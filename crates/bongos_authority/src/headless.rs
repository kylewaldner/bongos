//! The handoff of a project's authority without a window: the engine host's `authority-handoff`
//! commands. The engine host registers [`serve`] for them and tells [`connection_closed`] when a
//! connection to a project's socket goes.
//!
//! `statement {direction, dry_run}` plans the handoff through [`commands::prepare`], refuses as
//! the window's run would (a lane in the middle of a job, another engine's `handoff` lock), and
//! answers the plan text with the [`ProtectedChangeStatement`] a person signs: the handoff N+1 and
//! a fresh 128-bit nonce from the system's random source. The host keeps that statement in memory
//! in a slot of the connection that asked ([`StatementSlots`]): each connection holds at most one,
//! a new `statement` on it replaces only its own, and it is gone once the connection closes or
//! `github_lanes.setup.handoff_statement_seconds` pass. There is no cap over a project, so no
//! number of statements asked on other connections takes a connection's own slot. A dry run
//! answers the plan only and keeps nothing. Nothing is written to the project, its state or the
//! remote.
//!
//! `run {line}` on the connection that asked for the statement hands the authority over. It takes
//! the connection's statement out of its slot first ([`StatementSlots::take`]), so the nonce is
//! used once whatever happens next: a second `run`, a `run` on another connection or one after
//! the statement expired finds nothing and asks for a new statement. The line must name that
//! statement's nonce. The plan is then made again now, through the same path as `statement`,
//! with the same nonce and the method the line's statement carries, and the line is checked with
//! [`verify_person_proof`] against the statement made now (a line for another plan is refused),
//! the approvers chain of this machine's approvals directory ([`FileApprovers`], public key ids only: the key store is never
//! opened), the project's pinned approvers root and the `[approval]` rule of the definitions at
//! the statement's definitions commit. Agents count as unconfined here (chat agents are never
//! confined), so with the shipped defaults only a key in `[approval] paired_key_ids` passes, and
//! `weaker = "refuse"` refuses every line. Only then is the verified proof made the person at the
//! keyboard, named as the proof's approver ([`WorkContext::proven`]), and the handoff run as the
//! window runs it, except that the definitions change lands with the line as the person's land
//! approval (`ProjectRepo::land_handoff_with_proof`): this host has no approval signer, and the
//! landing check verifies the line against the change. The answer reports the direction, the
//! handoff number, the remote and the proof's mode line.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context as _, Result, anyhow};
use bongos_approvals::approvers::FileApprovers;
use bongos_approvals::person_command::{AcquiredMode, PersonCommandRefusal, proof_policy};
use bongos_approvals_model::{
    ProofMethod, ProofMode, ProofVerb, ProtectedChangeStatement, SignedProtectedChange,
    TrustedApprovers, before_files_digest, content_digest, plan_handoff_digest,
    verify_person_proof,
};
use bongos_project_repo::{
    ApprovalPolicy, AuthoritySettings, GithubLanesSettings, MAIN_BRANCH, ProjectRepo,
};
use bongos_project_repo_model::authority::EngineId;
use bongos_work_model::ProjectFile;
use bongos_work_model::commands::Context as WorkContext;
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use gpui::{App, AppContext as _, Global, Task};
use parking_lot::Mutex;
use serde_json::{Value, json};
use settings::Settings as _;

use crate::commands::{
    self, Direction, Executed, HandoffReport, Handoffs, Prepared, RealHandoffs, refusal_text,
};
use crate::handoff::{HANDOFF_LOCK, HandoffConfig, HandoffRefused, target_store, writer};
use crate::locks::RemoteLocks;
use bongos_core::time::{Clock, SystemClock};

/// The namespace of the engine host's handoff commands.
pub const HANDOFF_NAMESPACE: &str = "authority-handoff";

/// The file whose text a handoff statement binds as what the handoff replaces.
const PROJECT_FILE_PATH: &str = "definitions/project.toml";

/// What `run` says when the connection holds no statement.
pub const NO_STATEMENT: &str = "Refused: this connection holds no statement to run (it was used, \
                                expired or asked on another connection); ask for a new statement.";

/// Whether the agents of this process are confined. Chat agents are never confined, so neither
/// are the engine host's; it is no input, so no caller can say otherwise.
const AGENTS_CONFINED: bool = false;

/// A connection to the engine host, by the host's number for it.
pub type Connection = u64;

/// A statement the host keeps for one connection until it is used, replaced or dropped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outstanding {
    pub statement: ProtectedChangeStatement,
    pub direction: Direction,
    pub remote: String,
    /// When it is dropped, in seconds since the epoch by the slots' clock.
    pub expires_at: u64,
}

/// One connection's slot: the request being planned on it and the statement it holds.
struct Slot {
    request: u64,
    /// When the slot goes if nothing renews it: the statement's expiry, or for a request still
    /// being planned the expiry its statement would have had.
    expires_at: u64,
    outstanding: Option<Outstanding>,
}

/// The statements the host keeps, one slot per project and connection.
pub struct StatementSlots {
    clock: Arc<dyn Clock>,
    next_request: AtomicU64,
    slots: Mutex<HashMap<(String, Connection), Slot>>,
}

impl StatementSlots {
    /// Slots timed by `clock`.
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        StatementSlots {
            clock,
            next_request: AtomicU64::new(1),
            slots: Mutex::new(HashMap::new()),
        }
    }

    /// The seconds since the epoch by the slots' clock.
    pub fn now(&self) -> u64 {
        u64::try_from(self.clock.now().unix_seconds()).unwrap_or(0)
    }

    /// The statement `connection` holds for `project`, unless it expired (then it is dropped).
    pub fn outstanding(&self, project: &str, connection: Connection) -> Option<Outstanding> {
        let now = self.now();
        let mut slots = self.slots.lock();
        let key = (project.to_string(), connection);
        let slot = slots.get(&key)?;
        if slot.expires_at <= now {
            slots.remove(&key);
            return None;
        }
        slot.outstanding.clone()
    }

    /// How many statements are kept now, over every project and connection.
    pub fn outstanding_count(&self) -> usize {
        let now = self.now();
        self.slots
            .lock()
            .values()
            .filter(|slot| slot.outstanding.is_some() && slot.expires_at > now)
            .count()
    }

    /// Takes the statement `connection` holds for `project` out of its slot, unless it expired:
    /// it is used once. The slot is emptied either way.
    pub fn take(&self, project: &str, connection: Connection) -> Option<Outstanding> {
        let now = self.now();
        let slot = self
            .slots
            .lock()
            .remove(&(project.to_string(), connection))?;
        if slot.expires_at <= now {
            return None;
        }
        slot.outstanding
    }

    /// Drops what `connection` holds for `project`.
    pub fn connection_closed(&self, project: &str, connection: Connection) {
        self.slots.lock().remove(&(project.to_string(), connection));
    }

    /// Starts a request on `connection`, dropping the statement it held, and every expired slot.
    fn begin(&self, project: &str, connection: Connection, lifetime_seconds: u64) -> u64 {
        let now = self.now();
        let request = self.next_request.fetch_add(1, Ordering::SeqCst);
        let mut slots = self.slots.lock();
        slots.retain(|_, slot| slot.expires_at > now);
        slots.insert(
            (project.to_string(), connection),
            Slot {
                request,
                expires_at: now.saturating_add(lifetime_seconds),
                outstanding: None,
            },
        );
        request
    }

    /// Keeps `outstanding` for `connection`, unless the connection closed or asked again since
    /// `request` began.
    fn fill(
        &self,
        project: &str,
        connection: Connection,
        request: u64,
        outstanding: Outstanding,
    ) -> bool {
        let mut slots = self.slots.lock();
        match slots.get_mut(&(project.to_string(), connection)) {
            Some(slot) if slot.request == request => {
                slot.expires_at = outstanding.expires_at;
                slot.outstanding = Some(outstanding);
                true
            }
            _ => false,
        }
    }

    /// Forgets `request` if it is still the one being planned on `connection`.
    fn abandon(&self, project: &str, connection: Connection, request: u64) {
        let mut slots = self.slots.lock();
        let key = (project.to_string(), connection);
        if slots.get(&key).is_some_and(|slot| slot.request == request) {
            slots.remove(&key);
        }
    }
}

/// This process's slots, on the machine's clock.
struct GlobalSlots(Arc<StatementSlots>);

impl Global for GlobalSlots {}

/// This process's statement slots.
pub fn slots(cx: &mut App) -> Arc<StatementSlots> {
    if cx.try_global::<GlobalSlots>().is_none() {
        cx.set_global(GlobalSlots(Arc::new(StatementSlots::new(Arc::new(
            SystemClock,
        )))));
    }
    cx.global::<GlobalSlots>().0.clone()
}

/// Drops what `connection` to `project`'s socket holds.
pub fn connection_closed(project: &str, connection: Connection, cx: &mut App) {
    if let Some(slots) = cx.try_global::<GlobalSlots>() {
        slots.0.connection_closed(project, connection);
    }
}

/// What `statement` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatementRequest {
    pub direction: Direction,
    pub dry_run: bool,
    /// How the person will sign it.
    pub method: ProofMethod,
}

impl StatementRequest {
    /// Reads `{direction, dry_run, method}` (`method` is `keyring` unless `paired`).
    pub fn parse(payload: &Value) -> Result<Self> {
        let word = payload["direction"]
            .as_str()
            .context("the statement names no direction (to-github or to-local)")?;
        let direction = Direction::parse(word)
            .ok_or_else(|| anyhow!("unknown direction `{word}`; use to-github or to-local"))?;
        let method = match payload["method"].as_str() {
            None | Some("keyring") => ProofMethod::Keyring,
            Some("paired") => ProofMethod::Paired,
            Some(other) => return Err(anyhow!("unknown method `{other}`; use keyring or paired")),
        };
        Ok(StatementRequest {
            direction,
            dry_run: payload["dry_run"].as_bool().unwrap_or(false),
            method,
        })
    }
}

/// Serves one `authority-handoff` command from `connection` for `repo`, whose writer this
/// process holds, as `engine`.
pub fn serve(
    payload: Value,
    repo: ProjectRepo,
    engine: EngineId,
    connection: Connection,
    cx: &mut App,
) -> Task<Result<Value>> {
    enum Verb {
        Statement(StatementRequest),
        Run(String),
    }
    let verb = match payload["verb"].as_str() {
        Some("statement") => StatementRequest::parse(&payload).map(Verb::Statement),
        Some("run") => payload["line"]
            .as_str()
            .map(|line| Verb::Run(line.to_string()))
            .context("the run names no line (the signed proof line of the statement)"),
        Some(verb) => Err(anyhow!("unknown authority-handoff verb `{verb}`")),
        None => Err(anyhow!("the authority-handoff command names no verb")),
    };
    // A run takes the connection's statement whatever it answers, so a refusal before the run
    // proper still uses the nonce.
    let is_run = payload["verb"].as_str() == Some("run");
    let verb = match verb {
        Ok(verb) => verb,
        Err(error) => {
            if is_run {
                slots(cx).take(&repo.location().id, connection);
            }
            return Task::ready(Err(error));
        }
    };
    let system = match repo.opened_authority() {
        Some(opened) => Ok(opened.record().clone()),
        None => repo.authority_record(),
    };
    let record = match system {
        Ok(record) => record,
        Err(error) => {
            if is_run {
                slots(cx).take(&repo.location().id, connection);
            }
            return Task::ready(Err(anyhow!("Hand over authority: {error:#}")));
        }
    };
    let remote = record
        .remote
        .clone()
        .filter(|remote| !remote.trim().is_empty())
        .or_else(|| repo.location().remote.clone())
        .unwrap_or_else(|| "origin".to_string());
    let lifetime_seconds = GithubLanesSettings::try_get(cx)
        .map(|settings| settings.setup.handoff_statement_seconds)
        .unwrap_or(bongos_project_repo::DEFAULT_SETUP_HANDOFF_STATEMENT_SECONDS);
    repo.use_installed_hooks(cx);
    let config = HandoffConfig::new(
        repo,
        engine,
        remote,
        cx.background_executor().clone(),
        AuthoritySettings::get_global(cx).clone(),
    );
    let slots = slots(cx);
    let answering = match verb {
        Verb::Statement(request) => statement(
            config,
            record.system,
            request,
            slots,
            connection,
            u64::from(lifetime_seconds),
        ),
        Verb::Run(line) => run(
            config,
            record.system,
            line,
            slots,
            connection,
            machine_trust(bongos_approvals::approvals_dir(paths::data_dir())),
        ),
    };
    cx.background_spawn(answering)
}

/// What a proof line is checked against: the approvers chain and the project's pinned root.
pub struct Trust {
    pub approvers: Arc<dyn TrustedApprovers>,
    /// The project's pinned approvers root ([`ProjectRepo::pinned_approval_root`]).
    pub pinned_root: Option<String>,
}

/// Reads the [`Trust`] of a project when a `run` checks its line.
pub type LoadTrust = Box<dyn FnOnce(&ProjectRepo) -> Result<Trust> + Send>;

/// The trust of this machine: the approvers chain listed in `approvals_dir` (public keys only;
/// one that cannot be read trusts no one) and the project's pinned root.
pub fn machine_trust(approvals_dir: PathBuf) -> LoadTrust {
    Box::new(move |repo| {
        let pinned_root = repo.pinned_approval_root().map_err(|error| {
            anyhow!("Refused: this project's pinned approvers root cannot be read: {error:#}")
        })?;
        Ok(Trust {
            approvers: Arc::new(FileApprovers::load(&approvals_dir).unwrap_or_default()),
            pinned_root,
        })
    })
}

/// Hands `config`'s project, now under `system`, over as the person whose signed proof `line`
/// is, with the statement `connection` holds in `slots`. See the module docs for the checks. A
/// refusal or a failure is the error, with the window's words.
///
/// The statement is taken before this returns, so it is used once whether or not the line then
/// verifies and the handoff then runs.
pub fn run(
    config: HandoffConfig,
    system: String,
    line: String,
    slots: Arc<StatementSlots>,
    connection: Connection,
    trust: LoadTrust,
) -> BoxFuture<'static, Result<Value>> {
    let project = config.repo.location().id.clone();
    let taken = slots.take(&project, connection);
    Box::pin(async move {
        let outstanding = taken.ok_or_else(|| anyhow!(NO_STATEMENT))?;
        let line = line.trim();
        let signed = SignedProtectedChange::from_line(line)
            .map_err(|refusal| anyhow!(PersonCommandRefusal::from(refusal).to_string()))?;
        if signed.statement.nonce != outstanding.statement.nonce {
            return Err(anyhow!(
                "Refused: the proof line does not name this connection's statement (another \
                 nonce); the statement is used, so ask for a new one and sign it."
            ));
        }

        // The statement as it would be made now, for the same handoff and nonce, and with the
        // method the line's statement carries: the person's command signs it as `keyring` or,
        // when it paired, as `paired`, whichever the statement asked for.
        let request = StatementRequest {
            direction: outstanding.direction,
            dry_run: false,
            method: signed.statement.method,
        };
        let nonce = Some(outstanding.statement.nonce.clone());
        let expected = match plan_statement(&config, &system, request, nonce, &slots, 0).await? {
            Planned::Statement(_, now) => now.statement,
            Planned::DryRun(_) => return Err(anyhow!("a run is no dry run")),
        };

        let trust = trust(&config.repo)?;
        let approval = approval_policy_at(&config.repo, &expected.definitions_commit).await;
        let policy = proof_policy(&approval, AGENTS_CONFINED);
        let now = slots_time(&slots);
        let verified = verify_person_proof(
            line,
            &expected,
            &*trust.approvers,
            trust.pinned_root.as_deref(),
            &policy,
            now,
        )
        .map_err(|refusal| anyhow!(PersonCommandRefusal::from(refusal).to_string()))?;
        let proof = mode_line(verified.mode(), verified.approver());

        // The person is the proof's approver, and the definitions change lands with the line:
        // this host has no approval signer, and the line is the person's signature.
        let last = Arc::new(Mutex::new(None));
        let handoffs = Recorded {
            inner: RealHandoffs::new(config, system, now, None)
                .with_proof(WorkContext::proven(verified), line.to_string()),
            last: last.clone(),
        };
        match commands::execute(&handoffs, true).await {
            Executed::Done(progress) => {
                let report = last
                    .lock()
                    .take()
                    .context("the handoff ran without a report")?;
                Ok(json!({
                    "handed_over": true,
                    "direction": report.direction.as_word(),
                    "handoff": report.target,
                    "remote": report.remote,
                    "landed": report.landed,
                    "proof": proof,
                    "progress": progress,
                }))
            }
            Executed::Stopped(text) => Err(anyhow!(
                "{proof}\n{text}\nThe statement was used: ask for a new one to run again."
            )),
            Executed::Declined => Err(anyhow!("the handoff was not confirmed")),
        }
    })
}

/// The mode line of a proof accepted in `mode`, as the person's command prints it.
fn mode_line(mode: ProofMode, approver: &str) -> String {
    let acquired = match mode {
        ProofMode::Verified => AcquiredMode::Verified,
        ProofMode::Paired => AcquiredMode::Paired,
        ProofMode::Weaker => AcquiredMode::KeyringWeaker,
    };
    acquired.line(approver)
}

/// The `[approval]` rule of the project file at `commit`. A file that cannot be read or parsed
/// gives the strict rule, which lists no paired key, so every line is refused while agents are
/// unconfined.
async fn approval_policy_at(repo: &ProjectRepo, commit: &str) -> ApprovalPolicy {
    project_file_at(repo, commit)
        .await
        .and_then(|text| toml::from_str::<ProjectFile>(&text).ok())
        .and_then(|project| ApprovalPolicy::parse(Some(&project)).ok())
        .unwrap_or_else(ApprovalPolicy::strict)
}

/// The slots' clock as a time.
fn slots_time(slots: &StatementSlots) -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp(slots.now() as i64, 0).unwrap_or_default()
}

/// Plans the handoff of `config`'s project, now under `system`, for `connection` and answers the
/// plan and the statement to sign, kept in `slots` for `lifetime_seconds`. A dry run answers the
/// plan only. A refusal or a failure is the error, with the window's words; nothing is kept then.
///
/// The connection's slot is taken before this returns, so a close of the connection told after
/// it drops what the planning keeps.
pub fn statement(
    config: HandoffConfig,
    system: String,
    request: StatementRequest,
    slots: Arc<StatementSlots>,
    connection: Connection,
    lifetime_seconds: u64,
) -> BoxFuture<'static, Result<Value>> {
    let project = config.repo.location().id.clone();
    let ticket = (!request.dry_run).then(|| slots.begin(&project, connection, lifetime_seconds));
    Box::pin(async move {
        let planned =
            plan_statement(&config, &system, request, None, &slots, lifetime_seconds).await;
        match (planned, ticket) {
            (Ok(Planned::DryRun(plan)), _) => Ok(json!({ "dry_run": true, "plan": plan })),
            (Ok(Planned::Statement(plan, outstanding)), Some(request)) => {
                // A connection that closed or asked again meanwhile keeps nothing of this one.
                if !slots.fill(&project, connection, request, outstanding.clone()) {
                    return Err(anyhow!(
                        "Hand over authority: the statement was dropped while it was planned \
                         (its connection closed or asked for another)"
                    ));
                }
                Ok(statement_json(&plan, &outstanding, slots.now()))
            }
            (Ok(Planned::Statement(..)), None) => Err(anyhow!("a dry run keeps no statement")),
            (Err(error), ticket) => {
                if let Some(request) = ticket {
                    slots.abandon(&project, connection, request);
                }
                Err(error)
            }
        }
    })
}

enum Planned {
    DryRun(String),
    Statement(String, Outstanding),
}

/// The handoffs of a project through [`RealHandoffs`], keeping the last plan made.
struct Recorded {
    inner: RealHandoffs,
    last: Arc<Mutex<Option<HandoffReport>>>,
}

impl Handoffs for Recorded {
    fn system(&self) -> String {
        self.inner.system()
    }

    fn hand_over(&self, dry_run: bool) -> BoxFuture<'static, Result<HandoffReport>> {
        let planning = self.inner.hand_over(dry_run);
        let last = self.last.clone();
        Box::pin(async move {
            let report = planning.await?;
            *last.lock() = Some(report.clone());
            Ok(report)
        })
    }
}

/// Plans the handoff and makes the statement to sign, with `nonce` (a fresh one when `None`).
/// `statement` and `run` both plan through here, so a run checks its line against the statement
/// `statement` would make now.
async fn plan_statement(
    config: &HandoffConfig,
    system: &str,
    request: StatementRequest,
    nonce: Option<String>,
    slots: &StatementSlots,
    lifetime_seconds: u64,
) -> Result<Planned> {
    if let Some(direction) = Direction::from_system(system)
        && direction != request.direction
    {
        let refused = match request.direction {
            Direction::ToGithub => HandoffRefused::NotLocal {
                system: system.to_string(),
            },
            Direction::ToLocal => HandoffRefused::NotGithub {
                system: system.to_string(),
            },
        };
        return Err(anyhow!(refusal_text(&refused.into())));
    }
    let last = Arc::new(Mutex::new(None));
    let handoffs = Recorded {
        inner: RealHandoffs::new(config.clone(), system.to_string(), slots_time(slots), None),
        last: last.clone(),
    };
    let plan = match commands::prepare(&handoffs, request.dry_run).await {
        Prepared::Stopped(text) => return Err(anyhow!(text)),
        Prepared::DryRun(text) => return Ok(Planned::DryRun(text)),
        Prepared::Confirm { plan, .. } => plan,
    };
    let report = last
        .lock()
        .take()
        .context("the handoff was planned without a plan")?;

    // What the run refuses before it changes anything, asked now so the person signs nothing
    // that would be refused: a lane in the middle of a job here, another engine's handoff lock.
    let activity = config.activity.running();
    if !activity.is_empty() {
        return Err(anyhow!(refusal_text(
            &HandoffRefused::WorkRunning { activity }.into()
        )));
    }
    let store = target_store(config, report.target);
    let first_use = match store.inner.fetch().await {
        Ok(refs) => refs.is_empty(),
        Err(error) => {
            return Err(anyhow!(refusal_text(&anyhow!(error).context(format!(
                "the remote {} cannot be reached",
                report.remote
            )))));
        }
    };
    let locks = RemoteLocks::new(
        &store,
        writer(&config.repo)?,
        config.lock_clock.clone(),
        config.lock_expiry_seconds,
    );
    let lock = locks.view(HANDOFF_LOCK).await.map_err(|error| {
        anyhow!(refusal_text(&anyhow!(error).context(format!(
            "the remote {} cannot be reached",
            report.remote
        ))))
    })?;
    if let Some(lock) = lock
        && lock.record.holder != config.engine
    {
        return Err(anyhow!(refusal_text(
            &HandoffRefused::LockHeld {
                holder: lock.record.holder,
                age_seconds: lock.age_seconds,
            }
            .into()
        )));
    }

    let mut plan = plan;
    if report.direction == Direction::ToGithub {
        if first_use {
            plan.push_str(&format!(
                "The remote holds no state yet: it is created at handoff {}\n",
                report.target
            ));
        } else {
            plan.push_str(&format!(
                "The remote state is created at handoff {}\n",
                report.target
            ));
        }
    }

    let commit = definitions_commit(&config.repo).await?;
    let nonce = match nonce {
        Some(nonce) => nonce,
        None => fresh_nonce()?,
    };
    let statement = ProtectedChangeStatement {
        project_id: config.repo.location().id.clone(),
        verb: ProofVerb::HandOver,
        plan_digest: plan_handoff_digest(report.direction.as_word(), report.target, &report.remote),
        before_digest: before_digest(&config.repo, &commit).await,
        definitions_commit: commit,
        handoff: Some(report.target),
        nonce,
        method: request.method,
    };
    Ok(Planned::Statement(
        plan,
        Outstanding {
            statement,
            direction: report.direction,
            remote: report.remote,
            expires_at: slots.now().saturating_add(lifetime_seconds),
        },
    ))
}

/// The main commit of the project's repository, whose definitions the plan was made from.
async fn definitions_commit(repo: &ProjectRepo) -> Result<String> {
    repo.git()
        .rev_parse(&repo.location().repository, MAIN_BRANCH)
        .await
        .context("reading the project's main commit")
}

/// The digest of the project file at `commit`: the `[authority]` table the handoff replaces.
async fn before_digest(repo: &ProjectRepo, commit: &str) -> String {
    let text = project_file_at(repo, commit).await;
    before_files_digest(&[(PROJECT_FILE_PATH, text.as_deref())])
}

/// The text of the project file at `commit`, when it has one.
async fn project_file_at(repo: &ProjectRepo, commit: &str) -> Option<String> {
    if commit.is_empty() {
        return None;
    }
    repo.git()
        .run(
            &repo.location().repository,
            &["show", &format!("{commit}:{PROJECT_FILE_PATH}")],
        )
        .await
        .ok()
}

/// 128 bits from the system's random source, as 32 hex digits.
fn fresh_nonce() -> Result<String> {
    use ring::rand::{SecureRandom as _, SystemRandom};
    let mut bytes = [0u8; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow!("the system's random source failed"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn statement_json(plan: &str, outstanding: &Outstanding, now: u64) -> Value {
    let statement = &outstanding.statement;
    let signing_bytes = statement.signing_bytes();
    json!({
        "dry_run": false,
        "plan": plan,
        "direction": outstanding.direction.as_word(),
        "remote": outstanding.remote,
        "expires_in_seconds": outstanding.expires_at.saturating_sub(now),
        "statement": {
            "project_id": statement.project_id,
            "verb": statement.verb.as_word(),
            "definitions_commit": statement.definitions_commit,
            "plan_digest": statement.plan_digest,
            "before_digest": statement.before_digest,
            "handoff": statement.handoff,
            "nonce": statement.nonce,
            "method": statement.method.as_word(),
            "signing_bytes_hex": signing_bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>(),
            "digest": content_digest(&signing_bytes),
        },
    })
}

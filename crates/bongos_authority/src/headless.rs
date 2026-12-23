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

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context as _, Result, anyhow};
use bongos_approvals_model::{
    ProofMethod, ProofVerb, ProtectedChangeStatement, before_files_digest, content_digest,
    plan_handoff_digest,
};
use bongos_project_repo::{AuthoritySettings, GithubLanesSettings, MAIN_BRANCH, ProjectRepo};
use bongos_project_repo_model::authority::EngineId;
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use gpui::{App, AppContext as _, Global, Task};
use parking_lot::Mutex;
use serde_json::{Value, json};
use settings::Settings as _;

use crate::commands::{
    self, Direction, HandoffReport, Handoffs, Prepared, RealHandoffs, refusal_text,
};
use crate::handoff::{HANDOFF_LOCK, HandoffConfig, HandoffRefused, target_store, writer};
use crate::locks::{LockClock, RemoteLocks, SystemClock};

/// The namespace of the engine host's handoff commands.
pub const HANDOFF_NAMESPACE: &str = "authority-handoff";

/// The file whose text a handoff statement binds as what the handoff replaces.
const PROJECT_FILE_PATH: &str = "definitions/project.toml";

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
    clock: Arc<dyn LockClock>,
    next_request: AtomicU64,
    slots: Mutex<HashMap<(String, Connection), Slot>>,
}

impl StatementSlots {
    /// Slots timed by `clock`.
    pub fn new(clock: Arc<dyn LockClock>) -> Self {
        StatementSlots {
            clock,
            next_request: AtomicU64::new(1),
            slots: Mutex::new(HashMap::new()),
        }
    }

    /// The seconds since the epoch by the slots' clock.
    pub fn now(&self) -> u64 {
        self.clock.now()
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
    match payload["verb"].as_str() {
        Some("statement") => {}
        Some(verb) => return Task::ready(Err(anyhow!("unknown authority-handoff verb `{verb}`"))),
        None => return Task::ready(Err(anyhow!("the authority-handoff command names no verb"))),
    }
    let request = match StatementRequest::parse(&payload) {
        Ok(request) => request,
        Err(error) => return Task::ready(Err(error)),
    };
    let system = match repo.opened_authority() {
        Some(opened) => Ok(opened.record().clone()),
        None => repo.authority_record(),
    };
    let record = match system {
        Ok(record) => record,
        Err(error) => return Task::ready(Err(anyhow!("Hand over authority: {error:#}"))),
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
    let config = HandoffConfig::new(
        repo,
        engine,
        remote,
        cx.background_executor().clone(),
        AuthoritySettings::get_global(cx).clone(),
    );
    let slots = slots(cx);
    let planning = statement(
        config,
        record.system,
        request,
        slots,
        connection,
        u64::from(lifetime_seconds),
    );
    cx.background_spawn(planning)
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
        let planned = plan_statement(&config, &system, request, &slots, lifetime_seconds).await;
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

async fn plan_statement(
    config: &HandoffConfig,
    system: &str,
    request: StatementRequest,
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
    let now = DateTime::<Utc>::from_timestamp(slots.now() as i64, 0).unwrap_or_default();
    let last = Arc::new(Mutex::new(None));
    let handoffs = Recorded {
        inner: RealHandoffs::new(config.clone(), system.to_string(), now, None),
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

    let statement = ProtectedChangeStatement {
        project_id: config.repo.location().id.clone(),
        verb: ProofVerb::HandOver,
        definitions_commit: definitions_commit(&config.repo).await?,
        plan_digest: plan_handoff_digest(report.direction.as_word(), report.target, &report.remote),
        before_digest: before_digest(&config.repo).await?,
        handoff: Some(report.target),
        nonce: fresh_nonce()?,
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

/// The digest of the project file at main: the `[authority]` table the handoff replaces.
async fn before_digest(repo: &ProjectRepo) -> Result<String> {
    let commit = definitions_commit(repo).await?;
    let text = repo
        .git()
        .run(
            &repo.location().repository,
            &["show", &format!("{commit}:{PROJECT_FILE_PATH}")],
        )
        .await
        .ok();
    Ok(before_files_digest(&[(PROJECT_FILE_PATH, text.as_deref())]))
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

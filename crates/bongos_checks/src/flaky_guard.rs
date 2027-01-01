//! The landing guard of the flaky test registry: the `flaky-registry` landing check over every
//! change that touches `definitions/checks/flaky.toml`.
//!
//! A change a person makes passes: a person may add, edit or remove entries. Any other change
//! (an agent's, a workflow's, the healer's, the engine's own writer's) is diffed against master's
//! registry and passes only when every difference is an added entry, an entry pointed at another
//! fix queue item (a relink), or a removed entry, each with a matching proof row in the state of
//! the engine the landing runs in: the row of the test's signature and the change's kind, naming
//! the same check and key byte for byte and the same item, whose record ids are this engine's
//! evidence records with a first-time flake of that test (an add), a sighting of it (a relink:
//! a known flake, a first-time one, or a registered test not accepted past the rate threshold),
//! or the repeat runs of its closing record (a remove). A change of `version` or `[registry]`, of
//! any other field of an entry, and a change with no such proof are refused with the line.
//!
//! The proofs are read where the landing runs ([`ProofSource`]): a job that lands through
//! another engine finds no proof there. A state read that fails is a no verdict, never a pass. A
//! proof row whose change master already holds proves nothing more and is deleted by
//! [`prune_proofs`]; a proof whose landing never happened proves only that one change.
//!
//! The registry writer's own changes (author the workflow [`WRITER`], made by no run) need an
//! approval like any job's: [`FlakyWriterScope`], an approval hook of the `declared-scope` rule,
//! approves one that changes only `definitions/checks/flaky.toml` and only by entries added,
//! relinked or removed. It reads no proof: the `flaky-registry` check, which every such landing
//! runs, refuses a difference without one.
//!
//! The guard is registered at startup whatever `task_checks.flaky_registry` says: the engine
//! reads that setting afresh on every run, so a change that lands while it is off would otherwise
//! reach master unchecked and be honored once it is turned on.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use bongos_checks_model::decl::Severity;
use bongos_checks_model::flaky::{
    self, Entry, FlakeId, FlakyOutcome, Platform, Registry, TestVerdict,
};
use bongos_project_repo::{
    ApprovalHook, ApprovalHooks, ApprovalInput, ApprovalOpinion, AutomaticRule, CheckInput,
    CheckOutcome, CheckPhase, LandingCheck, LandingChecks, StateRead, StateTx,
};
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_project_repo_model::{AuthorKind, ChangeSummary};
use bongos_work_model::Author;
use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::future::BoxFuture;
use gpui::{App, Context, Entity};

use crate::engine::ChecksEngine;
use crate::error::ChecksError;
use crate::evidence_store::EVIDENCE_NAMESPACE;
use crate::flaky_state::{
    ChangeKind, ClosingRow, ProofRow, delete_proof, proof_key, scan_closing, scan_proof,
    scan_proof_in,
};
use crate::flaky_writer::{RegistryChange, WRITER};

/// The name of the landing check.
pub const FLAKY_REGISTRY: &str = "flaky-registry";
/// How a refusal of the registry file begins.
const FILE: &str = "flaky.toml";

/// Registers the `flaky-registry` landing check, whose proofs `engine` reads from its own state,
/// and the [`FlakyWriterScope`] approval hook, whatever `task_checks.flaky_registry` says.
pub fn register(engine: &Entity<ChecksEngine>, cx: &mut App) {
    let (sender, receiver) = smol::channel::unbounded::<ProofQuery>();
    let engine = engine.downgrade();
    cx.spawn(async move |cx| {
        while let Ok(query) = receiver.recv().await {
            let Ok(answer) =
                engine.update(cx, |engine, cx| engine.proof_facts(&query.project_id, cx))
            else {
                break;
            };
            query.reply.send(answer).ok();
        }
    })
    .detach();
    LandingChecks::register(
        Arc::new(FlakyRegistryGuard::new(Arc::new(EngineProofs(sender)))),
        cx,
    );
    ApprovalHooks::register(Arc::new(FlakyWriterScope), cx);
}

/// The approval hook of the registry writer's own changes (see the module docs).
pub struct FlakyWriterScope;

impl FlakyWriterScope {
    pub const NAME: &'static str = "flaky-registry-writer";
}

impl ApprovalHook for FlakyWriterScope {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn rule(&self) -> Option<AutomaticRule> {
        Some(AutomaticRule::DeclaredScope)
    }

    fn judge(&self, input: &ApprovalInput) -> ApprovalOpinion {
        let author = &input.meta.author;
        if !is_writer(author) {
            return ApprovalOpinion::NoOpinion;
        }
        let paths: Vec<&str> = input
            .summary
            .files
            .iter()
            .map(|(path, _)| path.as_str())
            .collect();
        let texts = registry_text(input.master_root)
            .and_then(|master| Ok((master, registry_text(input.change_root)?)));
        match texts {
            Ok((master, change)) => {
                writer_opinion(author, &paths, master.as_deref(), change.as_deref())
            }
            Err(error) => ApprovalOpinion::NeedsPerson(error.to_string()),
        }
    }
}

/// Whether `author` is the registry writer: the workflow [`WRITER`], named by no run (a run's
/// change names its run, so no job's change passes for the writer's).
fn is_writer(author: &Author) -> bool {
    author.kind() == AuthorKind::Workflow && author.name == WRITER && author.run.is_none()
}

/// What [`FlakyWriterScope`] says of a change by `author` of the files `paths` (relative to
/// `definitions/`), with master's and the change's registry texts.
pub fn writer_opinion(
    author: &Author,
    paths: &[&str],
    master: Option<&str>,
    change: Option<&str>,
) -> ApprovalOpinion {
    if !is_writer(author) {
        return ApprovalOpinion::NoOpinion;
    }
    if paths.is_empty() || paths.iter().any(|path| *path != flaky::REGISTRY_PATH) {
        return ApprovalOpinion::NeedsPerson(format!(
            "the registry writer may change only {}",
            flaky::REGISTRY_PATH
        ));
    }
    match diff(master, change) {
        Ok(differences) if !differences.is_empty() => ApprovalOpinion::Approve(format!(
            "the flaky registry writer changed only {} entries of {} (the {FLAKY_REGISTRY} check proves each)",
            differences.len(),
            flaky::REGISTRY_PATH
        )),
        Ok(_) => ApprovalOpinion::NeedsPerson(format!(
            "the registry writer's change does not change an entry of {}",
            flaky::REGISTRY_PATH
        )),
        Err(refusals) => ApprovalOpinion::NeedsPerson(refusals.join("; ")),
    }
}

/// What the guard reads of the landing engine's state: the proof rows by their
/// `<signature>/<change kind>` key, the closing rows by signature, and the flaky outcome of each
/// evidence record a proof names, by record id (`None`: a record with no outcome).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProofFacts {
    pub proofs: BTreeMap<String, ProofRow>,
    pub closing: BTreeMap<String, ClosingRow>,
    pub records: BTreeMap<String, Option<FlakyOutcome>>,
}

/// Reads the [`ProofFacts`] of a state store. Only the evidence records a proof names are
/// decoded; a record id with no record is absent from `records`.
pub fn read_facts(read: &StateRead) -> Result<ProofFacts> {
    let proofs: BTreeMap<String, ProofRow> = scan_proof(read)?.into_iter().collect();
    let closing = scan_closing(read)?.into_iter().collect();
    let wanted: BTreeSet<&str> = proofs
        .values()
        .flat_map(|row| row.record_ids.iter().map(String::as_str))
        .collect();
    let mut records = BTreeMap::new();
    if !wanted.is_empty() {
        for (key, value) in read.kv(EVIDENCE_NAMESPACE).scan("")? {
            let id = key.rsplit('/').next().unwrap_or(&key);
            if !wanted.contains(id) {
                continue;
            }
            let record: bongos_checks_model::EvidenceRecord = value
                .try_into()
                .map_err(|error| anyhow::anyhow!("reading the evidence record {key}: {error}"))?;
            records.insert(record.id.clone(), record.flaky);
        }
    }
    Ok(ProofFacts {
        proofs,
        closing,
        records,
    })
}

/// Where the guard reads the proofs of the project a landing is for.
pub trait ProofSource: Send + Sync + 'static {
    fn facts(&self, project_id: &str) -> BoxFuture<'static, Result<ProofFacts, ChecksError>>;
}

/// A question for the engine: the [`ProofFacts`] of a project's state.
struct ProofQuery {
    project_id: String,
    reply: oneshot::Sender<Result<ProofFacts, ChecksError>>,
}

/// The proofs of the engine of this process, asked on its thread.
struct EngineProofs(smol::channel::Sender<ProofQuery>);

impl ProofSource for EngineProofs {
    fn facts(&self, project_id: &str) -> BoxFuture<'static, Result<ProofFacts, ChecksError>> {
        let (reply, answer) = oneshot::channel();
        let sent = self
            .0
            .try_send(ProofQuery {
                project_id: project_id.to_string(),
                reply,
            })
            .is_ok();
        async move {
            if !sent {
                return Err(ChecksError::EngineNotRunning);
            }
            answer
                .await
                .unwrap_or_else(|_| Err(ChecksError::EngineStopped))
        }
        .boxed()
    }
}

impl ChecksEngine {
    /// The [`ProofFacts`] of the state of `project_id` as this engine holds it.
    fn proof_facts(
        &self,
        project_id: &str,
        cx: &mut Context<Self>,
    ) -> Result<ProofFacts, ChecksError> {
        let project =
            self.source
                .project(project_id, cx)
                .ok_or_else(|| ChecksError::ProjectNotOpen {
                    project: project_id.to_string(),
                })?;
        let state = project
            .state()
            .ok_or_else(|| ChecksError::ProjectStateNotOpen {
                project: project_id.to_string(),
            })?;
        state
            .read(read_facts)
            .map_err(|error| ChecksError::ReadingProofs(format!("{error:#}")))
    }
}

/// The `flaky-registry` landing check.
pub struct FlakyRegistryGuard {
    proofs: Arc<dyn ProofSource>,
}

impl FlakyRegistryGuard {
    pub fn new(proofs: Arc<dyn ProofSource>) -> Self {
        Self { proofs }
    }
}

/// Whether the change touches `definitions/checks/flaky.toml`.
pub fn touches_registry(summary: &ChangeSummary) -> bool {
    summary
        .files
        .iter()
        .any(|(path, _)| path == flaky::REGISTRY_PATH)
}

/// The kind a change is judged by: the change's own author when that is a job, otherwise the one
/// asking for the landing (as the landing's protected checks judge it).
pub fn judged_kind(change_author: Option<AuthorKind>, lander: AuthorKind) -> AuthorKind {
    match change_author {
        Some(
            kind @ (AuthorKind::Agent
            | AuthorKind::Workflow
            | AuthorKind::Healer
            | AuthorKind::Unattributed),
        ) => kind,
        _ => lander,
    }
}

/// The registry text of the tree at `root`: `Ok(None)` when it has none; a file that is not
/// UTF-8 reads as text that does not parse.
fn registry_text(root: &Path) -> Result<Option<String>, ChecksError> {
    let path = root.join(DEFINITIONS_DIR).join(flaky::REGISTRY_PATH);
    match std::fs::read(&path) {
        Ok(bytes) => Ok(Some(
            String::from_utf8(bytes).unwrap_or_else(|_| "\0 not valid UTF-8".to_string()),
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(ChecksError::ReadingRegistry {
            path: flaky::REGISTRY_PATH.to_string(),
            why: error.to_string(),
        }),
    }
}

impl LandingCheck for FlakyRegistryGuard {
    fn name(&self) -> &str {
        FLAKY_REGISTRY
    }

    fn phase(&self) -> CheckPhase {
        CheckPhase::InQueue
    }

    fn applies(&self, summary: &ChangeSummary) -> bool {
        touches_registry(summary)
    }

    fn run(&self, input: CheckInput) -> BoxFuture<'static, CheckOutcome> {
        let texts = registry_text(input.master_root)
            .and_then(|master| Ok((master, registry_text(input.root)?)));
        let author = judged_kind(
            input.summary.author.as_ref().map(|author| author.kind()),
            input.meta.author.kind(),
        );
        let project_id = input.project.id.clone();
        let proofs = self.proofs.clone();
        async move {
            let (master, change) = match texts {
                Ok(texts) => texts,
                Err(error) => return CheckOutcome::no_verdict(error.to_string()),
            };
            guard(
                GuardInput {
                    master: master.as_deref(),
                    change: change.as_deref(),
                    author,
                    project_id: project_id.as_deref(),
                },
                &*proofs,
            )
            .await
        }
        .boxed()
    }
}

/// What the guard judges.
pub struct GuardInput<'a> {
    /// Master's registry text; `None` when master has none.
    pub master: Option<&'a str>,
    /// The change's registry text; `None` when the change has none.
    pub change: Option<&'a str>,
    /// The kind the change is judged by ([`judged_kind`]).
    pub author: AuthorKind,
    pub project_id: Option<&'a str>,
}

/// The guard's verdict on a change (see the module docs). The proofs are read only when a job's
/// change has differences that need them.
pub async fn guard(input: GuardInput<'_>, proofs: &dyn ProofSource) -> CheckOutcome {
    if input.master == input.change || input.author == AuthorKind::Person {
        return CheckOutcome::Pass;
    }
    let differences = match diff(input.master, input.change) {
        Ok(differences) => differences,
        Err(refusals) => return CheckOutcome::from_refusals(refusals),
    };
    if differences.is_empty() {
        return CheckOutcome::Pass;
    }
    let Some(project_id) = input.project_id else {
        return CheckOutcome::no_verdict("the project has no id");
    };
    match proofs.facts(project_id).await {
        Ok(facts) => CheckOutcome::from_refusals(unproven(&differences, &facts)),
        Err(error) => {
            CheckOutcome::no_verdict(format!("the flaky proofs could not be read: {error}"))
        }
    }
}

/// One difference of a change's registry from master's that a job may make with a proof.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Difference {
    /// An entry master does not have (as the change has it).
    Add(Entry),
    /// An entry whose item alone changed (as the change has it).
    Relink(Entry),
    /// An entry the change does not have (as master has it).
    Remove(Entry),
}

/// The line of the `[registry]` table in `text`, or 1.
fn registry_line(text: &str) -> usize {
    text.lines()
        .position(|line| line.trim_start().starts_with("[registry]"))
        .map_or(1, |index| index + 1)
}

/// The differences of the change's registry from master's, or the refusals of what no job may
/// change: the file created or deleted, a file that does not parse, `version` or `[registry]`,
/// and any field of an entry besides its item.
pub fn diff(master: Option<&str>, change: Option<&str>) -> Result<Vec<Difference>, Vec<String>> {
    let (master, change) = match (master, change) {
        (None, None) => return Ok(Vec::new()),
        (Some(_), None) => {
            return Err(vec![format!(
                "{FILE}: a job may not delete the registry; a person removes it"
            )]);
        }
        (None, Some(_)) => {
            return Err(vec![format!(
                "{FILE}: line 1: a job may not create the registry; a person creates it with its queue"
            )]);
        }
        (Some(master), Some(change)) => (master, change),
    };
    let errors = |findings: &[bongos_checks_model::Finding]| -> Vec<String> {
        findings
            .iter()
            .filter(|finding| finding.severity == Severity::Error)
            .map(|finding| {
                format!(
                    "{FILE}: line {}: {}",
                    finding.line.unwrap_or(1),
                    finding.message
                )
            })
            .collect()
    };
    let (new, findings) = flaky::parse(change);
    let refused = errors(&findings);
    if !refused.is_empty() {
        return Err(refused);
    }
    let (old, findings) = flaky::parse(master);
    if !errors(&findings).is_empty() {
        return Err(vec![format!(
            "{FILE}: master's registry is invalid; only a person may change it"
        )]);
    }
    let mut refusals = Vec::new();
    if old.queue != new.queue {
        refusals.push(format!(
            "{FILE}: line {}: a job may not change [registry]",
            registry_line(change)
        ));
    }
    let mut differences = Vec::new();
    for entry in &new.tests {
        match old.lookup(&FlakeId::new(&entry.check, &entry.key), Platform::default()) {
            None => differences.push(Difference::Add(entry.clone())),
            Some(before) => {
                let same_but_item = before.group == entry.group
                    && before.first_seen == entry.first_seen
                    && before.evidence == entry.evidence;
                if !same_but_item {
                    refusals.push(format!(
                        "{FILE}: line {}: a job may change only the item of an existing entry",
                        entry.line
                    ));
                } else if before.item != entry.item {
                    differences.push(Difference::Relink(entry.clone()));
                }
            }
        }
    }
    for entry in &old.tests {
        if new
            .lookup(&FlakeId::new(&entry.check, &entry.key), Platform::default())
            .is_none()
        {
            differences.push(Difference::Remove(entry.clone()));
        }
    }
    if refusals.is_empty() {
        Ok(differences)
    } else {
        Err(refusals)
    }
}

/// The proof row of `kind` for `entry`, when it names the entry's check and key byte for byte.
fn proof_of<'a>(facts: &'a ProofFacts, entry: &Entry, kind: ChangeKind) -> Option<&'a ProofRow> {
    let key = proof_key(
        &Registry::signature(&FlakeId::new(&entry.check, &entry.key), Platform::default()),
        kind,
    );
    facts.proofs.get(&key).filter(|row| {
        row.change == kind.as_str()
            && row.check == entry.check
            && row.key == entry.key
            && !row.record_ids.is_empty()
    })
}

/// Whether every record of `row` is one of this engine's evidence records whose flaky outcome
/// gives `entry`'s test a verdict `wanted` accepts.
fn records_show(
    facts: &ProofFacts,
    row: &ProofRow,
    entry: &Entry,
    wanted: fn(&TestVerdict) -> bool,
) -> bool {
    row.record_ids.iter().all(|id| {
        facts
            .records
            .get(id)
            .and_then(Option::as_ref)
            .is_some_and(|outcome| {
                outcome.tests.iter().any(|test| {
                    test.check == entry.check && test.key == entry.key && wanted(&test.verdict)
                })
            })
    })
}

fn first_time(verdict: &TestVerdict) -> bool {
    matches!(verdict, TestVerdict::FirstTime { .. })
}

/// A verdict that may prove a relink. `NotAccepted` stands for two cases: a registered test past
/// the rate threshold, which files a sighting, and an unregistered test past the first-time cap,
/// which files nothing. The guard cannot tell them apart from the record, so it accepts both; that
/// is safe because a relink is only of an entry master has, and an add is proven by
/// [`first_time`] alone, so a `NotAccepted` record never proves an add.
fn sighted(verdict: &TestVerdict) -> bool {
    matches!(
        verdict,
        TestVerdict::Known { .. }
            | TestVerdict::KnownNotRerun
            | TestVerdict::FirstTime { .. }
            | TestVerdict::NotAccepted { .. }
    )
}

/// Whether `difference` has its proof in `facts`.
pub fn proven(difference: &Difference, facts: &ProofFacts) -> bool {
    match difference {
        Difference::Add(entry) => proof_of(facts, entry, ChangeKind::Add).is_some_and(|row| {
            row.item == entry.item && records_show(facts, row, entry, first_time)
        }),
        Difference::Relink(entry) => proof_of(facts, entry, ChangeKind::Relink)
            .is_some_and(|row| row.item == entry.item && records_show(facts, row, entry, sighted)),
        Difference::Remove(entry) => {
            let signature =
                Registry::signature(&FlakeId::new(&entry.check, &entry.key), Platform::default());
            proof_of(facts, entry, ChangeKind::Remove).is_some_and(|row| {
                facts.closing.get(&signature).is_some_and(|closing| {
                    row.record_ids
                        .iter()
                        .all(|id| closing.record_ids.contains(id))
                })
            })
        }
    }
}

/// The refusals of the differences that have no proof in `facts`, with their lines (a removed
/// entry's line is master's).
pub fn unproven(differences: &[Difference], facts: &ProofFacts) -> Vec<String> {
    differences
        .iter()
        .filter(|difference| !proven(difference, facts))
        .map(|difference| match difference {
            Difference::Add(entry) => format!(
                "{FILE}: line {}: a job may add an entry only with the engine's rerun evidence for that test",
                entry.line
            ),
            Difference::Relink(entry) => format!(
                "{FILE}: line {}: a job may relink an entry only with the engine's proof of its new item",
                entry.line
            ),
            Difference::Remove(entry) => format!(
                "{FILE}: line {} of master: a job may remove an entry only with the engine's closing evidence for that test",
                entry.line
            ),
        })
        .collect()
}

/// The proof row of `change` with `record_ids`, at `at` (RFC 3339), with the signature and kind
/// it is stored under.
pub fn proof_row(
    change: &RegistryChange,
    record_ids: Vec<String>,
    at: impl Into<String>,
) -> (String, ChangeKind, ProofRow) {
    let (kind, item) = match change {
        RegistryChange::Add(entry) => (ChangeKind::Add, entry.item.clone()),
        RegistryChange::Relink { item, .. } => (ChangeKind::Relink, Some(item.clone())),
        RegistryChange::Remove { .. } => (ChangeKind::Remove, None),
    };
    let row = ProofRow {
        change: kind.as_str().to_string(),
        record_ids,
        at: at.into(),
        check: change.check().to_string(),
        key: change.key().to_string(),
        item,
    };
    (
        Registry::signature(
            &FlakeId::new(change.check(), change.key()),
            Platform::default(),
        ),
        kind,
        row,
    )
}

/// Deletes the proof rows whose change `master` already holds: an add or relink whose entry master
/// has with the proof's item, a relink or remove of an entry master no longer has. Returns how
/// many it deleted.
pub fn prune_proofs(tx: &mut StateTx, master: &Registry) -> Result<usize> {
    let mut deleted = 0;
    for (key, row) in scan_proof_in(tx)? {
        let Some((signature, kind)) = key.rsplit_once('/') else {
            continue;
        };
        let kind = match kind {
            "add" => ChangeKind::Add,
            "relink" => ChangeKind::Relink,
            "remove" => ChangeKind::Remove,
            _ => continue,
        };
        let entry = master.lookup(&FlakeId::new(&row.check, &row.key), Platform::default());
        let held = match kind {
            ChangeKind::Add => entry.is_some_and(|entry| entry.item == row.item),
            ChangeKind::Relink => entry.is_none_or(|entry| entry.item == row.item),
            ChangeKind::Remove => entry.is_none(),
        };
        if held
            && Registry::signature(&FlakeId::new(&row.check, &row.key), Platform::default())
                == signature
        {
            delete_proof(tx, signature, kind)?;
            deleted += 1;
        }
    }
    Ok(deleted)
}

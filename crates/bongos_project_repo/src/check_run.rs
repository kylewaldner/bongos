//! Running the checks of one change on one tree: the facts are read once, the tree and master
//! are materialized while a registered check may read them, and every result is stored under
//! `(change, check, tree, stamp)`. A stored pass or fail with the same tree and stamp is reused;
//! a result for another tree or stamp is never counted, and a no verdict is always tried again.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use anyhow::{Context as _, Result};
use bongos_project_repo_model::checks::{
    CheckOutcome, CheckPhase, LiveFacts, StagedTodoMove, Stamp,
};
use bongos_project_repo_model::{Author, ChangeMeta, TaskStateRecord};
use bongos_work_model::ProjectFile;
use serde::{Deserialize, Serialize};

use crate::builtin_checks::{BuiltinInput, ChangeFacts, builtin_stamp, run_builtin, staged_moves};
use crate::create::ProjectRepo;
use crate::declared_checks::{CheckPlan, plan};
use crate::document_checks::{DocumentWrite, checks as document_checks, read_write};
use crate::git::{CommitId, Git, TreeId};
use crate::landing::LandingResult;
use crate::landing_checks::{CheckInput, CheckRegistry, LandingCheck, LandingRules};
use crate::outcome::{CheckFailure, LandingRefusal, LandingWait};
use crate::pins::PinGuard;
use crate::record_checks::{RecordAppend, checks as record_checks, read_append, touches_records};
use crate::state::StateWriter;

/// A check's outcome on one tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckResult {
    pub check: String,
    pub tree: String,
    pub stamp: String,
    pub outcome: CheckOutcome,
    /// The tree the judgment really ran on, when this result was carried over a rebase from an
    /// earlier tree; `None` when it ran on `tree`.
    pub ran_on: Option<String>,
}

/// How a result is stored.
#[derive(Serialize, Deserialize)]
struct StoredResult {
    check: String,
    tree: String,
    stamp: String,
    outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    output: Option<PathBuf>,
    /// The master commit the judgment read, and the digest of the change's files it judged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    master: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    /// The tree it really ran on, when this is a carried copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ran_on: Option<String>,
}

/// What a stored judgment read besides its tree: the master commit and the change's own files. A
/// pass or fail of a check that survives unrelated master changes stands while the change's files
/// are the same and master moved only in other files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Provenance {
    pub(crate) master: Option<String>,
    pub(crate) content: Option<String>,
}

impl Provenance {
    /// What `run` read: master and the digest of the change's files.
    fn of(run: &CheckRun) -> Self {
        Self {
            master: Some(run.facts.master_commit.clone()),
            content: Some(content_digest(&run.facts)),
        }
    }
}

/// A digest of the `(path, mode, object)` of every file the change adds, changes or removes.
fn content_digest(facts: &ChangeFacts) -> String {
    use sha2::{Digest as _, Sha256};
    let entries: BTreeMap<&str, (&str, &str)> = facts
        .new
        .entries
        .iter()
        .map(|entry| {
            (
                entry.path.as_str(),
                (entry.mode.as_str(), entry.object.as_str()),
            )
        })
        .collect();
    let mut lines: Vec<String> = facts
        .changed
        .iter()
        .map(|file| match entries.get(file.path.as_str()) {
            Some((mode, object)) => format!("{}\0{mode}\0{object}", file.path),
            None => format!("{}\0-\0-", file.path),
        })
        .collect();
    lines.sort();
    let mut hasher = Sha256::new();
    for line in &lines {
        hasher.update(line.as_bytes());
        hasher.update(b"\n");
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl CheckResult {
    fn to_record(&self, provenance: &Provenance) -> Result<String> {
        let (text, output) = match &self.outcome {
            CheckOutcome::Pass => (None, None),
            CheckOutcome::Fail { message, output } => (Some(message.clone()), output.clone()),
            CheckOutcome::NoVerdict { reason, output } => (Some(reason.clone()), output.clone()),
        };
        toml::to_string(&StoredResult {
            check: self.check.clone(),
            tree: self.tree.clone(),
            stamp: self.stamp.clone(),
            outcome: self.outcome.word().to_string(),
            text,
            output,
            master: provenance.master.clone(),
            content: provenance.content.clone(),
            ran_on: self.ran_on.clone(),
        })
        .context("serializing a check result")
    }

    pub(crate) fn from_record(record: &str) -> Result<Self> {
        Ok(Self::from_record_with(record)?.0)
    }

    fn from_record_with(record: &str) -> Result<(Self, Provenance)> {
        let stored: StoredResult = toml::from_str(record).context("reading a check result")?;
        let text = stored.text.unwrap_or_default();
        let outcome = match stored.outcome.as_str() {
            "pass" => CheckOutcome::Pass,
            "fail" => CheckOutcome::Fail {
                message: text,
                output: stored.output,
            },
            _ => CheckOutcome::NoVerdict {
                reason: text,
                output: stored.output,
            },
        };
        let provenance = Provenance {
            master: stored.master,
            content: stored.content,
        };
        Ok((
            Self {
                check: stored.check,
                tree: stored.tree,
                stamp: stored.stamp,
                outcome,
                ran_on: stored.ran_on,
            },
            provenance,
        ))
    }
}

/// What the results say: refused with every failure, or waiting for the first no verdict.
pub(crate) fn verdict(results: &[CheckResult]) -> Option<LandingResult> {
    let failures: Vec<LandingRefusal> = results
        .iter()
        .filter_map(|result| match &result.outcome {
            CheckOutcome::Fail { message, .. } => Some(LandingRefusal::Check {
                check: result.check.to_string(),
                message: message.to_string(),
                failure: CheckFailure::classify(&result.check.to_string(), &message.to_string()),
            }),
            _ => None,
        })
        .collect();
    if !failures.is_empty() {
        return Some(LandingResult::Refused { reasons: failures });
    }
    results.iter().find_map(|result| match &result.outcome {
        CheckOutcome::NoVerdict { reason, .. } => Some(LandingResult::NoVerdict {
            reason: LandingWait::Check {
                check: result.check.to_string(),
                reason: reason.to_string(),
            },
        }),
        _ => None,
    })
}

/// The checks of one change on one tree, against master at `facts.master_commit`.
pub(crate) struct CheckRun {
    pub(crate) change_id: String,
    pub(crate) facts: ChangeFacts,
    pub(crate) registry: CheckRegistry,
    /// The definition rules every check of the run reads, read with `registry`.
    pub(crate) rules: std::sync::Arc<crate::DefinitionRuleSet>,
    pub(crate) plan: CheckPlan,
    pub(crate) live: LiveFacts,
    pub(crate) project: ProjectFile,
    pub(crate) meta: ChangeMeta,
    pub(crate) staged_moves: Vec<StagedTodoMove>,
    pub(crate) timer: crate::landing_queue::Timer,
    /// The document write recorded for the change, when it is one.
    pub(crate) document: Option<DocumentWrite>,
    /// The record append recorded for the change, when it is one.
    pub(crate) record: Option<RecordAppend>,
    git: Git,
    repository: PathBuf,
    /// The materialized change tree and master, while a registered check may read them.
    pins: Option<(PinGuard, PinGuard)>,
}

impl CheckRun {
    pub(crate) fn tree(&self) -> &str {
        &self.facts.new.id
    }

    /// The input of a registered check; [`ProjectRepo::pin`] must have run.
    pub(crate) fn input(&self) -> CheckInput<'_> {
        let (root, master_root) = self
            .pins
            .as_ref()
            .expect("the trees are materialized before a registered check runs");
        CheckInput {
            project: &self.project,
            master: CommitId(self.facts.master_commit.clone()),
            tree: TreeId(self.facts.new.id.clone()),
            root: root.path(),
            master_root: master_root.path(),
            summary: &self.facts.summary,
            meta: &self.meta,
            rules: &self.rules,
            live: &self.live,
            timer: self.timer.clone(),
            changed: &self.facts.changed,
            document: self.document.as_ref(),
            record: self.record.as_ref(),
            git: &self.git,
            repository: &self.repository,
        }
    }

    /// The checks and rules the run was prepared with, for the next run of the same landing.
    pub(crate) fn landing_rules(&self) -> LandingRules {
        LandingRules {
            registry: self.registry.clone(),
            rules: self.rules.clone(),
        }
    }

    /// The started tasks among those the change touches.
    pub(crate) fn started_touched(&self) -> BTreeSet<String> {
        let ids = self.facts.touched_task_ids();
        self.live.started_set(ids.iter().map(String::as_str))
    }

    fn builtin_input<'a>(&'a self, options: &'a crate::LandOptions) -> BuiltinInput<'a> {
        BuiltinInput {
            facts: &self.facts,
            rules: &self.rules,
            live: &self.live,
            change_id: &self.change_id,
            meta: &self.meta,
            staged_moves: &self.staged_moves,
            size_limits: options.size_limits,
            secret_patterns: &options.secret_patterns,
            authority_enabled: options.authority_enabled,
        }
    }
}

impl ProjectRepo {
    /// Reads what the checks of `change_id` at `treeish` against master at `master` need, with
    /// the checks and rules `checks` the landing read when it started.
    pub(crate) async fn prepare_checks(
        &self,
        checks: &LandingRules,
        change_id: &str,
        master: &str,
        treeish: &str,
        meta: &ChangeMeta,
        author: &Author,
    ) -> Result<CheckRun> {
        self.prepare_checks_with_live(checks, change_id, master, treeish, meta, author, None)
            .await
    }

    /// [`Self::prepare_checks`] whose live facts also read `extra` (the started tasks of a
    /// remote authority, as just fetched) and what the registered prefetches read now.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn prepare_checks_with_live(
        &self,
        checks: &LandingRules,
        change_id: &str,
        master: &str,
        treeish: &str,
        meta: &ChangeMeta,
        author: &Author,
        extra: Option<std::sync::Arc<dyn bongos_project_repo_model::checks::LiveSource>>,
    ) -> Result<CheckRun> {
        let LandingRules { registry, rules } = checks.clone();
        let folders: Vec<String> = rules.folder_names().map(str::to_string).collect();
        let facts = ChangeFacts::read(
            &self.git,
            &self.location.repository,
            master,
            treeish,
            &folders,
            author,
        )
        .await?;
        let master_project = facts
            .master
            .definitions
            .as_ref()
            .ok()
            .and_then(|tree| tree.project.clone());
        let mut plan = plan(master_project.as_ref(), &registry, &rules);
        // A change with a document write runs the document checks, which no project's
        // declarations can disable; any other change never sees them.
        let document = self.read_state(|read| read_write(read, change_id))?;
        if document.is_some() {
            plan.checks.extend(document_checks());
        }
        // The same for a record append; and a change to `definitions/records/` without one runs
        // `records-by-append`, which refuses it unless a person made it.
        let record = self.read_state(|read| read_append(read, change_id))?;
        if record.is_some() {
            plan.checks.extend(record_checks());
        }
        if record.is_some() || touches_records(facts.changed.iter().map(|file| &*file.path)) {
            plan.checks
                .push(std::sync::Arc::new(crate::record_checks::RecordsByAppend));
        }
        let mut live = self.live_facts(&registry, &facts.task_ids())?;
        if let Some(source) = extra {
            live.register(source);
        }
        // The prefetched sources are read here, before any check runs; a failed read fails the
        // landing. A new tree that does not parse is refused by the schema check without them.
        if let Ok(new) = &facts.new.definitions {
            for prefetch in &registry.prefetch {
                live.register(prefetch.fetch(self, new).await?);
            }
        }
        let staged = self
            .read_state(|read| read.staged(change_id))?
            .unwrap_or_default();
        let project = facts
            .new
            .definitions
            .as_ref()
            .ok()
            .and_then(|tree| tree.project.clone())
            .or(master_project)
            .unwrap_or_else(|| ProjectFile::new(""));
        Ok(CheckRun {
            change_id: change_id.to_string(),
            facts,
            registry,
            rules,
            plan,
            live,
            project,
            meta: meta.clone(),
            staged_moves: staged_moves(&staged),
            timer: self.engine.timer(),
            document,
            record,
            git: self.git.clone(),
            repository: self.location.repository.clone(),
            pins: None,
        })
    }

    /// The live facts over `ids`: their state rows and the registered sources.
    pub(crate) fn live_facts(&self, registry: &CheckRegistry, ids: &[String]) -> Result<LiveFacts> {
        let states: BTreeMap<String, TaskStateRecord> = self.read_state(|read| {
            let mut states = BTreeMap::new();
            for id in ids {
                if let Some(record) = read.task(id)? {
                    states.insert(id.clone(), record);
                }
            }
            Ok(states)
        })?;
        let holds = self.read_state(crate::moves::holds_in)?;
        let mut live = LiveFacts::from_states(states);
        live.register(std::sync::Arc::new(crate::moves::MoveClaims(holds)));
        for source in &registry.live {
            live.register(source.clone());
        }
        Ok(live)
    }

    /// The live facts over the tasks `ids` now: their state rows, the moves' `moving` claims and
    /// the registered sources. [`LiveFacts::held`] says which a move holds.
    pub fn live_facts_for(&self, ids: &[String]) -> Result<LiveFacts> {
        self.live_facts(&self.check_registry(), ids)
    }

    /// The hold on `task_id`, when a move holds it.
    pub fn hold(
        &self,
        task_id: &str,
    ) -> Result<Option<bongos_project_repo_model::checks::HoldReason>> {
        Ok(self.read_state(crate::moves::holds_in)?.remove(task_id))
    }

    /// Materializes the change's tree and master for the registered checks of `run`.
    pub(crate) async fn pin(&self, run: &mut CheckRun) -> Result<()> {
        if run.pins.is_none() {
            let root = self.materialize(&run.facts.new.id).await?;
            let master = self.materialize(&run.facts.master_commit).await?;
            run.pins = Some((root, master));
        }
        Ok(())
    }

    pub(crate) fn store_result(
        &self,
        writer: &StateWriter,
        change_id: &str,
        result: &CheckResult,
    ) -> Result<()> {
        self.store_result_with(writer, change_id, result, &Provenance::default())
    }

    fn store_result_with(
        &self,
        writer: &StateWriter,
        change_id: &str,
        result: &CheckResult,
        provenance: &Provenance,
    ) -> Result<()> {
        let record = result.to_record(provenance)?;
        writer.transact(|tx| {
            tx.set_check_result(
                change_id,
                &result.check,
                &result.tree,
                &result.stamp,
                &record,
            )
        })
    }

    /// The built-ins on the run's tree, each result stored.
    pub(crate) fn run_builtins(
        &self,
        writer: &StateWriter,
        run: &CheckRun,
    ) -> Result<Vec<CheckResult>> {
        let options = self.land_options();
        let input = run.builtin_input(&options);
        let mut results = Vec::new();
        for name in &run.plan.builtins {
            let result = CheckResult {
                check: name.to_string(),
                tree: run.tree().to_string(),
                stamp: builtin_stamp(name, &input).0,
                outcome: run_builtin(name, &input),
                ran_on: None,
            };
            self.store_result(writer, &run.change_id, &result)?;
            results.push(result);
        }
        Ok(results)
    }

    /// The registered and declared checks of `phase` that apply, at once; a stored pass or fail
    /// for the same tree and stamp is reused. Returns the results and the stamp of each.
    pub(crate) async fn run_registered(
        &self,
        writer: &StateWriter,
        run: &mut CheckRun,
        phase: CheckPhase,
    ) -> Result<(Vec<CheckResult>, BTreeMap<String, Stamp>)> {
        let checks: Vec<_> = run
            .plan
            .checks_in(phase)
            .into_iter()
            .filter(|check| check.applies(&run.facts.summary))
            .collect();
        if checks.is_empty() {
            return Ok((Vec::new(), BTreeMap::new()));
        }
        self.pin(run).await?;
        let tree = run.tree().to_string();
        let mut stamps = BTreeMap::new();
        let mut results: Vec<Option<CheckResult>> = Vec::new();
        let mut pending = Vec::new();
        for (index, check) in checks.iter().enumerate() {
            let stamp = check.stamp(&run.input());
            stamps.insert(check.name().to_string(), stamp.clone());
            let stored = self
                .read_state(|read| {
                    read.check_result(&run.change_id, check.name(), &tree, stamp.as_str())
                })?
                .map(|record| CheckResult::from_record(&record))
                .transpose()?
                .filter(|result| !matches!(result.outcome, CheckOutcome::NoVerdict { .. }));
            let stored = match stored {
                Some(stored) => Some(stored),
                None => match self.carried_result(run, check.as_ref(), &stamp).await? {
                    Some((carried, provenance)) => {
                        self.store_result_with(writer, &run.change_id, &carried, &provenance)?;
                        Some(carried)
                    }
                    None => None,
                },
            };
            if stored.is_none() {
                pending.push((index, stamp, check.run(run.input())));
            }
            results.push(stored);
        }
        // The pins in `run` stay until every future here has completed.
        let (indexes, futures): (Vec<_>, Vec<_>) = pending
            .into_iter()
            .map(|(index, stamp, future)| ((index, stamp), future))
            .unzip();
        let outcomes = futures::future::join_all(futures).await;
        let provenance = Provenance::of(run);
        for ((index, stamp), outcome) in indexes.into_iter().zip(outcomes) {
            let result = CheckResult {
                check: checks[index].name().to_string(),
                tree: tree.clone(),
                stamp: stamp.0,
                outcome,
                ran_on: None,
            };
            self.store_result_with(writer, &run.change_id, &result, &provenance)?;
            results[index] = Some(result);
        }
        Ok((results.into_iter().flatten().collect(), stamps))
    }

    /// The stamps the checks of `run` would store now for the checks named in `seen`; the names
    /// whose stamp differs from the one they saw (or that no longer apply).
    pub(crate) async fn moved_stamps(
        &self,
        run: &mut CheckRun,
        seen: &BTreeMap<String, Stamp>,
    ) -> Result<BTreeSet<String>> {
        if seen.is_empty() {
            return Ok(BTreeSet::new());
        }
        self.pin(run).await?;
        let mut now = BTreeMap::new();
        for check in &run.plan.checks {
            if check.applies(&run.facts.summary) {
                now.insert(check.name().to_string(), check.stamp(&run.input()));
            }
        }
        for check in &run.plan.amending {
            if check.applies(&run.facts.summary) {
                now.insert(check.name().to_string(), check.stamp(&run.input()));
            }
        }
        let mut moved = BTreeSet::new();
        for (name, stamp) in seen {
            if now.get(name) == Some(stamp) {
                continue;
            }
            // A judgment that stands over the rebase has not moved, though its tree did.
            let current = run
                .plan
                .checks
                .iter()
                .find(|check| check.name() == name)
                .cloned();
            if let (Some(check), Some(current)) = (current, now.get(name)) {
                if self
                    .carried_result(run, check.as_ref(), current)
                    .await?
                    .is_some()
                {
                    continue;
                }
            }
            moved.insert(name.clone());
        }
        Ok(moved)
    }

    /// The stored pass or fail of `check` on this change that stands on the tree of `run` though
    /// it ran on another: the check's judgment survives unrelated changes, the option is on, the
    /// change's own files are the same, and master moved since the commit it read only in files
    /// the change does not touch. A no verdict is never carried. The copy is for the current tree
    /// and `stamp`, and says which tree it ran on.
    async fn carried_result(
        &self,
        run: &CheckRun,
        check: &dyn LandingCheck,
        stamp: &Stamp,
    ) -> Result<Option<(CheckResult, Provenance)>> {
        if !check.survives_unrelated() || !self.land_options().judgment_survives_unrelated {
            return Ok(None);
        }
        let content = content_digest(&run.facts);
        let rows = self.read_state(|read| read.check_results(&run.change_id))?;
        let touched: BTreeSet<&str> = run
            .facts
            .changed
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        // The newest stored judgment first.
        for (name, record) in rows.iter().rev() {
            if name != check.name() {
                continue;
            }
            let (stored, provenance) = CheckResult::from_record_with(record)?;
            let Some(master) = provenance.master.as_deref() else {
                continue;
            };
            if matches!(stored.outcome, CheckOutcome::NoVerdict { .. })
                || provenance.content.as_deref() != Some(content.as_str())
            {
                continue;
            }
            let Ok(moved) = self
                .git
                .diff_names(&self.location.repository, master, &run.facts.master_commit)
                .await
            else {
                continue;
            };
            if moved.iter().any(|path| touched.contains(path.as_str())) {
                continue;
            }
            let ran_on = stored.ran_on.clone().unwrap_or_else(|| stored.tree.clone());
            return Ok(Some((
                CheckResult {
                    check: stored.check,
                    tree: run.tree().to_string(),
                    stamp: stamp.0.clone(),
                    outcome: stored.outcome,
                    ran_on: Some(ran_on),
                },
                provenance,
            )));
        }
        Ok(None)
    }

    /// The stored check results of `change_id`, every tree.
    pub fn check_results(&self, change_id: &str) -> Result<Vec<CheckResult>> {
        let rows = self.read_state(|read| read.check_results(change_id))?;
        rows.iter()
            .map(|(_, record)| CheckResult::from_record(record))
            .collect()
    }

    /// The stored check results of `change_id` on `tree`; results for other trees are not
    /// counted.
    pub fn check_results_on(&self, change_id: &str, tree: &str) -> Result<Vec<CheckResult>> {
        Ok(self
            .check_results(change_id)?
            .into_iter()
            .filter(|result| result.tree == tree)
            .collect())
    }
}

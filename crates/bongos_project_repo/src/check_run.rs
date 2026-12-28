//! Running the checks of one change on one tree: the facts are read once, the tree and master
//! are materialized while a registered check may read them, and every result is stored under
//! `(change, check, tree, stamp)`. A stored pass or fail with the same tree and stamp is reused;
//! a result for another tree or stamp is not counted, and a no verdict is always tried again.
//! The one exception is a judgment check's pass or fail when `judgment_survives_unrelated` is
//! on: it stands on a rebased tree whose change is the same patch, when the files master changed
//! since the master the result read are none of the change's (see [`ProjectRepo::carried_result`]).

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
use crate::landing_checks::{CheckInput, CheckRegistry, LandingCheck};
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
    /// The master commit the check read, when it was recorded.
    pub master: Option<String>,
    /// The change's patch id against `master`, when it was recorded.
    pub patch: Option<String>,
    /// The tree the check actually ran on, when the result was kept from it after a rebase over
    /// unrelated files.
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    master: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    patch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ran_on: Option<String>,
}

impl CheckResult {
    fn to_record(&self) -> Result<String> {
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
            master: self.master.clone(),
            patch: self.patch.clone(),
            ran_on: self.ran_on.clone(),
        })
        .context("serializing a check result")
    }

    pub(crate) fn from_record(record: &str) -> Result<Self> {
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
        Ok(Self {
            check: stored.check,
            tree: stored.tree,
            stamp: stored.stamp,
            outcome,
            master: stored.master,
            patch: stored.patch,
            ran_on: stored.ran_on,
        })
    }
}

/// What the results say: refused with every failure, or waiting for the first no verdict.
pub(crate) fn verdict(results: &[CheckResult]) -> Option<LandingResult> {
    let failures: Vec<String> = results
        .iter()
        .filter_map(|result| match &result.outcome {
            CheckOutcome::Fail { message, .. } => Some(format!("{}: {message}", result.check)),
            _ => None,
        })
        .collect();
    if !failures.is_empty() {
        return Some(LandingResult::Refused { reasons: failures });
    }
    results.iter().find_map(|result| match &result.outcome {
        CheckOutcome::NoVerdict { reason, .. } => Some(LandingResult::NoVerdict {
            reason: format!("{}: {reason}", result.check),
        }),
        _ => None,
    })
}

/// The checks of one change on one tree, against master at `facts.master_commit`.
pub(crate) struct CheckRun {
    pub(crate) change_id: String,
    pub(crate) facts: ChangeFacts,
    pub(crate) registry: CheckRegistry,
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
            hooks: &self.registry.hooks,
            live: &self.live,
            timer: self.timer.clone(),
            changed: &self.facts.changed,
            document: self.document.as_ref(),
            record: self.record.as_ref(),
            git: &self.git,
            repository: &self.repository,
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
            registry: &self.registry,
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
    /// Reads what the checks of `change_id` at `treeish` against master at `master` need.
    pub(crate) async fn prepare_checks(
        &self,
        change_id: &str,
        master: &str,
        treeish: &str,
        meta: &ChangeMeta,
        author: &Author,
    ) -> Result<CheckRun> {
        self.prepare_checks_with_live(change_id, master, treeish, meta, author, None)
            .await
    }

    /// [`Self::prepare_checks`] whose live facts also read `extra` (the started tasks of a
    /// remote authority, as just fetched) and what the registered prefetches read now.
    pub(crate) async fn prepare_checks_with_live(
        &self,
        change_id: &str,
        master: &str,
        treeish: &str,
        meta: &ChangeMeta,
        author: &Author,
        extra: Option<std::sync::Arc<dyn bongos_project_repo_model::checks::LiveSource>>,
    ) -> Result<CheckRun> {
        let registry = self.check_registry();
        let folders: Vec<String> = registry
            .folders
            .iter()
            .map(|(name, _)| name.clone())
            .collect();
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
        let mut plan = plan(master_project.as_ref(), &registry);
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
        let record = result.to_record()?;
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
                master: None,
                patch: None,
                ran_on: None,
            };
            self.store_result(writer, &run.change_id, &result)?;
            results.push(result);
        }
        Ok(results)
    }

    /// The patch id of the run's change against its master, `None` when git cannot tell.
    async fn run_patch(&self, run: &CheckRun) -> Option<String> {
        self.git
            .patch_id(
                &self.location.repository,
                &run.facts.master_commit,
                run.tree(),
            )
            .await
            .ok()
    }

    /// The stored result of the judgment check `check` kept for the run's tree under `stamp`,
    /// when `judgment_survives_unrelated` is on and the newest result of the check for the change
    /// is a pass or fail on another tree, of the same patch, and no file master changed since the
    /// master that result read is one the change changes (then or now). Never a no verdict.
    pub(crate) async fn carried_result(
        &self,
        run: &CheckRun,
        check: &dyn LandingCheck,
        stamp: &Stamp,
    ) -> Result<Option<CheckResult>> {
        if !check.judgment() || !self.land_options().judgment_survives_unrelated {
            return Ok(None);
        }
        let tree = run.tree();
        let Some(old) = self
            .check_results(&run.change_id)?
            .into_iter()
            .filter(|result| result.check == check.name())
            .last()
        else {
            return Ok(None);
        };
        if old.tree == tree || matches!(old.outcome, CheckOutcome::NoVerdict { .. }) {
            return Ok(None);
        }
        let (Some(master), Some(patch)) = (old.master.as_deref(), old.patch.as_deref()) else {
            return Ok(None);
        };
        if self.run_patch(run).await.as_deref() != Some(patch) {
            return Ok(None);
        }
        let ran_on = old.ran_on.clone().unwrap_or_else(|| old.tree.clone());
        let repository = &self.location.repository;
        let names = |from: String, to: String| async move {
            self.git.diff_names(repository, &from, &to).await.ok()
        };
        let master_now = run.facts.master_commit.clone();
        let (Some(moved), Some(changed_then), Some(changed_now)) = (
            names(master.to_string(), master_now.clone()).await,
            names(master.to_string(), ran_on.clone()).await,
            names(master_now, tree.to_string()).await,
        ) else {
            return Ok(None);
        };
        if moved
            .iter()
            .any(|path| changed_then.contains(path) || changed_now.contains(path))
        {
            return Ok(None);
        }
        Ok(Some(CheckResult {
            check: old.check,
            tree: tree.to_string(),
            stamp: stamp.0.clone(),
            outcome: old.outcome,
            master: old.master,
            patch: old.patch,
            ran_on: Some(ran_on),
        }))
    }

    /// The registered and declared checks of `phase` that apply, at once; a stored pass or fail
    /// for the same tree and stamp is reused, and a judgment check's result carried over a rebase
    /// (see [`Self::carried_result`]). Returns the results and the stamp of each.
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
                None => {
                    let carried = self.carried_result(run, check.as_ref(), &stamp).await?;
                    if let Some(carried) = &carried {
                        self.store_result(writer, &run.change_id, carried)?;
                    }
                    carried
                }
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
        // A judgment check's result records the master it read and the change's patch, so a
        // later rebase can tell whether it still stands.
        let judged = indexes.iter().any(|(index, _)| checks[*index].judgment());
        let patch = if judged {
            self.run_patch(run).await
        } else {
            None
        };
        for ((index, stamp), outcome) in indexes.into_iter().zip(outcomes) {
            let judgment = checks[index].judgment();
            let result = CheckResult {
                check: checks[index].name().to_string(),
                tree: tree.clone(),
                stamp: stamp.0,
                outcome,
                master: judgment.then(|| run.facts.master_commit.clone()),
                patch: patch.clone().filter(|_| judgment),
                ran_on: None,
            };
            self.store_result(writer, &run.change_id, &result)?;
            results[index] = Some(result);
        }
        Ok((results.into_iter().flatten().collect(), stamps))
    }

    /// The stamps the checks of `run` would store now for the checks named in `seen`; the names
    /// whose stamp differs from the one they saw (or that no longer apply). A judgment check
    /// whose result carries over to the run's tree (see [`Self::carried_result`]) has not moved;
    /// the carried result is stored.
    pub(crate) async fn moved_stamps(
        &self,
        writer: &StateWriter,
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
            let Some(stamp_now) = now.get(name) else {
                moved.insert(name.clone());
                continue;
            };
            if stamp_now == stamp {
                continue;
            }
            let judgment = run
                .plan
                .checks
                .iter()
                .find(|check| check.name() == name && check.judgment())
                .cloned();
            if let Some(check) = judgment
                && let Some(carried) = self.carried_result(run, check.as_ref(), stamp_now).await?
            {
                self.store_result(writer, &run.change_id, &carried)?;
                continue;
            }
            moved.insert(name.clone());
        }
        Ok(moved)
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

//! The engine that runs a task's checks. One run per task at a time: its checks run one after
//! another in the order of the effective set, except that a check another check names in
//! `or_accepted` runs right after that check. A second request for a task whose run is live is
//! refused with the reason.
//!
//! The engine starts no agent and calls no model; it reads the task and its trees through the
//! seams of [`TaskSource`], [`RunWorktrees`] and [`TaskTrees`], and runs every check as a
//! [`CheckRun`]. Its events tell a view to redraw: [`ChecksEvent::Changed`] after any record or
//! live change, [`ChecksEvent::Waiting`] when a part queues for a pool and
//! [`ChecksEvent::Finished`] when a check has its verdict.
//!
//! Cancel stops the part that runs and runs no further check. The parts that finished stay in
//! the check's finished record, so the next run on the same key resumes after them.
//!
//! What runs now is also written to the project's state store as live rows (see
//! [`crate::live`]), throttled per task by `task_checks.live_write_ms` on the engine's clock.
//!
//! [`ChecksEngine::drain`] stops everything when the state writer moves to another process, and
//! [`ChecksEngine::undrain`] takes runs again when that move is abandoned.
//!
//! A run with parameters (items, a repeat, or the base tree) records evidence that satisfies
//! nothing. A base run checks out the merge-base of the task branch and its base branch in a
//! second tree a lane lends ([`TaskTrees::second_tree`]), whose lease the engine holds until
//! the check ends, or, when none is lent now, in a temporary tree under
//! `task_checks.scratch_dir` that is removed when the check ends, however it ends. The task's
//! own tree is never touched. Every check gets `BONGOS_CHECK_EVIDENCE`: the records of the task
//! on its tree and on its base tree, and those of the same workflow run.
//!
//! A check that fails is classified against the flaky test registry at the run's pin before the
//! next check runs ([`crate::flaky_run`]): its failing tests run again alone inside this run, and
//! the outcome is written onto its record. With `task_checks.flaky_registry` off, or no registry
//! at the pin, nothing of that runs. A finished check, failed or passed, also appends one entry to
//! the flake history of each registered test it included ([`crate::flaky_history`]).
//! The fix item of a flaky test whose fix landed closes after repeat runs at the head of the base
//! branch ([`crate::flaky_close`]); a closing that found the task's run live is tried again when
//! that run ends.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bongos_checks_model::decl::{self, CheckDecl};
use bongos_checks_model::evidence::{
    CheckState, Current, EvidenceRecord, Params, StartedBy, TreeKind,
};
use bongos_checks_model::section::{Live, TaskSection, TreeState, section};
use bongos_checks_model::verdict::{NoVerdictReason, Verdict};
use bongos_checks_model::{Applicability, Row};
use bongos_project_repo::{MAIN_BRANCH, StateWriter};
use bongos_workflow::RunId;
use bongos_workflow_model::NodeKey;
use futures::StreamExt as _;
use futures::channel::{mpsc, oneshot};
use futures::{FutureExt as _, select_biased};
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, EventEmitter, Global, Task, WeakEntity,
};
use settings::Settings as _;

use crate::base_tree::{LentTreeError, TempTree, check_out_lent_tree, sweep_scratch};
use crate::changed_files::{ChangedFiles, changed_files, merge_base};
use crate::command_logic::dump_text;
use crate::evidence_store::{scan_records, scan_task_records, task_prefix};
use crate::flaky_history::{Included, PassedRow, included_of, record_passed};
use crate::flaky_run::{self, Classified, FailedRow};
use crate::flaky_seams::HostedRunner;
use crate::live::{Flush, LiveRow, LiveRows};
use crate::pin::{Pin, master_definitions};
use crate::pools::{CheckClock, CheckPoolsRegistry, ExecutorClock};
use crate::run::{CheckRun, LiveState, Now, RunTree};
use crate::run_table::{Submission, SubmissionOrigin};
use crate::settings::TaskChecksSettings;
use crate::task_git::TaskGit;
use crate::task_source::{TREE_KEYS_FOLDER, TaskChecks, TaskSource, WorkTaskSource};
use crate::task_tree::{RunWorktrees, TaskTree, WorkflowRunWorktrees, resolve_task_tree};
use crate::tree_key::{key_inputs_digest, trees_key};
use crate::trees::{EnvBase, SecondTree, SecondTreeLease, TaskTreesRegistry};
use crate::workflow_node::NodeTry;
use bongos_confine::protected::ProtectedLocations;
use bongos_core::cancel::CancelToken;

/// What a run of checks is asked for.
#[derive(Clone, Debug)]
pub struct RunChecksRequest {
    pub task_id: String,
    /// The checks to run, in the order of the task's set; `None` runs every judged check.
    pub checks: Option<Vec<String>>,
    /// Close the matching unfinished records as superseded and keep no earlier part.
    pub clean: bool,
    pub started_by: StartedBy,
    /// The workflow node (a `use = "checks"` node) the run is for; `None` for a manual run.
    pub node: Option<(RunId, NodeKey)>,
    /// `Some` for a parameterized run (items, a repeat, or the base tree), whose records
    /// satisfy nothing.
    pub params: Option<Params>,
}

impl RunChecksRequest {
    /// A person's request for every check of `task_id`.
    pub fn person(task_id: impl Into<String>) -> Self {
        Self {
            task_id: task_id.into(),
            checks: None,
            clean: false,
            started_by: StartedBy::Person,
            node: None,
            params: None,
        }
    }

    /// The tree the run's checks run on: the base tree when its parameters say so.
    pub fn tree_kind(&self) -> TreeKind {
        self.params
            .as_ref()
            .and_then(|params| params.tree)
            .unwrap_or(TreeKind::Tip)
    }
}

/// Why a run was not started. The text is what a command shows.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("{task} has no working tree; checks need one")]
    NoTree { task: String },
    #[error("{task} has no checks")]
    NoChecks { task: String },
    #[error("{task} has no check named {check}")]
    UnknownCheck { task: String, check: String },
    #[error("check set '{set}' does not exist")]
    UnknownSet { set: String },
    #[error("{task} already has checks running")]
    Running { task: String },
    #[error("{task} belongs to a project with no state store; checks need one")]
    NoState { task: String },
    #[error("checks of {task} cannot start while the engine moves to the host")]
    Draining { task: String },
    /// A prepared run could not be made: what it lacks, or what failed.
    #[error("checks of {task} cannot run: {why}")]
    NotPrepared { task: String, why: String },
}

/// A run whose task and tree are known without the engine's lookups: a branch job's task, which
/// no Work store, tree registry or project state writer knows.
#[derive(Clone)]
pub struct PreparedRun {
    pub task: TaskChecks,
    /// The tree the checks run on, in place of the task's own tree or a fan-out branch's.
    pub tree: TaskTree,
    /// Whether flaky tests are filed (and earlier filings retried) from this run. Off, the run
    /// still classifies and reruns its failures but leaves filing to whoever adopts its records.
    pub file_flaky: bool,
    /// The complete environment every check process of the run starts from, in place of the
    /// tree's (a lane's, else bongos's own): a branch job's, which holds none of the job's
    /// withheld secrets. `None` keeps the tree's.
    pub env: Option<Vec<(String, String)>>,
    /// When the run must have ended, on the engine's clock: a slice's tests not in the registry
    /// are rerun only when their reruns fit before it ([`crate::flaky_run`]). `None` sets no
    /// limit.
    pub rerun_by: Option<Instant>,
}

impl Refusal {
    /// The no verdict a refused run stands for: no tree is [`NoVerdictReason::TreeUnavailable`].
    pub fn no_verdict(&self) -> Option<NoVerdictReason> {
        match self {
            Self::NoTree { .. } => Some(NoVerdictReason::TreeUnavailable(self.to_string())),
            _ => None,
        }
    }
}

/// How one check of a run ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckResult {
    pub check: String,
    pub verdict: Verdict,
    /// The record the verdict is in; `None` when the check could not even start.
    pub record_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunOutcome {
    Refused(Refusal),
    Ran {
        /// The checks that ended, in the order they ran.
        results: Vec<CheckResult>,
        cancelled: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunReport {
    pub task_id: String,
    pub outcome: RunOutcome,
}

impl RunReport {
    fn refused(task_id: &str, refusal: Refusal) -> Self {
        Self {
            task_id: task_id.to_string(),
            outcome: RunOutcome::Refused(refusal),
        }
    }

    pub fn refusal(&self) -> Option<&Refusal> {
        match &self.outcome {
            RunOutcome::Refused(refusal) => Some(refusal),
            RunOutcome::Ran { .. } => None,
        }
    }

    pub fn results(&self) -> &[CheckResult] {
        match &self.outcome {
            RunOutcome::Ran { results, .. } => results,
            RunOutcome::Refused(_) => &[],
        }
    }

    pub fn cancelled(&self) -> bool {
        matches!(
            self.outcome,
            RunOutcome::Ran {
                cancelled: true,
                ..
            }
        )
    }
}

/// What a view of the checks redraws on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChecksEvent {
    /// A record or a live row of the task changed.
    Changed { task_id: String },
    /// Part of a check waits in line for `pool`, at `position`, 1 first.
    Waiting {
        task_id: String,
        check: String,
        pool: String,
        position: u32,
    },
    /// A check of the run has its verdict.
    Finished {
        task_id: String,
        check: String,
        verdict: Verdict,
    },
    /// The engine takes runs again after a drain ([`ChecksEngine::undrain`]).
    Undrained,
}

/// The Checks section of a task and what is live in it now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChecksStatus {
    pub section: TaskSection,
    pub live: BTreeMap<String, Live>,
    /// Whether a run of the task is live.
    pub running: bool,
}

/// The second trees a run holds now; dropping one releases it.
pub(crate) type Leases = Rc<RefCell<Vec<Box<dyn SecondTreeLease>>>>;

pub(crate) struct ActiveRun {
    pub(crate) stop: CancelToken,
    pub(crate) live: BTreeMap<String, Live>,
    pub(crate) writer: Arc<StateWriter>,
    pub(crate) node: Option<(RunId, NodeKey)>,
    pub(crate) leases: Leases,
}

/// Everything a run needs, gathered before it starts.
#[derive(Clone)]
struct Plan {
    request: RunChecksRequest,
    task: TaskChecks,
    rows: Vec<Row>,
    tree: TaskTree,
    writer: Arc<StateWriter>,
    stop: CancelToken,
    settings: TaskChecksSettings,
    pools: Option<Rc<dyn crate::pools::CheckPools>>,
    /// The locations no job may write, read by the confined parts.
    protected: ProtectedLocations,
    trees: Option<Rc<dyn crate::trees::TaskTrees>>,
    clock: Rc<dyn CheckClock>,
    now: Now,
    leases: Leases,
    /// The trees the checks run on instead of the task's own, when they are recorded ones.
    recorded: Option<RecordedTrees>,
    /// [`PreparedRun::file_flaky`].
    file_flaky: bool,
    /// [`PreparedRun::env`].
    env: Option<Vec<(String, String)>>,
    /// [`PreparedRun::rerun_by`].
    rerun_by: Option<Instant>,
    /// [`crate::process::JobDeadline`] when the run was planned.
    job_deadline: Option<u64>,
}

impl Plan {
    /// The plan of one rerun of a check of this run for the flaky registry: clean, with
    /// `params` and `started_by`, stopped through `stop`, on the same trees, leases and settings.
    fn for_rerun(&self, params: Params, started_by: StartedBy, stop: CancelToken) -> Plan {
        Plan {
            request: RunChecksRequest {
                checks: None,
                clean: true,
                started_by,
                params: Some(params),
                ..self.request.clone()
            },
            rows: Vec::new(),
            stop,
            // One try per rerun: a rerun with no verdict is inconclusive, not paused and retried.
            settings: TaskChecksSettings {
                no_verdict_reruns: 0,
                ..self.settings.clone()
            },
            ..self.clone()
        }
    }
}

/// Trees a run checks instead of a task's own: tree objects a tree key named, each written out
/// in a tree a lane lends or under the scratch folder by whoever starts the run (who releases
/// or removes it afterward). A check's
/// tree key is derived from the tree ids, never from the folders, and its key inputs are read
/// from the tree objects.
#[derive(Clone, Debug)]
pub(crate) struct RecordedTrees {
    /// The repository a check that names none runs in.
    pub(crate) own: String,
    pub(crate) trees: Vec<RecordedTree>,
}

/// One repository's recorded tree.
#[derive(Clone, Debug)]
pub(crate) struct RecordedTree {
    pub(crate) repo: String,
    /// A directory of the repository whose object store holds the tree.
    pub(crate) repository: PathBuf,
    pub(crate) tree: String,
    /// Where the tree is written out.
    pub(crate) path: PathBuf,
    /// The environment a check starts from there: a lent tree's, else bongos's own.
    pub(crate) env: EnvBase,
}

impl RecordedTrees {
    /// The trees of `repos` (the repository a check names, in its order), their key and the
    /// digest of `key_inputs` read from the first tree.
    pub(crate) async fn state(
        &self,
        git: &TaskGit,
        repos: &[String],
        key_inputs: &[String],
    ) -> Result<(Vec<&RecordedTree>, String, String), NoVerdictReason> {
        let mut trees = Vec::with_capacity(repos.len());
        for repo in repos {
            let repo = if repo.is_empty() { &self.own } else { repo };
            let tree = self
                .trees
                .iter()
                .find(|tree| &tree.repo == repo)
                .ok_or_else(|| {
                    NoVerdictReason::TreeUnavailable(format!("the recorded tree has no {repo}"))
                })?;
            trees.push(tree);
        }
        let Some(first) = trees.first() else {
            return Err(NoVerdictReason::TreeUnavailable(
                "the recorded tree is empty".to_string(),
            ));
        };
        let key = recorded_key(
            trees
                .iter()
                .map(|tree| (tree.repo.as_str(), tree.tree.as_str())),
        );
        let inputs =
            crate::tree_key::key_inputs_in_tree(git, &first.repository, &first.tree, key_inputs)
                .await
                .map_err(|error| start_failed("reading the key inputs", error))?;
        Ok((trees, key, inputs))
    }
}

/// The key of recorded trees: one tree's id, or [`crate::tree_key::combine_trees`] over the
/// `(repository, tree id)` pairs.
pub(crate) fn recorded_key<'a>(trees: impl Iterator<Item = (&'a str, &'a str)>) -> String {
    let pairs: Vec<(&str, crate::tree_key::TreeKey)> = trees
        .map(|(repo, tree)| (repo, crate::tree_key::TreeKey(tree.to_string())))
        .collect();
    match pairs.as_slice() {
        [(_, key)] => key.as_str().to_string(),
        _ => crate::tree_key::combine_trees(&pairs).as_str().to_string(),
    }
}

/// What a check run tells the engine while it runs.
enum Message {
    Changed,
    Live(LiveState),
}

/// The checks the engine will run and the tree they run in. The task has a state writer.
pub(crate) struct Preflight {
    pub task: TaskChecks,
    pub rows: Vec<Row>,
    pub tree: TaskTree,
}

/// The rows to run, in order: every judged row, or those named, in the order of the set with a
/// check an `or_accepted` names moved to right after the check that names it. `Err` when the
/// task has no checks or `only` names a check it does not have.
pub fn plan_rows(task: &TaskChecks, only: Option<&[String]>) -> Result<Vec<Row>, Refusal> {
    let judged = task.set.judged();
    if task.set.applicability != Applicability::Checks || judged.is_empty() {
        return Err(Refusal::NoChecks {
            task: task.name.clone(),
        });
    }
    if let Some(names) = only
        && let Some(missing) = names
            .iter()
            .find(|name| !judged.iter().any(|row| &row.decl.name == *name))
    {
        return Err(Refusal::UnknownCheck {
            task: task.name.clone(),
            check: missing.clone(),
        });
    }
    let mut order: Vec<Row> = judged.to_vec();
    // Each pass moves one check; a loop of names ends after as many passes as there are rows.
    for _ in 0..order.len() {
        let moved = (0..order.len()).find_map(|at| {
            let by = order[at].decl.or_accepted.as_deref()?;
            let accepting = order.iter().position(|row| row.decl.name == by)?;
            (accepting < at).then_some((accepting, at))
        });
        let Some((accepting, at)) = moved else {
            break;
        };
        let row = order.remove(accepting);
        order.insert(at, row);
    }
    if let Some(names) = only {
        order.retain(|row| names.contains(&row.decl.name));
    }
    Ok(order)
}

/// Every record of the task, oldest first; none when its project has no state store.
pub fn task_records(task: &TaskChecks) -> Vec<EvidenceRecord> {
    task.writer()
        .and_then(|writer| {
            writer
                .read(|read| scan_task_records(read, &task.task_id))
                .ok()
        })
        .unwrap_or_default()
}

struct GlobalChecksEngine(Entity<ChecksEngine>);

impl Global for GlobalChecksEngine {}

/// The global engine of task checks.
pub struct ChecksEngine {
    pub(crate) source: Rc<dyn TaskSource>,
    pub(crate) runs: Rc<dyn RunWorktrees>,
    pub(crate) clock: Rc<dyn CheckClock>,
    pub(crate) now: Now,
    pub(crate) table: crate::run_table::RunTable,
    /// The live rows in the state store, throttled.
    pub(crate) live_rows: LiveRows,
    /// The done decider's projects and pins.
    pub(crate) decider: crate::decider::Decider,
    /// The checks landings asked for that run now, and their jobs receiver ([`crate::landing`]).
    pub(crate) landings: crate::landing::Landings,
    /// The flaky test filer and closer, and whether the fix queue is followed.
    pub(crate) flaky: crate::flaky_registry::FlakyRegistry,
    /// The hard cut of the hosted job this engine runs in ([`crate::process::JOB_DEADLINE_VAR`]).
    pub(crate) job_deadline: Option<u64>,
}

/// Reads the `(run, key)` of a checks node's tries in flight.
pub(crate) type NodeTries = Rc<dyn Fn() -> Vec<(RunId, NodeKey)>>;

impl EventEmitter<ChecksEvent> for ChecksEngine {}

/// The current time as RFC 3339 text.
fn wall_clock_now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

impl ChecksEngine {
    pub fn new(
        source: Rc<dyn TaskSource>,
        runs: Rc<dyn RunWorktrees>,
        clock: Rc<dyn CheckClock>,
        now: Now,
    ) -> Self {
        Self {
            source,
            runs,
            clock,
            now,
            table: crate::run_table::RunTable::default(),
            live_rows: LiveRows::default(),
            decider: crate::decider::Decider::default(),
            landings: crate::landing::Landings::default(),
            flaky: crate::flaky_registry::FlakyRegistry::default(),
            job_deadline: None,
        }
    }

    /// The engine of the app: over the Work tree, the workflow engine and the executor's clock.
    pub(crate) fn for_app(cx: &App) -> Self {
        Self::new(
            Rc::new(WorkTaskSource),
            Rc::new(WorkflowRunWorktrees),
            Rc::new(ExecutorClock(cx.background_executor().clone())),
            Arc::new(wall_clock_now),
        )
    }

    /// Makes `engine` the global one.
    pub fn install(engine: Self, cx: &mut App) -> Entity<Self> {
        let entity = cx.new(|_| engine);
        cx.set_global(GlobalChecksEngine(entity.clone()));
        entity
    }

    /// Sets the hosted job's hard cut, in seconds since the Unix epoch, which every check
    /// started from now on gets as `BONGOS_JOB_DEADLINE`; `None` clears it.
    pub fn set_job_deadline(&mut self, deadline: Option<u64>) {
        self.job_deadline = deadline;
    }

    /// The global engine, once [`crate::init`] has run.
    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalChecksEngine>()
            .map(|global| global.0.clone())
    }

    /// The tree of `task`'s own repository: see [`crate::task_tree`] for the order. While the
    /// decision for a run's completion runs, it is that run's worktree.
    pub fn task_tree(&self, task: &TaskChecks, cx: &App) -> Option<TaskTree> {
        if let Some(tree) = self.decider.completing_tree(&task.task_id) {
            return Some(tree);
        }
        let trees = TaskTreesRegistry::get(cx);
        resolve_task_tree(
            &task.task_id,
            task.repo.as_deref(),
            task.worktree.as_deref(),
            self.runs.as_ref(),
            trees.as_deref(),
            cx,
        )
    }

    /// The task as the engine sees it, if it is known and has a project.
    pub fn task(&self, task_id: &str, cx: &App) -> Option<TaskChecks> {
        self.source.task(task_id, cx)
    }

    /// Whether the task has checks to run.
    pub fn has_checks(&self, task_id: &str, cx: &App) -> bool {
        self.task(task_id, cx)
            .is_some_and(|task| plan_rows(&task, None).is_ok())
    }

    /// The rows [`Self::preflight`] would run, for the views that only name them.
    pub fn preflight_rows(
        &self,
        task_id: &str,
        only: Option<&[String]>,
        cx: &App,
    ) -> Result<Vec<Row>, Refusal> {
        self.preflight(task_id, only, cx)
            .map(|preflight| preflight.rows)
    }

    /// Why a run of `only` (or every check) of `task_id` would be refused, if it would.
    pub(crate) fn preflight(
        &self,
        task_id: &str,
        only: Option<&[String]>,
        cx: &App,
    ) -> Result<Preflight, Refusal> {
        // The refusals keep their order: no task, no checks, no tree, then no state.
        let task = self.known_task(task_id, cx)?;
        let rows = plan_rows(&task, only)?;
        let tree = self.task_tree(&task, cx).ok_or_else(|| Refusal::NoTree {
            task: task.name.clone(),
        })?;
        writer_of(&task)?;
        Ok(Preflight { task, rows, tree })
    }

    /// The task and the writer of its checks state, with no tree: what adopting a branch's
    /// records needs once the branch's worktree is gone. Refused as [`Self::preflight`] refuses
    /// an unknown task or one with no state store.
    pub fn task_and_writer(
        &self,
        task_id: &str,
        cx: &App,
    ) -> Result<(TaskChecks, Arc<StateWriter>), Refusal> {
        let task = self.known_task(task_id, cx)?;
        let writer = writer_of(&task)?;
        Ok((task, writer))
    }

    fn known_task(&self, task_id: &str, cx: &App) -> Result<TaskChecks, Refusal> {
        self.task(task_id, cx).ok_or_else(|| Refusal::NoChecks {
            task: task_id.to_string(),
        })
    }

    /// The Checks section of the task and what is live in it; `None` when the task is unknown.
    pub fn status(&self, task_id: &str, cx: &App) -> Option<ChecksStatus> {
        let task = self.task(task_id, cx)?;
        let records = task_records(&task);
        let tree = match self.task_tree(&task, cx) {
            Some(_) => TreeState::Available,
            None => TreeState::Unavailable,
        };
        let live = self
            .table
            .active(task_id)
            .map(|run| run.live.clone())
            .unwrap_or_default();
        let current = self.table.current_of(task_id);
        Some(ChecksStatus {
            section: section(&task.set, &records, &current, &tree, &live),
            live,
            running: self.table.is_running(task_id),
        })
    }

    /// What the task's checks are now, from the last run's keys: the `current` that
    /// [`bongos_checks_model::evidence::satisfied`] reads. Empty before any run.
    pub fn current(&self, task_id: &str) -> Current {
        self.table.current_of(task_id)
    }

    /// Recomputes the tree key of each of the task's check rows from its tree as it is now, and
    /// updates the task's current keys, so a row whose result was for an earlier tree reads as
    /// stale. A row whose state cannot be computed keeps the one it has, and nothing changes when
    /// a newer write or refresh of the task's current keys came first. Nothing is run.
    pub fn refresh_current(&mut self, task_id: &str, cx: &mut Context<Self>) -> Task<()> {
        let generation = self.bump_generation(task_id);
        let Some(task) = self.task(task_id, cx) else {
            return Task::ready(());
        };
        let rows = task.set.judged().to_vec();
        if rows.is_empty() {
            return Task::ready(());
        }
        let Some(tree) = self.task_tree(&task, cx) else {
            return Task::ready(());
        };
        let trees = TaskTreesRegistry::get(cx);
        // A row whose state cannot be computed now keeps the one it has.
        let keep = self.current(task_id);
        let task_id = task_id.to_string();
        cx.spawn(async move |this, cx| {
            // The definitions a run reads, so a digest agrees with the records' digests.
            let pin = match Pin::materialize(&task.project, MAIN_BRANCH).await {
                Ok(pin) => pin,
                Err(error) => {
                    log::debug!("refreshing the checks of {task_id}: {error:#}");
                    return;
                }
            };
            let mut keys = crate::decider::TreeKeys::default();
            let Ok(current) = crate::decider::current_of(
                &task,
                &tree.path,
                trees.as_ref(),
                &rows,
                &pin,
                &mut keys,
                Some(&keep),
            )
            .await
            else {
                return;
            };
            this.update(cx, |engine, cx| {
                if engine.table.is_generation(&task_id, generation) {
                    engine.replace_current(&task_id, current, cx);
                }
            })
            .ok();
        })
    }

    /// Stores `current` as what the task's checks are now, as a done decision computed it.
    pub(crate) fn store_current(
        &mut self,
        task_id: &str,
        current: Current,
        cx: &mut Context<Self>,
    ) {
        self.bump_generation(task_id);
        self.replace_current(task_id, current, cx);
    }

    /// Sets the task's current keys, telling the views only when they changed.
    fn replace_current(&mut self, task_id: &str, current: Current, cx: &mut Context<Self>) {
        if !self.table.replace_current(task_id, current) {
            return;
        }
        cx.emit(ChecksEvent::Changed {
            task_id: task_id.to_string(),
        });
    }

    /// The next generation of the task's current keys.
    fn bump_generation(&mut self, task_id: &str) -> u64 {
        self.table.bump_generation(task_id)
    }

    /// Every record of the task, oldest first; none when the task is unknown.
    pub fn records(&self, task_id: &str, cx: &App) -> Vec<EvidenceRecord> {
        self.task(task_id, cx)
            .map(|task| task_records(&task))
            .unwrap_or_default()
    }

    /// The text `task: dump checks` writes; `None` when the task is unknown.
    pub fn dump(&self, task_id: &str, cx: &App) -> Option<String> {
        let task = self.task(task_id, cx)?;
        let status = self.status(task_id, cx)?;
        let current = self.table.current_of(task_id);
        Some(dump_text(
            &task,
            self.task_tree(&task, cx).as_ref(),
            &status.section,
            &task_records(&task),
            &current,
        ))
    }

    /// Whether a run of the task is live.
    pub fn is_running(&self, task_id: &str) -> bool {
        self.table.is_running(task_id)
    }

    /// The task workflow run `run` works on, as the workflow engine knows it.
    pub fn task_of_run(&self, run: &str, cx: &App) -> Option<String> {
        self.runs.task_of(run, cx)
    }

    /// The workflow node (a `use = "checks"` node) the task's live run is for; `None` when no
    /// run is live or it is a manual one.
    pub fn node_of(&self, task_id: &str) -> Option<&(RunId, NodeKey)> {
        self.table.active(task_id)?.node.as_ref()
    }

    /// The live run for workflow node `key` of run `run`: its task, and what each of its checks
    /// is doing now.
    pub fn node_live(&self, run: &str, key: &NodeKey) -> Option<(&str, &BTreeMap<String, Live>)> {
        self.table.active_runs().find_map(|(task_id, active)| {
            let (node_run, node_key) = active.node.as_ref()?;
            (node_run == run && node_key == key).then_some((task_id.as_str(), &active.live))
        })
    }

    /// After a relaunch: stops the processes an earlier bongos left running for the parts of
    /// workflow node `key` of run `run` (on `task_id`), found through their unfinished records.
    /// The records stay unfinished, so the node's next try resumes them with their finished
    /// parts. Nothing is stopped while this engine runs that node itself. Resolves with one
    /// outcome per part of each such record.
    pub fn kill_node_orphans(
        &self,
        task_id: &str,
        run: &str,
        key: &NodeKey,
        cx: &App,
    ) -> Task<Vec<bongos_workflow::process::OrphanOutcome>> {
        if self.node_live(run, key).is_some() {
            return Task::ready(Vec::new());
        }
        let Some((task, writer)) = self
            .task(task_id, cx)
            .and_then(|task| task.writer().map(|writer| (task, writer)))
        else {
            return Task::ready(Vec::new());
        };
        self.kill_node_orphans_in(&writer, &task.task_id, run, key, cx)
    }

    /// [`Self::kill_node_orphans`] over the records of `subject` (a task, or a project run's
    /// subject) in the store of `writer`.
    pub fn kill_node_orphans_in(
        &self,
        writer: &StateWriter,
        subject: &str,
        run: &str,
        key: &NodeKey,
        cx: &App,
    ) -> Task<Vec<bongos_workflow::process::OrphanOutcome>> {
        if self.node_live(run, key).is_some() {
            return Task::ready(Vec::new());
        }
        let node_key = key.to_string();
        let records = writer
            .read(|read| scan_task_records(read, subject))
            .unwrap_or_default();
        let parts: Vec<_> = records
            .into_iter()
            .filter(|record| {
                !record.is_finished()
                    && matches!(&record.started_by, StartedBy::Run { run_id, node_key: started }
                        if run_id == run && *started == node_key)
            })
            .flat_map(|record| record.parts)
            .collect();
        if parts.is_empty() {
            return Task::ready(Vec::new());
        }
        cx.background_spawn(async move { crate::process::kill_orphan_parts(&parts) })
    }

    /// At load: stops the processes an earlier bongos left running for the parts of every
    /// unfinished task record in the store of `writer` (a person's run or a workflow node's), but
    /// those of a task this engine runs now. The records stay unfinished, so the next run on the
    /// same key resumes from their finished parts. Resolves with one outcome per part of each
    /// such record.
    pub fn kill_store_orphans(
        &self,
        writer: &StateWriter,
        cx: &App,
    ) -> Task<Vec<bongos_workflow::process::OrphanOutcome>> {
        let records = match writer.read(|read| scan_records(read, "")) {
            Ok(records) => records,
            Err(error) => {
                log::error!("reading the checks records to stop orphan parts: {error:#}");
                return Task::ready(Vec::new());
            }
        };
        let parts: Vec<_> = records
            .into_iter()
            .filter(|record| {
                !record.is_finished()
                    && !matches!(record.started_by, StartedBy::Landing { .. })
                    && !self.table.is_running(&record.task_id)
            })
            .flat_map(|record| record.parts)
            .collect();
        if parts.is_empty() {
            return Task::ready(Vec::new());
        }
        cx.background_spawn(async move { crate::process::kill_orphan_parts(&parts) })
    }

    /// Stops the run of the task: the part that runs is stopped and no further check starts.
    /// False when no run is live.
    pub fn cancel(&mut self, task_id: &str) -> bool {
        match self.table.active(task_id) {
            Some(run) => {
                run.stop.cancel();
                true
            }
            None => false,
        }
    }

    /// Runs the checks of the request. The returned task resolves with the report; the run goes
    /// on if it is dropped.
    pub fn run(&mut self, request: RunChecksRequest, cx: &mut Context<Self>) -> Task<RunReport> {
        let task_id = request.task_id.clone();
        match self.start(request, cx) {
            Ok(report) => report,
            Err(refusal) => Task::ready(RunReport::refused(&task_id, refusal)),
        }
    }

    /// Starts the checks of the request, or says why not. The returned task resolves with the
    /// report; the run goes on if it is dropped.
    pub fn start(
        &mut self,
        request: RunChecksRequest,
        cx: &mut Context<Self>,
    ) -> Result<Task<RunReport>, Refusal> {
        self.start_by(request, None, cx)
    }

    /// [`Self::start`] with the run's slice reruns fitting before `rerun_by`
    /// ([`PreparedRun::rerun_by`]): a local checks node's `max_minutes` from its try's start.
    pub fn start_by(
        &mut self,
        request: RunChecksRequest,
        rerun_by: Option<Instant>,
        cx: &mut Context<Self>,
    ) -> Result<Task<RunReport>, Refusal> {
        let mut prepared = self.prepare_run(&request, cx)?;
        prepared.rerun_by = rerun_by;
        let plan = self.plan(request, prepared, cx)?;
        Ok(self.launch(plan, cx))
    }

    /// Runs the checks of the request on `prepared`'s task and tree, which the engine does not
    /// look up: no Work store, tree registry or project state writer need know them, and the
    /// records go to the task's own writer ([`TaskChecks::writer`]). The rows are planned as for
    /// any run, and the run is refused as [`Self::start`] refuses one while the engine is drained
    /// or the task has a live run. The returned task resolves with the report; the run goes on
    /// if it is dropped.
    pub fn run_prepared(
        &mut self,
        request: RunChecksRequest,
        prepared: PreparedRun,
        cx: &mut Context<Self>,
    ) -> Task<RunReport> {
        let task_id = request.task_id.clone();
        match self.plan(request, prepared, cx) {
            Ok(plan) => self.launch(plan, cx),
            Err(refusal) => Task::ready(RunReport::refused(&task_id, refusal)),
        }
    }

    /// Starts the checks of the request on `recorded` trees instead of `task`'s own (whose
    /// repository is overridden by them): the closing checks of a group on its last child's
    /// tree. Refused like any run when the task has a live run or the engine is drained. The
    /// run is stopped through `stop` and holds `leases`, the second trees its recorded trees
    /// are written out in, so a drain releases them.
    pub(crate) fn start_recorded(
        &mut self,
        request: RunChecksRequest,
        task: TaskChecks,
        recorded: RecordedTrees,
        stop: CancelToken,
        leases: Leases,
        cx: &mut Context<Self>,
    ) -> Result<Task<RunReport>, Refusal> {
        let rows = plan_rows(&task, request.checks.as_deref())?;
        let writer = writer_of(&task)?;
        let Some(first) = recorded.trees.first() else {
            return Err(Refusal::NoTree { task: task.name });
        };
        if self.table.is_drained() {
            return Err(Refusal::Draining { task: task.name });
        }
        if self.table.is_running(&request.task_id) {
            return Err(Refusal::Running { task: task.name });
        }
        let tree = TaskTree {
            path: first.path.clone(),
            run: None,
        };
        let plan = Plan {
            request,
            task: TaskChecks {
                repo: Some(recorded.own.clone()),
                base_branch: None,
                ..task
            },
            rows,
            tree,
            writer,
            stop,
            settings: TaskChecksSettings::get_global(cx).clone(),
            pools: CheckPoolsRegistry::get(cx),
            protected: crate::engine::protected_locations(cx),
            trees: None,
            clock: self.clock.clone(),
            now: self.now.clone(),
            leases,
            recorded: Some(recorded),
            file_flaky: true,
            env: None,
            rerun_by: None,
            job_deadline: self.job_deadline,
        };
        Ok(self.launch(plan, cx))
    }

    fn launch(&mut self, plan: Plan, cx: &mut Context<Self>) -> Task<RunReport> {
        let task_id = plan.request.task_id.clone();
        self.live_rows.adopt(&plan.writer);
        self.table.insert_active(
            task_id.clone(),
            ActiveRun {
                stop: plan.stop.clone(),
                live: BTreeMap::new(),
                writer: plan.writer.clone(),
                node: plan.request.node.clone(),
                leases: plan.leases.clone(),
            },
        );
        cx.emit(ChecksEvent::Changed {
            task_id: task_id.clone(),
        });
        let (reply, report) = oneshot::channel();
        let id = task_id.clone();
        // A run on recorded trees keys other trees than the task's own.
        let refresh = plan.recorded.is_none();
        cx.spawn(async move |this, cx| {
            let outcome = execute(plan, &this, cx).await;
            this.update(cx, |engine, cx| {
                engine.table.remove_active(&id);
                if refresh {
                    // The tree may have changed while the run ran.
                    engine.refresh_current(&id, cx).detach();
                }
                engine.live_rows.release(&id);
                engine.tell_idle(cx);
                // A closing the task's run kept waiting is tried again now that it ended.
                engine.flaky_close_after_run(&id, cx);
                cx.emit(ChecksEvent::Changed {
                    task_id: id.clone(),
                });
            })
            .ok();
            reply
                .send(RunReport {
                    task_id: id,
                    outcome,
                })
                .ok();
        })
        .detach();
        cx.background_spawn(async move {
            report.await.unwrap_or(RunReport {
                task_id,
                outcome: RunOutcome::Ran {
                    results: Vec::new(),
                    cancelled: true,
                },
            })
        })
    }

    /// Stops everything before the state writer moves to another process: no part or check
    /// starts and new runs are refused until [`Self::undrain`]; every running part is stopped as
    /// at quit (SIGTERM, then SIGKILL within `task_checks.kill_grace_seconds`), the parts that
    /// finished staying in each unfinished record so a later run on the same key resumes from
    /// them; every pool lease is dropped with its part; every second tree a base run holds is
    /// released when its check ends, and at the latest when the drain resolves (so is every second
    /// tree a group's closing run holds, while its trees are made ready or its checks run); and
    /// `checks.live` is cleared at once, with every pending or scheduled live write forgotten.
    ///
    /// Resolves once every run has ended, or once the grace has passed on the engine's clock,
    /// whichever comes first, with the workflow nodes whose runs it stopped (none for manual
    /// runs) and every other workflow checks key in flight then: one waiting for its next
    /// repeat, behind another run of its task, or to start while drained. Each such key is
    /// taken over by whoever drained (its try stops once the run records `ChecksDrained`), so a
    /// waiting checks key never holds the drain of the workflow runs. Every landing check that runs is stopped too and answered no verdict, "the engine
    /// is moving to the host", once its process has ended (so the landing keeps its trees until
    /// then), and a landing job that arrives while drained is answered so at once; the landing
    /// tries again later.
    ///
    /// Guaranteed at resolution: every run was told to stop, no run or part starts while
    /// drained, every second tree lease is released (but one whose tree git is checking out
    /// right then, which goes as soon as that git command ends, with no other after it), and
    /// `checks.live` is empty and stays so while drained (no live row is written). Not
    /// guaranteed when the grace wins: a run that
    /// has not ended yet is still active ([`Self::is_running`]), its process may still be
    /// exiting, its pool lease may still be held, its temporary tree may not be removed yet and
    /// its record may not yet hold the stopped part; those settle when the run ends.
    pub fn drain(&mut self, cx: &mut Context<Self>) -> Task<Vec<(RunId, NodeKey)>> {
        self.table.set_drained(true);
        self.live_rows.bump_epoch();
        // At once, so an undrain before this resolves starts from no stale row and no write
        // left scheduled for a dropped timer.
        self.live_rows.clear_all();
        self.decider.forget_holds();
        let mut stopped = Vec::new();
        let mut leases = Vec::new();
        for run in self.table.active_runs().map(|(_, run)| run) {
            leases.push(run.leases.clone());
            run.stop.cancel();
            if let Some(node) = &run.node {
                stopped.push(node.clone());
            }
        }
        // A group run still making its trees ready holds its leases outside any active run.
        for group in self.decider.group_holds.values() {
            group.stop.cancel();
            leases.push(group.leases.clone());
        }
        self.landings.mark_moving();
        let ended = if self.table.no_active() && self.landings.is_empty() {
            None
        } else {
            let (sender, receiver) = oneshot::channel();
            self.table.push_idle(sender);
            Some(receiver)
        };
        let grace = Duration::from_secs(u64::from(
            TaskChecksSettings::get_global(cx).kill_grace_seconds,
        ));
        let bound = self.clock.sleep(grace);
        let node_tries = self.table.node_tries();
        cx.spawn(async move |_, _| {
            if let Some(ended) = ended {
                let mut ended = ended.fuse();
                let mut bound = bound.fuse();
                select_biased! {
                    _ = ended => {},
                    _ = bound => {},
                }
            }
            for leases in leases {
                leases.borrow_mut().clear();
            }
            // Read now, once the runs stopped: a stopped node's try waits again to start, and
            // a key that finished meanwhile is reported as usual, so it is not named.
            for tries in &node_tries {
                for node in tries() {
                    if !stopped.contains(&node) {
                        stopped.push(node);
                    }
                }
            }
            stopped
        })
    }

    /// Removes the temporary base trees a crash left in the scratch folder: every one whose
    /// owner process is gone. Resolves with the trees removed. `git` runs the removals, trusting
    /// the temporary trees that are linked worktrees of the configured code repositories.
    pub fn sweep_scratch(&self, git: TaskGit, cx: &mut Context<Self>) -> Task<Vec<PathBuf>> {
        let scratch = TaskChecksSettings::get_global(cx).scratch_folder();
        let git = git.with_trusted_repositories(self.source.code_repositories(cx));
        cx.background_spawn(async move {
            let index_dir = scratch.join(TREE_KEYS_FOLDER);
            sweep_scratch(&git, &scratch, &index_dir).await
        })
    }

    /// Runs the checks of the request once the engine takes runs and the task has no live run,
    /// after every run submitted before it ([`Self::start`] refuses one then). The returned task
    /// resolves with the report, a refusal of another kind included; the run goes on if it is
    /// dropped.
    pub fn submit(&mut self, request: RunChecksRequest, cx: &mut Context<Self>) -> Task<RunReport> {
        let (reply, report) = oneshot::channel();
        let task_id = request.task_id.clone();
        self.table.push_waiting(Submission {
            task_id: task_id.clone(),
            origin: SubmissionOrigin::Direct { request, reply },
        });
        self.start_ready(cx);
        cx.background_spawn(async move {
            report.await.unwrap_or(RunReport {
                task_id,
                outcome: RunOutcome::Ran {
                    results: Vec::new(),
                    cancelled: true,
                },
            })
        })
    }

    /// Queues a workflow checks node's try behind the runs submitted before it, and starts what
    /// can start. A try that cannot run at all is answered at once.
    pub(crate) fn submit_try(&mut self, node_try: NodeTry, cx: &mut Context<Self>) {
        if let Some(submission) = node_try.submission(self, cx) {
            self.table.push_waiting(submission);
            self.start_ready(cx);
        }
    }

    /// Starts the waiting submissions that can start now, oldest first
    /// ([`RunTable::next_ready`]): when a submission arrives, a run ends or the engine
    /// undrains. A submission that fails to start is answered and the next one is considered.
    /// With task checks off, every waiting node try is answered so.
    ///
    /// [`RunTable::next_ready`]: crate::run_table::RunTable::next_ready
    pub(crate) fn start_ready(&mut self, cx: &mut Context<Self>) {
        if !TaskChecksSettings::get_global(cx).enabled {
            for submission in self.table.take_waiting_tries() {
                if let Some(back) = self.start_submission(submission, cx) {
                    self.table.push_waiting(back);
                }
            }
        }
        let mut from = 0;
        while let Some((index, submission)) = self.table.next_ready(from) {
            match self.start_submission(submission, cx) {
                Some(back) => {
                    self.table.put_back(index, back);
                    from = index + 1;
                }
                None => from = index,
            }
        }
    }

    /// Starts one submission; `Some` when it waits on after all.
    fn start_submission(
        &mut self,
        submission: Submission,
        cx: &mut Context<Self>,
    ) -> Option<Submission> {
        let Submission { task_id, origin } = submission;
        match origin {
            SubmissionOrigin::Node(node_try) => {
                node_try.start(self, cx).map(|node_try| Submission {
                    task_id,
                    origin: SubmissionOrigin::Node(node_try),
                })
            }
            SubmissionOrigin::Direct { request, reply } => match self.start(request.clone(), cx) {
                Ok(report) => {
                    cx.background_spawn(async move {
                        reply.send(report.await).ok();
                    })
                    .detach();
                    None
                }
                Err(Refusal::Running { .. } | Refusal::Draining { .. }) => Some(Submission {
                    task_id,
                    origin: SubmissionOrigin::Direct { request, reply },
                }),
                Err(refusal) => {
                    reply.send(RunReport::refused(&task_id, refusal)).ok();
                    None
                }
            },
        }
    }

    /// Starts the waiting submissions that can start now ([`Self::start_ready`]), then tells
    /// those waiting for the engine to be idle, once no run and no landing check is left.
    pub(crate) fn tell_idle(&mut self, cx: &mut Context<Self>) {
        self.start_ready(cx);
        if self.table.no_active() && self.landings.is_empty() {
            for idle in self.table.take_idle() {
                idle.send(()).ok();
            }
        }
    }

    /// Takes runs again after [`Self::drain`], when the writer stays in this process, and says so
    /// with [`ChecksEvent::Undrained`]: a workflow checks node the drain stopped starts again
    /// from its kept parts.
    pub fn undrain(&mut self, cx: &mut Context<Self>) {
        self.table.set_drained(false);
        // The drain cleared the hold rows: the decider writes them again.
        self.decider.poke_all();
        self.start_ready(cx);
        cx.emit(ChecksEvent::Undrained);
    }

    /// Whether the engine is drained.
    pub fn is_drained(&self) -> bool {
        self.table.is_drained()
    }

    /// Writes `row` as the live row of `check` of `task_id`, at most once per task per
    /// `task_checks.live_write_ms`; a later row of the same task waits and replaces earlier
    /// ones.
    fn write_live(&mut self, task_id: &str, check: &str, row: LiveRow, cx: &mut Context<Self>) {
        if self.table.is_drained() {
            return;
        }
        let Some(writer) = self.table.active(task_id).map(|run| run.writer.clone()) else {
            return;
        };
        let interval =
            Duration::from_millis(u64::from(TaskChecksSettings::get_global(cx).live_write_ms));
        let row = self.live_rows.next_row(task_id, check, row);
        let now = self.clock.now();
        let flush = self
            .live_rows
            .update(&writer, task_id, check, row, now, interval);
        self.schedule_live(task_id, flush, cx);
    }

    /// Writes the task's live rows now or later, as `flush` says.
    pub(crate) fn schedule_live(&mut self, task_id: &str, flush: Flush, cx: &mut Context<Self>) {
        match flush {
            Flush::Now => self.flush_live(task_id),
            Flush::After(wait) => {
                let wait = self.clock.sleep(wait);
                let epoch = self.live_rows.epoch();
                let task_id = task_id.to_string();
                cx.spawn(async move |this, cx| {
                    wait.await;
                    this.update(cx, |engine, _| {
                        if engine.live_rows.epoch() == epoch {
                            engine.flush_live(&task_id);
                        }
                    })
                    .ok();
                })
                .detach();
            }
            Flush::Scheduled | Flush::Unchanged => {}
        }
    }

    fn flush_live(&mut self, task_id: &str) {
        if self.table.is_drained() {
            return;
        }
        if let Err(error) = self.live_rows.flush(task_id, self.clock.now()) {
            log::error!("writing the live rows of checks: {error:#}");
        }
        if !self.table.is_running(task_id) {
            self.live_rows.release(task_id);
        }
    }

    /// Whether the live rows keep anything of the task, for tests.
    #[cfg(test)]
    pub(crate) fn keeps_live_task(&self, task_id: &str) -> bool {
        self.live_rows.has_task(task_id)
    }

    /// The live rows written so far, for tests.
    #[cfg(test)]
    pub(crate) fn live_writes(&self) -> Vec<crate::live::LiveWrite> {
        self.live_rows.writes.clone()
    }

    /// The prepared run of a request the engine looks up: the task, its tree (a fan-out
    /// branch's worktree for a node in one) and its writer, filing flaky tests.
    fn prepare_run(&self, request: &RunChecksRequest, cx: &App) -> Result<PreparedRun, Refusal> {
        let Preflight { task, tree, .. } =
            self.preflight(&request.task_id, request.checks.as_deref(), cx)?;
        let tree = match self.node_branch_tree(request, cx) {
            None => tree,
            Some(Some(branch)) => branch,
            // Never the run's own worktree in its stead.
            Some(None) => return Err(Refusal::NoTree { task: task.name }),
        };
        Ok(PreparedRun {
            task,
            tree,
            file_flaky: true,
            env: None,
            rerun_by: None,
        })
    }

    fn plan(
        &self,
        request: RunChecksRequest,
        prepared: PreparedRun,
        cx: &App,
    ) -> Result<Plan, Refusal> {
        let PreparedRun {
            task,
            tree,
            file_flaky,
            env,
            rerun_by,
        } = prepared;
        let rows = plan_rows(&task, request.checks.as_deref())?;
        let writer = writer_of(&task)?;
        if self.table.is_drained() {
            return Err(Refusal::Draining { task: task.name });
        }
        if self.table.is_running(&request.task_id) {
            return Err(Refusal::Running { task: task.name });
        }
        Ok(Plan {
            request,
            task,
            rows,
            tree,
            writer,
            stop: CancelToken::default(),
            settings: TaskChecksSettings::get_global(cx).clone(),
            pools: CheckPoolsRegistry::get(cx),
            protected: crate::engine::protected_locations(cx),
            trees: TaskTreesRegistry::get(cx),
            clock: self.clock.clone(),
            now: self.now.clone(),
            leases: Rc::default(),
            recorded: None,
            file_flaky,
            env,
            rerun_by,
            job_deadline: self.job_deadline,
        })
    }

    /// For a workflow node in a fan-out branch: `Some` with the worktree of that branch, or
    /// `Some(None)` when it is not there. `None` for any other request, which runs on the task's
    /// tree.
    fn node_branch_tree(&self, request: &RunChecksRequest, cx: &App) -> Option<Option<TaskTree>> {
        let (run, key) = request.node.as_ref()?;
        let (fan, index) = key.branch.last()?;
        Some(
            self.runs
                .branch_worktree(run, fan, *index, cx)
                .filter(|path| path.is_dir())
                .map(|path| TaskTree {
                    path,
                    run: Some(run.clone()),
                }),
        )
    }

    /// Applies what a check run said.
    fn apply(&mut self, task_id: &str, check: &str, message: Message, cx: &mut Context<Self>) {
        if let Message::Live(state) = &message {
            let live = match state {
                LiveState::Waiting { status, .. } => Some(Live::Waiting {
                    pool: status.pool.clone(),
                    place: status.position,
                    secs: self
                        .clock
                        .now()
                        .saturating_duration_since(status.since)
                        .as_secs(),
                }),
                LiveState::Running { part, parts } => Some(Live::Running {
                    part: *part,
                    of: *parts,
                    kept: self.kept_parts(task_id, check),
                }),
                LiveState::Rerun { .. } => None,
            };
            let row = match &live {
                Some(Live::Waiting { pool, place, .. }) => Some(LiveRow::Waiting {
                    pool: pool.clone(),
                    place: *place,
                    since: (self.now)(),
                }),
                Some(Live::Running { part, of, kept }) => Some(LiveRow::Running {
                    part: *part,
                    of: *of,
                    kept: *kept,
                    since: (self.now)(),
                }),
                None => None,
            };
            if let Some(run) = self.table.active_mut(task_id) {
                match live {
                    Some(live) => run.live.insert(check.to_string(), live),
                    None => run.live.remove(check),
                };
            }
            if let Some(row) = row {
                self.write_live(task_id, check, row, cx);
            }
            if let LiveState::Waiting { status, .. } = state {
                cx.emit(ChecksEvent::Waiting {
                    task_id: task_id.to_string(),
                    check: check.to_string(),
                    pool: status.pool.clone(),
                    position: status.position,
                });
            }
        }
        cx.emit(ChecksEvent::Changed {
            task_id: task_id.to_string(),
        });
    }

    /// The parts of the check's unfinished record that have ended: the ones a run keeps.
    fn kept_parts(&self, task_id: &str, check: &str) -> u32 {
        let Some(run) = self.table.active(task_id) else {
            return 0;
        };
        let records = run
            .writer
            .read(|read| scan_records(read, &task_prefix(task_id)))
            .unwrap_or_default();
        let open: Option<EvidenceRecord> = records
            .into_iter()
            .filter(|record| record.check == check && !record.is_finished())
            .max_by(|a, b| a.id.cmp(&b.id));
        open.map_or(0, |record| {
            let kept = record
                .parts
                .iter()
                .filter(|part| part.ended.is_some())
                .count();
            u32::try_from(kept).unwrap_or(u32::MAX)
        })
    }

    fn finished(
        &mut self,
        task_id: &str,
        check: &str,
        state: Option<CheckState>,
        verdict: &Verdict,
        cx: &mut Context<Self>,
    ) {
        if let Some(run) = self.table.active_mut(task_id) {
            run.live.remove(check);
        }
        let row = LiveRow::Ended {
            verdict: verdict.clone(),
            since: (self.now)(),
        };
        self.write_live(task_id, check, row, cx);
        if let Some(state) = state {
            self.bump_generation(task_id);
            self.table.set_check_state(task_id, check, state);
        }
        cx.emit(ChecksEvent::Finished {
            task_id: task_id.to_string(),
            check: check.to_string(),
            verdict: verdict.clone(),
        });
        // A project run's pass may count toward closing a flaky test's item.
        let writer = self.table.active(task_id).map(|run| run.writer.clone());
        self.flaky_count_project_run(task_id, writer, cx);
    }
}

/// The writer of `task`'s checks state, or the refusal of a task with none.
fn writer_of(task: &TaskChecks) -> Result<Arc<StateWriter>, Refusal> {
    task.writer().ok_or_else(|| Refusal::NoState {
        task: task.name.clone(),
    })
}

fn start_failed(what: &str, error: impl std::fmt::Display) -> NoVerdictReason {
    NoVerdictReason::StartFailed(format!("{what}: {error}"))
}

/// Runs the rows of `plan` one after another.
async fn execute(plan: Plan, this: &WeakEntity<ChecksEngine>, cx: &mut AsyncApp) -> RunOutcome {
    let task_id = plan.request.task_id.clone();
    let mut results: Vec<CheckResult> = Vec::new();
    let pin = match Pin::materialize(&plan.task.project, MAIN_BRANCH).await {
        Ok(pin) => Arc::new(pin),
        Err(error) => {
            let reason = start_failed("pinning the definitions", format!("{error:#}"));
            for row in &plan.rows {
                let verdict = Verdict::NoVerdict(reason.clone());
                results.push(CheckResult {
                    check: row.decl.name.clone(),
                    verdict: verdict.clone(),
                    record_id: None,
                });
                this.update(cx, |engine, cx| {
                    engine.finished(&task_id, &row.decl.name, None, &verdict, cx)
                })
                .ok();
            }
            return RunOutcome::Ran {
                results,
                cancelled: false,
            };
        }
    };
    let mut cancelled = false;
    for row in &plan.rows {
        if plan.stop.is_cancelled() {
            cancelled = true;
            break;
        }
        let name = row.decl.name.clone();
        let (sender, messages) = mpsc::unbounded();
        let mut leftovers = Leftovers::default();
        let prepared = prepare(&plan, row, &pin, sender, &mut leftovers).await;
        let mut ended = None;
        let (verdict, record_id, state) = match prepared {
            Err(reason) => (Verdict::NoVerdict(reason), None, None),
            Ok((check_run, state)) => {
                match drive(check_run, messages, &task_id, &name, this, cx).await {
                    Ok(record) => {
                        let verdict = record.verdict.clone();
                        let id = record.id.clone();
                        ended = Some(record);
                        (verdict, Some(id), state)
                    }
                    Err(error) => (
                        Verdict::NoVerdict(start_failed("the check run", format!("{error:#}"))),
                        None,
                        state,
                    ),
                }
            }
        };
        leftovers.clear().await;
        plan.leases.borrow_mut().clear();
        // Before the next row, so before the row's `or_accepted` check runs or is read.
        let mut classifying_stopped = false;
        if let Some(record) = &ended
            && flaky_applies(&plan)
            && plan.settings.flaky_registry
        {
            let included = included_of(&plan.task.output_dir, record);
            if verdict == Verdict::Fail {
                classifying_stopped =
                    classify_failed_row(&plan, row, &pin, record, &included, this, cx).await
                        == Classified::Stopped;
            } else if verdict == Verdict::Pass {
                // The flake history keeps a not-flaked entry for each registered test it ran.
                record_passed(PassedRow {
                    enabled: true,
                    parameterized: plan.settings.flaky_parameterized,
                    decl: &row.decl,
                    pin: &pin,
                    writer: &plan.writer,
                    record,
                    included: &included,
                });
            }
        }
        this.update(cx, |engine, cx| {
            engine.finished(&task_id, &name, state, &verdict, cx)
        })
        .ok();
        let ended_cancelled =
            classifying_stopped || verdict == Verdict::NoVerdict(NoVerdictReason::Cancelled);
        results.push(CheckResult {
            check: name,
            verdict,
            record_id,
        });
        if ended_cancelled {
            cancelled = true;
            break;
        }
    }
    // What earlier filings of this project still owe is tried again after each run that files.
    if plan.file_flaky && plan.settings.flaky_registry && flaky_applies(&plan) {
        let project = plan.task.project.location().id.clone();
        this.update(cx, |engine, cx| {
            engine.retry_flaky(&project, &plan.writer, cx)
        })
        .ok();
    }
    RunOutcome::Ran { results, cancelled }
}

/// Runs `check_run` to its end, telling the engine what it says on the way.
async fn drive(
    check_run: CheckRun,
    mut messages: mpsc::UnboundedReceiver<Message>,
    task_id: &str,
    name: &str,
    this: &WeakEntity<ChecksEngine>,
    cx: &mut AsyncApp,
) -> anyhow::Result<EvidenceRecord> {
    let mut running = Box::pin(check_run.run()).fuse();
    let result = loop {
        select_biased! {
            result = running => break result,
            message = messages.next() => {
                if let Some(message) = message {
                    this.update(cx, |engine, cx| engine.apply(task_id, name, message, cx))
                        .ok();
                }
            }
        }
    };
    while let Ok(message) = messages.try_recv() {
        this.update(cx, |engine, cx| engine.apply(task_id, name, message, cx))
            .ok();
    }
    result
}

/// Whether the flaky registry speaks for `plan`'s run: a whole run always; a parameterized one
/// (which satisfies nothing, but a workflow node routes on it) only with
/// `task_checks.flaky_parameterized` on, and never a flaky rerun itself.
fn flaky_applies(plan: &Plan) -> bool {
    match &plan.request.params {
        None => true,
        Some(params) => plan.settings.flaky_parameterized && !params.flaky_rerun,
    }
}

/// Classifies the failing tests of `record`, the fail `row` just ended with, against the flaky
/// registry at `pin` (see [`crate::flaky_run`]); its reruns run inside this run of the task.
async fn classify_failed_row(
    plan: &Plan,
    row: &Row,
    pin: &Arc<Pin>,
    record: &EvidenceRecord,
    included: &Included,
    this: &WeakEntity<ChecksEngine>,
    cx: &mut AsyncApp,
) -> Classified {
    if !flaky_applies(plan) {
        return Classified::NotApplicable;
    }
    let changed = match changed_files(
        &TaskGit::of_task(&plan.task),
        &plan.tree.path,
        plan.task.base_branch.as_deref(),
    )
    .await
    {
        Ok(ChangedFiles::Changed(set)) => Some(set.paths),
        _ => None,
    };
    let failed = FailedRow {
        enabled: plan.settings.flaky_registry,
        parameterized: plan.settings.flaky_parameterized,
        slices: plan.settings.flaky_slices,
        decl: &row.decl,
        pin,
        writer: &plan.writer,
        record,
        stop: &plan.stop,
        clock: plan.clock.as_ref(),
        hosted: cx.update(|cx| HostedRunner::get(cx)),
        included,
        rerun_by: plan.rerun_by,
        changed: changed.as_deref(),
    };
    let project = plan.task.project.location().id.clone();
    let rerun_cx = cx.clone();
    let classified = classify_and_file(
        failed,
        &project,
        &plan.writer,
        plan.file_flaky,
        |params, started_by, stop| {
            let this = this.clone();
            let mut cx = rerun_cx.clone();
            async move { run_rerun(plan, row, pin, params, started_by, stop, &this, &mut cx).await }
        },
        this,
        cx,
    )
    .await;
    // Each rerun lets go of its second trees when it ends; none is held past the reruns.
    plan.leases.borrow_mut().clear();
    classified
}

/// Classifies the failing tests of `failed` against the flaky registry at its pin through
/// [`flaky_run::classify_failed`], running each rerun through `rerun`, and, when `file` is on,
/// files a written outcome for `project`. The task gate and landing checks both classify through
/// this.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn classify_and_file<F, Fut>(
    failed: FailedRow<'_>,
    project: &str,
    writer: &Arc<StateWriter>,
    file: bool,
    rerun: F,
    this: &WeakEntity<ChecksEngine>,
    cx: &mut AsyncApp,
) -> Classified
where
    F: FnMut(Params, StartedBy, CancelToken) -> Fut,
    Fut: Future<Output = Option<EvidenceRecord>>,
{
    let pin = failed.pin;
    let record = failed.record;
    let classified = flaky_run::classify_failed(failed, rerun).await;
    // The outcome alone decides the row; filing it runs on its own and changes nothing of it. A
    // run that does not file leaves it to whoever adopts the record.
    if file
        && let Classified::Written(outcome) = &classified
        && let Some(registry) = flaky_run::registry_at(pin)
    {
        this.update(cx, |engine, cx| {
            engine.file_flaky(project, writer, &registry, record, outcome, cx)
        })
        .ok();
    }
    classified
}

/// One rerun of `row` for the flaky registry: a clean run on the same pin with `params` and
/// `started_by`, stopped through `stop`. Its temporary trees and leases go when it ends, as for
/// any check. The record it wrote, or `None` when it wrote none.
#[allow(clippy::too_many_arguments)]
async fn run_rerun(
    plan: &Plan,
    row: &Row,
    pin: &Arc<Pin>,
    params: Params,
    started_by: StartedBy,
    stop: CancelToken,
    this: &WeakEntity<ChecksEngine>,
    cx: &mut AsyncApp,
) -> Option<EvidenceRecord> {
    let rerun = plan.for_rerun(params, started_by, stop);
    let name = &row.decl.name;
    let (sender, messages) = mpsc::unbounded();
    let mut leftovers = Leftovers::default();
    let record = match prepare(&rerun, row, pin, sender, &mut leftovers).await {
        Err(reason) => {
            log::info!(
                "checks: a flaky rerun of {name} did not start: {}",
                reason.text()
            );
            None
        }
        Ok((check_run, _)) => {
            match drive(check_run, messages, &plan.request.task_id, name, this, cx).await {
                Ok(record) => Some(record),
                Err(error) => {
                    log::error!("checks: a flaky rerun of {name}: {error:#}");
                    None
                }
            }
        }
    };
    leftovers.clear().await;
    plan.leases.borrow_mut().clear();
    record
}

/// What a check's run leaves to undo when it ends: its temporary trees and its evidence file.
/// A temporary tree dropped without [`Leftovers::clear`] is still removed, on a thread.
#[derive(Default)]
struct Leftovers {
    temps: Vec<TempTree>,
    evidence: Option<PathBuf>,
}

impl Leftovers {
    async fn clear(&mut self) {
        for temp in self.temps.drain(..) {
            temp.remove().await;
        }
        if let Some(evidence) = self.evidence.take() {
            std::fs::remove_file(evidence).ok();
        }
    }
}

/// One repository's tree a check runs in.
pub(crate) struct RepoTree {
    pub(crate) repo: String,
    pub(crate) path: PathBuf,
    pub(crate) env: EnvBase,
}

/// The tip tree of each repository the check runs in, in its order: the task's own tree for the
/// task's own repository (and for a check that names none), else the tree a lane serves.
fn tip_trees(plan: &Plan, decl: &CheckDecl) -> Result<Vec<RepoTree>, NoVerdictReason> {
    tip_trees_of(&plan.task, &plan.tree.path, plan.trees.as_ref(), decl)
}

/// The repositories `decl` runs in, in its order: those it names, else the task's own.
pub(crate) fn check_repos(task: &TaskChecks, decl: &CheckDecl) -> Vec<String> {
    let own = task.repo.clone().unwrap_or_default();
    decl.repos
        .clone()
        .filter(|repos| !repos.is_empty())
        .unwrap_or_else(|| vec![own])
}

/// [`tip_trees`] for `task`, whose own tree is `own_tree`, with the lanes' trees `trees`.
pub(crate) fn tip_trees_of(
    task: &TaskChecks,
    own_tree: &Path,
    trees: Option<&Rc<dyn crate::trees::TaskTrees>>,
    decl: &CheckDecl,
) -> Result<Vec<RepoTree>, NoVerdictReason> {
    repo_trees(task, own_tree, trees, check_repos(task, decl))
}

/// The tip tree of each of `repos` for `task`: its own tree for its own repository, else the
/// tree a lane serves.
pub(crate) fn repo_trees(
    task: &TaskChecks,
    own_tree: &Path,
    trees: Option<&Rc<dyn crate::trees::TaskTrees>>,
    repos: Vec<String>,
) -> Result<Vec<RepoTree>, NoVerdictReason> {
    let own = task.repo.clone().unwrap_or_default();
    repos
        .into_iter()
        .map(|repo| {
            let path = if repo == own {
                Some(own_tree.to_path_buf())
            } else {
                trees.and_then(|trees| trees.tip(&task.task_id, &repo))
            };
            let path = path.ok_or_else(|| {
                NoVerdictReason::TreeUnavailable(format!("{} has no tree in {repo}", task.name))
            })?;
            let env = EnvBase::for_tip(trees.map(|trees| trees.as_ref()), &task.task_id, &repo);
            Ok(RepoTree { repo, path, env })
        })
        .collect()
}

/// The key of `trees`: one tree's own key, or the digest of the sorted (repository, key) pairs.
pub(crate) async fn key_of(
    git: &TaskGit,
    trees: &[RepoTree],
    index_dir: &Path,
) -> Result<String, NoVerdictReason> {
    let pairs: Vec<(&str, &Path)> = trees
        .iter()
        .map(|tree| (tree.repo.as_str(), tree.path.as_path()))
        .collect();
    trees_key(git, &pairs, index_dir)
        .await
        .map(|key| key.as_str().to_string())
        .map_err(|error| NoVerdictReason::TreeUnavailable(error.to_string()))
}

/// The commits a base-kind run checks out: those `at` names, else the merge-base of each tip's
/// `HEAD` and the task's base branch, resolved now.
async fn base_commits(
    git: &TaskGit,
    tips: &[RepoTree],
    branch: Option<&str>,
    at: Option<&str>,
) -> Result<Vec<String>, String> {
    if let Some(at) = at {
        let repos: Vec<&str> = tips.iter().map(|tip| tip.repo.as_str()).collect();
        return at_commits(&repos, at);
    }
    let branch = branch.ok_or_else(|| "the task has no base branch".to_string())?;
    let mut commits = Vec::with_capacity(tips.len());
    for tip in tips {
        let commit = merge_base(git, &tip.path, branch)
            .await
            .map_err(|error| format!("finding the base commit: {error}"))?;
        commits.push(commit);
    }
    Ok(commits)
}

/// The commits of a run's `at`, one per repository of the tips, in their order: the one commit for a single
/// repository, else `<repository>=<commit>` pairs separated by spaces (as `base_text` writes).
pub(crate) fn at_commits(repos: &[&str], at: &str) -> Result<Vec<String>, String> {
    let words: Vec<&str> = at.split_whitespace().collect();
    if words.is_empty() {
        return Err("the base commit is empty".to_string());
    }
    if let ([_], [word]) = (repos, &words[..])
        && !word.contains('=')
    {
        return Ok(vec![word.to_string()]);
    }
    let mut pairs = Vec::with_capacity(words.len());
    for word in &words {
        let (repo, commit) = word
            .split_once('=')
            .filter(|(repo, commit)| !repo.is_empty() && !commit.is_empty())
            .ok_or_else(|| format!("the base commit {word:?} is not <repository>=<commit>"))?;
        if !repos.contains(&repo) {
            return Err(format!(
                "the base commit names an unknown repository {repo:?}"
            ));
        }
        if pairs.iter().any(|(seen, _): &(&str, &str)| *seen == repo) {
            return Err(format!("the base commit names {repo:?} twice"));
        }
        pairs.push((repo, commit));
    }
    repos
        .iter()
        .map(|repo| {
            pairs
                .iter()
                .find(|(named, _)| named == repo)
                .map(|(_, commit)| commit.to_string())
                .ok_or_else(|| format!("the base commit names no commit for {repo:?}"))
        })
        .collect()
}

/// The base commits as a record keeps them: the commit for one repository, else
/// `<repository>=<commit>` pairs separated by spaces.
pub(crate) fn base_text(tips: &[RepoTree], commits: &[String]) -> String {
    match commits {
        [commit] => commit.clone(),
        _ => tips
            .iter()
            .zip(commits)
            .map(|(tip, commit)| format!("{}={commit}", tip.repo))
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// The base tree of each repository at its commit: the second tree a lane lends now, checked
/// out at the commit (its lease held in `plan.leases`), else a temporary tree, kept in
/// `leftovers` for removal. Never waits for a lease.
async fn base_trees(
    plan: &Plan,
    tips: &[RepoTree],
    commits: &[String],
    leftovers: &mut Leftovers,
) -> Result<Vec<RepoTree>, NoVerdictReason> {
    let task = &plan.task;
    let git = &TaskGit::of_task(&task);
    let mut protected: Vec<&Path> = tips.iter().map(|tip| tip.path.as_path()).collect();
    protected.push(plan.tree.path.as_path());
    protected.push(task.project.location().repository.as_path());
    let mut trees = Vec::with_capacity(tips.len());
    for (tip, commit) in tips.iter().zip(commits) {
        if plan.stop.is_cancelled() {
            return Err(NoVerdictReason::Cancelled);
        }
        let answer = plan
            .trees
            .as_ref()
            .map_or(SecondTree::Unavailable, |trees| {
                trees.second_tree(&task.task_id, &tip.repo)
            });
        match answer {
            SecondTree::Lease(lease) => {
                let path = lease.path().to_path_buf();
                let env = EnvBase::for_lease(lease.as_ref());
                // Held here, out of a drain's reach, while git changes the tree: a lease is
                // let go only once no git command runs in it. Dropped on an error.
                check_out_lent_tree(git, &path, commit, &protected, &plan.stop)
                    .await
                    .map_err(|error| match error {
                        LentTreeError::Stopped => NoVerdictReason::Cancelled,
                        LentTreeError::Failed(why) => NoVerdictReason::StartFailed(why),
                    })?;
                plan.leases.borrow_mut().push(lease);
                if plan.stop.is_cancelled() {
                    return Err(NoVerdictReason::Cancelled);
                }
                trees.push(RepoTree {
                    repo: tip.repo.clone(),
                    path,
                    env,
                });
            }
            SecondTree::Busy | SecondTree::Unavailable => {
                let temp = TempTree::create(
                    git,
                    &tip.path,
                    &plan.settings.scratch_folder(),
                    commit,
                    &task.index_dir,
                    &protected,
                )
                .await
                .map_err(NoVerdictReason::StartFailed)?;
                trees.push(RepoTree {
                    repo: tip.repo.clone(),
                    path: temp.path().to_path_buf(),
                    env: EnvBase::Own,
                });
                leftovers.temps.push(temp);
            }
        }
    }
    Ok(trees)
}

/// Writes the read-only `BONGOS_CHECK_EVIDENCE` file: every record of the task on `tip_key`, on
/// the base tree at `base`, and of the same workflow run, oldest first.
fn write_evidence(
    plan: &Plan,
    tip_key: &str,
    base: Option<&str>,
) -> Result<PathBuf, NoVerdictReason> {
    use std::os::unix::fs::PermissionsExt as _;

    let task = &plan.task;
    let records = plan
        .writer
        .read(|read| scan_records(read, &task_prefix(&task.task_id)))
        .map_err(|error| start_failed("reading the evidence", format!("{error:#}")))?;
    let run_id = match &plan.request.started_by {
        StartedBy::Run { run_id, .. } => Some(run_id.clone()),
        _ => plan.request.node.as_ref().map(|(run, _)| run.clone()),
    };
    let mut listed: Vec<&EvidenceRecord> = records
        .iter()
        .filter(|record| {
            record.task_id == task.task_id
                && (record.tree_key == tip_key
                    || (record.tree == TreeKind::Base
                        && base.is_some()
                        && record.base.as_deref() == base)
                    || run_id.as_ref().is_some_and(|id| {
                        matches!(&record.started_by, StartedBy::Run { run_id, .. } if run_id == id)
                    }))
        })
        .collect();
    listed.sort_by(|a, b| a.id.cmp(&b.id));
    let json = serde_json::json!({
        "task_id": task.task_id,
        "tree_key": tip_key,
        "base": base,
        "run_id": run_id,
        "records": listed,
    });
    std::fs::create_dir_all(&task.output_dir)
        .map_err(|error| start_failed("creating the output folder", error))?;
    let path = task
        .output_dir
        .join(format!("evidence-{}.json", uuid::Uuid::now_v7()));
    std::fs::write(&path, json.to_string())
        .map_err(|error| start_failed("writing the evidence file", error))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444))
        .map_err(|error| start_failed("writing the evidence file", error))?;
    Ok(path)
}

/// The digest of `decl` with the files it names, read from `pin`.
pub(crate) fn check_digest(decl: &CheckDecl, pin: &Pin) -> Result<decl::Digest, NoVerdictReason> {
    let mut files = BTreeMap::new();
    for path in decl.named_files() {
        let resolved = pin
            .resolve(path)
            .map_err(|error| start_failed("reading the check's files", error))?;
        let bytes = std::fs::read(&resolved)
            .map_err(|error| start_failed(&format!("reading {path}"), error))?;
        files.insert(path.to_string(), bytes);
    }
    decl::digest(decl, &files).map_err(|error| start_failed("digesting the check", error))
}

/// The run of one check: its digest, its trees and their key, its environment and its hooks,
/// and the check's current state on the tip (none for a base run). A reason when it cannot
/// start. What must be undone when the check ends goes into `leftovers`.
async fn prepare(
    plan: &Plan,
    row: &Row,
    pin: &Arc<Pin>,
    sender: mpsc::UnboundedSender<Message>,
    leftovers: &mut Leftovers,
) -> Result<(CheckRun, Option<CheckState>), NoVerdictReason> {
    let task = &plan.task;
    let decl = row.decl.clone();
    let digest = check_digest(&decl, pin)?;
    let git = TaskGit::of_task(&task);
    if let Some(recorded) = &plan.recorded {
        let (trees, key, key_inputs) = recorded
            .state(&git, &check_repos(task, &decl), &decl.key_inputs)
            .await?;
        let trees: Vec<RepoTree> = trees
            .into_iter()
            .map(|tree| RepoTree {
                repo: tree.repo.clone(),
                path: tree.path.clone(),
                env: tree.env.clone(),
            })
            .collect();
        let state = CheckState::new(&key, &key_inputs, &digest);
        leftovers.evidence = Some(write_evidence(plan, &key, None)?);
        return Ok((
            check_run(
                plan, decl, digest, pin, trees, key, key_inputs, None, sender, leftovers,
            )?,
            Some(state),
        ));
    }
    let tips = tip_trees(plan, &decl)?;
    let tip_key = key_of(&git, &tips, &task.index_dir).await?;
    let kind = plan.request.tree_kind();
    let at = plan
        .request
        .params
        .as_ref()
        .and_then(|params| params.at.as_deref())
        .filter(|_| kind == TreeKind::Base);
    let commits = base_commits(&git, &tips, task.base_branch.as_deref(), at).await;
    let base = commits
        .as_ref()
        .ok()
        .map(|commits| base_text(&tips, commits));
    let (trees, key) = match kind {
        TreeKind::Tip => (tips, tip_key.clone()),
        TreeKind::Base => {
            let commits = commits.map_err(NoVerdictReason::StartFailed)?;
            let trees = base_trees(plan, &tips, &commits, leftovers).await?;
            let key = key_of(&git, &trees, &task.index_dir).await?;
            (trees, key)
        }
    };
    let inputs: Vec<_> = decl
        .key_inputs
        .iter()
        .map(|path| trees[0].path.join(path))
        .collect();
    let key_inputs = key_inputs_digest(&inputs)
        .map_err(|error| start_failed("reading the key inputs", error))?;
    let state = (kind == TreeKind::Tip).then(|| CheckState::new(&key, &key_inputs, &digest));
    leftovers.evidence = Some(write_evidence(plan, &tip_key, base.as_deref())?);
    let base = (kind == TreeKind::Base).then_some(base).flatten();
    Ok((
        check_run(
            plan, decl, digest, pin, trees, key, key_inputs, base, sender, leftovers,
        )?,
        state,
    ))
}

/// The base a check process of `plan` starts from on a tree whose own is `tree`: the plan's
/// environment ([`PreparedRun::env`]) when it has one, keeping the tree's declared directories,
/// else the tree's own.
fn run_env(plan: &Plan, tree: EnvBase) -> EnvBase {
    env_over(plan.env.as_ref(), tree)
}

/// [`run_env`] with the plan's environment `env`. An empty `env` is an empty environment,
/// never bongos's own.
pub(crate) fn env_over(env: Option<&Vec<(String, String)>>, tree: EnvBase) -> EnvBase {
    match (env, tree) {
        (None, tree) => tree,
        (Some(env), EnvBase::Declared { dirs, .. }) if !env.is_empty() => EnvBase::Declared {
            env: env.clone(),
            dirs,
        },
        (Some(env), _) => EnvBase::Lane(env.clone()),
    }
}

/// The run of one check on `trees` (the first is where it runs), keyed `key`.
#[allow(clippy::too_many_arguments)]
fn check_run(
    plan: &Plan,
    decl: CheckDecl,
    digest: decl::Digest,
    pin: &Arc<Pin>,
    trees: Vec<RepoTree>,
    key: String,
    key_inputs: String,
    base: Option<String>,
    sender: mpsc::UnboundedSender<Message>,
    leftovers: &Leftovers,
) -> Result<CheckRun, NoVerdictReason> {
    let task = &plan.task;
    let kind = plan.request.tree_kind();
    let mut trees = trees.into_iter();
    let Some(first) = trees.next() else {
        return Err(NoVerdictReason::TreeUnavailable(format!(
            "{} has no tree to check",
            task.name
        )));
    };
    let other_trees = trees
        .map(|tree| RunTree {
            path: tree.path,
            env: run_env(plan, tree.env),
        })
        .collect();
    let changed = sender.clone();
    let check_run = CheckRun {
        task_id: task.task_id.clone(),
        decl,
        digest: digest.to_string(),
        pin: pin.clone(),
        master: master_definitions(&task.project),
        tree: first.path,
        other_trees,
        tree_kind: kind,
        base,
        tree_key: key,
        key_inputs,
        git: TaskGit::of_task(&task),
        base_branch: task.base_branch.clone(),
        env: run_env(plan, first.env),
        job_deadline: plan.job_deadline,
        output_dir: task.output_dir.clone(),
        evidence: leftovers.evidence.clone(),
        params: plan.request.params.clone(),
        started_by: plan.request.started_by.clone(),
        clean: plan.request.clean,
        settings: plan.settings.clone(),
        writer: plan.writer.clone(),
        stop: plan.stop.clone(),
        now: plan.now.clone(),
        on_changed: Some(Arc::new(move |_: &str| {
            changed.unbounded_send(Message::Changed).ok();
        })),
        project_id: task.project.location().id.clone(),
        node: plan.request.node.clone(),
        pools: plan.pools.clone(),
        protected: plan.protected.clone(),
        clock: plan.clock.clone(),
        on_live: Some(Rc::new(move |state: &LiveState| {
            sender.unbounded_send(Message::Live(state.clone())).ok();
        })),
        #[cfg(test)]
        fail_part_end: None,
        #[cfg(test)]
        sandbox_probe: None,
    };
    Ok(check_run)
}

#[cfg(test)]
mod for_rerun_tests {
    use super::*;
    use crate::engine_tests::{TASK, World};
    use gpui::TestAppContext;

    /// The plan of a rerun as it was built by hand, field by field.
    fn built_by_hand(
        plan: &Plan,
        params: Params,
        started_by: StartedBy,
        stop: CancelToken,
    ) -> Plan {
        Plan {
            request: RunChecksRequest {
                task_id: plan.request.task_id.clone(),
                checks: None,
                clean: true,
                started_by,
                node: plan.request.node.clone(),
                params: Some(params),
            },
            task: plan.task.clone(),
            rows: Vec::new(),
            tree: plan.tree.clone(),
            writer: plan.writer.clone(),
            stop,
            settings: TaskChecksSettings {
                no_verdict_reruns: 0,
                ..plan.settings.clone()
            },
            pools: plan.pools.clone(),
            trees: plan.trees.clone(),
            clock: plan.clock.clone(),
            now: plan.now.clone(),
            leases: plan.leases.clone(),
            recorded: plan.recorded.clone(),
            file_flaky: plan.file_flaky,
            env: plan.env.clone(),
            rerun_by: plan.rerun_by,
            protected: plan.protected.clone(),
            job_deadline: plan.job_deadline,
        }
    }

    #[gpui::test]
    fn a_rerun_plan_is_the_hand_built_one(cx: &mut TestAppContext) {
        let world = World::new(cx, true);
        let mut request = RunChecksRequest::person(TASK);
        request.checks = Some(vec!["docs".to_string()]);
        let plan = world.engine.read_with(cx, |engine, cx| {
            let prepared = engine.prepare_run(&request, cx).unwrap();
            let mut plan = engine.plan(request.clone(), prepared, cx).unwrap();
            plan.env = Some(vec![("A".to_string(), "b".to_string())]);
            plan.file_flaky = false;
            plan
        });
        assert!(!plan.rows.is_empty());
        let params = Params {
            items: vec!["one".to_string()],
            repeat_index: Some(2),
            tree: None,
            at: Some("abc".to_string()),
            flaky_rerun: true,
        };
        let started_by = StartedBy::GroupDecision;
        let stop = CancelToken::default();
        let new = plan.for_rerun(params.clone(), started_by.clone(), stop.clone());
        let old = built_by_hand(&plan, params, started_by, stop);

        assert_eq!(format!("{:?}", new.request), format!("{:?}", old.request));
        assert_eq!(new.task.task_id, old.task.task_id);
        assert_eq!(new.task.name, old.task.name);
        assert_eq!(new.task.worktree, old.task.worktree);
        assert!(new.rows.is_empty() && old.rows.is_empty());
        assert_eq!(new.tree, old.tree);
        assert!(Arc::ptr_eq(&new.writer, &old.writer));
        assert_eq!(new.settings, old.settings);
        assert_eq!(new.settings.no_verdict_reruns, 0);
        assert_eq!(new.pools.is_some(), old.pools.is_some());
        assert_eq!(new.trees.is_some(), old.trees.is_some());
        assert!(Rc::ptr_eq(&new.clock, &old.clock));
        assert!(Rc::ptr_eq(&new.leases, &old.leases));
        assert!(Rc::ptr_eq(&new.leases, &plan.leases));
        assert_eq!(new.file_flaky, old.file_flaky);
        assert_eq!(new.env, old.env);
        assert_eq!(new.rerun_by, old.rerun_by);
        assert!(new.recorded.is_none() && old.recorded.is_none());
    }
}

/// The locations no check may write, from the project hooks; none, logged as an error, when the
/// hooks were never installed, since a check then runs with nothing protected.
pub(crate) fn protected_locations(cx: &App) -> ProtectedLocations {
    match bongos_project_repo::project_hooks(cx) {
        Some(hooks) => hooks.protected_locations.clone(),
        None => {
            log::error!("no project hooks: checks run with no protected locations");
            Default::default()
        }
    }
}

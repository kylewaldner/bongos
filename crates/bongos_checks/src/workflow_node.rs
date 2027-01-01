//! The workflow step "run checks": the built-in behind a program node with `use = "checks"`, and
//! its live status line in the run view.
//!
//! The workflow runtime starts, polls and stops the node through [`ChecksNode`], which hands each
//! request to a worker on the app's main thread; the worker runs the [`ChecksEngine`] with the
//! node's parameters (`with`: `checks`, `items` or `items_from`, `item`, `repeat`, `tree`) and
//! reports the fixed output (`verdict`, `failing`, `scope`, `evidence`, `summary`, and the
//! optional `cleared` when flaky reruns cleared a failed run), on which the workflow
//! routes. The node has no process of its own (pid 0 in the run's log); the processes are
//! the check's parts, which the engine records and stops.
//!
//! - A check runs as long as it needs: no workflow time or output cap applies, and the key holds
//!   no session slot (pools govern checks).
//! - A stop (halt, cancel, quit, a join `any`) cancels the node's checks; the parts that finished
//!   stay in the unfinished record, so the next try of the key resumes from them, and the stopped
//!   try is never reported.
//! - When the task already has checks running (a person's run, or this key's stopped try still
//!   ending) the node waits for them to end, then starts.
//! - A drain stops the node's checks and reports nothing for it: whoever drained takes the key over
//!   (the engine's [`ChecksEngine::drain`] names it, and a key waiting to start too). When the drain is abandoned
//!   ([`ChecksEngine::undrain`]), the key's checks start again from the kept parts.
//! - After a relaunch the processes an earlier bongos left running for the parts are stopped when
//!   the engine first follows the project's store, and again by [`BuiltinNode::recover`] for each
//!   interrupted key a loaded run names.
//! - In a fan-out branch the checks run in the branch's worktree, never the run's.
//! - A branch of a spread fan-out runs elsewhere as a detached built-in ([`DetachedBuiltin`]):
//!   its checks run on the branch's tree with an ephemeral task and a throwaway store, filing
//!   nothing, and come back as an evidence bundle that the engine which started the run adopts
//!   (records, output tails and rate history in one write) before it files their flaky tests.
//! - A run without a task (a project run) runs the check set its `with.set` names, read at the
//!   project's master, as the run's subject ([`run_subject`]) while `task_checks.project_runs` is
//!   on; off, it gives no verdict ("the run's task is not known"). A missing set fails the node,
//!   and so does `with.set` on a run with a task.
//! - A failed node also reports `failing_output`, the tail of the captured output of the failing
//!   parts (the engine keeps it outside the run's worktree, where an agent cannot read), and
//!   `failing_output_file`, a copy of it under `.bongos-check-output/` of the run's worktree
//!   (a folder that ignores itself); a node that passed or gave no verdict has neither.
//! - While `task_checks.enabled` is false the node gives no verdict ("task checks are off"), which
//!   holds the run unless the definition routes it.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use bongos_checks_model::bundle::{BundleOutput, EvidenceBundle, Fit};
use bongos_checks_model::decl::{CheckDecl, FlakyPolicy};
use bongos_checks_model::evidence::{
    EvidenceRecord, Origin, Output, Params, Scope, StartedBy, TreeKind, cleared_node_fail,
};
use bongos_checks_model::flaky::{FlakeHistory, FlakeId, Platform, Registry};
use bongos_checks_model::section::Live;
use bongos_checks_model::verdict::Verdict;
use bongos_project_repo::{MAIN_BRANCH, StateTx, StateWriter};
use bongos_workflow::builtin_nodes::{
    DetachedBuiltin, DetachedBuiltinJob, DetachedBuiltinOutcome, NodeSubject, render_builtin_with,
};
use bongos_workflow::detached::DEADLINE_GRACE;
use bongos_workflow::runtime::Finish;
use bongos_workflow::{
    BuiltinNode, BuiltinNodes, BuiltinStart, NodeStatus, NodeStatusSource, NodeStatusSources, RunId,
};
use bongos_workflow_model::definition::CHECKS_PROGRAM;
use bongos_workflow_model::{Failure, FailureReason, NodeKey, RunState};
use futures::channel::mpsc;
use futures::future::FusedFuture;
use futures::{FutureExt as _, StreamExt as _, select_biased};
use gpui::{App, AsyncApp, Context, Entity, Task, WeakEntity};
use serde_json::{Value, json};
use settings::Settings as _;

use crate::detached_task::{self, EphemeralTask};
use crate::engine::{
    CheckResult, ChecksEngine, ChecksEvent, PreparedRun, Refusal, RunChecksRequest, RunReport,
    plan_rows,
};
use crate::evidence_store::{EVIDENCE_NAMESPACE, record_key, scan_task_records, store_record};
use crate::flaky_file::{Filer, Filing};
use crate::flaky_history::{append_outcomes_in, history_for};
use crate::flaky_run::{registry_at, registry_in};
use crate::flaky_state::PendingRow;
use crate::output_view::{part_logs, read_output};
use crate::pin::{Pin, master_definitions};
use crate::project_run;
use crate::run_table::{Submission, SubmissionOrigin};
use crate::settings::TaskChecksSettings;
use crate::subject::run_subject;
use crate::task_source::TaskChecks;

/// A try of a key: `(run, key, try number)`.
pub(crate) type TryId = (RunId, NodeKey, u32);

/// What a checks node asks for, read from its `with` when its try starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeJob {
    pub run: RunId,
    pub key: NodeKey,
    pub try_number: u32,
    /// The checks to run; `None` runs the task's whole set.
    pub checks: Option<Vec<String>>,
    /// The items the checks are scoped to, from `items`, `items_from` or `item`.
    pub items: Option<Vec<String>>,
    /// How many times the checks run; the verdict combines the repeats.
    pub repeat: u32,
    pub tree: TreeKind,
    /// The check set a run without a task runs, from `with.set`.
    pub set: Option<String>,
    /// The node's own `max_minutes`, when it sets one: a local try's slice reruns must fit
    /// before that long after the try starts ([`PreparedRun::rerun_by`]).
    pub max_minutes: Option<u32>,
    /// The run's worktree, when it has one: where a failed node's `failing_output_file` goes.
    pub worktree: Option<std::path::PathBuf>,
}

impl NodeJob {
    /// Reads the node's `with` against the run's state: `items_from` names an earlier node's
    /// list field, and `item = "{{item}}"` is the item of the fan-out branch the key runs in.
    pub fn read(start: &BuiltinStart<'_>) -> Result<Self, Failure> {
        let key = start.key;
        let failure = |detail: String| {
            Failure::new(
                FailureReason::ProgramResultInvalid,
                Some(key.clone()),
                detail,
            )
        };
        let node = start
            .definition
            .node(&key.node)
            .ok_or_else(|| failure(format!("no node '{}' in the definition", key.node)))?;
        let item = branch_item(start, key);
        if item.is_none() && node.with.values().any(mentions_item) {
            return Err(failure(
                "`with.item` names the fan-out item, but this key has none".to_string(),
            ));
        }
        let rendered = render_builtin_with(start, &node.with, item.as_deref())
            .map_err(|error| failure(format!("`with` cannot be expanded: {error}")))?;
        let with = read_with(
            &rendered,
            &|reference| items_from(start.state, key, reference),
            &|| branch_item(start, key),
        )
        .map_err(failure)?;
        Ok(Self {
            run: start.run.to_string(),
            key: key.clone(),
            try_number: start.try_number,
            checks: with.checks,
            items: with.items,
            repeat: with.repeat,
            tree: with.tree,
            set: with.set,
            max_minutes: node.settings.max_minutes,
            worktree: start
                .binding
                .map(|binding| binding.worktree.path.clone())
                .filter(|path| !path.as_os_str().is_empty()),
        })
    }

    /// Reads a detached branch's `with` as [`Self::read`] reads a node's, with the branch's
    /// `item` for `{{item}}`. A detached branch has no run state, so `with.items_from` is
    /// refused (a fan whose checks branch sets it runs inside the run). The job runs under the
    /// constant run id of detached nodes, as the first try of the node's first pass.
    pub fn read_detached(job: &DetachedBuiltinJob) -> Result<Self, String> {
        let with = read_with(
            &job.with,
            &|reference| {
                Err(format!(
                    "`with.items_from` names {reference}, which a branch run elsewhere cannot read"
                ))
            },
            &|| job.item.clone(),
        )?;
        Ok(Self {
            run: DETACHED_RUN.to_string(),
            key: NodeKey::new(job.node.clone(), 1),
            try_number: 1,
            checks: with.checks,
            items: with.items,
            repeat: with.repeat,
            tree: with.tree,
            set: with.set,
            max_minutes: job.max_minutes,
            worktree: None,
        })
    }

    /// The time the slice reruns of a try started at `now` must fit before: `now` plus the
    /// node's `max_minutes`, or `None` when it sets none (or the sum overflows the clock).
    pub fn rerun_by(&self, now: Instant) -> Option<Instant> {
        let minutes = self.max_minutes?;
        now.checked_add(Duration::from_secs(u64::from(minutes) * 60))
    }

    /// Whether the run has parameters, so its records satisfy nothing.
    pub fn parameterized(&self) -> bool {
        self.items.is_some() || self.repeat > 1 || self.tree == TreeKind::Base
    }

    /// The engine's request for repeat `repeat_index` (1 first) on `task_id`.
    pub fn request(&self, task_id: &str, repeat_index: u32) -> RunChecksRequest {
        let params = self.parameterized().then(|| Params {
            items: self.items.clone().unwrap_or_default(),
            repeat_index: (self.repeat > 1).then_some(repeat_index),
            tree: (self.tree == TreeKind::Base).then_some(TreeKind::Base),
            at: None,
            flaky_rerun: false,
        });
        RunChecksRequest {
            task_id: task_id.to_string(),
            checks: self.checks.clone(),
            clean: false,
            started_by: StartedBy::Run {
                run_id: self.run.clone(),
                node_key: self.key.to_string(),
            },
            node: Some((self.run.clone(), self.key.clone())),
            params,
        }
    }

    fn try_id(&self) -> TryId {
        (self.run.clone(), self.key.clone(), self.try_number)
    }
}

/// The run id a detached branch runs under, as the workflow's detached nodes do.
const DETACHED_RUN: &str = "detached";

/// What a checks node's `with` asks for.
struct WithParams {
    checks: Option<Vec<String>>,
    items: Option<Vec<String>>,
    repeat: u32,
    tree: TreeKind,
    set: Option<String>,
}

/// Whether a `with` value names `{{item}}`.
fn mentions_item(value: &toml::Value) -> bool {
    match value {
        toml::Value::String(text) => text.contains("{{item}}"),
        toml::Value::Array(items) => items.iter().any(mentions_item),
        toml::Value::Table(table) => table.values().any(mentions_item),
        _ => false,
    }
}

/// Reads `with`: `items_from` resolves a `with.items_from` reference, `item` gives the fan-out
/// item `{{item}}` stands for.
fn read_with(
    with: &toml::Table,
    items_from: &dyn Fn(&str) -> Result<Vec<String>, String>,
    item: &dyn Fn() -> Option<String>,
) -> Result<WithParams, String> {
    let checks = with
        .get("checks")
        .map(text_list)
        .transpose()
        .map_err(|()| "`with.checks` must be a list of check names".to_string())?;
    let mut items = with
        .get("items")
        .map(text_list)
        .transpose()
        .map_err(|()| "`with.items` must be a list of text".to_string())?;
    if let Some(reference) = with.get("items_from").and_then(toml::Value::as_str) {
        items = Some(items_from(reference)?);
    }
    if let Some(text) = with.get("item").and_then(toml::Value::as_str) {
        let text = if text.contains("{{item}}") {
            let value = item().ok_or_else(|| {
                "`with.item` names the fan-out item, but this key has none".to_string()
            })?;
            text.replace("{{item}}", &value)
        } else {
            text.to_string()
        };
        items.get_or_insert_with(Vec::new).push(text);
    }
    let repeat = match with.get("repeat") {
        None => 1,
        Some(value) => value
            .as_integer()
            .and_then(|count| u32::try_from(count).ok())
            .filter(|count| *count >= 1)
            .ok_or_else(|| "`with.repeat` must be a positive integer".to_string())?,
    };
    let tree = match with.get("tree").and_then(toml::Value::as_str) {
        None | Some("tip") => TreeKind::Tip,
        Some("base") => TreeKind::Base,
        Some(other) => {
            return Err(format!(
                "`with.tree` must be \"tip\" or \"base\", not \"{other}\""
            ));
        }
    };
    let set = with
        .get("set")
        .map(|value| value.as_str().map(str::to_string).ok_or(()))
        .transpose()
        .map_err(|()| "`with.set` must be the name of a check set".to_string())?;
    Ok(WithParams {
        checks,
        items,
        repeat,
        tree,
        set,
    })
}

fn text_list(value: &toml::Value) -> Result<Vec<String>, ()> {
    value
        .as_array()
        .ok_or(())?
        .iter()
        .map(|item| item.as_str().map(str::to_string).ok_or(()))
        .collect()
}

/// The text of a JSON value an item names: a string as it is, anything else as JSON.
fn item_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// The last result of node `node` in `branch` or an enclosing branch.
fn last_result<'a>(state: &'a RunState, node: &str, branch: &[(String, u32)]) -> Option<&'a Value> {
    state
        .finished
        .iter()
        .rev()
        .filter(|finished| finished.key.node == node && branch.starts_with(&finished.key.branch))
        .find_map(|finished| finished.result.as_ref())
}

/// `<node>.<field>`: the list field of the last result of an earlier node.
fn items_from(state: &RunState, key: &NodeKey, reference: &str) -> Result<Vec<String>, String> {
    let Some((node, field)) = reference.split_once('.') else {
        return Err(format!(
            "`with.items_from` must be \"<node>.<list field>\", not \"{reference}\""
        ));
    };
    let result = last_result(state, node, &key.branch).ok_or_else(|| {
        format!("`with.items_from` names {reference}, but '{node}' has no result")
    })?;
    match result.get(field) {
        Some(Value::Array(items)) => Ok(items.iter().map(item_text).collect()),
        _ => Err(format!(
            "`with.items_from` names {reference}, which is not a list in '{node}''s result"
        )),
    }
}

/// The item of the fan-out branch `key` runs in: the fan node's list at the branch's index.
fn branch_item(start: &BuiltinStart<'_>, key: &NodeKey) -> Option<String> {
    let ((fan, index), outer) = key.branch.split_last()?;
    let result = last_result(start.state, fan, outer)?;
    let node = start.definition.node(fan)?;
    node.routes
        .iter()
        .filter_map(|route| route.fan_out.as_ref())
        .find_map(|fan_out| match result.get(&fan_out.over) {
            Some(Value::Array(items)) => items.get(*index as usize).map(item_text),
            _ => None,
        })
}

/// What the runtime and the worker share.
#[derive(Default)]
struct Shared {
    /// The tries that ended and are not polled yet.
    finishes: Vec<Finish>,
    /// The try in flight of each key.
    current: BTreeMap<(RunId, NodeKey), u32>,
    /// Tries stopped whose run has not ended yet; nothing of theirs is reported.
    stopped: BTreeSet<TryId>,
}

impl Shared {
    /// Reports `finish` unless its try was stopped or replaced.
    fn finish(&mut self, finish: Finish) {
        let id = (finish.run.clone(), finish.key.clone(), finish.try_number);
        if self.stopped.remove(&id) {
            return;
        }
        let slot = (finish.run.clone(), finish.key.clone());
        if self.current.get(&slot) == Some(&finish.try_number) {
            self.current.remove(&slot);
            self.finishes.push(finish);
        }
    }
}

enum Message {
    Start(NodeJob),
    Stop(Vec<TryId>),
    Recover {
        run: RunId,
        keys: Vec<NodeKey>,
    },
    /// The engine changed for `task_id`, or for every task (an undrain).
    Wake {
        task_id: Option<String>,
    },
    Ended {
        id: TryId,
        report: RunReport,
    },
    /// The engine started the try's repeat from its queue.
    Launched(Job),
    /// The engine found the try cannot run, with how it ends.
    Done {
        job: Job,
        outcome: Result<Value, Outcome>,
    },
}

/// A checks node's try as it waits in the engine's queue ([`crate::run_table::SubmissionOrigin::Node`]):
/// the try (its id, the repeat that starts next and its `rerun_by` among it), with the worker it
/// reports to.
pub(crate) struct NodeTry {
    job: Job,
    shared: Arc<Mutex<Shared>>,
    messages: mpsc::UnboundedSender<Message>,
}

impl NodeTry {
    /// The try: `(run, key, try number)`.
    pub(crate) fn try_id(&self) -> TryId {
        self.job.job.try_id()
    }

    /// Whether the try is of the worker sharing `shared`.
    fn of(&self, shared: &Arc<Mutex<Shared>>) -> bool {
        Arc::ptr_eq(&self.shared, shared)
    }

    /// The try as it waits in the engine's queue, on what its checks run; `None` when it cannot
    /// run at all, and is answered so.
    pub(crate) fn submission(mut self, engine: &ChecksEngine, cx: &App) -> Option<Submission> {
        match self.ready(engine, cx) {
            Err(Launch::Done(outcome)) => {
                self.answer(outcome);
                None
            }
            Ok(_) | Err(Launch::Wait) => Some(Submission {
                task_id: self.job.task_id.clone().unwrap_or_default(),
                origin: SubmissionOrigin::Node(self),
            }),
        }
    }

    /// The task the try's checks run on, once checks are on and its subject is known; `Err`
    /// with how the try goes on otherwise.
    fn ready(&mut self, engine: &ChecksEngine, cx: &App) -> Result<String, Launch> {
        if !TaskChecksSettings::get_global(cx).enabled {
            return Err(Launch::Done(Err(no_verdict("task checks are off"))));
        }
        if self.job.task_id.is_none() {
            Worker::subject(&mut self.job, engine, cx)?;
        }
        self.job
            .task_id
            .clone()
            .ok_or_else(|| Launch::Done(Err(no_verdict("the run's task is not known"))))
    }

    /// Starts the try's next repeat, or answers how it ends; `Some` when it waits on (the
    /// engine is drained or its task has a live run). A stopped try is dropped.
    pub(crate) fn start(
        mut self,
        engine: &mut ChecksEngine,
        cx: &mut Context<ChecksEngine>,
    ) -> Option<Self> {
        let id = self.try_id();
        if self
            .shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .stopped
            .remove(&id)
        {
            return None;
        }
        let task_id = match self.ready(engine, cx) {
            Ok(task_id) => task_id,
            Err(Launch::Done(outcome)) => {
                self.answer(outcome);
                return None;
            }
            Err(Launch::Wait) => return Some(self),
        };
        if engine.is_drained() || engine.is_running(&task_id) {
            return Some(self);
        }
        let job = &self.job;
        let request = job.job.request(&task_id, job.repeat_index);
        let report = match &job.prepared {
            // A refusal of a prepared run comes in its report, which `ended` reads.
            Some(prepared) => {
                let mut prepared = prepared.clone();
                prepared.rerun_by = prepared.rerun_by.or(job.rerun_by);
                engine.run_prepared(request, prepared, cx)
            }
            None => match engine.start_by(request, job.rerun_by, cx) {
                Ok(report) => report,
                Err(refusal) => match refused(&refusal, job.job.set.as_deref()) {
                    Launch::Done(outcome) => {
                        self.answer(outcome);
                        return None;
                    }
                    Launch::Wait => return Some(self),
                },
            },
        };
        let messages = self.messages.clone();
        cx.spawn(async move |_, _| {
            let report = report.await;
            messages.unbounded_send(Message::Ended { id, report }).ok();
        })
        .detach();
        self.messages
            .unbounded_send(Message::Launched(self.job))
            .ok();
        None
    }

    fn answer(self, outcome: Result<Value, Outcome>) {
        self.messages
            .unbounded_send(Message::Done {
                job: self.job,
                outcome,
            })
            .ok();
    }
}

/// The [`BuiltinNode`] of `use = "checks"`.
pub struct ChecksNode {
    messages: mpsc::UnboundedSender<Message>,
    shared: Arc<Mutex<Shared>>,
    /// The engine a detached branch runs in, and the one that adopts a branch's evidence.
    engine: WeakEntity<ChecksEngine>,
    /// The byte limit of a detached branch's evidence bundle.
    evidence_bytes: AtomicUsize,
}

/// The byte limit of a detached branch's evidence bundle until [`ChecksNode::set_evidence_bytes`]
/// sets it: the default of the hosted `fan.evidence_bytes`.
pub const DEFAULT_EVIDENCE_BYTES: usize = 262_144;

impl ChecksNode {
    fn shared(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets the byte limit a detached branch fits its evidence bundle to (`fan.evidence_bytes`).
    pub fn set_evidence_bytes(&self, bytes: usize) {
        self.evidence_bytes.store(bytes, Ordering::Relaxed);
    }

    /// The built-in over `engine`, with its worker on the main thread; nothing is registered.
    pub fn new(engine: &Entity<ChecksEngine>, cx: &mut App) -> (Arc<Self>, Rc<ChecksNodeStatus>) {
        let (messages, receiver) = mpsc::unbounded();
        let shared = Arc::new(Mutex::new(Shared::default()));
        // A drain names every key in flight here, waiting ones included, not only those whose
        // checks run: a key waiting for a repeat or behind another run of its task is in flight
        // in the workflow run all the same.
        let tries = Arc::downgrade(&shared);
        engine.update(cx, |engine, _| {
            engine.table.push_node_tries(Rc::new(move || {
                tries.upgrade().map_or_else(Vec::new, |shared| {
                    let shared = shared.lock().unwrap_or_else(PoisonError::into_inner);
                    shared.current.keys().cloned().collect()
                })
            }));
        });
        let worker = Rc::new(RefCell::new(Worker {
            engine: engine.downgrade(),
            shared: shared.clone(),
            messages: messages.clone(),
            launched: BTreeMap::new(),
        }));
        let wake = messages.clone();
        cx.subscribe(engine, move |_, event: &ChecksEvent, _| {
            let task_id = match event {
                ChecksEvent::Changed { task_id }
                | ChecksEvent::Waiting { task_id, .. }
                | ChecksEvent::Finished { task_id, .. } => Some(task_id.clone()),
                ChecksEvent::Undrained => None,
            };
            wake.unbounded_send(Message::Wake { task_id }).ok();
        })
        .detach();
        let looping = worker.clone();
        cx.spawn(async move |cx| {
            let mut receiver = receiver;
            while let Some(message) = receiver.next().await {
                let refresh = looping.borrow_mut().handle(message, cx);
                if refresh {
                    cx.update(NodeStatusSources::changed);
                }
            }
        })
        .detach();
        let status = Rc::new(ChecksNodeStatus {
            engine: engine.downgrade(),
            worker,
        });
        let node = Self {
            messages,
            shared,
            engine: engine.downgrade(),
            evidence_bytes: AtomicUsize::new(DEFAULT_EVIDENCE_BYTES),
        };
        (Arc::new(node), status)
    }

    /// Registers the built-in and its status source for `use = "checks"`, and the built-in as
    /// the detached one of `use = "checks"` branches.
    pub fn register(engine: &Entity<ChecksEngine>, cx: &mut App) -> Arc<Self> {
        let (node, status) = Self::new(engine, cx);
        BuiltinNodes::register(CHECKS_PROGRAM, node.clone(), cx);
        BuiltinNodes::register_detached(CHECKS_PROGRAM, node.clone(), cx);
        NodeStatusSources::register(CHECKS_PROGRAM, status, cx);
        cx.set_global(RegisteredChecksNode(node.clone()));
        node
    }

    /// The built-in [`Self::register`] registered last, when it ran.
    pub fn registered(cx: &App) -> Option<Arc<Self>> {
        cx.try_global::<RegisteredChecksNode>()
            .map(|registered| registered.0.clone())
    }
}

/// The built-in of `use = "checks"` as registered, for a host that sets its evidence limit.
struct RegisteredChecksNode(Arc<ChecksNode>);

impl gpui::Global for RegisteredChecksNode {}

impl BuiltinNode for ChecksNode {
    fn start(&self, start: BuiltinStart<'_>) -> Result<(), Failure> {
        let job = NodeJob::read(&start)?;
        self.shared()
            .current
            .insert((job.run.clone(), job.key.clone()), job.try_number);
        if self.messages.unbounded_send(Message::Start(job)).is_err() {
            self.shared()
                .current
                .remove(&(start.run.to_string(), start.key.clone()));
            return Err(Failure::new(
                FailureReason::WorktreeUnavailable,
                Some(start.key.clone()),
                "the checks engine is not running",
            ));
        }
        Ok(())
    }

    fn poll(&self) -> Vec<Finish> {
        std::mem::take(&mut self.shared().finishes)
    }

    fn stop(&self, tries: &[(String, NodeKey)]) {
        let mut stopped = Vec::new();
        {
            let mut shared = self.shared();
            for (run, key) in tries {
                shared
                    .finishes
                    .retain(|finish| !(finish.run == *run && finish.key == *key));
                if let Some(try_number) = shared.current.remove(&(run.clone(), key.clone())) {
                    let id = (run.clone(), key.clone(), try_number);
                    shared.stopped.insert(id.clone());
                    stopped.push(id);
                }
            }
        }
        if !stopped.is_empty() {
            self.messages.unbounded_send(Message::Stop(stopped)).ok();
        }
    }

    fn recover(&self, run: &str, keys: &[NodeKey]) {
        self.messages
            .unbounded_send(Message::Recover {
                run: run.to_string(),
                keys: keys.to_vec(),
            })
            .ok();
    }
}

/// The complete environment a detached branch's check processes start from: `base` (the job
/// process's own) cut to the passed variables, with the job's edits applied
/// ([`DetachedBuiltinJob::process_env`]), and `SCCACHE_BASEDIRS` set to the branch's tree when
/// that environment uses sccache. A variable that is not unicode is left out.
pub(crate) fn branch_check_env(
    job: &DetachedBuiltinJob,
    base: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> Vec<(String, String)> {
    let base = base
        .into_iter()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)));
    let mut env: std::collections::BTreeMap<String, String> =
        job.process_env(base).into_iter().collect();
    bongos_workflow_model::sccache::set_base_dirs(&mut env, &job.tree);
    env.into_iter().collect()
}

/// A branch of a spread fan-out runs its checks detached, in a branch job: on the branch's own
/// tree, with an ephemeral task whose records go to a throwaway store
/// ([`crate::detached_task`]), filing nothing. The engine that started the run then adopts the
/// evidence the branch brought back and files its flaky tests.
impl DetachedBuiltin for ChecksNode {
    /// Runs the job's checks with `file_flaky` off, cut at the node's `max_minutes` (the job's
    /// deadline less the detached grace) on the engine's clock. A job of a run without a task
    /// that names its run and `with.set` runs that set as the run's subject ([`run_subject`])
    /// while `task_checks.project_runs` is on. A job that names no task (and is no such
    /// subject) or no project fails, and never runs against the detached run's constant task.
    /// A finished run
    /// reports the node's fixed output with a bundle of every record it wrote and the
    /// rate-history entries it appended, fitted to the evidence byte limit.
    fn run(&self, job: DetachedBuiltinJob, cx: &mut App) -> Task<DetachedBuiltinOutcome> {
        let label = job.label.clone();
        let key = NodeKey::new(job.node.clone(), 1);
        let failed = move |detail: String| branch_failure(&key, detail);
        let admitted = match admit_branch(&self.engine, &job, &failed, cx) {
            Ok(admitted) => admitted,
            Err(outcome) => return Task::ready(*outcome),
        };
        let Admitted {
            task_id,
            subject,
            node_job,
            engine,
        } = admitted;
        let limit = cut_limit(job.deadline);
        let limit_name = cut_limit_name(&job);
        // The checks' processes start from the job's edited environment over the passed
        // variables, never from this process's own, which holds the job's withheld secrets.
        let env = branch_check_env(&job, std::env::vars_os());
        let set = node_job.set.clone();
        let (mut prepared, state) = match open_branch(job, subject, set, env, &label, cx) {
            Ok(opened) => opened,
            Err(Detail(detail)) => return Task::ready(failed(detail)),
        };
        let clock = engine.read(cx).clock.clone();
        let decls = judged_decls(&prepared);
        let evidence_bytes = self.evidence_bytes.load(Ordering::Relaxed);
        cx.spawn(async move |cx| {
            // The cut, on the engine's clock: a slice's new tests are rerun only when their
            // reruns fit before it.
            prepared.rerun_by = clock.now().checked_add(limit);
            let timer = clock.sleep(limit).fuse();
            let end = run_repeats(&engine, cx, &prepared, &node_job, &task_id, &label, timer).await;
            if end.cut {
                let minutes = limit.as_secs().div_ceil(60);
                return failed(format!(
                    "{label} stopped at its time limit of {minutes} min ({limit_name})"
                ));
            }
            finish_branch(
                &state,
                &task_id,
                &label,
                &node_job,
                &decls,
                end,
                evidence_bytes,
            )
            .unwrap_or_else(|Detail(detail)| failed(detail))
        })
    }

    /// The last `rate_window` rate-history entries, in the project's checks state, of every
    /// test the registry at master lists for the node's checks (`with.checks`, else the task's
    /// whole set), as [`detached_task::history_toml`] writes them; `None` when there are none
    /// or the request names no task. A project run's branch (no task, `with.set`, the setting
    /// on) reads its subject's history in the project's state, from the set's checks. An unknown
    /// task or set, or one with no state store, cannot be placed. The registry is read at the project's master pin (its master checkout's
    /// `definitions/`), not from the branch's tree.
    fn freeze(
        &self,
        subject: &NodeSubject,
        _node: &str,
        with: &toml::Table,
        cx: &mut App,
    ) -> Result<Option<String>, String> {
        let task_id = subject.task.as_deref().filter(|task| !task.is_empty());
        // A project run's branch freezes its subject's history, from its set's checks.
        let set = with.get("set").and_then(toml::Value::as_str);
        let project_run = task_id.is_none()
            && set.is_some()
            && !subject.run.is_empty()
            && TaskChecksSettings::get_global(cx).project_runs;
        // As the local launch does, a task run's node naming `with.set` fails before any branch.
        if task_id.is_some() && set.is_some() && TaskChecksSettings::get_global(cx).project_runs {
            return Err("`with.set` is for runs without a task".to_string());
        }
        if task_id.is_none() && !project_run {
            return Ok(None);
        }
        let engine = self
            .engine
            .upgrade()
            .ok_or_else(|| "the checks engine is not running".to_string())?;
        let checks = with
            .get("checks")
            .map(text_list)
            .transpose()
            .map_err(|()| "`with.checks` must be a list of check names".to_string())?;
        let (task, writer) = match task_id {
            Some(task_id) => engine.read(cx).task_and_writer(task_id, cx),
            None => engine.read(cx).run_task_and_writer(&subject.run, set, cx),
        }
        .map_err(|refusal| refusal.to_string())?;
        let rows = plan_rows(&task, checks.as_deref()).map_err(|refusal| refusal.to_string())?;
        let Some(registry) = registry_in(&master_definitions(&task.project)) else {
            return Ok(None);
        };
        let mut frozen = FlakeHistory::new();
        for row in &rows {
            let window = FlakyPolicy::resolve(row.decl.flaky.as_ref()).rate_window as usize;
            let ids: Vec<FlakeId> = registry
                .tests
                .iter()
                .filter(|entry| entry.check == row.decl.name)
                .map(|entry| FlakeId::new(&entry.check, &entry.key))
                .collect();
            let history = history_for(&writer, &ids);
            for (id, mut outcomes) in history {
                let excess = outcomes.len().saturating_sub(window);
                outcomes.drain(..excess);
                if !outcomes.is_empty() {
                    frozen.insert(id, outcomes);
                }
            }
        }
        Ok((!frozen.is_empty()).then(|| detached_task::history_toml(&frozen)))
    }

    /// Takes the branch's records, with their output tails, and its rate-history entries into
    /// the task's checks state in one write, then files the flaky outcomes of the records it
    /// took (their pending rows are written in that same write, the queue is called after).
    /// Needs the task and its state, not its tree, which may be gone. A record already present
    /// is kept as it is, and a bundle with one present appends no history: adopting a bundle
    /// again changes nothing. Each record is marked with the branch it came from, so it
    /// satisfies no task row. A run without a task (a project run) takes the bundle into its
    /// subject's records in the project's state, and refuses a bundle holding any record that
    /// is not of its subject or does not name the run. Resolves with the result the branch
    /// reported.
    fn adopt(
        &self,
        key: &NodeKey,
        subject: &NodeSubject,
        bundle: &str,
        cx: &mut App,
    ) -> Task<Result<Value, String>> {
        let (bundle, result) = match read_bundle(bundle) {
            Ok(read) => read,
            Err(Detail(error)) => return Task::ready(Err(error)),
        };
        let Some(first) = bundle.records.first() else {
            return Task::ready(Ok(result));
        };
        let task_id = first.task_id.clone();
        let run_task = subject.task.as_deref().filter(|task| !task.is_empty());
        if let Err(Detail(error)) = check_bundle_owner(&bundle, &task_id, run_task, subject, cx) {
            return Task::ready(Err(error));
        }
        let Some(engine) = self.engine.upgrade() else {
            return Task::ready(Err("the checks engine is not running".to_string()));
        };
        let found = match run_task {
            Some(_) => engine.read(cx).task_and_writer(&task_id, cx),
            None => engine.read(cx).run_task_and_writer(&subject.run, None, cx),
        };
        let (task, writer) = match found {
            Ok(found) => found,
            Err(refusal) => return Task::ready(Err(refusal.to_string())),
        };
        let filing = TaskChecksSettings::get_global(cx).flaky_registry;
        let origin = origin_of(key);
        cx.spawn(async move |cx| {
            let adopted = Adopted {
                engine: &engine,
                task: &task,
                writer: &writer,
                bundle: &bundle,
                task_id: &task_id,
            };
            adopt_records(&adopted, origin, filing, cx)
                .await
                .map_err(|Detail(error)| error)?;
            Ok(result)
        })
    }
}

/// Why a branch or an adoption cannot go on, in the words of the failure it reports.
struct Detail(String);

/// Parses a branch's evidence bundle and the result it reports.
fn read_bundle(bundle: &str) -> Result<(EvidenceBundle, Value), Detail> {
    let bundle = EvidenceBundle::parse(bundle)
        .map_err(|error| Detail(format!("the evidence bundle does not parse: {error}")))?;
    let result = match bundle.result.as_deref().map(serde_json::from_str::<Value>) {
        Some(Ok(result)) => result,
        Some(Err(error)) => {
            return Err(Detail(format!(
                "the evidence bundle's result does not parse: {error}"
            )));
        }
        None => return Err(Detail("the evidence bundle has no result".to_string())),
    };
    Ok((bundle, result))
}

/// Refuses a bundle whose records are of more than one task, of a task other than the run's, or
/// (for a project run) not of the run's own subject; a project run needs its setting on.
fn check_bundle_owner(
    bundle: &EvidenceBundle,
    task_id: &str,
    run_task: Option<&str>,
    subject: &NodeSubject,
    cx: &App,
) -> Result<(), Detail> {
    if bundle
        .records
        .iter()
        .any(|record| record.task_id != task_id)
    {
        return Err(Detail(
            "the evidence bundle holds records of more than one task".to_string(),
        ));
    }
    match run_task {
        Some(run_task) if run_task != task_id => Err(Detail(format!(
            "the evidence bundle is of task {task_id}, not of the run's task {run_task}"
        ))),
        Some(_) => Ok(()),
        // A project run takes only records of its own subject, each naming the run.
        None => {
            let run_subject = run_subject(&subject.run);
            if let Some(bad) = bundle.records.iter().find(|record| {
                record.task_id != run_subject
                    || record.project_run.as_deref() != Some(subject.run.as_str())
            }) {
                return Err(Detail(format!(
                    "the evidence bundle holds record {} of {}, not of the run {}",
                    bad.id,
                    bad.project_run.as_deref().map_or_else(
                        || format!("task {}", bad.task_id),
                        |run| { format!("run {run}") }
                    ),
                    subject.run
                )));
            }
            if !TaskChecksSettings::get_global(cx).project_runs {
                return Err(Detail(
                    "the run has no task and project runs' checks are off".to_string(),
                ));
            }
            Ok(())
        }
    }
}

/// What an adoption reads and writes.
struct Adopted<'a> {
    engine: &'a Entity<ChecksEngine>,
    task: &'a TaskChecks,
    writer: &'a Arc<StateWriter>,
    bundle: &'a EvidenceBundle,
    task_id: &'a str,
}

/// Takes the bundle's records that are not present into the task's state, with the flaky
/// registry at their pin when `filing`.
async fn adopt_records(
    adopted: &Adopted<'_>,
    origin: Origin,
    filing: bool,
    cx: &mut AsyncApp,
) -> Result<(), Detail> {
    let Adopted {
        engine,
        task,
        writer,
        bundle,
        task_id,
    } = *adopted;
    let registry = if filing {
        adopted_registry(task, &bundle.records).await
    } else {
        None
    };
    let present = writer
        .read(|read| scan_task_records(read, task_id))
        .map_err(|error| Detail(format!("reading the task's evidence: {error:#}")))?
        .into_iter()
        .map(|record| record.id)
        .collect::<BTreeSet<String>>();
    let records = local_records(task, bundle, &present, origin).map_err(Detail)?;
    let windows = rate_windows(task, registry.as_ref());
    let adoption = Adoption {
        task,
        writer,
        bundle,
        task_id,
        records: &records,
        windows: &windows,
        registry: registry.as_ref(),
    };
    engine.update(cx, |engine, cx| write_adopted(engine, cx, &adoption))
}

/// What an adoption writes: the task's records of a bundle that are not present yet, the
/// bundle's history entries and the flaky filings of the new records.
struct Adoption<'a> {
    task: &'a TaskChecks,
    writer: &'a Arc<StateWriter>,
    bundle: &'a EvidenceBundle,
    task_id: &'a str,
    records: &'a [EvidenceRecord],
    windows: &'a BTreeMap<String, u32>,
    registry: Option<&'a Registry>,
}

/// Writes the adoption in one transaction, then enters and works the flaky rows it wrote and
/// announces the change.
fn write_adopted(
    engine: &mut ChecksEngine,
    cx: &mut Context<ChecksEngine>,
    adoption: &Adoption<'_>,
) -> Result<(), Detail> {
    let filer = engine.flaky_filer(cx);
    let project = adoption.task.project.location().id.clone();
    let mut rows = Vec::new();
    adoption
        .writer
        .transact(|tx| {
            rows.clear();
            adopt_in(tx, adoption, &filer, &project, engine, cx, &mut rows)
        })
        .map_err(|error| Detail(format!("writing the adopted evidence: {error:#}")))?;
    filer.enter_rows(&project, &rows);
    engine.work_flaky(&project, adoption.writer, rows, cx);
    cx.emit(ChecksEvent::Changed {
        task_id: adoption.task_id.to_string(),
    });
    Ok(())
}

/// In `tx`: stores the records not present, appends the bundle's history unless one was
/// present, and owes the flaky outcomes of the stored records into `rows`.
fn adopt_in(
    tx: &mut StateTx,
    adoption: &Adoption<'_>,
    filer: &Filer,
    project: &str,
    engine: &ChecksEngine,
    cx: &App,
    rows: &mut Vec<(String, PendingRow)>,
) -> anyhow::Result<()> {
    let mut taken = Vec::new();
    let mut any_present = false;
    for record in adoption.records {
        if tx
            .kv(EVIDENCE_NAMESPACE)
            .get(&record_key(record))?
            .is_some()
        {
            any_present = true;
            continue;
        }
        store_record(tx, record)?;
        taken.push(record);
    }
    if !any_present {
        for entry in &adoption.bundle.history {
            let window = adoption
                .windows
                .get(&entry.signature)
                .copied()
                .unwrap_or(FlakyPolicy::PORTABLE.rate_window);
            let outcome = [(entry.signature.clone(), entry.flaked)];
            append_outcomes_in(tx, &outcome, window)?;
        }
    }
    if let Some(registry) = adoption.registry {
        for record in taken {
            let Some(outcome) = &record.flaky else {
                continue;
            };
            let owed = filer.owe_in(
                tx,
                &Filing {
                    project,
                    state: adoption.writer,
                    registry,
                    record,
                    outcome,
                    workflow: engine.workflow_of_record(record, cx),
                },
                rows,
            )?;
            rows.extend(owed);
        }
    }
    Ok(())
}

/// The limit the cut names: the node's `max_minutes`, else the deadline it was given.
fn cut_limit_name(job: &DetachedBuiltinJob) -> &'static str {
    if job.max_minutes.is_some() {
        "max_minutes"
    } else {
        "deadline"
    }
}

/// The declarations of the checks the prepared run judges.
fn judged_decls(prepared: &PreparedRun) -> Vec<CheckDecl> {
    prepared
        .task
        .set
        .judged()
        .iter()
        .map(|row| row.decl.clone())
        .collect()
}

/// The failure of a detached branch, naming `key`'s node.
fn branch_failure(key: &NodeKey, detail: String) -> DetachedBuiltinOutcome {
    DetachedBuiltinOutcome {
        failure: Some(Failure::new(
            FailureReason::ProgramResultInvalid,
            Some(key.clone()),
            detail,
        )),
        ..DetachedBuiltinOutcome::default()
    }
}

/// What a detached branch's job asks for, found valid.
struct Admitted {
    task_id: String,
    subject: Option<String>,
    node_job: NodeJob,
    engine: Entity<ChecksEngine>,
}

/// Reads the job: the task or subject it runs as, its node's settings and the engine. A job that
/// cannot run fails (or, with checks off, gives no verdict) as the outcome returned.
fn admit_branch(
    engine: &WeakEntity<ChecksEngine>,
    job: &DetachedBuiltinJob,
    failed: &dyn Fn(String) -> DetachedBuiltinOutcome,
    cx: &App,
) -> Result<Admitted, Box<DetachedBuiltinOutcome>> {
    let label = &job.label;
    let task = job.task.clone().filter(|task| !task.is_empty());
    // A branch of a project run runs its set as the run's subject, while the setting is on.
    let subject = match (&task, &job.run, job.with.get("set")) {
        (None, Some(run), Some(_))
            if !run.is_empty() && TaskChecksSettings::get_global(cx).project_runs =>
        {
            Some(run_subject(run))
        }
        _ => None,
    };
    let Some(task_id) = task.or_else(|| subject.clone()) else {
        return Err(Box::new(failed(format!(
            "{label} cannot run checks: the request names no task"
        ))));
    };
    if job.project.is_none() {
        return Err(Box::new(failed(format!(
            "{label} cannot run checks: the request names no project repository"
        ))));
    }
    let node_job = match NodeJob::read_detached(job) {
        Ok(node_job) => node_job,
        Err(detail) => return Err(Box::new(failed(format!("{label}: {detail}")))),
    };
    let Some(engine) = engine.upgrade() else {
        return Err(Box::new(failed(format!(
            "{label} cannot run checks: the checks engine is not running"
        ))));
    };
    if !TaskChecksSettings::get_global(cx).enabled {
        return Err(Box::new(DetachedBuiltinOutcome {
            result: Some(no_verdict_output("task checks are off")),
            ..DetachedBuiltinOutcome::default()
        }));
    }
    Ok(Admitted {
        task_id,
        subject,
        node_job,
        engine,
    })
}

/// Opens the branch's ephemeral task on its own tree and the state store it brings records to;
/// the detail of why it cannot.
fn open_branch(
    job: DetachedBuiltinJob,
    subject: Option<String>,
    set: Option<String>,
    env: Vec<(String, String)>,
    label: &str,
    cx: &App,
) -> Result<(PreparedRun, Arc<StateWriter>), Detail> {
    let spec = EphemeralTask {
        env: Some(env),
        task: job.task,
        subject,
        set,
        repo: job.repo,
        base_branch: job.base_branch,
        tree: job.tree,
        project: job.project,
        code_repository: job.code_repository,
        scratch: job.scratch,
        history: job.frozen,
    };
    let prepared = match detached_task::open(spec, cx) {
        Ok(prepared) => prepared,
        Err(Refusal::NotPrepared { why, .. }) => {
            return Err(Detail(format!("{label} cannot run checks: {why}")));
        }
        Err(refusal) => return Err(Detail(format!("{label} cannot run checks: {refusal}"))),
    };
    let Some(state) = prepared.task.state.clone() else {
        return Err(Detail(format!(
            "{label} cannot run checks: its checks state is not open"
        )));
    };
    Ok((prepared, state))
}

/// How the repeats of a branch's checks ended.
struct RepeatEnd {
    /// The time limit cut them.
    cut: bool,
    results: Vec<CheckResult>,
    ended: Option<Outcome>,
}

/// Runs the node's repeats one after the other on the prepared run, until the `timer` (the cut)
/// fires, a check is refused or the run is stopped.
async fn run_repeats(
    engine: &Entity<ChecksEngine>,
    cx: &mut AsyncApp,
    prepared: &PreparedRun,
    node_job: &NodeJob,
    task_id: &str,
    label: &str,
    mut timer: impl FusedFuture<Output = ()> + Unpin,
) -> RepeatEnd {
    let mut cut = false;
    let mut results: Vec<CheckResult> = Vec::new();
    let mut ended: Option<Outcome> = None;
    for repeat_index in 1..=node_job.repeat {
        let request = node_job.request(task_id, repeat_index);
        let run = engine.update(cx, |engine, cx| {
            engine.run_prepared(request, prepared.clone(), cx)
        });
        let mut run = run.fuse();
        let report = select_biased! {
            report = run => report,
            () = timer => {
                cut = true;
                engine.update(cx, |engine, _| engine.cancel(task_id));
                run.await
            }
        };
        results.extend(report.results().iter().cloned());
        if cut {
            break;
        }
        match report.refusal() {
            Some(Refusal::UnknownCheck { check, .. }) => {
                ended = Some(Outcome::Failed(format!(
                    "check {check} is not in the task's set"
                )));
                break;
            }
            Some(refusal) => {
                ended = Some(no_verdict(&refusal.to_string()));
                break;
            }
            None => {}
        }
        if report.cancelled() {
            ended = Some(Outcome::Failed(format!(
                "{label}: its checks were stopped before they ended"
            )));
            break;
        }
    }
    RepeatEnd {
        cut,
        results,
        ended,
    }
}

/// The outcome of a branch whose repeats ended without a cut: the node's result and the bundle of
/// the records its checks wrote; the detail of why it cannot be made.
fn finish_branch(
    state: &StateWriter,
    task_id: &str,
    label: &str,
    node_job: &NodeJob,
    decls: &[CheckDecl],
    end: RepeatEnd,
    evidence_bytes: usize,
) -> Result<DetachedBuiltinOutcome, Detail> {
    let records = state
        .read(|read| scan_task_records(read, task_id))
        .map_err(|error| {
            Detail(format!(
                "{label}: reading the evidence its checks wrote: {error:#}"
            ))
        })?;
    let result = match end.ended {
        None => {
            let slice = slice_of(Some(label), &node_job.key, node_job.items.as_deref());
            node_result_in(&end.results, &records, decls, slice.as_deref())
        }
        Some(Outcome::NoVerdict(summary)) => no_verdict_output(&summary),
        Some(Outcome::Failed(detail)) => return Err(Detail(detail)),
    };
    let bundle = branch_bundle(state, records, &result, evidence_bytes)
        .map_err(|detail| Detail(format!("{label}: {detail}")))?;
    Ok(DetachedBuiltinOutcome {
        result: Some(result),
        failure: None,
        bundle: Some(bundle),
    })
}

/// When a detached run is cut: at the job's deadline less the grace the detached wait gives
/// past the node's `max_minutes`, so the run ends naming its limit before the wait gives up.
fn cut_limit(deadline: Duration) -> Duration {
    deadline
        .checked_sub(DEADLINE_GRACE)
        .filter(|limit| !limit.is_zero())
        .unwrap_or(deadline)
}

/// The fixed output of a node with no verdict, with `summary`.
fn no_verdict_output(summary: &str) -> Value {
    json!({
        "verdict": "no_verdict",
        "failing": [],
        "scope": "",
        "evidence": [],
        "summary": summary,
    })
}

/// The branch of `key` an adopted record came from: the key's text and its innermost fan-out
/// index; a branch's records satisfy no task row.
fn origin_of(key: &NodeKey) -> Origin {
    Origin {
        request: key.to_string(),
        index: key.branch.last().map_or(0, |(_, index)| *index),
        round: 0,
    }
}

/// The bundle of a detached run whose throwaway store is `state`: its `records`, the tail of each
/// one's output, the history entries it appended beyond the seed and the node's `result`,
/// fitted to `limit` bytes by cutting output tails.
fn branch_bundle(
    state: &StateWriter,
    records: Vec<EvidenceRecord>,
    result: &Value,
    limit: usize,
) -> Result<String, String> {
    let history = detached_task::appended(state)
        .map_err(|error| format!("reading the appended flake history: {error:#}"))?;
    let outputs = records
        .iter()
        .filter_map(|record| {
            let text = read_output(record)?;
            let start = text.len().saturating_sub(limit);
            let start = (start..=text.len())
                .find(|index| text.is_char_boundary(*index))
                .unwrap_or(text.len());
            Some(BundleOutput {
                record: record.id.clone(),
                tail: text[start..].to_string(),
                truncated_bytes: start as u64,
            })
        })
        .collect();
    let mut bundle = EvidenceBundle {
        result: Some(result.to_string()),
        records,
        outputs,
        history,
        ..EvidenceBundle::default()
    };
    let written = |error: toml::ser::Error| format!("writing its evidence: {error}");
    match bundle.fit(limit).map_err(written)? {
        Fit::Fits => bundle.to_toml().map_err(written),
        Fit::TooLarge { bytes } => Err(format!(
            "its evidence is {bytes} bytes with every output cut, above the limit of {limit} \
             (fan.evidence_bytes)"
        )),
    }
}

/// The registry the adopted `records` were classified against: the one at their pin, else at
/// master's; `None` when it has none.
async fn adopted_registry(task: &TaskChecks, records: &[EvidenceRecord]) -> Option<Registry> {
    let commit = records
        .iter()
        .find(|record| record.flaky.is_some())
        .map_or(MAIN_BRANCH, |record| record.pin_commit.as_str());
    let pin = match Pin::materialize(&task.project, commit).await {
        Ok(pin) => pin,
        Err(_) => Pin::materialize(&task.project, MAIN_BRANCH).await.ok()?,
    };
    registry_at(&pin)
}

/// Whether `id` is one plain path component: not empty, no separator, not `.` or `..`.
fn is_plain_component(id: &str) -> bool {
    let mut components = std::path::Path::new(id).components();
    matches!(
        (components.next(), components.next()),
        (Some(std::path::Component::Normal(_)), None)
    ) && !id.contains(['/', '\\'])
}

/// The records of `bundle` as this engine keeps them: marked with `origin` (unless they carry
/// one), their output tails written into the task's output folder. A record in `present` is
/// left as it is, its output untouched.
fn local_records(
    task: &TaskChecks,
    bundle: &EvidenceBundle,
    present: &BTreeSet<String>,
    origin: Origin,
) -> Result<Vec<EvidenceRecord>, String> {
    let mut records = Vec::with_capacity(bundle.records.len());
    if let Some(bad) = bundle
        .records
        .iter()
        .find(|record| !is_plain_component(&record.id))
    {
        return Err(format!(
            "the evidence bundle holds a record id that is not a plain name: {:?}",
            bad.id
        ));
    }
    for record in &bundle.records {
        let mut record = record.clone();
        record.origin.get_or_insert_with(|| origin.clone());
        let tail = bundle
            .outputs
            .iter()
            .find(|output| output.record == record.id);
        record.output = match tail {
            Some(output) => {
                let folder = task.output_dir.join(&record.id);
                if !present.contains(&record.id) {
                    std::fs::create_dir_all(&folder)
                        .and_then(|()| std::fs::write(folder.join("part-1.log"), &output.tail))
                        .map_err(|error| format!("writing the output of {}: {error}", record.id))?;
                }
                Output::Path(folder.to_string_lossy().into_owned())
            }
            None => Output::Deleted,
        };
        records.push(record);
    }
    Ok(records)
}

/// The `rate_window` of each registered test of the task's checks, by signature.
fn rate_windows(task: &TaskChecks, registry: Option<&Registry>) -> BTreeMap<String, u32> {
    let Some(registry) = registry else {
        return BTreeMap::new();
    };
    let rows = plan_rows(task, None).unwrap_or_default();
    registry
        .tests
        .iter()
        .filter_map(|entry| {
            let row = rows.iter().find(|row| row.decl.name == entry.check)?;
            let window = FlakyPolicy::resolve(row.decl.flaky.as_ref()).rate_window;
            Some((
                Registry::signature(&FlakeId::new(&entry.check, &entry.key), Platform::default()),
                window,
            ))
        })
        .collect()
}

/// A try waiting to start its next repeat, or running one.
struct Job {
    job: NodeJob,
    /// The task the checks run on, or a project run's subject ([`run_subject`]).
    task_id: Option<String>,
    /// A project run's prepared run of its set, opened when the try first launches.
    prepared: Option<PreparedRun>,
    /// The repeat that runs or starts next, 1 first.
    repeat_index: u32,
    /// The results of the repeats that ended.
    results: Vec<CheckResult>,
    /// When the try's slice reruns must have ended: its `max_minutes` from its start, on the
    /// engine's clock ([`NodeJob::rerun_by`]).
    rerun_by: Option<Instant>,
}

/// The main-thread side of [`ChecksNode`].
struct Worker {
    engine: WeakEntity<ChecksEngine>,
    shared: Arc<Mutex<Shared>>,
    messages: mpsc::UnboundedSender<Message>,
    /// The tries whose checks run now, by `(run, key)`. Those waiting to start wait in the
    /// engine's queue ([`crate::run_table::RunTable::next_ready`]).
    launched: BTreeMap<(RunId, NodeKey), Job>,
}

impl Worker {
    fn shared(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_stopped(&self, id: &TryId) -> bool {
        self.shared().stopped.contains(id)
    }

    /// Handles one message; whether an open run view should read its status lines again.
    fn handle(&mut self, message: Message, cx: &mut AsyncApp) -> bool {
        match message {
            Message::Start(job) => {
                if !self.is_stopped(&job.try_id()) {
                    // The try's time limit starts now, however long it waits to launch.
                    let rerun_by = self
                        .engine
                        .read_with(cx, |engine, _| job.rerun_by(engine.clock.now()))
                        .ok()
                        .flatten();
                    self.submit(
                        Job {
                            job,
                            task_id: None,
                            prepared: None,
                            repeat_index: 1,
                            results: Vec::new(),
                            rerun_by,
                        },
                        cx,
                    );
                }
                true
            }
            Message::Stop(ids) => {
                for id in ids {
                    self.stop(&id, cx);
                }
                true
            }
            Message::Recover { run, keys } => {
                self.recover(&run, &keys, cx);
                false
            }
            Message::Wake { task_id } => {
                let of_task =
                    |job: &Job| task_id.is_none() || job.task_id.as_deref() == task_id.as_deref();
                self.launched.values().any(&of_task)
                    || self
                        .engine
                        .read_with(cx, |engine, _| {
                            engine
                                .table
                                .waiting_tries()
                                .any(|node_try| node_try.of(&self.shared) && of_task(&node_try.job))
                        })
                        .unwrap_or(false)
            }
            Message::Ended { id, report } => {
                self.ended(id, report, cx);
                true
            }
            Message::Launched(job) => {
                let slot = (job.job.run.clone(), job.job.key.clone());
                self.launched.insert(slot, job);
                true
            }
            Message::Done { job, outcome } => {
                self.report(&job, outcome);
                true
            }
        }
    }

    /// Hands the try to the engine's queue, which starts it once it can
    /// ([`ChecksEngine::submit_try`]).
    fn submit(&self, job: Job, cx: &mut AsyncApp) {
        let mut node_try = Some(NodeTry {
            job,
            shared: self.shared.clone(),
            messages: self.messages.clone(),
        });
        self.engine
            .update(cx, |engine, cx| {
                if let Some(node_try) = node_try.take() {
                    engine.submit_try(node_try, cx);
                }
            })
            .ok();
        if let Some(node_try) = node_try {
            self.report(&node_try.job, Err(no_verdict("the checks engine is gone")));
        }
    }

    fn stop(&mut self, id: &TryId, cx: &mut AsyncApp) {
        let shared = self.shared.clone();
        let removed = self
            .engine
            .update(cx, |engine, _| {
                engine.table.remove_waiting(|submission| {
                    matches!(&submission.origin, SubmissionOrigin::Node(node_try)
                        if node_try.of(&shared) && node_try.try_id() == *id)
                })
            })
            .unwrap_or(false);
        if removed {
            // It never started, so nothing of it will end.
            self.shared().stopped.remove(id);
            return;
        }
        let slot = (id.0.clone(), id.1.clone());
        let Some(job) = self.launched.get(&slot) else {
            self.shared().stopped.remove(id);
            return;
        };
        if job.job.try_number != id.2 {
            self.shared().stopped.remove(id);
            return;
        }
        let Some(task_id) = job.task_id.clone() else {
            return;
        };
        self.engine
            .update(cx, |engine, _| {
                if engine.node_of(&task_id) == Some(&slot) {
                    engine.cancel(&task_id);
                }
            })
            .ok();
    }

    fn recover(&self, run: &str, keys: &[NodeKey], cx: &mut AsyncApp) {
        let tasks = self
            .engine
            .update(cx, |engine, cx| {
                let keys = keys.iter().filter(|key| {
                    !self
                        .launched
                        .contains_key(&(run.to_string(), (*key).clone()))
                });
                match engine.task_of_run(run, cx).filter(|task| !task.is_empty()) {
                    Some(task_id) => Some(
                        keys.map(|key| engine.kill_node_orphans(&task_id, run, key, cx))
                            .collect::<Vec<_>>(),
                    ),
                    None if TaskChecksSettings::get_global(cx).project_runs => {
                        let subject = run_subject(run);
                        let writer = engine.run_writer(run, cx).ok()?;
                        Some(
                            keys.map(|key| {
                                engine.kill_node_orphans_in(&writer, &subject, run, key, cx)
                            })
                            .collect::<Vec<_>>(),
                        )
                    }
                    None => None,
                }
            })
            .ok()
            .flatten()
            .unwrap_or_default();
        for task in tasks {
            task.detach();
        }
    }

    /// Finds what the try's checks run on: the run's task, or with `task_checks.project_runs` on,
    /// the subject of a run without one (a project run's task is empty), whose set it opens.
    /// `Err` with how the try goes on when it cannot launch now.
    fn subject(job: &mut Job, engine: &ChecksEngine, cx: &App) -> Result<(), Launch> {
        let task = engine
            .task_of_run(&job.job.run, cx)
            .filter(|task| !task.is_empty());
        let project_runs = TaskChecksSettings::get_global(cx).project_runs;
        match (task, project_runs) {
            (Some(_), true) if job.job.set.is_some() => Err(Launch::Done(Err(Outcome::Failed(
                "`with.set` is for runs without a task".to_string(),
            )))),
            (Some(task), _) => {
                job.task_id = Some(task);
                Ok(())
            }
            (None, false) => Err(Launch::Done(Err(no_verdict("the run's task is not known")))),
            (None, true) => {
                let Some(set) = job.job.set.clone() else {
                    return Err(Launch::Done(Err(Outcome::Failed(
                        "a run without a task names its check set in `with.set`".to_string(),
                    ))));
                };
                let prepared = project_run::open(engine, &job.job.run, &job.job.key, &set, cx)
                    .map_err(|refusal| refused(&refusal, Some(&set)))?;
                if let Err(refusal) = plan_rows(&prepared.task, job.job.checks.as_deref()) {
                    return Err(refused(&refusal, Some(&set)));
                }
                job.task_id = Some(prepared.task.task_id.clone());
                job.prepared = Some(prepared);
                Ok(())
            }
        }
    }

    fn ended(&mut self, id: TryId, report: RunReport, cx: &mut AsyncApp) {
        let slot = (id.0.clone(), id.1.clone());
        if self
            .launched
            .get(&slot)
            .is_none_or(|job| job.job.try_number != id.2)
        {
            // A try no longer launched (stopped, then replaced): nothing of it is reported.
            self.shared().stopped.remove(&id);
            return;
        }
        let Some(mut job) = self.launched.remove(&slot) else {
            return;
        };
        if self.is_stopped(&id) {
            self.shared().stopped.remove(&id);
            return;
        }
        if report.cancelled() {
            let drained = self
                .engine
                .read_with(cx, |engine, _| engine.is_drained())
                .unwrap_or(false);
            if drained {
                // The drain hands the key over: nothing is reported, and the repeat starts again
                // from its kept parts if the engine takes runs again here.
                self.submit(job, cx);
                return;
            }
        }
        job.results.extend(report.results().iter().cloned());
        if let Some(refusal) = report.refusal() {
            match refused(refusal, job.job.set.as_deref()) {
                // Another run of the subject started first: the try waits for it to end.
                Launch::Wait => self.submit(job, cx),
                Launch::Done(outcome) => self.report(&job, outcome),
            }
            return;
        }
        if !report.cancelled() && job.repeat_index < job.job.repeat {
            job.repeat_index += 1;
            self.submit(job, cx);
            return;
        }
        let (records, task) = match &job.prepared {
            Some(prepared) => {
                let task = &prepared.task;
                let records = task
                    .writer()
                    .and_then(|writer| {
                        writer
                            .read(|read| scan_task_records(read, &task.task_id))
                            .ok()
                    })
                    .unwrap_or_default();
                (records, Some(task.clone()))
            }
            None => {
                let records = job
                    .task_id
                    .as_deref()
                    .and_then(|task_id| {
                        self.engine
                            .read_with(cx, |engine, cx| engine.records(task_id, cx))
                            .ok()
                    })
                    .unwrap_or_default();
                let task = job.task_id.as_deref().and_then(|task_id| {
                    self.engine
                        .read_with(cx, |engine, cx| engine.task(task_id, cx))
                        .ok()
                        .flatten()
                });
                (records, task)
            }
        };
        let decls: Vec<CheckDecl> = task
            .map(|task| {
                task.set
                    .judged()
                    .iter()
                    .map(|row| row.decl.clone())
                    .collect()
            })
            .unwrap_or_default();
        let slice = slice_of(None, &job.job.key, job.job.items.as_deref());
        let mut result = node_result_in(&job.results, &records, &decls, slice.as_deref());
        if let Some(tree) = &job.job.worktree {
            save_failing_output(&mut result, tree, &job.job.key);
        }
        self.report(&job, Ok(result));
    }

    fn report(&self, job: &Job, outcome: Result<Value, Outcome>) {
        let job = &job.job;
        let outcome = match outcome {
            Ok(result) => Ok(result),
            Err(Outcome::NoVerdict(summary)) => Ok(no_verdict_output(&summary)),
            Err(Outcome::Failed(detail)) => Err(Failure::new(
                FailureReason::ProgramResultInvalid,
                Some(job.key.clone()),
                detail,
            )),
        };
        let finish = Finish {
            outcome,
            ..Finish::ok(
                job.run.clone(),
                job.key.clone(),
                job.try_number,
                Value::Null,
            )
        };
        self.shared().finish(finish);
    }
}

/// How a try goes on when it does not start now.
enum Launch {
    Wait,
    Done(Result<Value, Outcome>),
}

/// How a try ends without a run of checks.
enum Outcome {
    /// The node gives no verdict, with this summary.
    NoVerdict(String),
    /// The node fails (a definition problem).
    Failed(String),
}

fn no_verdict(summary: &str) -> Outcome {
    Outcome::NoVerdict(summary.to_string())
}

/// How a try goes on after `refusal`, of a run of check set `set` when it names one: a run of
/// the same task or subject already running, or a drain, waits; an unknown set or check fails
/// the node; anything else gives no verdict.
fn refused(refusal: &Refusal, set: Option<&str>) -> Launch {
    match refusal {
        Refusal::Running { .. } | Refusal::Draining { .. } => Launch::Wait,
        Refusal::UnknownSet { .. } => Launch::Done(Err(Outcome::Failed(refusal.to_string()))),
        Refusal::UnknownCheck { check, .. } => Launch::Done(Err(Outcome::Failed(match set {
            Some(set) => format!("check {check} is not in check set '{set}'"),
            None => format!("check {check} is not in the task's set"),
        }))),
        refusal => Launch::Done(Err(no_verdict(&refusal.to_string()))),
    }
}

/// The fixed output of a checks node from the results of its checks (over every repeat):
/// `fail` when any check failed, else `no_verdict` when any had none (or none ran), else `pass`.
/// `failing` names the checks that did not pass, `evidence` the records, and `summary` says why
/// there was no verdict, or how many checks passed.
///
/// A fail whose flaky reruns cleared it counts as a pass: a parameterized one ([`cleared_verdict`])
/// and a whole run whose record clears (`cleared_node_fail`, with the check's decl in `decls`,
/// so a project run's own record clears its node though it satisfies no task row). The
/// flaky note goes in `summary` and each cleared test in the optional `cleared` list, as
/// `<check>: <key> (<items>)` for a parameterized run and `<check>: <key>` for a whole one.
pub fn node_result(
    results: &[CheckResult],
    records: &[EvidenceRecord],
    decls: &[CheckDecl],
) -> Value {
    node_result_in(results, records, decls, None)
}

/// The most failing test lines a checks node's output lists; the rest are only counted.
pub const OUTPUT_TESTS_CAP: usize = 500;

/// The slice a node's failing tests are read in: the detached job's `label`; else the key's
/// innermost fan-out branch; else the node's items (`with.item` or `with.items`) joined by `, `;
/// else none.
pub fn slice_of(label: Option<&str>, key: &NodeKey, items: Option<&[String]>) -> Option<String> {
    if let Some(label) = label.filter(|label| !label.is_empty()) {
        return Some(label.to_string());
    }
    if let Some((fan, index)) = key.branch.last() {
        return Some(format!("branch {index} of '{fan}'"));
    }
    items
        .filter(|items| !items.is_empty())
        .map(|items| items.join(", "))
}

/// [`node_result`] for a node run in `slice` (see [`slice_of`]). When a check failed, the output
/// also carries `failing_tests`, one `<check>: <test>` (`<check>: <test> (<slice>)` with a slice)
/// per failing test of the failed checks' records and their parts, in record order and without
/// duplicates, at most [`OUTPUT_TESTS_CAP`] of them, and `failing_tests_more` with the count left
/// out. A node that failed no test writes neither.
pub fn node_result_in(
    results: &[CheckResult],
    records: &[EvidenceRecord],
    decls: &[CheckDecl],
    slice: Option<&str>,
) -> Value {
    let (cleared_of, cleared_flags) = cleared_results(results, records, decls);
    let owned = cleared_as_pass(results, &cleared_flags);
    let results = owned.as_slice();
    let (verdict, first_no_verdict) = verdict_of(results);
    let failing = failing_checks(results);
    let evidence: Vec<&str> = results
        .iter()
        .filter_map(|result| result.record_id.as_deref())
        .collect();
    let scopes = evidence_scopes(&evidence, records);
    let summary = summary_of(
        verdict,
        first_no_verdict,
        results,
        records,
        &cleared_of,
        &cleared_flags,
    );
    let mut output = json!({
        "verdict": verdict,
        "failing": failing,
        "scope": scopes.join("; "),
        "evidence": evidence,
        "summary": summary,
    });
    let cleared = cleared_tests(results, records, &cleared_of, &cleared_flags);
    if !cleared.is_empty() {
        output["cleared"] = json!(cleared);
    }
    let mut tests = failing_test_lines(results, records, slice);
    if !tests.is_empty() {
        let more = tests.len().saturating_sub(OUTPUT_TESTS_CAP);
        tests.truncate(OUTPUT_TESTS_CAP);
        output["failing_tests"] = json!(tests);
        output["failing_tests_more"] = json!(more);
    }
    if verdict == "fail" {
        let text = failing_output_of(results, records);
        if !text.is_empty() {
            output["failing_output"] = json!(text);
        }
    }
    output
}

/// For each result, what its record's flaky reruns cleared when it is a parameterized fail, and
/// whether the result counts as cleared at all (that, or a failed whole run whose failures were
/// all cleared as registered flakes).
fn cleared_results(
    results: &[CheckResult],
    records: &[EvidenceRecord],
    decls: &[CheckDecl],
) -> (Vec<Option<Cleared>>, Vec<bool>) {
    let record_of = |result: &CheckResult| results_record(records, result);
    let cleared_of: Vec<Option<Cleared>> = results
        .iter()
        .map(|result| {
            (result.verdict == Verdict::Fail)
                .then(|| record_of(result).and_then(cleared_verdict))
                .flatten()
        })
        .collect();
    // A failed result whose record's failures were all cleared as registered flakes is satisfied.
    let whole_cleared = |result: &CheckResult| {
        result.verdict == Verdict::Fail
            && record_of(result)
                .zip(decls.iter().find(|decl| decl.name == result.check))
                .is_some_and(|(record, decl)| cleared_node_fail(decl, record))
    };
    let cleared_flags: Vec<bool> = results
        .iter()
        .zip(&cleared_of)
        .map(|(result, cleared)| cleared.is_some() || whole_cleared(result))
        .collect();
    (cleared_of, cleared_flags)
}

/// `results` with each cleared one passing.
fn cleared_as_pass(results: &[CheckResult], cleared_flags: &[bool]) -> Vec<CheckResult> {
    results
        .iter()
        .zip(cleared_flags)
        .map(|(result, cleared)| CheckResult {
            verdict: if *cleared {
                Verdict::Pass
            } else {
                result.verdict.clone()
            },
            ..result.clone()
        })
        .collect()
}

/// The node's verdict word, and the first check with no verdict and its reason.
fn verdict_of(results: &[CheckResult]) -> (&'static str, Option<(&str, String)>) {
    let failed = results.iter().any(|result| result.verdict == Verdict::Fail);
    let first_no_verdict = results.iter().find_map(|result| match &result.verdict {
        Verdict::NoVerdict(reason) => Some((result.check.as_str(), reason.text())),
        _ => None,
    });
    let verdict = if failed {
        "fail"
    } else if first_no_verdict.is_some() || results.is_empty() {
        "no_verdict"
    } else {
        "pass"
    };
    (verdict, first_no_verdict)
}

/// The checks that did not pass, once each, in result order.
fn failing_checks(results: &[CheckResult]) -> Vec<&str> {
    let mut failing: Vec<&str> = Vec::new();
    for result in results.iter().filter(|result| !result.verdict.is_pass()) {
        if !failing.contains(&result.check.as_str()) {
            failing.push(&result.check);
        }
    }
    failing
}

/// One `<check>: <scope>` per distinct scope of the records of the `evidence` ids.
fn evidence_scopes(evidence: &[&str], records: &[EvidenceRecord]) -> Vec<String> {
    let mut scopes: Vec<String> = Vec::new();
    for id in evidence {
        if let Some(record) = records.iter().find(|record| record.id == *id) {
            let scope = match &record.variant.scope {
                Scope::All => "all".to_string(),
                Scope::Items { count, .. } => format!("{count} items"),
                Scope::None { reason } => format!("nothing in scope: {reason}"),
                Scope::Unscoped => "unscoped".to_string(),
            };
            let scope = format!("{}: {scope}", record.check);
            if !scopes.contains(&scope) {
                scopes.push(scope);
            }
        }
    }
    scopes
}

/// The node's summary line: the reason of the first check with no verdict, else how many checks
/// passed with the notes of the cleared ones.
fn summary_of(
    verdict: &str,
    first_no_verdict: Option<(&str, String)>,
    results: &[CheckResult],
    records: &[EvidenceRecord],
    cleared_of: &[Option<Cleared>],
    cleared_flags: &[bool],
) -> String {
    match (verdict, first_no_verdict) {
        ("no_verdict", Some((_, reason))) => reason,
        ("no_verdict", None) => "no check ran".to_string(),
        _ => {
            let passed = results
                .iter()
                .filter(|result| result.verdict.is_pass())
                .count();
            let mut summary = format!("{passed} of {} checks passed", results.len());
            let mut notes: Vec<String> = Vec::new();
            for ((result, _), parameterized) in results
                .iter()
                .zip(cleared_flags)
                .zip(cleared_of)
                .filter(|((_, cleared), _)| **cleared)
            {
                let note = match parameterized {
                    Some(parameterized) => Some(parameterized.note.clone()),
                    None => results_record(records, result)
                        .and_then(|record| record.flaky.as_ref().map(|outcome| outcome.note())),
                };
                let note = note
                    .filter(|note| !note.is_empty())
                    .map(|note| format!("{}: {note}", result.check))
                    .unwrap_or_default();
                if !note.is_empty() && !notes.contains(&note) {
                    notes.push(note);
                }
            }
            if !notes.is_empty() {
                summary = format!("{summary}; {}", notes.join("; "));
            }
            summary
        }
    }
}

/// Each cleared test: a parameterized record's with its items, a whole run's as its key.
fn cleared_tests(
    results: &[CheckResult],
    records: &[EvidenceRecord],
    cleared_of: &[Option<Cleared>],
    cleared_flags: &[bool],
) -> Vec<String> {
    let mut cleared: Vec<String> = Vec::new();
    for ((result, parameterized), whole) in results.iter().zip(cleared_of).zip(cleared_flags) {
        let tests: Vec<String> = match parameterized {
            Some(parameterized) => parameterized.tests.clone(),
            None if *whole => results_record(records, result)
                .map(|record| {
                    record
                        .failing
                        .iter()
                        .map(|key| format!("{}: {key}", record.check))
                        .collect()
                })
                .unwrap_or_default(),
            None => Vec::new(),
        };
        for test in tests {
            if !cleared.contains(&test) {
                cleared.push(test);
            }
        }
    }
    cleared
}

/// One `<check>: <test>` (`<check>: <test> (<slice>)` with a slice) per failing test of the
/// failed checks' records and their parts, in record order and without duplicates.
fn failing_test_lines(
    results: &[CheckResult],
    records: &[EvidenceRecord],
    slice: Option<&str>,
) -> Vec<String> {
    let mut tests: Vec<String> = Vec::new();
    for result in results.iter().filter(|r| r.verdict == Verdict::Fail) {
        let Some(record) = results_record(records, result) else {
            continue;
        };
        let names = record
            .failing
            .iter()
            .chain(record.parts.iter().flat_map(|part| part.failing.iter()));
        for name in names {
            let line = match slice {
                Some(slice) => format!("{}: {name} ({slice})", record.check),
                None => format!("{}: {name}", record.check),
            };
            if !tests.contains(&line) {
                tests.push(line);
            }
        }
    }
    tests
}

/// The most of one failing part's log `failing_output` keeps: its tail.
const FAILING_OUTPUT_PART_BYTES: usize = 4096;
/// The most `failing_output` holds in all; later parts are left out.
const FAILING_OUTPUT_BYTES: usize = 8192;
/// The folder of a worktree that holds the copy of `failing_output`; it ignores itself.
const FAILING_OUTPUT_DIR: &str = ".bongos-check-output";

/// The tail of the logs of the failing parts (every part when none is marked failed) of each
/// failed check's record, each under a header naming the check, the part and the log's file name
/// (not its path: the engine's log folder is outside the agent's reach).
fn failing_output_of(results: &[CheckResult], records: &[EvidenceRecord]) -> String {
    let mut text = String::new();
    let mut seen: Vec<&str> = Vec::new();
    for result in results.iter().filter(|r| r.verdict == Verdict::Fail) {
        let Some(record) = results_record(records, result) else {
            continue;
        };
        if seen.contains(&record.id.as_str()) {
            continue;
        }
        seen.push(&record.id);
        let Output::Path(folder) = &record.output else {
            continue;
        };
        let logs = part_logs(std::path::Path::new(folder));
        let marked: Vec<u32> = record
            .parts
            .iter()
            .filter(|part| part.verdict == Verdict::Fail)
            .map(|part| part.n)
            .collect();
        for (n, path) in logs {
            if !marked.is_empty() && !marked.contains(&n) {
                continue;
            }
            let bytes = std::fs::read(&path).unwrap_or_default();
            let log = String::from_utf8_lossy(&bytes);
            let mut start = log.len().saturating_sub(FAILING_OUTPUT_PART_BYTES);
            while !log.is_char_boundary(start) {
                start += 1;
            }
            let cut = if start > 0 { "(cut)\n" } else { "" };
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let mut section = format!(
                "--- {} part {n} ({name}) ---\n{cut}{}",
                record.check,
                &log[start..]
            );
            if !section.ends_with('\n') {
                section.push('\n');
            }
            if text.len() + section.len() > FAILING_OUTPUT_BYTES {
                return text;
            }
            text.push_str(&section);
        }
    }
    text
}

/// Copies the `failing_output` of `result`, when it has one, to a file in `tree` (under a folder
/// that git ignores) and names the file in `failing_output_file`. Does nothing when the node did
/// not fail or the file cannot be written.
pub fn save_failing_output(result: &mut Value, tree: &std::path::Path, key: &NodeKey) {
    let Some(text) = result.get("failing_output").and_then(Value::as_str) else {
        return;
    };
    let dir = tree.join(FAILING_OUTPUT_DIR);
    // Node and fan names hold only [a-z0-9_-], so the name needs no escaping.
    let mut name = key.node.clone();
    for (fan, index) in &key.branch {
        name.push_str(&format!("-{fan}-{index}"));
    }
    let file = dir.join(format!("{name}-p{}.log", key.pass));
    let written = std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::write(dir.join(".gitignore"), "*\n"))
        .and_then(|()| std::fs::write(&file, text));
    if written.is_ok() {
        result["failing_output_file"] = json!(file.to_string_lossy());
    }
}

/// What a parameterized record's flaky reruns cleared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cleared {
    pub check: String,
    /// The outcome's note, such as `pass, 1 flaky (rerun and passed)`; a first-time flake (a
    /// test not in the registry, judged with `task_checks.flaky_slices` on) is worded
    /// `first-time flake, filed` ([`flaky::FlakyOutcome::slice_note`]).
    pub note: String,
    /// One `<check>: <key> (<item>)` per cleared test, the record's items joined.
    pub tests: Vec<String>,
}

/// The cleared flakes of `record` when it is a parameterized fail whose flaky outcome clears every
/// failing test; `None` for anything else, a whole run included (`node_result` clears a whole run
/// itself through `cleared_node_fail`).
pub fn cleared_verdict(record: &EvidenceRecord) -> Option<Cleared> {
    let params = record.variant.params.as_ref()?;
    let outcome = record.flaky.as_ref()?;
    if record.verdict != Verdict::Fail
        || record.failing.is_empty()
        || !outcome.clears(&record.failing)
    {
        return None;
    }
    let items = params.items.join(", ");
    let tests = record
        .failing
        .iter()
        .map(|key| {
            if items.is_empty() {
                format!("{}: {key}", record.check)
            } else {
                format!("{}: {key} ({items})", record.check)
            }
        })
        .collect();
    Some(Cleared {
        check: record.check.clone(),
        note: outcome.slice_note(),
        tests,
    })
}

fn results_record<'a>(
    records: &'a [EvidenceRecord],
    result: &CheckResult,
) -> Option<&'a EvidenceRecord> {
    let id = result.record_id.as_deref()?;
    records.iter().find(|record| record.id == id)
}

/// The flaky note of `check`: that of its latest record whose reruns cleared its failing tests.
/// `None` when it has none.
fn flaky_note(records: &[EvidenceRecord], check: &str) -> Option<String> {
    let outcome = records
        .iter()
        .rev()
        .find(|record| record.check == check && record.flaky.is_some())?
        .flaky
        .as_ref()?;
    let note = outcome.note();
    (!outcome.blocks_accepting() && !note.is_empty()).then_some(note)
}

/// The status line of a running checks node: what each check is doing, with the flaky note of
/// a check whose earlier record carries one.
pub fn status_line(live: &BTreeMap<String, Live>, records: &[EvidenceRecord]) -> String {
    let lines: Vec<String> = live
        .iter()
        .map(|(check, live)| match flaky_note(records, check) {
            Some(note) => format!("{check}: {} ({note})", live.text()),
            None => format!("{check}: {}", live.text()),
        })
        .collect();
    if lines.is_empty() {
        "checks starting".to_string()
    } else {
        lines.join("; ")
    }
}

/// The run view's line for a running checks node: what each of its checks is doing.
pub struct ChecksNodeStatus {
    engine: WeakEntity<ChecksEngine>,
    worker: Rc<RefCell<Worker>>,
}

impl NodeStatusSource for ChecksNodeStatus {
    fn status(&self, run_id: &str, key: &NodeKey, cx: &App) -> Option<NodeStatus> {
        let engine = self.engine.upgrade()?;
        let engine = engine.read(cx);
        if let Some((task_id, live)) = engine.node_live(run_id, key) {
            let records = engine.records(task_id, cx);
            let line = status_line(live, &records);
            return Some(NodeStatus { line, detail: None });
        }
        let worker = self.worker.try_borrow().ok()?;
        let waiting = engine.table.waiting_tries().any(|node_try| {
            node_try.of(&worker.shared)
                && node_try.job.job.run == run_id
                && node_try.job.job.key == *key
        });
        waiting.then(|| NodeStatus {
            line: if engine.is_drained() {
                "waiting: checks are moving to another process".to_string()
            } else {
                "waiting: the task's checks are running elsewhere".to_string()
            },
            detail: None,
        })
    }
}

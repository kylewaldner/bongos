//! The state the engine keeps for its runs: the live run of each task, the runs waiting to
//! start, what each task's checks are now, whether the engine is drained, who waits for it to be
//! idle, and the workflow checks keys in flight.

use std::collections::{BTreeMap, VecDeque};

use bongos_checks_model::evidence::Current;
use futures::channel::oneshot;

use crate::engine::{ActiveRun, NodeTries, RunChecksRequest, RunReport};
use crate::workflow_node::NodeTry;

/// A run of a task's checks waiting in [`RunTable`]'s queue to start: while the engine is
/// drained, or while the task has a live run.
pub(crate) struct Submission {
    /// The task the run is of.
    pub task_id: String,
    pub origin: SubmissionOrigin,
}

/// Who asked for a [`Submission`].
pub(crate) enum SubmissionOrigin {
    /// A direct run ([`crate::engine::ChecksEngine::submit`]), answered on `reply`.
    Direct {
        request: RunChecksRequest,
        reply: oneshot::Sender<RunReport>,
    },
    /// A workflow checks node's try, with its try id, the repeat that starts next and its
    /// `rerun_by` ([`NodeTry`]).
    Node(NodeTry),
}

/// What [`crate::engine::ChecksEngine`] holds about its runs.
#[derive(Default)]
pub(crate) struct RunTable {
    active: BTreeMap<String, ActiveRun>,
    /// The runs waiting to start, oldest first: direct runs and workflow checks nodes' tries in
    /// one queue, so they start in the order they came.
    waiting: VecDeque<Submission>,
    /// What each task's checks are now, from the last run's keys.
    current: BTreeMap<String, Current>,
    /// Counts the writes and refreshes of each task's `current`, so a refresh that a newer
    /// write or refresh overtook leaves it alone.
    current_generation: BTreeMap<String, u64>,
    /// While true no run starts and no live row is written.
    drained: bool,
    /// Told when the last active run and the last landing check have ended.
    idle: Vec<oneshot::Sender<()>>,
    /// The workflow checks keys in flight, read from each [`crate::workflow_node::ChecksNode`]
    /// over this engine: whether their checks run, or they wait (for the next repeat, behind
    /// another run of the task, or for the drain to end). A drain names them all.
    node_tries: Vec<NodeTries>,
}

impl RunTable {
    /// What the task's checks are now; empty before any run.
    pub fn current_of(&self, task_id: &str) -> Current {
        self.current.get(task_id).cloned().unwrap_or_default()
    }

    /// Sets the task's current keys; whether they changed.
    pub fn replace_current(&mut self, task_id: &str, current: Current) -> bool {
        if self.current.get(task_id) == Some(&current) {
            return false;
        }
        self.current.insert(task_id.to_string(), current);
        true
    }

    /// Sets the state of one check among the task's current keys.
    pub fn set_check_state(
        &mut self,
        task_id: &str,
        check: &str,
        state: bongos_checks_model::evidence::CheckState,
    ) {
        self.current
            .entry(task_id.to_string())
            .or_default()
            .checks
            .insert(check.to_string(), state);
    }

    /// The next generation of the task's current keys.
    pub fn bump_generation(&mut self, task_id: &str) -> u64 {
        let generation = self
            .current_generation
            .entry(task_id.to_string())
            .or_default();
        *generation += 1;
        *generation
    }

    /// Whether `generation` is the latest of the task's current keys.
    pub fn is_generation(&self, task_id: &str, generation: u64) -> bool {
        self.current_generation.get(task_id) == Some(&generation)
    }

    /// Whether a run of the task is live.
    pub fn is_running(&self, task_id: &str) -> bool {
        self.active.contains_key(task_id)
    }

    /// Whether no run is live.
    pub fn no_active(&self) -> bool {
        self.active.is_empty()
    }

    /// The task's live run.
    pub fn active(&self, task_id: &str) -> Option<&ActiveRun> {
        self.active.get(task_id)
    }

    /// The task's live run, to change.
    pub fn active_mut(&mut self, task_id: &str) -> Option<&mut ActiveRun> {
        self.active.get_mut(task_id)
    }

    /// Every live run, by task id.
    pub fn active_runs(&self) -> impl Iterator<Item = (&String, &ActiveRun)> {
        self.active.iter()
    }

    /// Records the live run of the task.
    pub fn insert_active(&mut self, task_id: String, run: ActiveRun) {
        self.active.insert(task_id, run);
    }

    /// Forgets the live run of the task.
    pub fn remove_active(&mut self, task_id: &str) {
        self.active.remove(task_id);
    }

    /// Whether the engine is drained.
    pub fn is_drained(&self) -> bool {
        self.drained
    }

    /// Sets whether the engine is drained.
    pub fn set_drained(&mut self, drained: bool) {
        self.drained = drained;
    }

    /// Adds one to wait for the engine to be idle.
    pub fn push_idle(&mut self, sender: oneshot::Sender<()>) {
        self.idle.push(sender);
    }

    /// Takes those waiting for the engine to be idle.
    pub fn take_idle(&mut self) -> Vec<oneshot::Sender<()>> {
        std::mem::take(&mut self.idle)
    }

    /// Adds the reader of a checks node's tries in flight.
    pub fn push_node_tries(&mut self, tries: NodeTries) {
        self.node_tries.push(tries);
    }

    /// The readers of the checks nodes' tries in flight.
    pub fn node_tries(&self) -> Vec<NodeTries> {
        self.node_tries.clone()
    }

    /// Adds a run to the end of the queue.
    pub fn push_waiting(&mut self, submission: Submission) {
        self.waiting.push_back(submission);
    }

    /// Puts back at `index` a submission [`Self::next_ready`] took that could not start after
    /// all.
    pub fn put_back(&mut self, index: usize, submission: Submission) {
        self.waiting
            .insert(index.min(self.waiting.len()), submission);
    }

    /// Takes the oldest submission at `from` or after that can start now: the engine is not
    /// drained, its task has no live run, and no older submission of its task waits. With its
    /// place in the queue.
    pub fn next_ready(&mut self, from: usize) -> Option<(usize, Submission)> {
        if self.drained {
            return None;
        }
        let index = (from..self.waiting.len()).find(|&index| {
            let task_id = &self.waiting[index].task_id;
            !self.active.contains_key(task_id)
                && !self
                    .waiting
                    .iter()
                    .take(index)
                    .any(|older| older.task_id == *task_id)
        })?;
        Some((index, self.waiting.remove(index)?))
    }

    /// Takes every waiting workflow node try out of the queue, oldest first.
    pub fn take_waiting_tries(&mut self) -> Vec<Submission> {
        let (tries, rest): (VecDeque<_>, VecDeque<_>) = std::mem::take(&mut self.waiting)
            .into_iter()
            .partition(|submission| matches!(submission.origin, SubmissionOrigin::Node(_)));
        self.waiting = rest;
        tries.into()
    }

    /// Removes the waiting submissions `which` picks; whether there was any.
    pub fn remove_waiting(&mut self, which: impl Fn(&Submission) -> bool) -> bool {
        let before = self.waiting.len();
        self.waiting.retain(|submission| !which(submission));
        self.waiting.len() != before
    }

    /// The waiting workflow node tries, oldest first.
    pub fn waiting_tries(&self) -> impl Iterator<Item = &NodeTry> {
        self.waiting
            .iter()
            .filter_map(|submission| match &submission.origin {
                SubmissionOrigin::Node(node_try) => Some(node_try),
                SubmissionOrigin::Direct { .. } => None,
            })
    }
}

//! The work-ahead watcher: keeps each leaf worked ahead of its parent (child C, parent P, a
//! `workahead/<C>` record of the store) holding P's newest commits, by merging P's branch tip into
//! C's branch whenever it moves.
//!
//! One watcher runs per project, in the dispatcher of the writer. It reads the work-ahead records
//! at every dispatcher pass ([`WorkAheadWatch::refresh`]); with none it subscribes to nothing and
//! does nothing else, so a project that does not pipeline behaves as before. With records it
//! subscribes to its [`ParentSource`], whose wake (a ref change of the shared repository, and the
//! `reevaluate_interval` timer for [`LocalRefs`]; on a runner, a fetch of the parent's pushed
//! branch every `remote_poll_seconds` that saw a new tip, [`PushedBranch`]) runs one evaluation
//! ([`WorkAheadWatch::wake`]).
//!
//! An evaluation reads P's tip for every record this engine holds or that is free and, when C
//! lacks it ([`forward_merge::need`]), merges it, one merge per child at a time:
//!
//! - No live run on C: [`forward_merge::merge_idle`] on C's task branch. A conflict (nothing is
//!   written) or a dirty checkout keeps the merge `pending` on the record, which the next job on C
//!   applies; the record survives a restart.
//! - C's run is between nodes: [`forward_merge::merge_in_tree`] in its run worktree, and a notice
//!   in the attempt's [`BOUNDARY_DIR`], copied into the `notices/` of the next node try once it
//!   runs, so its hook tells the agent. A conflict stays in the tree for the next node to resolve.
//!   The phase is read again just before the merge; a node that starts during the merge itself is
//!   not caught.
//! - C's run is in a node: a `notices/<n>.json` and the `merge-pending` marker in the node try's
//!   record directory, which the try's hook merges at its next stop; the watcher then reads the
//!   hook's `merged/<n>.json` and records it.
//!
//! What the hook did is recorded on the run (`ForwardMerged`, `WorkAheadNotice`, appended to the
//! attempt's event log, each once: a `<n>.logged` file marks it) and in C's history.
//!
//! When the node that had a conflicted merge ends, the watcher checks it: the merge commit must
//! exist and hold every line P's new commits added in the conflicted files. Otherwise the run is
//! halted with "forward merge conflict unresolved: <files>", the conflict left in its tree.
//!
//! The branch is the truth: a crash between two writes is caught up at the next evaluation, which
//! asks [`forward_merge::need`] again. A tip that cannot be read is tried again at the next wake,
//! and the record is left as it is. Only merges are made: C's branch is never rebased, reset or
//! force-pushed.
//!
//! # Parent changed
//!
//! Before any merge an evaluation asks whether P changed under C ([`ChildPlaces::parent_change`]:
//! P halted (its owner or its run), was cancelled, or was split into subtasks; and here, P's new
//! tip does not descend from the `merged_tip` C holds, so P was rewritten). Then the record becomes
//! [`WorkAheadState::ParentChanged`] in one transaction, with a history line: no merge is made,
//! a merge handed to C's running node is taken back (its marker removed), and a live run on C is
//! paused at its next node boundary ([`ChildPlaces::pause`], recorded `Paused` on the run). A
//! pause that fails is tried again at every later wake while the record is ParentChanged and a run
//! is live on C (kept in memory: a restart does not try it again). The state is written only when
//! the stored record is still as the evaluation read it, so an evaluation older than a person's
//! continue does not undo it. C's branch and worktree are not touched. The picker starts no new job of C while its record is not
//! active, and the record stays across restarts until a person resolves it
//! ([`crate::work_ahead_resolve`]). Records that are not active are never evaluated, so nothing
//! here turns them back to active. A change a person chose to continue through
//! ([`WorkAheadRecord::accepted`]) is not raised again while P still shows it, and is forgotten
//! once P no longer does.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow};
use bongos_confine::safe_git::SafeGit;
use bongos_lanes_model::{
    OwnerState, ParentChange, PendingMerge, TaskId, WorkAheadRecord, WorkAheadState,
};
use bongos_project_repo::StateWriter;
use bongos_work_engine::forward_merge::{self, ForwardMerge, ForwardOutcome, ForwardRequest};
use bongos_workflow::RunStatus;
use bongos_workflow::work_ahead_hook::{
    self, MARKER_FILE, MERGED_DIR, Marker, MergedRecord, NOTICES_DIR, Notice,
};
use bongos_workflow_model::record::Event;
use futures::StreamExt as _;
use gpui::{App, AppContext as _, AsyncApp, Subscription, Task};

use crate::dispatch_job::append_history;
use crate::dispatcher::LanesParts;
use crate::store::{delete_work_ahead, put_work_ahead, read_work_ahead, read_work_ahead_in};

/// A commit id.
pub(crate) type Sha = String;

/// The clock of the watcher, in unix seconds. Injected, so tests never read the wall clock.
pub(crate) type UnixClock = Rc<dyn Fn() -> u64>;

/// The directory, inside a run's attempt directory, that holds the notices of merges made between
/// nodes: its `notices/` is copied into the next node try's.
pub(crate) const BOUNDARY_DIR: &str = "work-ahead";
/// The suffix of the file that marks a notice or merge record as recorded on the run.
const LOGGED_SUFFIX: &str = "logged";
/// The prefix of the halt reason of an unresolved forward merge conflict.
pub(crate) const UNRESOLVED: &str = "forward merge conflict unresolved";

/// The parent of a worked-ahead child: its task, and its branch in the repository checkout
/// `repository`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParentRef {
    pub(crate) task: TaskId,
    pub(crate) repository: PathBuf,
    pub(crate) branch: String,
}

/// Where a parent's tip is read, and what says it may have moved.
pub(crate) trait ParentSource {
    /// The tip of the parent's branch; `None` when the branch is missing. An error is retried at
    /// the next wake.
    fn tip(&self, parent: &ParentRef, cx: &mut App) -> Task<Result<Option<Sha>>>;
    /// Calls `wake` whenever a parent in one of `repositories` may have moved, until the
    /// subscription is dropped.
    fn changed(
        &self,
        repositories: &BTreeSet<PathBuf>,
        wake: Rc<dyn Fn(&mut App)>,
        cx: &mut App,
    ) -> Subscription;
}

/// Where a worked-ahead child lives: its repository checkout and task branch, and its parent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Place {
    pub(crate) repository: PathBuf,
    pub(crate) child_branch: String,
    pub(crate) parent: ParentRef,
}

/// Where the run on a child stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RunPhase {
    /// No live run works the child.
    Idle,
    /// A live run whose worktree is not made yet: nothing is merged now.
    Starting,
    /// A live run between nodes, in `worktree` on its run branch `branch`.
    Boundary {
        run: String,
        worktree: PathBuf,
        branch: String,
        attempt_dir: Option<PathBuf>,
    },
    /// A live run in a node, whose try keeps its records in `try_dir`.
    MidNode {
        run: String,
        worktree: PathBuf,
        branch: String,
        attempt_dir: Option<PathBuf>,
        try_dir: PathBuf,
    },
}

impl RunPhase {
    fn attempt_dir(&self) -> Option<&Path> {
        match self {
            RunPhase::Boundary { attempt_dir, .. } | RunPhase::MidNode { attempt_dir, .. } => {
                attempt_dir.as_deref()
            }
            RunPhase::Idle | RunPhase::Starting => None,
        }
    }

    fn running_try(&self) -> Option<&Path> {
        match self {
            RunPhase::MidNode { try_dir, .. } => Some(try_dir),
            _ => None,
        }
    }

    /// The live run on the child of `record`: the phase's own, or for a run whose worktree is not
    /// made yet the record's; `None` when no run is live.
    fn live_run(&self, record: &WorkAheadRecord) -> Option<String> {
        match self {
            RunPhase::Idle => None,
            RunPhase::Starting => record.run_id.clone(),
            RunPhase::Boundary { run, .. } | RunPhase::MidNode { run, .. } => Some(run.clone()),
        }
    }
}

/// What the watcher needs of the project and its run engine.
pub(crate) trait ChildPlaces {
    /// Where the child of `record` lives; `None` when its task, its parent's branch or its
    /// repository is not known (it is looked at again at the next wake).
    fn place(&self, record: &WorkAheadRecord, cx: &App) -> Option<Place>;
    /// Where the run on the child stands.
    fn phase(&self, record: &WorkAheadRecord, cx: &App) -> RunPhase;
    /// Halts `run`; the reason is recorded by the caller.
    fn halt(&self, run: &str, reason: &str, cx: &mut App) -> Result<(), String>;
    /// Hands `text` to the run, to start its next agent node's prompt (a node that gets no hook
    /// calls: a program node, a CLI with no settings file). Whether it was taken; only then is
    /// the notice marked told.
    fn prefix_next_prompt(&self, _run: &str, _text: &str, _cx: &mut App) -> bool {
        false
    }
    /// What the review of the parent found, from its last finished node's result note.
    fn findings(&self, _parent: &TaskId, _cx: &App) -> Option<String> {
        None
    }
    /// Gives `run` its work-ahead hook again when the engine lost it (a restart).
    fn restore_hook(&self, _run: &str, _cx: &mut App) {}
    /// A forward merge changed the tree of `child`: its checks are judged on the new tree, and a
    /// review that ran is reopened with `reason` in its history. Never called for a merge that
    /// left the tree as it was.
    fn rerun_after_merge(&self, _child: &TaskId, _reason: &str, _cx: &mut App) {}
    /// Once the parent of `record` is Done: the place of the child's last forward merge, whose
    /// `parent` is the branch the parent landed on (the default branch, or the group branch of a
    /// group leaf). `None` while the parent is not Done.
    fn landing_place(&self, _record: &WorkAheadRecord, _cx: &App) -> Option<Place> {
        None
    }
    /// The child holds the branch its parent landed on: the child is now based on `base`, its open
    /// pull request is retargeted to it and it works ahead of nothing. Made again after an error.
    fn land(&self, _child: &TaskId, _base: &str, _cx: &mut App) -> Result<(), String> {
        Ok(())
    }
    /// How the parent of `record` changed since the child started, as the task graph and the run
    /// state show it: halted (its owner or its run), cancelled, or split into subtasks. A rewrite
    /// of its branch is found by the watcher itself. `None` when it did not change.
    fn parent_change(&self, _record: &WorkAheadRecord, _cx: &App) -> Option<ParentChange> {
        None
    }
    /// Pauses `run` at its next node boundary: the nodes running finish, no new one starts.
    fn pause(&self, run: &str, _cx: &mut App) -> Result<(), String> {
        Err(format!("run {run} cannot be paused here"))
    }
}

/// The watcher of one project.
pub(crate) struct WorkAheadWatch {
    writer: Arc<StateWriter>,
    source: Rc<dyn ParentSource>,
    places: Rc<dyn ChildPlaces>,
    git: SafeGit,
    clock: UnixClock,
    state: RefCell<WatchState>,
}

#[derive(Default)]
struct WatchState {
    /// The subscription to the parent source, with the repositories it watches.
    subscription: Option<(BTreeSet<PathBuf>, Subscription)>,
    /// The records as last seen: each child with its run, and whether it is active.
    seen: Vec<(TaskId, Option<String>, bool)>,
    /// The children with an evaluation in flight: one merge per child at a time.
    in_flight: BTreeSet<TaskId>,
    /// The children woken while in flight, evaluated again once done.
    again: BTreeSet<TaskId>,
    /// For a child with a conflict in its tree, the node try that resolves it, once seen.
    resolving: BTreeMap<TaskId, PathBuf>,
    /// The halts made for an unresolved conflict, so each check halts its run once.
    halted: BTreeSet<HaltKey>,
    /// The halts that failed and were recorded, so a retry records the failure once.
    halt_failures: BTreeSet<HaltKey>,
    /// The children whose parent landing was seen: woken once, and again only after a failed
    /// landing.
    landing_seen: BTreeSet<TaskId>,
    /// The children whose parent changed while a run was live on them and whose pause failed:
    /// the pause is tried again at every evaluation while the record is ParentChanged and a run
    /// is live. Kept in memory only.
    pausing: BTreeSet<TaskId>,
}

/// One check of an unresolved conflict: the run, the parent's tip merged, and the node try
/// that was to resolve it. A run resumed after a halt whose next node drops the lines again is a
/// new check, and halts again.
type HaltKey = (String, Sha, Option<PathBuf>);

/// A run to halt for an unresolved conflict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Halt {
    pub(crate) run: String,
    pub(crate) reason: String,
    pub(crate) parent_sha: Sha,
    /// The node try whose end was checked.
    pub(crate) resolver: Option<PathBuf>,
}

impl WorkAheadWatch {
    pub(crate) fn new(
        writer: Arc<StateWriter>,
        source: Rc<dyn ParentSource>,
        places: Rc<dyn ChildPlaces>,
        git: SafeGit,
        clock: UnixClock,
    ) -> Rc<Self> {
        Rc::new(Self {
            writer,
            source,
            places,
            git,
            clock,
            state: RefCell::default(),
        })
    }

    /// The watcher of a dispatcher: the project's shared repositories read through [`LocalRefs`]
    /// (on a runner, the parents' pushed branches through [`PushedBranch`], fetched every
    /// `remote_poll`), its run engine for the runs, and the system clock.
    pub(crate) fn for_dispatcher(parts: &LanesParts, remote_poll: Duration, cx: &App) -> Rc<Self> {
        let source: Rc<dyn ParentSource> = if crate::engine_scope::EngineScope::current(cx)
            .runner
            .is_some()
        {
            Rc::new(PushedBranch::new(origin_fetch(), remote_poll))
        } else {
            let interval = parts.host.reevaluate_interval(cx);
            Rc::new(LocalRefs::new(
                git(),
                <dyn fs::Fs>::try_global(cx),
                interval,
            ))
        };
        Self::new(
            parts.writer.clone(),
            source,
            Rc::new(EnginePlaces {
                parts: parts.clone(),
            }),
            git(),
            Rc::new(unix_now),
        )
    }

    /// Whether the watcher is subscribed to its parent source.
    #[cfg(test)]
    pub(crate) fn is_subscribed(&self) -> bool {
        self.state.borrow().subscription.is_some()
    }

    /// The children with an evaluation in flight.
    #[cfg(test)]
    pub(crate) fn in_flight(&self) -> BTreeSet<TaskId> {
        self.state.borrow().in_flight.clone()
    }

    /// Reads the records: with none, drops the subscription and does nothing else. With some,
    /// gives their runs their hooks back, subscribes, and evaluates when a record or its run
    /// changed since the last look (a new job on a child applies its pending merge at once).
    pub(crate) fn refresh(self: &Rc<Self>, cx: &mut App) {
        let records = match self.writer.read(read_work_ahead) {
            Ok(records) => watched(records),
            Err(error) => {
                log::warn!("lanes: reading the work-ahead records: {error:#}");
                return;
            }
        };
        if records.is_empty() {
            let mut state = self.state.borrow_mut();
            state.subscription = None;
            state.seen.clear();
            state.resolving.clear();
            state.landing_seen.clear();
            state.pausing.clear();
            return;
        }
        for record in records.values() {
            if let (Some(_), Some(run), WorkAheadState::Active) =
                (&record.lane, &record.run_id, &record.state)
            {
                self.places.restore_hook(run, cx);
            }
        }
        let repositories: BTreeSet<PathBuf> = records
            .values()
            .filter_map(|record| self.places.place(record, cx))
            .flat_map(|place| [place.repository, place.parent.repository])
            .collect();
        let subscribed = self
            .state
            .borrow()
            .subscription
            .as_ref()
            .is_some_and(|(watched, _)| *watched == repositories);
        if !subscribed {
            let weak = Rc::downgrade(self);
            let wake: Rc<dyn Fn(&mut App)> = Rc::new(move |cx| {
                if let Some(watch) = weak.upgrade() {
                    watch.wake(cx).detach();
                }
            });
            let subscription = self.source.changed(&repositories, wake, cx);
            self.state.borrow_mut().subscription = Some((repositories, subscription));
        }
        // A record a person resolved back to active is evaluated at once, like a new job.
        let seen: Vec<(TaskId, Option<String>, bool)> = records
            .values()
            .map(|record| {
                (
                    record.child.clone(),
                    record.run_id.clone(),
                    record.state.is_active(),
                )
            })
            .collect();
        let landing: BTreeSet<TaskId> = records
            .values()
            .filter(|record| self.places.landing_place(record, cx).is_some())
            .map(|record| record.child.clone())
            .collect();
        let landing_due = {
            let mut state = self.state.borrow_mut();
            let due = landing
                .iter()
                .any(|child| !state.landing_seen.contains(child));
            state.landing_seen = landing;
            due
        };
        let changed = self.state.borrow().seen != seen;
        if changed || landing_due {
            self.state.borrow_mut().seen = seen;
            self.wake(cx).detach();
        }
    }

    /// One evaluation: every active record this engine holds or that is free, each child at most
    /// once at a time (a child in flight is evaluated again when it is done). The task ends when
    /// every child it started is done.
    pub(crate) fn wake(self: &Rc<Self>, cx: &mut App) -> Task<()> {
        let records = match self.writer.read(read_work_ahead) {
            Ok(records) => {
                let mut records = watched(records);
                self.retry_pauses(&records, cx);
                records.retain(|_, record| record.state.is_active());
                records
            }
            Err(error) => {
                log::warn!("lanes: reading the work-ahead records: {error:#}");
                return Task::ready(());
            }
        };
        let mut started = Vec::new();
        for child in records.into_keys() {
            {
                let mut state = self.state.borrow_mut();
                if state.in_flight.contains(&child) {
                    state.again.insert(child);
                    continue;
                }
                state.in_flight.insert(child.clone());
            }
            started.push(self.evaluate(child, cx));
        }
        cx.foreground_executor().spawn(async move {
            futures::future::join_all(started).await;
        })
    }

    /// Tries again the pauses that failed: for each such child still ParentChanged with a run
    /// live on it, pauses that run (the phase's, which may be newer than the one first tried).
    /// A child whose record was resolved, or whose run ended, is dropped.
    fn retry_pauses(&self, records: &BTreeMap<TaskId, WorkAheadRecord>, cx: &mut App) {
        let pausing: Vec<TaskId> = self.state.borrow().pausing.iter().cloned().collect();
        for child in pausing {
            let run = records
                .get(&child)
                .filter(|record| matches!(record.state, WorkAheadState::ParentChanged { .. }))
                .and_then(|record| self.places.phase(record, cx).live_run(record));
            let Some(run) = run else {
                self.state.borrow_mut().pausing.remove(&child);
                continue;
            };
            match self.places.pause(&run, cx) {
                Ok(()) => {
                    self.state.borrow_mut().pausing.remove(&child);
                    self.record_history(
                        &child,
                        &[format!("run {run} pauses at its next node boundary")],
                    );
                }
                Err(error) => {
                    log::debug!("lanes: pausing run {run} again: {error}; tried at the next wake");
                }
            }
        }
    }

    /// Appends `lines` to `child`'s history in one transaction.
    fn record_history(&self, child: &TaskId, lines: &[String]) {
        if lines.is_empty() {
            return;
        }
        let now = rfc3339((self.clock)());
        let written = self.writer.transact(|tx| {
            for line in lines {
                append_history(tx, child, line, &now)?;
            }
            Ok(())
        });
        if let Err(error) = written {
            log::warn!("lanes: recording the history of work-ahead {child}: {error:#}");
        }
    }

    /// Evaluates `child`, already in flight, until no wake came for it meanwhile.
    fn evaluate(self: &Rc<Self>, child: TaskId, cx: &mut App) -> Task<()> {
        let this = self.clone();
        cx.spawn(async move |cx| {
            loop {
                this.evaluate_once(&child, cx).await;
                let again = {
                    let mut state = this.state.borrow_mut();
                    let again = state.again.remove(&child);
                    if !again {
                        state.in_flight.remove(&child);
                    }
                    again
                };
                if !again {
                    break;
                }
            }
        })
    }

    async fn evaluate_once(self: &Rc<Self>, child: &TaskId, cx: &mut AsyncApp) {
        let prepared = cx.update(|cx| self.prepare(child, cx));
        let Some((input, tip, landing)) = prepared else {
            return;
        };
        let tip = tip.await.map_err(|error| format!("{error:#}"));
        // A node may have started (or ended) while the tip was read: a merge made for the phase
        // read before would land in the tree of a running node. Evaluated again at once instead.
        let current = cx.update(|cx| self.places.phase(&input.record, cx));
        if current != input.phase {
            self.state.borrow_mut().again.insert(child.clone());
            return;
        }
        let git = self.git.clone();
        let landing_base = input.place.parent.branch.clone();
        let read = input.record.clone();
        let (output, landed) = cx
            .background_executor()
            .spawn(async move {
                let check = landing.then(|| {
                    (
                        input.record.clone(),
                        input.place.clone(),
                        input.phase.clone(),
                    )
                });
                let target = tip.clone();
                let output = step(&git, StepInput { tip, ..input });
                let landed = check.is_some_and(|(record, place, phase)| {
                    holds_landing(&git, &record, &place, &phase, &target, &output)
                });
                (output, landed)
            })
            .await;
        let base = landed.then_some(landing_base);
        cx.update(|cx| {
            // A record changed meanwhile is evaluated again, landing included.
            if self.apply(child, &read, output, cx)
                && let Some(base) = base
            {
                self.land(child, &base, cx);
            }
        });
    }

    /// The child holds what its parent landed: it is based on `base` now, its pull request
    /// retargeted, and its record deleted. A failure leaves the record and is made again.
    fn land(&self, child: &TaskId, base: &str, cx: &mut App) {
        let landed = self.places.land(child, base, cx).and_then(|()| {
            let now = rfc3339((self.clock)());
            self.writer
                .transact(|tx| {
                    delete_work_ahead(tx, child)?;
                    append_history(
                        tx,
                        child,
                        &format!("its parent landed: now based on {base}"),
                        &now,
                    )
                })
                .map_err(|error| format!("{error:#}"))
        });
        if let Err(error) = landed {
            log::warn!("lanes: landing the work-ahead of {child} on {base}: {error}");
            self.state.borrow_mut().landing_seen.remove(child);
        }
    }

    /// The input of a step for `child` and the read of its parent's tip; `None` when the record
    /// is gone or its place is not known.
    fn prepare(
        &self,
        child: &TaskId,
        cx: &mut App,
    ) -> Option<(StepInput, Task<Result<Option<Sha>>>, bool)> {
        let record = match self.writer.read(read_work_ahead) {
            Ok(mut records) => records.remove(child)?,
            Err(error) => {
                log::warn!("lanes: reading the work-ahead record of {child}: {error:#}");
                return None;
            }
        };
        // Once the parent is Done the last merge is of the branch it landed on.
        let landing = self.places.landing_place(&record, cx);
        let is_landing = landing.is_some();
        let Some(place) = landing.or_else(|| self.places.place(&record, cx)) else {
            log::debug!("lanes: the branches of work-ahead {child} are not known yet");
            return None;
        };
        let phase = self.places.phase(&record, cx);
        let findings = self.places.findings(&record.parent, cx);
        // A parent that landed (Done) did not change under the child: it is merged, not halted,
        // cancelled or split.
        let parent_change = (!is_landing)
            .then(|| self.places.parent_change(&record, cx))
            .flatten();
        let tip = self.source.tip(&place.parent, cx);
        let resolving = self.state.borrow().resolving.get(child).cloned();
        let input = StepInput {
            record,
            place,
            phase,
            tip: Err(String::new()),
            now: (self.clock)(),
            findings,
            resolving,
            parent_change,
            landing: is_landing,
        };
        Some((input, tip, is_landing))
    }

    /// Applies what a step decided over `read`, the record as the step read it: the record and
    /// history in one transaction, then the pause, the halt and the notice for the next prompt.
    ///
    /// The transaction checks that the stored record is still active with the parent, merged tip
    /// and accepted change the step read; otherwise a person (or another writer) changed it
    /// meanwhile, so the step's change of the record is dropped, with its parent change and pause,
    /// and the child is evaluated again. A continue is never undone by an evaluation older than it.
    /// Whether the step was applied: `false` when the record was stale.
    fn apply(
        &self,
        child: &TaskId,
        read: &WorkAheadRecord,
        output: StepOutput,
        cx: &mut App,
    ) -> bool {
        {
            let mut state = self.state.borrow_mut();
            match &output.resolving {
                Some(try_dir) => {
                    state.resolving.insert(child.clone(), try_dir.clone());
                }
                None => {
                    state.resolving.remove(child);
                }
            }
        }
        let now = rfc3339((self.clock)());
        let mut history = output.history;
        let mut halt = None;
        if let Some(Halt {
            run,
            reason,
            parent_sha,
            resolver,
        }) = output.halt
        {
            let key: HaltKey = (run.clone(), parent_sha, resolver);
            let done = self.state.borrow().halted.contains(&key);
            let halted = done
                || match self.places.halt(&run, &reason, cx) {
                    Ok(()) => {
                        history.push(format!("run {run} halted: {reason}"));
                        let mut state = self.state.borrow_mut();
                        state.halt_failures.remove(&key);
                        state.halted.insert(key);
                        true
                    }
                    Err(error) => {
                        // The resolving try is kept: the check, and the halt, run again at the
                        // next wake.
                        log::warn!("lanes: halting run {run} ({reason}): {error}");
                        if self.state.borrow_mut().halt_failures.insert(key) {
                            history.push(format!("{reason}; halting run {run} failed: {error}"));
                        }
                        false
                    }
                };
            if halted {
                // The node that runs once a person resumes the run resolves the conflict anew,
                // and its end is checked again.
                self.state.borrow_mut().resolving.remove(child);
            }
            halt = Some(run);
        }
        let touches_record = output.update.is_some()
            || !output.changed.is_empty()
            || output.parent_changed.is_some()
            || output.forget_accepted;
        let mut recorded = true;
        let mut stale = false;
        let mut parent_changed = None;
        if touches_record || !history.is_empty() {
            let written = self.writer.transact(|tx| {
                let mut stale = false;
                let mut parent_changed = None;
                if touches_record {
                    let mut records = read_work_ahead_in(tx)?;
                    if let Some(record) = records.get_mut(child) {
                        stale = !as_read(record, read);
                    }
                    if let Some(record) = records.get_mut(child).filter(|_| !stale) {
                        let mut next = record.clone();
                        if let Some(update) = &output.update {
                            update.apply_to(&mut next);
                        }
                        if let Some(why) = output.parent_changed {
                            next.state = WorkAheadState::ParentChanged {
                                why,
                                since: now.clone(),
                            };
                            next.accepted = None;
                            parent_changed = Some(why);
                            crate::pipeline_counters::bump_current(tx, |counters| {
                                counters.parent_changed += 1;
                            })?;
                        }
                        if output.forget_accepted {
                            next.accepted = None;
                        }
                        for file in &output.changed {
                            if !next.changed.contains(file) {
                                next.changed.push(file.clone());
                            }
                        }
                        if next != *record {
                            put_work_ahead(tx, &next)?;
                        }
                    }
                }
                for line in &history {
                    append_history(tx, child, line, &now)?;
                }
                if let Some(why) = parent_changed {
                    let line = format!(
                        "parent changed: {} {why}; no forward merge or new job until a person \
                         resolves it",
                        read.parent
                    );
                    append_history(tx, child, &line, &now)?;
                }
                Ok((stale, parent_changed))
            });
            match written {
                Ok(done) => (stale, parent_changed) = done,
                Err(error) => {
                    log::warn!("lanes: recording the forward merge of {child}: {error:#}");
                    recorded = false;
                }
            }
        }
        if stale {
            log::info!(
                "lanes: work-ahead {child} changed while it was evaluated; evaluating again"
            );
            self.state.borrow_mut().again.insert(child.clone());
            return false;
        }
        if parent_changed.is_some()
            && let Some(run) = &output.pause
        {
            let line = match self.places.pause(run, cx) {
                Ok(()) => format!("run {run} pauses at its next node boundary"),
                Err(error) => {
                    log::warn!("lanes: pausing run {run} after its parent changed: {error}");
                    self.state.borrow_mut().pausing.insert(child.clone());
                    format!("pausing run {run} failed: {error}; tried again at the next wake")
                }
            };
            self.record_history(child, &[line]);
        }
        if recorded
            && !output.changed.is_empty()
            && let Some(parent) = self.parent_of(child)
        {
            let reason = format!(
                "forward merge of {parent} changed {}",
                files_text(&output.changed)
            );
            self.places.rerun_after_merge(child, &reason, cx);
        }
        if halt.is_none()
            && let Some((run, dir)) = output.tell
        {
            self.tell_next_prompt(&run, &dir, cx);
        }
        true
    }

    /// The parent of `child`'s record, for the history text; `None` when the record is gone.
    fn parent_of(&self, child: &TaskId) -> Option<TaskId> {
        let records = self.writer.read(read_work_ahead).ok()?;
        records.get(child).map(|record| record.parent.clone())
    }

    /// Hands the notices of `dir` not told yet to the next agent node's prompt of `run`, and
    /// marks them told once taken.
    fn tell_next_prompt(&self, run: &str, dir: &Path, cx: &mut App) {
        let now = (self.clock)();
        let Some(prefix) = work_ahead_hook::prompt_prefix(dir, now) else {
            return;
        };
        if self.places.prefix_next_prompt(run, &prefix.text, cx) {
            work_ahead_hook::mark_prompt_told(dir, &prefix.numbers, now);
            if let Some(attempt) = dir.parent() {
                append_events(attempt, &logged_events(dir, "", &mut Vec::new()));
            }
        }
    }
}

/// The default branch of the checkout `repository`: what `origin/HEAD` names, else `main`.
fn default_branch(repository: &Path) -> String {
    std::fs::read_to_string(repository.join(".git/refs/remotes/origin/HEAD"))
        .ok()
        .and_then(|text| {
            text.trim()
                .strip_prefix("ref: refs/remotes/origin/")
                .map(str::to_string)
        })
        .unwrap_or_else(|| "main".to_string())
}

/// The most files a history line names.
const FILES_NAMED: usize = 8;

/// `files` for a history line: the first few, then how many more.
fn files_text(files: &[String]) -> String {
    let named = files.iter().take(FILES_NAMED).cloned().collect::<Vec<_>>();
    match files.len().checked_sub(FILES_NAMED) {
        Some(more) if more > 0 => format!("{} and {more} more", named.join(", ")),
        _ => named.join(", "),
    }
}

/// Whether the stored record is still as an evaluation read it, as far as its result depends on:
/// active, with the same parent, merged tip and accepted change.
fn as_read(stored: &WorkAheadRecord, read: &WorkAheadRecord) -> bool {
    stored.state.is_active()
        && stored.parent == read.parent
        && stored.merged_tip == read.merged_tip
        && stored.accepted == read.accepted
}

/// The records the watcher looks at: those no other engine holds.
fn watched(records: BTreeMap<TaskId, WorkAheadRecord>) -> BTreeMap<TaskId, WorkAheadRecord> {
    records
        .into_iter()
        .filter(|(_, record)| record.engine.is_none())
        .collect()
}

/// Whether the child holds the tip of the branch its parent landed on after `output`: nothing
/// waits on the record, and the branch the merge went into (the run's while one runs) has it.
fn holds_landing(
    git: &SafeGit,
    record: &WorkAheadRecord,
    place: &Place,
    phase: &RunPhase,
    tip: &Result<Option<Sha>, String>,
    output: &StepOutput,
) -> bool {
    let Ok(Some(tip)) = tip else {
        return false;
    };
    let pending = match &output.update {
        Some(update) => &update.pending,
        None => &record.pending_merge,
    };
    let branch = match phase {
        RunPhase::Starting => return false,
        RunPhase::Idle => &place.child_branch,
        RunPhase::Boundary { branch, .. } | RunPhase::MidNode { branch, .. } => branch,
    };
    pending.is_none()
        && output.halt.is_none()
        && forward_merge::need_blocking(
            git,
            &ForwardRequest {
                repository: &place.repository,
                child_branch: branch,
                parent_branch: &place.parent.branch,
                parent_tip: tip,
            },
        ) == Ok(false)
}

/// What a step of one child reads.
pub(crate) struct StepInput {
    pub(crate) record: WorkAheadRecord,
    pub(crate) place: Place,
    pub(crate) phase: RunPhase,
    pub(crate) tip: Result<Option<Sha>, String>,
    pub(crate) now: u64,
    pub(crate) findings: Option<String>,
    /// The node try seen resolving the conflict in the child's tree, if any.
    pub(crate) resolving: Option<PathBuf>,
    /// How the parent changed, as [`ChildPlaces::parent_change`] read it.
    pub(crate) parent_change: Option<ParentChange>,
    /// The parent is Done and `place.parent` is the branch it landed on: its tip need not descend
    /// from the parent commit the child last held (a squash merge), so it is no rewrite.
    pub(crate) landing: bool,
}

/// A change to a work-ahead record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecordUpdate {
    pub(crate) merged_tip: Option<Sha>,
    pub(crate) pending: Option<PendingMerge>,
}

impl RecordUpdate {
    fn apply_to(&self, record: &mut WorkAheadRecord) {
        if self.merged_tip.is_some() {
            record.merged_tip = self.merged_tip.clone();
        }
        record.pending_merge = self.pending.clone();
    }
}

/// What a step decided.
#[derive(Debug, Default)]
pub(crate) struct StepOutput {
    pub(crate) update: Option<RecordUpdate>,
    pub(crate) history: Vec<String>,
    /// The run to halt, and why.
    pub(crate) halt: Option<Halt>,
    pub(crate) resolving: Option<PathBuf>,
    /// The run whose next agent node's prompt gets the notices of the directory.
    pub(crate) tell: Option<(String, PathBuf)>,
    /// The files a merge made here changed in the child's tree; empty when it changed none.
    pub(crate) changed: Vec<String>,
    /// The parent changed: the record becomes [`WorkAheadState::ParentChanged`].
    pub(crate) parent_changed: Option<ParentChange>,
    /// The run to pause at its next node boundary, because the parent changed.
    pub(crate) pause: Option<String>,
    /// The parent no longer shows the change a person continued through: it is forgotten.
    pub(crate) forget_accepted: bool,
}

impl StepOutput {
    fn set(
        &mut self,
        record: &WorkAheadRecord,
        merged_tip: Option<Sha>,
        pending: Option<PendingMerge>,
    ) {
        let update = RecordUpdate {
            merged_tip,
            pending,
        };
        let mut next = record.clone();
        update.apply_to(&mut next);
        self.update = (next != *record).then_some(update);
    }
}

/// One evaluation of one child, blocking: see the module documentation.
pub(crate) fn step(git: &SafeGit, input: StepInput) -> StepOutput {
    let StepInput {
        record,
        place,
        phase,
        tip,
        now,
        findings,
        resolving,
        parent_change,
        landing,
    } = input;
    let mut out = StepOutput {
        resolving,
        ..StepOutput::default()
    };
    // A record whose parent changed, or that a person parked, is never merged into.
    if !record.state.is_active() {
        return out;
    }
    let raised = parent_change.filter(|why| record.accepted != Some(*why));
    out.forget_accepted = parent_change.is_none()
        && record
            .accepted
            .is_some_and(|accepted| accepted != ParentChange::Rewritten);
    let rewrite = || {
        if landing {
            None
        } else {
            rewritten(git, &record, &place, &tip)
        }
    };
    if let Some(why) = raised.or_else(rewrite) {
        return parent_changed(&record, &phase, why, out);
    }
    let mut pending = record.pending_merge.clone();

    // A merge made between nodes is told to the node that runs next.
    forward_boundary_notices(&phase, now);

    // A merge handed to a node try: record what its hook did.
    if let Some(handed) = pending.clone()
        && let Some(try_dir) = handed.try_dir.clone()
    {
        // The try may be of an older run or attempt than the phase's: its own attempt first.
        let attempt = attempt_of(&try_dir).or_else(|| phase.attempt_dir().map(Path::to_path_buf));
        let mut history = Vec::new();
        let events = logged_events(&try_dir, &record.parent.0, &mut history);
        if let Some(attempt) = &attempt {
            append_events(attempt, &events);
        }
        out.history.extend(history);
        // What the hook merged changed these files in the child's tree.
        for event in &events {
            if let Event::ForwardMerged {
                files,
                conflicts,
                delayed: None,
                ..
            } = event
                && conflicts.is_empty()
            {
                for file in files {
                    if !out.changed.contains(file) {
                        out.changed.push(file.clone());
                    }
                }
            }
        }
        let marker = read_marker(&try_dir);
        let marker_left = marker.is_some();
        let running = phase.running_try() == Some(try_dir.as_path());
        if let Some(marker) = marker.filter(|_| running) {
            // The parent moved again while its merge waits for the node's stop: a new notice
            // and marker of the newer tip replace it, in the same evaluation.
            if matches!(&tip, Ok(Some(newer)) if *newer != marker.parent_tip) {
                return finish_step(
                    git, &record, &place, &phase, tip, now, findings, pending, out,
                );
            }
            return out;
        }
        if marker_left {
            // The node ended with no stop that merged (a node with no hook): merged again here.
            let _ = std::fs::remove_file(try_dir.join(MARKER_FILE));
        }
        let conflicts = last_merged(&try_dir)
            .filter(|_| !marker_left)
            .map(|merged| merged.conflicts)
            .unwrap_or_default();
        pending = Some(PendingMerge {
            try_dir: None,
            in_tree: !conflicts.is_empty(),
            conflicts,
            ..handed
        });
        if pending.as_ref().is_some_and(|pending| pending.in_tree) {
            out.resolving = Some(try_dir);
        } else {
            pending = None;
        }
        out.set(&record, None, pending.clone());
    }

    // A conflict left in the tree: checked once the node that resolves it ended.
    if let Some(open) = pending.clone().filter(|pending| pending.in_tree) {
        match &phase {
            RunPhase::Starting => return out,
            RunPhase::MidNode { try_dir, .. } => match &out.resolving {
                Some(seen) if seen == try_dir => return out,
                Some(_) => {}
                None => {
                    out.resolving = Some(try_dir.clone());
                    return out;
                }
            },
            RunPhase::Boundary { .. } if out.resolving.is_none() => return out,
            RunPhase::Boundary { .. } => {}
            RunPhase::Idle => {
                // The run that held the conflict is over: its tree is not the child's branch,
                // so the merge is made again from the branch.
                out.resolving = None;
                pending = Some(PendingMerge {
                    in_tree: false,
                    ..open
                });
                out.set(&record, None, pending.clone());
                return finish_step(
                    git, &record, &place, &phase, tip, now, findings, pending, out,
                );
            }
        }
        let seen = out.resolving.take();
        let (worktree, run) = match &phase {
            RunPhase::Boundary { worktree, run, .. } | RunPhase::MidNode { worktree, run, .. } => {
                (worktree.clone(), run.clone())
            }
            RunPhase::Idle | RunPhase::Starting => return out,
        };
        match unresolved(
            git,
            &place.repository,
            &worktree,
            &open.parent_sha,
            &open.conflicts,
        ) {
            Ok(files) if files.is_empty() => {
                out.history.push(format!(
                    "the forward merge conflict with {} was resolved",
                    record.parent
                ));
                out.set(&record, Some(open.parent_sha.clone()), None);
            }
            Ok(files) => {
                let reason = format!("{UNRESOLVED}: {}", files.join(", "));
                // Kept until the halt is made, so a failed halt is tried again.
                out.resolving = seen.clone();
                out.halt = Some(Halt {
                    run,
                    reason,
                    parent_sha: open.parent_sha.clone(),
                    resolver: seen,
                });
            }
            Err(error) => {
                log::warn!(
                    "lanes: checking the forward merge of {} into {}: {error}",
                    record.parent,
                    record.child
                );
                // Checked again at the next wake.
                out.resolving = seen;
            }
        }
        return out;
    }

    finish_step(
        git, &record, &place, &phase, tip, now, findings, pending, out,
    )
}

/// [`ParentChange::Rewritten`] when the parent's tip `tip` does not descend from the parent commit
/// the child last held (`merged_tip`). Nothing when either is not known or git cannot tell (a
/// merged tip no longer in the repository): the next wake asks again.
fn rewritten(
    git: &SafeGit,
    record: &WorkAheadRecord,
    place: &Place,
    tip: &Result<Option<Sha>, String>,
) -> Option<ParentChange> {
    let (Ok(Some(tip)), Some(merged)) = (tip, &record.merged_tip) else {
        return None;
    };
    if tip == merged {
        return None;
    }
    match forward_merge::descends_blocking(git, &place.repository, merged, tip) {
        Ok(false) => Some(ParentChange::Rewritten),
        Ok(true) => None,
        Err(error) => {
            log::info!(
                "lanes: checking whether {} was rewritten: {error}; trying again at the next wake",
                record.parent
            );
            None
        }
    }
}

/// The parent of `record` changed (`why`): no merge, the live run on the child (the phase's)
/// paused at its next node boundary, and a merge handed to its running node taken back. The
/// history line is written by [`WorkAheadWatch::apply`] with the state, once it is.
fn parent_changed(
    record: &WorkAheadRecord,
    phase: &RunPhase,
    why: ParentChange,
    mut out: StepOutput,
) -> StepOutput {
    out.parent_changed = Some(why);
    out.pause = phase.live_run(record);
    if let Some(try_dir) = record
        .pending_merge
        .as_ref()
        .and_then(|pending| pending.try_dir.as_ref())
    {
        let marker = try_dir.join(MARKER_FILE);
        if marker.exists()
            && let Err(error) = std::fs::remove_file(&marker)
        {
            log::warn!(
                "lanes: taking back the forward merge handed to {}: {error}",
                try_dir.display()
            );
        }
    }
    out
}

/// The merge itself, once nothing handed to a node or left in a tree waits.
#[allow(clippy::too_many_arguments)]
fn finish_step(
    git: &SafeGit,
    record: &WorkAheadRecord,
    place: &Place,
    phase: &RunPhase,
    tip: Result<Option<Sha>, String>,
    now: u64,
    findings: Option<String>,
    pending: Option<PendingMerge>,
    mut out: StepOutput,
) -> StepOutput {
    let target = match tip {
        Ok(Some(tip)) => tip,
        // The parent's branch is gone: nothing to merge.
        Ok(None) => return out,
        // Retried at the next wake; a pending merge is still applied.
        Err(error) => match &pending {
            Some(pending) => {
                log::info!(
                    "lanes: reading the tip of {} failed ({error}); applying its pending merge",
                    record.parent
                );
                pending.parent_sha.clone()
            }
            None => {
                log::info!(
                    "lanes: reading the tip of {} failed ({error}); trying again at the next wake",
                    record.parent
                );
                return out;
            }
        },
    };
    let branch = match phase {
        RunPhase::Starting => return out,
        RunPhase::Idle => place.child_branch.clone(),
        RunPhase::Boundary { branch, .. } | RunPhase::MidNode { branch, .. } => branch.clone(),
    };
    let request = ForwardRequest {
        repository: &place.repository,
        child_branch: &branch,
        parent_branch: &place.parent.branch,
        parent_tip: &target,
    };
    match forward_merge::need_blocking(git, &request) {
        Ok(false) => {
            // Already held: the record catches up with the branch.
            let pending = pending.filter(|pending| pending.parent_sha != target);
            let pending = pending.filter(|pending| {
                forward_merge::need_blocking(
                    git,
                    &ForwardRequest {
                        parent_tip: &pending.parent_sha,
                        ..request
                    },
                )
                .unwrap_or(true)
            });
            out.set(record, Some(target), pending);
            return out;
        }
        Ok(true) => {}
        Err(error) => {
            log::info!(
                "lanes: checking whether {} holds {}: {error}; trying again at the next wake",
                record.child,
                record.parent
            );
            return out;
        }
    }
    let started_at = rfc3339(now);
    let waiting = |conflicts: Vec<String>, in_tree: bool, try_dir: Option<PathBuf>| PendingMerge {
        parent_sha: target.clone(),
        started_at: started_at.clone(),
        conflicts,
        in_tree,
        try_dir,
    };
    match phase {
        RunPhase::Starting => out,
        RunPhase::Idle => {
            match forward_merge::merge_idle_blocking(git, &request) {
                Ok(merge) => {
                    let line = merge_line(&record.parent, &merge);
                    match merge.outcome {
                        ForwardOutcome::Merged { files, .. } => {
                            out.changed = files;
                            out.set(record, Some(target), None);
                        }
                        ForwardOutcome::UpToDate => {
                            out.set(record, Some(target), None);
                        }
                        ForwardOutcome::Conflicted { paths } => {
                            out.set(record, None, Some(waiting(paths, false, None)));
                        }
                        ForwardOutcome::Delayed { .. } | ForwardOutcome::Deferred => {
                            out.set(record, None, Some(waiting(Vec::new(), false, None)));
                        }
                    }
                    out.history.extend(line);
                }
                Err(error) => log::warn!(
                    "lanes: merging {} into {}: {error}; trying again at the next wake",
                    record.parent,
                    record.child
                ),
            }
            out
        }
        RunPhase::Boundary {
            run,
            worktree,
            attempt_dir,
            ..
        } => {
            let notice = notice_of(git, place, &branch, &target, findings);
            match forward_merge::merge_in_tree_blocking(git, &request, worktree) {
                Ok(merge) => {
                    out.history.extend(merge_line(&record.parent, &merge));
                    let mut conflicts = Vec::new();
                    match &merge.outcome {
                        ForwardOutcome::Merged { files, .. } => {
                            out.changed = files.clone();
                            out.set(record, Some(target.clone()), None);
                        }
                        ForwardOutcome::UpToDate => {
                            out.set(record, Some(target.clone()), None);
                        }
                        ForwardOutcome::Conflicted { paths } => {
                            conflicts = paths.clone();
                            out.resolving = None;
                            out.set(record, None, Some(waiting(paths.clone(), true, None)));
                        }
                        ForwardOutcome::Delayed { .. } | ForwardOutcome::Deferred => {
                            out.set(record, None, Some(waiting(Vec::new(), false, None)));
                            return out;
                        }
                    }
                    if let Some(attempt) = attempt_dir {
                        append_events(attempt, &[forward_event(&record.parent, &merge, now)]);
                        if merge.outcome != ForwardOutcome::UpToDate {
                            let dir = attempt.join(BOUNDARY_DIR);
                            let notice = Notice {
                                conflicts,
                                ..notice
                            };
                            match write_notice(&dir, notice) {
                                Ok(_) => out.tell = Some((run.clone(), dir)),
                                Err(error) => {
                                    log::warn!("lanes: writing a work-ahead notice: {error}")
                                }
                            }
                        }
                    }
                }
                Err(error) => log::warn!(
                    "lanes: merging {} into the tree of {}: {error}; trying again at the next \
                     wake",
                    record.parent,
                    record.child
                ),
            }
            out
        }
        RunPhase::MidNode {
            worktree, try_dir, ..
        } => {
            if !try_dir.is_absolute() {
                log::warn!(
                    "lanes: the try directory {} of {} is not absolute; no merge is handed to it",
                    try_dir.display(),
                    record.child
                );
                return out;
            }
            let Some(try_id) = try_dir.file_name().and_then(|name| name.to_str()) else {
                return out;
            };
            let notice = notice_of(git, place, &branch, &target, findings);
            let written = write_notice(try_dir, notice).and_then(|n| {
                let marker = Marker {
                    try_id: try_id.to_string(),
                    n,
                    repository: place.repository.clone(),
                    worktree: worktree.clone(),
                    child_branch: branch.clone(),
                    parent_branch: place.parent.branch.clone(),
                    parent_tip: target.clone(),
                    since: now,
                };
                let json = serde_json::to_vec_pretty(&marker)?;
                write_atomically(try_dir, MARKER_FILE, &json)?;
                Ok(n)
            });
            match written {
                Ok(n) => {
                    out.history.push(format!(
                        "{} has new work: notice {n} handed to the running node",
                        record.parent
                    ));
                    out.set(
                        record,
                        None,
                        Some(waiting(Vec::new(), false, Some(try_dir.clone()))),
                    );
                }
                Err(error) => log::warn!(
                    "lanes: handing the merge of {} to the node of {}: {error}",
                    record.parent,
                    record.child
                ),
            }
            out
        }
    }
}

/// Hands the notices of merges made between nodes ([`BOUNDARY_DIR`] of the attempt) that were not
/// told yet to the node try now running: each is copied into the try's `notices/`, which its hook
/// tells the agent, and marked told where it was written. A lost mark repeats a notice; none is
/// dropped.
fn forward_boundary_notices(phase: &RunPhase, now: u64) {
    let RunPhase::MidNode {
        try_dir,
        attempt_dir,
        ..
    } = phase
    else {
        return;
    };
    if !try_dir.is_absolute() {
        return;
    }
    let Some(attempt) = attempt_dir.clone().or_else(|| attempt_of(try_dir)) else {
        return;
    };
    let dir = attempt.join(BOUNDARY_DIR);
    let Some(prefix) = work_ahead_hook::prompt_prefix(&dir, now) else {
        return;
    };
    let mut forwarded = Vec::new();
    for n in prefix.numbers {
        let path = dir.join(NOTICES_DIR).join(format!("{n}.json"));
        let Some(notice) = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Notice>(&text).ok())
        else {
            continue;
        };
        match write_notice(try_dir, notice) {
            Ok(copy) => {
                // Recorded on the run once, as the notice of the boundary directory.
                let logged = try_dir
                    .join(NOTICES_DIR)
                    .join(format!("{copy}.{LOGGED_SUFFIX}"));
                let _ = std::fs::write(logged, "");
                forwarded.push(n);
            }
            Err(error) => {
                log::warn!(
                    "lanes: handing work-ahead notice {n} to {}: {error}",
                    try_dir.display()
                );
                break;
            }
        }
    }
    if forwarded.is_empty() {
        return;
    }
    work_ahead_hook::mark_prompt_told(&dir, &forwarded, now);
    append_events(&attempt, &logged_events(&dir, "", &mut Vec::new()));
}

/// The history line of a merge, if it did anything worth telling.
fn merge_line(parent: &TaskId, merge: &ForwardMerge) -> Option<String> {
    match &merge.outcome {
        ForwardOutcome::Merged { commits, .. } => Some(format!(
            "merged {parent} forward: {commits} new commit{}",
            if *commits == 1 { "" } else { "s" }
        )),
        ForwardOutcome::Conflicted { paths } => Some(format!(
            "merging {parent} forward conflicted on {}",
            paths.join(", ")
        )),
        ForwardOutcome::Delayed { files } => Some(format!(
            "merging {parent} forward waits on {}",
            files.join(", ")
        )),
        ForwardOutcome::Deferred => Some(format!(
            "merging {parent} forward waits: the checkout has uncommitted changes"
        )),
        ForwardOutcome::UpToDate => None,
    }
}

fn forward_event(parent: &TaskId, merge: &ForwardMerge, now: u64) -> Event {
    let (commits, files, conflicts, delayed) = match &merge.outcome {
        ForwardOutcome::Merged { commits, files } => (*commits, files.clone(), Vec::new(), None),
        ForwardOutcome::Conflicted { paths } => (0, Vec::new(), paths.clone(), None),
        ForwardOutcome::Delayed { files } => (
            0,
            Vec::new(),
            Vec::new(),
            Some(format!("uncommitted edits to {}", files.join(", "))),
        ),
        ForwardOutcome::Deferred => (
            0,
            Vec::new(),
            Vec::new(),
            Some("the tree has uncommitted changes".to_string()),
        ),
        ForwardOutcome::UpToDate => (0, Vec::new(), Vec::new(), None),
    };
    Event::ForwardMerged {
        parent: parent.0.clone(),
        commits,
        files,
        conflicts,
        delayed,
        merged_at: rfc3339(now),
        told_at: None,
    }
}

/// The notice of the parent's new work: its new commits' subjects and the files they changed.
fn notice_of(
    git: &SafeGit,
    place: &Place,
    branch: &str,
    tip: &str,
    findings: Option<String>,
) -> Notice {
    let repo = repo_git(git, &place.repository);
    let range = format!("{branch}..{tip}");
    let commits = repo
        .as_ref()
        .and_then(|repo| run(repo, &["log", "--format=%s", &range]).ok())
        .map(|text| text.lines().map(str::to_string).collect())
        .unwrap_or_default();
    let changed = format!("{branch}...{tip}");
    let files = repo
        .as_ref()
        .and_then(|repo| run(repo, &["diff", "--name-only", "--no-renames", &changed]).ok())
        .map(|text| text.lines().map(str::to_string).collect())
        .unwrap_or_default();
    Notice {
        n: 0,
        parent: place.parent.task.0.clone(),
        parent_branch: place.parent.branch.clone(),
        commits,
        files,
        findings,
        conflicts: Vec::new(),
    }
}

/// Writes `notice` as the next `notices/<n>.json` of `dir`, numbered after every notice and merge
/// record there; its number.
fn write_notice(dir: &Path, notice: Notice) -> anyhow::Result<u32> {
    let n = next_number(dir);
    let notice = Notice { n, ..notice };
    let json = serde_json::to_vec_pretty(&notice)?;
    write_atomically(&dir.join(NOTICES_DIR), &format!("{n}.json"), &json)?;
    Ok(n)
}

fn next_number(dir: &Path) -> u32 {
    let highest = |sub: &str| {
        std::fs::read_dir(dir.join(sub))
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                let name = entry.ok()?.file_name();
                name.to_str()?.strip_suffix(".json")?.parse::<u32>().ok()
            })
            .max()
            .unwrap_or(0)
    };
    highest(NOTICES_DIR).max(highest(MERGED_DIR)) + 1
}

fn write_atomically(dir: &Path, name: &str, contents: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let temporary = dir.join(format!(".{name}.tmp"));
    std::fs::write(&temporary, contents)?;
    std::fs::rename(&temporary, dir.join(name))
}

fn read_marker(try_dir: &Path) -> Option<Marker> {
    serde_json::from_str(&std::fs::read_to_string(try_dir.join(MARKER_FILE)).ok()?).ok()
}

/// The merge record of `try_dir` with the highest number.
fn last_merged(try_dir: &Path) -> Option<MergedRecord> {
    numbers(&try_dir.join(MERGED_DIR))
        .into_iter()
        .next_back()
        .and_then(|n| read_merged(&try_dir.join(MERGED_DIR), n))
}

fn read_merged(dir: &Path, n: u32) -> Option<MergedRecord> {
    serde_json::from_str(&std::fs::read_to_string(dir.join(format!("{n}.json"))).ok()?).ok()
}

/// The numbers of the `<n>.json` files of `dir`, ascending.
fn numbers(dir: &Path) -> Vec<u32> {
    let mut numbers: Vec<u32> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let name = entry.ok()?.file_name();
            name.to_str()?.strip_suffix(".json")?.parse().ok()
        })
        .collect();
    numbers.sort_unstable();
    numbers
}

/// The run events of what the hook (or a prompt) did in `dir` and was not recorded yet, in
/// numeric order: a `ForwardMerged` per merge record, a `WorkAheadNotice` per delivered notice.
/// Each is marked recorded; `history` gets a line per merge.
fn logged_events(dir: &Path, parent: &str, history: &mut Vec<String>) -> Vec<Event> {
    let mut events = Vec::new();
    let merged_dir = dir.join(MERGED_DIR);
    for n in numbers(&merged_dir) {
        let logged = merged_dir.join(format!("{n}.{LOGGED_SUFFIX}"));
        if logged.exists() {
            continue;
        }
        let Some(merged) = read_merged(&merged_dir, n) else {
            continue;
        };
        let told_at = read_seconds(&merged_dir.join(format!("{n}.told"))).map(rfc3339);
        let text = if !merged.conflicts.is_empty() {
            format!(
                "merging {} forward in the running node conflicted on {}",
                merged.parent,
                merged.conflicts.join(", ")
            )
        } else if let Some(delayed) = &merged.delayed {
            format!(
                "merging {} forward in the running node waits: {delayed}",
                merged.parent
            )
        } else {
            format!(
                "merged {} forward in the running node: {} new commit{}",
                merged.parent,
                merged.commits,
                if merged.commits == 1 { "" } else { "s" }
            )
        };
        // A delayed merge is tried again at the next stop, which writes the record again.
        if merged.delayed.is_none() {
            let _ = std::fs::write(&logged, "");
        }
        history.push(text);
        events.push(Event::ForwardMerged {
            parent: if merged.parent.is_empty() {
                parent.to_string()
            } else {
                merged.parent.clone()
            },
            commits: merged.commits,
            files: merged.files,
            conflicts: merged.conflicts,
            delayed: merged.delayed,
            merged_at: rfc3339(merged.merged_at),
            told_at,
        });
    }
    let notices_dir = dir.join(NOTICES_DIR);
    for n in numbers(&notices_dir) {
        let logged = notices_dir.join(format!("{n}.{LOGGED_SUFFIX}"));
        if logged.exists() {
            continue;
        }
        let Some(at) = read_seconds(&notices_dir.join(format!("{n}.delivered"))) else {
            continue;
        };
        let _ = std::fs::write(&logged, "");
        events.push(Event::WorkAheadNotice { n, at: rfc3339(at) });
    }
    events
}

fn read_seconds(path: &Path) -> Option<u64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// The attempt directory a try directory is in (`<attempt>/nodes/...`).
fn attempt_of(try_dir: &Path) -> Option<PathBuf> {
    try_dir
        .ancestors()
        .find(|dir| {
            dir.parent()
                .and_then(Path::file_name)
                .is_some_and(|name| name == "attempts")
        })
        .map(Path::to_path_buf)
}

/// Appends `events` to the attempt's event log, when it has one.
fn append_events(attempt: &Path, events: &[Event]) {
    if events.is_empty() {
        return;
    }
    let path = attempt.join(bongos_workflow::runtime::EVENTS_FILE);
    if !path.is_file() {
        return;
    }
    let opened = std::fs::OpenOptions::new().append(true).open(&path);
    let mut file = match opened {
        Ok(file) => file,
        Err(error) => {
            log::warn!("lanes: opening {}: {error}", path.display());
            return;
        }
    };
    for event in events {
        if let Err(error) = bongos_workflow_model::record::append(&mut file, event) {
            log::warn!("lanes: appending to {}: {error}", path.display());
            return;
        }
    }
    let _ = file.flush();
}

/// The conflicted files whose resolution in the tree `worktree` (on `repository`) dropped a line
/// the parent's new commits added, or all of `paths` while the merge is unfinished (its
/// `MERGE_HEAD` is there) or no merge commit of `parent_tip` exists. Empty when it was resolved.
pub(crate) fn unresolved(
    git: &SafeGit,
    repository: &Path,
    worktree: &Path,
    parent_tip: &str,
    paths: &[String],
) -> Result<Vec<String>, String> {
    let git_dir =
        forward_merge::tree_git_dir(repository, worktree).map_err(|error| error.to_string())?;
    if std::fs::symlink_metadata(git_dir.join("MERGE_HEAD")).is_ok() {
        return Ok(paths.to_vec());
    }
    let tree = git
        .for_git_dir(git_dir, Some(worktree.to_path_buf()))
        .untrusted_tree()
        .allow_nested_repositories();
    let merges = run(&tree, &["rev-list", "--merges", "--parents", "HEAD"])?;
    let merge = merges.lines().find_map(|line| {
        let mut ids = line.split_whitespace();
        let merge = ids.next()?;
        let first = ids.next()?;
        ids.any(|id| id == parent_tip)
            .then(|| (merge.to_string(), first.to_string()))
    });
    let Some((merge, first)) = merge else {
        return Ok(paths.to_vec());
    };
    let base = run(&tree, &["merge-base", &first, parent_tip])?;
    let mut dropped = Vec::new();
    for path in paths {
        let diff = run(
            &tree,
            &[
                "diff",
                "--no-color",
                "--no-ext-diff",
                "--unified=0",
                &base,
                parent_tip,
                "--",
                path,
            ],
        )?;
        let added: Vec<&str> = diff
            .lines()
            .filter(|line| line.starts_with('+') && !line.starts_with("+++"))
            .map(|line| &line[1..])
            .filter(|line| !line.trim().is_empty())
            .collect();
        if added.is_empty() {
            continue;
        }
        let result = run(&tree, &["show", &format!("{merge}:{path}")]).unwrap_or_default();
        let kept: BTreeSet<&str> = result.lines().collect();
        if added.iter().any(|line| !kept.contains(line)) {
            dropped.push(path.clone());
        }
    }
    Ok(dropped)
}

/// Git on the common git directory of the checkout `repository`.
fn repo_git(git: &SafeGit, repository: &Path) -> Option<SafeGit> {
    let common = bongos_work_engine::worktrees_engine::common_git_dir(repository).ok()?;
    Some(git.for_git_dir(common, None))
}

/// Runs git `args`, which must succeed; its standard output, trailing whitespace trimmed.
fn run(git: &SafeGit, args: &[&str]) -> Result<String, String> {
    let output = futures::executor::block_on(async {
        let mut command = git
            .command(args)
            .await
            .map_err(|refusal| format!("{refusal:#}"))?;
        command
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .stdin(util::command::Stdio::null())
            .stdout(util::command::Stdio::piped())
            .stderr(util::command::Stdio::piped());
        command.output().await.map_err(|error| error.to_string())
    })?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_string())
    } else {
        Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// `secs` (unix seconds) as RFC 3339, the format of run event and history times.
pub(crate) fn rfc3339(secs: u64) -> String {
    chrono::DateTime::from_timestamp(i64::try_from(secs).unwrap_or(i64::MAX), 0)
        .unwrap_or_default()
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

/// The git the watcher runs: git on the `PATH`; every use replaces its git directory.
pub(crate) fn git() -> SafeGit {
    SafeGit::without_work_tree(PathBuf::new())
}

/// The parent tips of the shared repositories, read through [`SafeGit`]: woken by a watch of each
/// repository's refs ([`bongos_work_engine::ref_watch`]) and by a timer every
/// `reevaluate_interval`, on the executor's clock.
pub(crate) struct LocalRefs {
    git: SafeGit,
    fs: Option<Arc<dyn fs::Fs>>,
    interval: Duration,
}

impl LocalRefs {
    pub(crate) fn new(git: SafeGit, fs: Option<Arc<dyn fs::Fs>>, interval: Duration) -> Self {
        Self { git, fs, interval }
    }
}

impl ParentSource for LocalRefs {
    fn tip(&self, parent: &ParentRef, cx: &mut App) -> Task<Result<Option<Sha>>> {
        let git = self.git.clone();
        let parent = parent.clone();
        cx.background_spawn(async move {
            let repo = repo_git(&git, &parent.repository)
                .ok_or_else(|| anyhow!("{} is not a git checkout", parent.repository.display()))?;
            let reference = format!("refs/heads/{}^{{commit}}", parent.branch);
            let mut command = repo
                .command(&["rev-parse", "--verify", "--quiet", &reference])
                .await?;
            command
                .stdin(util::command::Stdio::null())
                .stdout(util::command::Stdio::piped())
                .stderr(util::command::Stdio::piped());
            let output = command.output().await?;
            match output.status.code() {
                Some(0) => Ok(Some(
                    String::from_utf8_lossy(&output.stdout).trim().to_string(),
                )),
                Some(1) if output.stderr.is_empty() => Ok(None),
                _ => Err(anyhow!(
                    "git rev-parse {reference} failed: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                )),
            }
        })
    }

    fn changed(
        &self,
        repositories: &BTreeSet<PathBuf>,
        wake: Rc<dyn Fn(&mut App)>,
        cx: &mut App,
    ) -> Subscription {
        let mut tasks: Vec<Task<()>> = Vec::new();
        if let Some(fs) = &self.fs {
            let dirs: BTreeSet<PathBuf> = repositories
                .iter()
                .filter_map(|repository| {
                    bongos_work_engine::worktrees_engine::common_git_dir(repository).ok()
                })
                .map(|dir| dir.canonicalize().unwrap_or(dir))
                .collect();
            for common in dirs {
                let fs = fs.clone();
                let wake = wake.clone();
                tasks.push(cx.spawn(async move |cx| {
                    let background = cx.background_executor().clone();
                    let (mut events, mut dirs) = background
                        .spawn({
                            let common = common.clone();
                            async move {
                                let (events, watcher) = fs
                                    .watch(
                                        &common,
                                        bongos_work_engine::ref_watch::REF_WATCH_LATENCY,
                                    )
                                    .await;
                                (
                                    events,
                                    bongos_work_engine::ref_watch::RefDirs::new(common, watcher),
                                )
                            }
                        })
                        .await;
                    while let Some(batch) = events.next().await {
                        let (matters, returned) = background
                            .spawn(async move {
                                let matters = dirs.handle(&batch);
                                (matters, dirs)
                            })
                            .await;
                        dirs = returned;
                        if matters {
                            cx.update(|cx| wake(cx));
                        }
                    }
                }));
            }
        }
        let interval = self.interval;
        tasks.push(cx.spawn(async move |cx| {
            loop {
                cx.background_executor().timer(interval).await;
                cx.update(|cx| wake(cx));
            }
        }));
        Subscription::new(move || drop(tasks))
    }
}

/// Reads the tip of a parent's branch on `origin` (fetching it into the checkout); `None` when
/// `origin` has no such branch.
pub(crate) type TipFetch = Rc<dyn Fn(&ParentRef, &mut App) -> Task<Result<Option<Sha>>>>;

/// The fetch a runner makes: `origin/<branch>` of the parent through [`SafeGit`] with the
/// repository's token ([`bongos_work_engine::branch_sync::fetch_tip`]).
pub(crate) fn origin_fetch() -> TipFetch {
    Rc::new(|parent, cx| {
        let Some((target, _)) =
            bongos_work_engine::branch_sync::task_target(&parent.task.0, true, cx)
        else {
            let task = &parent.task;
            return Task::ready(Err(anyhow!("{task} has no branch to fetch from origin")));
        };
        let branch = parent.branch.clone();
        cx.background_spawn(async move {
            bongos_work_engine::branch_sync::fetch_tip(&target, &branch)
                .await
                .map_err(|error| anyhow!("{error}"))
        })
    })
}

/// The parent tips on a runner, where no shared repository holds them: the parent's pushed branch
/// is fetched from `origin` every `interval`, and a poll that sees a new tip wakes the watcher.
/// That interval is the relay cycle: a parent job's push reaches the child within one of it.
pub(crate) struct PushedBranch {
    fetch: TipFetch,
    interval: Duration,
    /// The parents the watcher asked about, each with the tip last seen.
    seen: Rc<RefCell<Vec<(ParentRef, Option<Sha>)>>>,
}

impl PushedBranch {
    pub(crate) fn new(fetch: TipFetch, interval: Duration) -> Self {
        Self {
            fetch,
            interval,
            seen: Rc::default(),
        }
    }
}

/// Records `tip` as the one last seen of `parent`; whether it differs from the one before.
fn note_tip(
    seen: &RefCell<Vec<(ParentRef, Option<Sha>)>>,
    parent: &ParentRef,
    tip: Option<Sha>,
) -> bool {
    let mut seen = seen.borrow_mut();
    match seen.iter_mut().find(|(known, _)| known == parent) {
        Some((_, last)) => std::mem::replace(last, tip.clone()) != tip,
        None => {
            seen.push((parent.clone(), tip));
            false
        }
    }
}

impl ParentSource for PushedBranch {
    fn tip(&self, parent: &ParentRef, cx: &mut App) -> Task<Result<Option<Sha>>> {
        let fetched = (self.fetch)(parent, cx);
        let seen = self.seen.clone();
        let parent = parent.clone();
        cx.spawn(async move |_| {
            let tip = fetched.await?;
            note_tip(&seen, &parent, tip.clone());
            Ok(tip)
        })
    }

    fn changed(
        &self,
        _repositories: &BTreeSet<PathBuf>,
        wake: Rc<dyn Fn(&mut App)>,
        cx: &mut App,
    ) -> Subscription {
        let fetch = self.fetch.clone();
        let seen = self.seen.clone();
        let interval = self.interval;
        let task = cx.spawn(async move |cx| {
            loop {
                cx.background_executor().timer(interval).await;
                let parents: Vec<ParentRef> = seen
                    .borrow()
                    .iter()
                    .map(|(parent, _)| parent.clone())
                    .collect();
                let mut moved = false;
                for parent in parents {
                    let fetched = cx.update(|cx| fetch(&parent, cx));
                    match fetched.await {
                        Ok(tip) => moved |= note_tip(&seen, &parent, tip),
                        Err(error) => {
                            log::warn!(
                                "lanes: fetching the parent's branch {}: {error:#}",
                                parent.branch
                            );
                        }
                    }
                }
                if moved {
                    cx.update(|cx| wake(cx));
                }
            }
        });
        Subscription::new(move || drop(task))
    }
}

/// How `parent` changed in the work tree `tree`: cancelled (its status), split (it holds
/// subtasks now), or halted, when `run_halted` says the active run of the task is halted or
/// `owner_halted` says the owner of its top-level task is. The top-level task is the one right
/// under a project's top group (the owner records are keyed by it), or the root of a one-off.
/// `None` when `tree` does not know `parent` or it did not change.
pub(crate) fn parent_change_in(
    tree: &bongos_work_model::store::WorkTree,
    parent: &TaskId,
    run_halted: &dyn Fn(&str) -> bool,
    owner_halted: &dyn Fn(&TaskId) -> bool,
) -> Option<ParentChange> {
    let task = tree.task_by_id(&parent.0)?;
    if task
        .file
        .as_ref()
        .is_some_and(|file| file.status == bongos_work_model::Status::Cancelled)
    {
        return Some(ParentChange::Cancelled);
    }
    if !task.children.is_empty() {
        return Some(ParentChange::Split);
    }
    let project_top = |id: &str| {
        tree.projects
            .iter()
            .any(|project| project.task.id() == Some(id))
    };
    let mut top = parent.0.clone();
    while let Some(id) = tree.parent_of(&top).and_then(|task| task.id())
        && !project_top(id)
    {
        top = id.to_string();
    }
    (run_halted(&parent.0) || owner_halted(&TaskId::new(top))).then_some(ParentChange::Halted)
}

/// The places and runs of a dispatcher's project: the work tree for the branches, the host for
/// the repositories, the run engine for the runs.
pub(crate) struct EnginePlaces {
    pub(crate) parts: LanesParts,
}

impl ChildPlaces for EnginePlaces {
    fn place(&self, record: &WorkAheadRecord, cx: &App) -> Option<Place> {
        let tree = bongos_work_engine::WorkStore::global(cx)?
            .read(cx)
            .snapshot()?;
        let child = tree.task_by_id(&record.child.0)?.file.clone()?;
        let parent = tree.task_by_id(&record.parent.0)?.file.clone()?;
        let child_branch = child.branch.clone()?;
        let parent_branch = parent.branch.clone()?;
        let repository = |file: &bongos_work_model::TaskFile| {
            let name = file
                .repositories
                .first()
                .cloned()
                .or(file.repository.clone());
            self.parts.host.project_repository(name.as_deref(), cx)
        };
        let child_repository = repository(&child)?;
        let parent_repository = repository(&parent).unwrap_or_else(|| child_repository.clone());
        Some(Place {
            repository: child_repository,
            child_branch,
            parent: ParentRef {
                task: record.parent.clone(),
                repository: parent_repository,
                branch: parent_branch,
            },
        })
    }

    fn phase(&self, record: &WorkAheadRecord, _cx: &App) -> RunPhase {
        let (Some(_), Some(run)) = (&record.lane, &record.run_id) else {
            return RunPhase::Idle;
        };
        let engine = &self.parts.engine;
        if !engine
            .run_status(run)
            .is_some_and(|status| status.is_active())
        {
            return RunPhase::Idle;
        }
        let Some(work) = engine.run_worktree(run) else {
            return RunPhase::Starting;
        };
        let attempt_dir = engine.attempt_dir(run);
        match engine.running_tries(run).into_iter().next() {
            Some(try_dir) => RunPhase::MidNode {
                run: run.clone(),
                worktree: work.worktree,
                branch: work.run_branch,
                attempt_dir,
                try_dir,
            },
            None => RunPhase::Boundary {
                run: run.clone(),
                worktree: work.worktree,
                branch: work.run_branch,
                attempt_dir,
            },
        }
    }

    fn halt(&self, run: &str, reason: &str, cx: &mut App) -> Result<(), String> {
        log::warn!("lanes: halting run {run}: {reason}");
        self.parts.engine.halt_run(run, cx)
    }

    fn pause(&self, run: &str, cx: &mut App) -> Result<(), String> {
        log::info!("lanes: pausing run {run}: its work-ahead parent changed");
        self.parts.engine.pause_run(run, cx)
    }

    fn parent_change(&self, record: &WorkAheadRecord, cx: &App) -> Option<ParentChange> {
        let tree = bongos_work_engine::WorkStore::global(cx)?
            .read(cx)
            .snapshot()?;
        let engine = &self.parts.engine;
        let owners = self
            .parts
            .writer
            .read(crate::store::read_state)
            .map(|state| state.owners)
            .unwrap_or_default();
        parent_change_in(
            &tree,
            &record.parent,
            &|task| {
                engine
                    .active_run_of_task(task)
                    .is_some_and(|run| engine.run_status(&run) == Some(RunStatus::Halted))
            },
            &|top| {
                owners
                    .get(top)
                    .is_some_and(|owner| owner.state == OwnerState::Halted)
            },
        )
    }

    fn rerun_after_merge(&self, child: &TaskId, reason: &str, cx: &mut App) {
        if let Some(engine) = bongos_checks::ChecksEngine::global(cx) {
            engine.update(cx, |engine, cx| {
                engine.refresh_current(&child.0, cx).detach()
            });
        }
        let Some(store) = bongos_work_engine::WorkStore::global(cx) else {
            return;
        };
        let id = child.0.clone();
        let reason = reason.to_string();
        let ctx = bongos_work_model::commands::Context::new(
            crate::dispatch_job::HISTORY_BY,
            bongos_work_model::now(),
        );
        let write = store.update(cx, |store, cx| {
            store.write(
                ctx,
                move |tree, ctx| {
                    bongos_work_model::commands::todo_reopen_review(tree, ctx, &id, &reason)
                },
                cx,
            )
        });
        cx.background_spawn(async move {
            // A task with no review that ran refuses: nothing to reopen.
            if let Err(error) = write.await {
                log::debug!("lanes: not reopening the review after a forward merge: {error:#}");
            }
        })
        .detach();
    }

    fn landing_place(&self, record: &WorkAheadRecord, cx: &App) -> Option<Place> {
        let tree = bongos_work_engine::WorkStore::global(cx)?
            .read(cx)
            .snapshot()?;
        let parent = tree.task_by_id(&record.parent.0)?;
        if bongos_work_model::derive::state(parent, &tree) != bongos_work_model::derive::State::Done
        {
            return None;
        }
        let child_task = tree.task_by_id(&record.child.0)?;
        let child = child_task.file.clone()?;
        let name = child
            .repositories
            .first()
            .cloned()
            .or(child.repository.clone());
        let repository = self.parts.host.project_repository(name.as_deref(), cx)?;
        // A leaf of a branch-owning group lands on the group's branch, else on the default branch.
        let group = <bongos_work_engine::group_settings::TaskGroupsSettings as settings::Settings>::try_get(cx)
            .is_some_and(|groups| groups.branches)
            .then(|| bongos_work_model::groups::branch_group_of(child_task, &tree))
            .flatten()
            .and_then(|group| group.file.as_ref()?.group_branch.as_ref())
            .filter(|declared| {
                declared
                    .repository
                    .as_deref()
                    .is_none_or(|named| Some(named) == name.as_deref())
            })
            .map(|declared| declared.name.clone());
        let branch = group.unwrap_or_else(|| default_branch(&repository));
        Some(Place {
            child_branch: child.branch?,
            parent: ParentRef {
                task: record.parent.clone(),
                repository: repository.clone(),
                branch,
            },
            repository,
        })
    }

    fn land(&self, child: &TaskId, base: &str, cx: &mut App) -> Result<(), String> {
        let store = bongos_work_engine::WorkStore::global(cx).ok_or("no work store")?;
        let pull_request = store
            .read(cx)
            .snapshot()
            .and_then(|tree| tree.task_by_id(&child.0)?.file.clone())
            .and_then(|file| {
                let result = file.result?;
                matches!(
                    result.state,
                    Some(
                        bongos_work_model::ResultState::Open
                            | bongos_work_model::ResultState::Approved
                    )
                )
                .then_some(result.url)
                .flatten()
            })
            .and_then(|url| bongos_work_engine::worktrees_engine::pull_request(&url));
        let id = child.0.clone();
        let target = base.to_string();
        let ctx = bongos_work_model::commands::Context::new(
            crate::dispatch_job::HISTORY_BY,
            bongos_work_model::now(),
        );
        let write = store.update(cx, |store, cx| {
            store.write(
                ctx,
                move |tree, ctx| {
                    bongos_work_model::commands::work_ahead_landed(tree, ctx, &id, &target)
                },
                cx,
            )
        });
        let target = base.to_string();
        cx.background_spawn(async move {
            if let Err(error) = write.await {
                log::warn!(
                    "lanes: recording that the parent of a work-ahead leaf landed: {error:#}"
                );
            }
            if let Some((github, number)) = pull_request
                && let Some(repo) = bongos_forge::RepoRef::parse(&github)
            {
                let forge = bongos_forge::GhForge::new();
                let options = bongos_forge::CallOptions::default();
                if let Err(error) =
                    bongos_forge::Forge::pr_set_base(&forge, &options, &repo, number, &target)
                {
                    log::warn!("lanes: retargeting pull request {number} to {target}: {error}");
                }
            }
        })
        .detach();
        Ok(())
    }

    fn restore_hook(&self, run: &str, _cx: &mut App) {
        let Ok(program) = std::env::current_exe() else {
            return;
        };
        self.parts.engine.restore_work_ahead_hook(
            run,
            bongos_workflow::runner_claude::WorkAheadHook { program },
        );
    }
}

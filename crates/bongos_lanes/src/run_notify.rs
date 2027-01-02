//! One desktop notification when a workflow run ends: "Run finished" for a run that succeeded and
//! "Run failed" for one that failed, with the task's title as the body. The process that holds the
//! project's writer (a window, or the engine host) observes the workflow engine and hands the
//! notification to `bongos_notify` as a `Runs` event, which decides it against the `notifications`
//! settings (the master switch and the runs switch are off by default).
//!
//! An engine event names no previous state and fires on any status or gate change, so
//! [`RunNotifier`] remembers the last status it saw of each run (the newest 1024 runs). It sends
//! only on a change from a state that is not over into succeeded or failed; the runs the engine
//! held when it loaded are recorded as they were, so announcing them again sends nothing. A run
//! cancelled sends nothing. The status is recorded even when the send does not happen, so a run
//! never notifies twice.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use bongos_notify::{Event, Source, Target};
use bongos_work_engine::WorkStore;
use bongos_workflow::{RunId, RunStatus, WorkflowEngine, WorkflowEvent};
use gpui::App;

use crate::gate_notify::sole_writer;

/// How many runs the notifier remembers; the oldest seen is forgotten first.
const MAX_RUNS: usize = 1024;

/// The last status seen of each run, bounded.
#[derive(Default)]
pub(crate) struct RunNotifier {
    last_seen: HashMap<RunId, RunStatus>,
    order: VecDeque<RunId>,
    /// The bound, raised past [`MAX_RUNS`] when the engine held more runs than that at load, so
    /// no baselined run is forgotten and announced again as new.
    cap: usize,
    baselined: bool,
}

fn is_over(status: RunStatus) -> bool {
    matches!(
        status,
        RunStatus::Succeeded | RunStatus::Failed | RunStatus::Cancelled
    )
}

impl RunNotifier {
    fn record(&mut self, run: &str, status: RunStatus) {
        if self.last_seen.insert(run.to_string(), status).is_none() {
            self.order.push_back(run.to_string());
            let cap = self.cap.max(MAX_RUNS);
            while self.order.len() > cap {
                if let Some(oldest) = self.order.pop_front() {
                    self.last_seen.remove(&oldest);
                }
            }
        }
    }

    /// Records the status of each of `runs` the notifier has not seen: the runs the engine holds
    /// after a load or a reload, which announce again and must not notify.
    pub(crate) fn baseline(&mut self, runs: impl IntoIterator<Item = (RunId, RunStatus)>) {
        let runs: Vec<_> = runs.into_iter().collect();
        self.cap = self
            .cap
            .max(MAX_RUNS)
            .max(self.last_seen.len() + runs.len());
        for (run, status) in runs {
            if !self.last_seen.contains_key(&run) {
                self.record(&run, status);
            }
        }
        self.baselined = true;
    }

    /// Handles one engine event. The first one baselines every run `held` returns (the load
    /// batch) except this event's own run; `held` is not called afterwards. The own run is
    /// recorded at the status the event carries, and sends nothing when that status is over and
    /// the run was in the batch. A run whose first event is still running therefore notifies when
    /// it fails later, even if the engine already holds it as failed.
    pub(crate) fn observe(
        &mut self,
        held: impl FnOnce() -> Vec<(RunId, RunStatus)>,
        run: &str,
        status: RunStatus,
        title: impl FnOnce() -> String,
    ) -> Option<Event> {
        if !self.baselined {
            let mut in_batch = false;
            let others: Vec<_> = held()
                .into_iter()
                .filter(|(id, _)| {
                    let own = id == run;
                    in_batch |= own;
                    !own
                })
                .collect();
            self.cap = self.cap.max(others.len() + 1);
            self.baseline(others);
            if in_batch && is_over(status) && !self.last_seen.contains_key(run) {
                self.record(run, status);
                return None;
            }
        }
        self.changed(run, status, title)
    }

    /// Records `status` for `run` and returns the event to send when the run just finished or
    /// failed. A run never seen counts as not over.
    pub(crate) fn changed(
        &mut self,
        run: &str,
        status: RunStatus,
        title: impl FnOnce() -> String,
    ) -> Option<Event> {
        let previous = self.last_seen.get(run).copied();
        self.record(run, status);
        if previous.is_some_and(is_over) || previous == Some(status) {
            return None;
        }
        let headline = match status {
            RunStatus::Succeeded => "Run finished",
            RunStatus::Failed => "Run failed",
            _ => return None,
        };
        Some(Event {
            source: Source::Runs,
            kind: None,
            title: headline.to_string(),
            body: title(),
            target: Some(Target::Run(run.to_string())),
            key: bongos_notify::run_key(run, status == RunStatus::Failed),
        })
    }
}

/// Hands `event` to `bongos_notify` when this process holds the writer and the `Runs` source is on.
/// Returns whether it was handed on.
fn deliver(event: Option<Event>, holds_writer: bool, cx: &mut App) -> bool {
    let Some(event) = event else {
        return false;
    };
    if !holds_writer || !bongos_notify::enabled(Source::Runs, cx) {
        return false;
    }
    bongos_notify::notify(event, cx);
    true
}

/// The body of the notification of a run of `task_id`: the task's title (the first line of its
/// goal), else its id.
fn task_title(task_id: &str, cx: &App) -> String {
    WorkStore::global(cx)
        .and_then(|store| store.read(cx).snapshot())
        .and_then(|tree| {
            let goal = &tree.task_by_id(task_id)?.file.as_ref()?.goal;
            goal.lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| task_id.to_string())
}

/// The status of every run the engine holds.
fn held_runs(engine: &WorkflowEngine) -> Vec<(RunId, RunStatus)> {
    engine.read(|view| {
        view.all_runs()
            .into_iter()
            .filter_map(|run| {
                let status = view.status(&run)?;
                Some((run, status))
            })
            .collect()
    })
}

/// Starts notifying the ends of runs in this process. The engine loads its runs lazily and hands
/// them to the observer as one batch, so the first event baselines every run the engine holds,
/// the event's own included. Later events record only their own run; a run not seen counts as not
/// over. The engine has no load or reload event: a reload (a handover only) announces runs again,
/// and those already seen are in `last_seen`, so nothing is sent twice.
pub(crate) fn init(cx: &mut App) {
    let notifier = Rc::new(RefCell::new(RunNotifier::default()));
    WorkflowEngine::observe(cx, move |event, cx| {
        let WorkflowEvent::Changed {
            run,
            task_id,
            state,
        } = event;
        let mut notifier = notifier.borrow_mut();
        let held = || {
            cx.try_global::<WorkflowEngine>()
                .map(held_runs)
                .unwrap_or_default()
        };
        let holds_writer = sole_writer(cx).is_some();
        let event = notifier.observe(held, run, *state, || task_title(task_id, cx));
        deliver(event, holds_writer, cx);
    });
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use bongos_notify::NotificationSettings;
    use bongos_notify_model::{BURST_WINDOW, FakeClock, FakeSink, Policy};
    use gpui::TestAppContext;
    use settings::{Settings as _, SettingsStore};

    use super::*;

    struct Harness {
        clock: FakeClock,
        sink: FakeSink,
        notifier: RunNotifier,
    }

    impl Harness {
        fn new(cx: &mut TestAppContext) -> Self {
            let clock = FakeClock::new();
            let sink = FakeSink::new();
            cx.update(|cx| {
                if !cx.has_global::<SettingsStore>() {
                    let store = SettingsStore::test(cx);
                    cx.set_global(store);
                }
                let policy = Policy {
                    enabled: true,
                    runs: true,
                    ..Policy::default()
                };
                NotificationSettings::override_global(NotificationSettings { policy }, cx);
                bongos_notify::init_with(Arc::new(clock.clone()), Arc::new(sink.clone()), cx);
            });
            Self {
                clock,
                sink,
                notifier: RunNotifier::default(),
            }
        }

        fn event(&mut self, run: &str, status: RunStatus, writer: bool, cx: &mut TestAppContext) {
            let notifier = &mut self.notifier;
            cx.update(|cx| {
                let event = notifier.changed(run, status, || "Ship usage".to_string());
                deliver(event, writer, cx);
            });
        }

        fn delivered(&self, cx: &mut TestAppContext) -> Vec<(String, String)> {
            self.clock.advance(BURST_WINDOW);
            cx.executor().advance_clock(BURST_WINDOW);
            cx.run_until_parked();
            self.sink
                .delivered()
                .iter()
                .map(|n| (n.title().to_string(), n.body().to_string()))
                .collect()
        }
    }

    fn one(title: &str) -> Vec<(String, String)> {
        vec![(title.to_string(), "Ship usage".to_string())]
    }

    #[gpui::test]
    fn running_then_failed_sends_run_failed(cx: &mut TestAppContext) {
        let mut h = Harness::new(cx);
        h.event("r1", RunStatus::Running, true, cx);
        h.event("r1", RunStatus::Failed, true, cx);
        assert_eq!(h.delivered(cx), one("Run failed"));
    }

    #[gpui::test]
    fn running_then_succeeded_sends_run_finished(cx: &mut TestAppContext) {
        let mut h = Harness::new(cx);
        h.event("r1", RunStatus::Running, true, cx);
        h.event("r1", RunStatus::Succeeded, true, cx);
        assert_eq!(h.delivered(cx), one("Run finished"));
    }

    #[gpui::test]
    fn runs_over_at_load_send_nothing(cx: &mut TestAppContext) {
        let mut h = Harness::new(cx);
        h.notifier.baseline([
            ("a".to_string(), RunStatus::Succeeded),
            ("b".to_string(), RunStatus::Failed),
        ]);
        h.event("a", RunStatus::Succeeded, true, cx);
        h.event("b", RunStatus::Failed, true, cx);
        assert!(h.delivered(cx).is_empty());
    }

    fn t() -> String {
        "Ship usage".to_string()
    }

    #[test]
    fn a_load_batch_after_an_empty_engine_is_the_baseline() {
        let mut n = RunNotifier::default();
        let batch = vec![
            ("a".to_string(), RunStatus::Succeeded),
            ("b".to_string(), RunStatus::Failed),
        ];
        assert!(
            n.observe(|| batch.clone(), "a", RunStatus::Succeeded, t)
                .is_none()
        );
        assert!(n.observe(|| batch, "b", RunStatus::Failed, t).is_none());
    }

    #[test]
    fn a_new_run_failing_first_sends_even_after_another_runs_event() {
        let mut n = RunNotifier::default();
        let load = vec![("a".to_string(), RunStatus::Succeeded)];
        assert!(n.observe(|| load, "a", RunStatus::Succeeded, t).is_none());
        let held = vec![
            ("a".to_string(), RunStatus::Succeeded),
            ("b".to_string(), RunStatus::Failed),
        ];
        assert!(
            n.observe(|| held.clone(), "a", RunStatus::Succeeded, t)
                .is_none()
        );
        let sent = n.observe(|| held, "b", RunStatus::Failed, t);
        assert_eq!(sent.map(|e| e.title), Some("Run failed".to_string()));
    }

    #[test]
    fn a_reload_announcing_seen_runs_sends_nothing() {
        let mut n = RunNotifier::default();
        let load = vec![("a".to_string(), RunStatus::Failed)];
        assert!(n.observe(|| load, "a", RunStatus::Failed, t).is_none());
        assert!(
            n.observe(|| panic!("read once"), "a", RunStatus::Failed, t)
                .is_none()
        );
        assert!(
            n.observe(|| panic!("read once"), "a", RunStatus::Failed, t)
                .is_none()
        );
    }

    #[test]
    fn a_run_seen_running_first_notifies_when_it_fails_though_held_as_failed() {
        let mut n = RunNotifier::default();
        let held = || {
            vec![
                ("old".to_string(), RunStatus::Succeeded),
                ("x".to_string(), RunStatus::Failed),
            ]
        };
        assert!(n.observe(held, "x", RunStatus::Running, t).is_none());
        let sent = n.observe(|| panic!("read once"), "x", RunStatus::Failed, t);
        assert_eq!(sent.map(|e| e.title), Some("Run failed".to_string()));
    }

    #[gpui::test]
    fn a_run_started_after_load_that_fails_first_sends(cx: &mut TestAppContext) {
        let mut h = Harness::new(cx);
        h.notifier
            .baseline([("a".to_string(), RunStatus::Succeeded)]);
        h.event("new", RunStatus::Failed, true, cx);
        assert_eq!(h.delivered(cx), one("Run failed"));
    }

    #[gpui::test]
    fn a_repeat_or_a_gate_only_change_sends_once(cx: &mut TestAppContext) {
        let mut h = Harness::new(cx);
        h.event("r1", RunStatus::Running, true, cx);
        h.event("r1", RunStatus::WaitingOnYou, true, cx);
        h.event("r1", RunStatus::WaitingOnYou, true, cx);
        h.event("r1", RunStatus::Succeeded, true, cx);
        h.event("r1", RunStatus::Succeeded, true, cx);
        assert_eq!(h.delivered(cx), one("Run finished"));
    }

    #[gpui::test]
    fn cancelled_sends_nothing(cx: &mut TestAppContext) {
        let mut h = Harness::new(cx);
        h.event("r1", RunStatus::Running, true, cx);
        h.event("r1", RunStatus::Cancelled, true, cx);
        assert!(h.delivered(cx).is_empty());
    }

    #[gpui::test]
    fn a_process_without_the_writer_sends_nothing(cx: &mut TestAppContext) {
        let mut h = Harness::new(cx);
        h.event("r1", RunStatus::Running, false, cx);
        h.event("r1", RunStatus::Failed, false, cx);
        h.event("r1", RunStatus::Failed, true, cx);
        assert!(h.delivered(cx).is_empty());
    }

    #[test]
    fn the_run_key_matches_the_inbox_key_for_the_same_outcome() {
        let mut notifier = RunNotifier::default();
        let done = notifier.changed("r1", RunStatus::Succeeded, || "t".to_string());
        assert_eq!(done.map(|e| e.key), Some("run:r1:finished".to_string()));
        let failed = notifier.changed("r2", RunStatus::Failed, || "t".to_string());
        assert_eq!(failed.map(|e| e.key), Some("run:r2:failed".to_string()));
    }

    #[test]
    fn more_than_1024_held_runs_all_stay_baselined() {
        let mut notifier = RunNotifier::default();
        let held: Vec<_> = (0..1030)
            .map(|i| (format!("r{i}"), RunStatus::Failed))
            .collect();
        let sent = notifier.observe(
            || held.clone(),
            "r1029",
            RunStatus::Failed,
            || "title".to_string(),
        );
        assert!(sent.is_none());
        for i in 0..1029 {
            let run = format!("r{i}");
            assert!(
                notifier
                    .changed(&run, RunStatus::Failed, || "title".to_string())
                    .is_none(),
                "{run} notified"
            );
        }
    }

    #[test]
    fn a_reload_batch_with_a_failed_run_sends_nothing_for_it_later() {
        let mut notifier = RunNotifier::default();
        let held = vec![
            ("a".to_string(), RunStatus::Running),
            ("c".to_string(), RunStatus::Failed),
        ];
        let first = notifier.observe(|| held, "a", RunStatus::Running, || "t".to_string());
        assert!(first.is_none());
        assert!(
            notifier
                .changed("c", RunStatus::Failed, || "t".to_string())
                .is_none()
        );
    }

    #[test]
    fn only_the_newest_1024_runs_are_remembered() {
        let mut notifier = RunNotifier::default();
        for i in 0..MAX_RUNS + 5 {
            notifier.record(&format!("r{i}"), RunStatus::Succeeded);
        }
        assert_eq!(notifier.last_seen.len(), MAX_RUNS);
        assert!(!notifier.last_seen.contains_key("r0"));
        assert!(notifier.last_seen.contains_key("r1028"));
    }
}

//! Trigger firings over a real state store in a temporary directory and a fake run engine that
//! keeps each run's status (the test changes it) and refuses as the run engine does: at a
//! workflow's instance limit (a failed run that is not closed still counts) and for a task with
//! an active run. The clock is the test's, pinned and moved by offsets; nothing sleeps.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use bongos_lanes::{JobEngine, RunEnd};
use bongos_project_repo::StateWriter;
use bongos_workflow::WorkflowEvent;
use bongos_workflow::lifecycle::RefusalKind;
use bongos_workflow::{Refusal, RunId, RunStatus, RunTree, StartRequest, StartSubject};
use bongos_workflow_model::record::StartedBy;
use bongos_workflow_model::{InputValue, RunOrigin, UnattendedChoice, UnattendedSource};
use chrono::{DateTime, FixedOffset, TimeZone as _, Utc};
use futures::channel::mpsc::UnboundedReceiver;
use futures::channel::oneshot;
use gpui::{App, Task, TestAppContext};
use tempfile::TempDir;

use crate::broker_tests::location;
use crate::store_test_support::writer;
use crate::triggers::{FiringMarker, TRIGGERS_NAMESPACE, put_record};
use crate::{
    FIRING_IN_PROGRESS, FireOutcome, Firing, FiringKind, FiringResult, InFlightStarts,
    TriggerEvent, TriggerEvents, TriggerHost, TriggerLimits, TriggerRecord, Triggers,
    TriggersCommand, TriggersParts, Zone, read_trigger,
};

/// The pinned clock's origin, a midnight in UTC (the zone the tests read `at` times in). Every
/// time of a test is an offset from it.
pub(crate) fn base() -> DateTime<Utc> {
    Utc.timestamp_opt(1_772_323_200, 0).unwrap()
}

pub(crate) fn minutes(count: i64) -> chrono::Duration {
    chrono::Duration::minutes(count)
}

pub(crate) fn hours(count: i64) -> chrono::Duration {
    chrono::Duration::hours(count)
}

pub(crate) fn days(count: i64) -> chrono::Duration {
    chrono::Duration::days(count)
}

pub(crate) fn utc_zone() -> Zone {
    Zone::Fixed(FixedOffset::east_opt(0).unwrap())
}

/// A `triggers/triggers.toml` of `entries`.
pub(crate) fn file(entries: &[String]) -> String {
    format!("schema = 1\n{}", entries.concat())
}

/// One `[[trigger]]` entry.
pub(crate) fn entry(name: &str, on: &str, action: &str, extra: &str) -> String {
    format!("[[trigger]]\nname = \"{name}\"\non = {on}\naction = {action}\n{extra}\n")
}

/// A timer at 03:00 every day that runs `check` on the project with no tree.
pub(crate) fn nightly(extra: &str) -> String {
    entry(
        "nightly",
        "{ timer = { at = [\"03:00\"] } }",
        "{ workflow = \"check\" }",
        extra,
    )
}

/// The run engine of the trigger tests.
#[derive(Default)]
pub(crate) struct RunEngine {
    requests: RefCell<Vec<StartRequest>>,
    /// By run: its workflow, its task and its status.
    runs: RefCell<BTreeMap<String, (String, Option<String>, RunStatus)>>,
    /// The `instances` of each workflow; a workflow not listed is unlimited.
    pub(crate) limits: RefCell<BTreeMap<String, u32>>,
    /// The next start is refused with this.
    pub(crate) refuse: RefCell<Option<Refusal>>,
    /// The next cancel fails with this, leaving the run as it is.
    pub(crate) refuse_cancel: RefCell<Option<String>>,
    /// How the next starts return, in order ([`RunEngine::hold_next_start`]): held, or at once
    /// (`None`). With none left a start returns at once.
    held: RefCell<std::collections::VecDeque<Option<oneshot::Receiver<Option<Refusal>>>>>,
    /// The failure of each run that ended failed.
    failures: RefCell<BTreeMap<String, String>>,
    /// The failing test lines of each run.
    tests: RefCell<BTreeMap<String, Vec<String>>>,
    /// The reason a cancel of each run named.
    cancel_reasons: RefCell<BTreeMap<String, bongos_workflow_model::FailureReason>>,
    /// Who observes the runs' changes.
    observers: RefCell<Vec<Rc<dyn Fn(&WorkflowEvent, &mut App)>>>,
}

/// Ends a held start: `None` returns its run, a refusal fails it. Never sent (and kept), the
/// start hangs.
pub(crate) type HeldStart = oneshot::Sender<Option<Refusal>>;

impl RunEngine {
    /// Every start asked for, in order, refused ones too.
    pub(crate) fn requests(&self) -> Vec<StartRequest> {
        self.requests.borrow().clone()
    }

    /// The runs that started.
    pub(crate) fn started(&self) -> Vec<String> {
        self.runs.borrow().keys().cloned().collect()
    }

    /// Records run `run` of `workflow` as the engine's own start would, without a request: a
    /// start whose `run.toml` was written before its writer died.
    pub(crate) fn insert_run(&self, run: &str, workflow: &str, status: RunStatus) {
        self.runs
            .borrow_mut()
            .insert(run.to_string(), (workflow.to_string(), None, status));
    }

    /// Sets the failing test lines run `run` reports.
    pub(crate) fn set_failing_tests(&self, run: &str, lines: Vec<String>) {
        self.tests.borrow_mut().insert(run.to_string(), lines);
    }

    /// Cancels run `run` naming `reason` (or none, a person's cancel) and tells the observers.
    pub(crate) fn cancel_naming(
        &self,
        run: &str,
        reason: Option<bongos_workflow_model::FailureReason>,
        cx: &mut App,
    ) {
        if let Some(reason) = reason {
            self.cancel_reasons
                .borrow_mut()
                .insert(run.to_string(), reason);
        }
        self.change(run, RunStatus::Cancelled, cx);
    }

    pub(crate) fn set(&self, run: &str, status: RunStatus) {
        if let Some(entry) = self.runs.borrow_mut().get_mut(run) {
            entry.2 = status;
        }
    }

    /// Sets run `run`'s status to `state` and tells the observers, as the engine does; a failed
    /// run fails with `failure`.
    pub(crate) fn change(&self, run: &str, state: RunStatus, cx: &mut App) {
        self.set(run, state);
        if state == RunStatus::Failed {
            self.failures
                .borrow_mut()
                .insert(run.to_string(), "step failed: exit 1".to_string());
        }
        let observers = self.observers.borrow().clone();
        let event = WorkflowEvent::Changed {
            run: run.to_string(),
            task_id: String::new(),
            state,
        };
        for observer in observers {
            observer(&event, cx);
        }
    }

    /// Holds the next start in its call: its run is recorded at once (its `run.toml` written),
    /// and the call returns only once the test ends it on the sender.
    pub(crate) fn hold_next_start(&self) -> HeldStart {
        let (end, held) = oneshot::channel();
        self.held.borrow_mut().push_back(Some(held));
        end
    }

    /// The next start, after those held or passed before it, returns at once.
    pub(crate) fn pass_next_start(&self) {
        self.held.borrow_mut().push_back(None);
    }
}

impl JobEngine for RunEngine {
    fn start(&self, request: StartRequest, _cx: &mut App) -> Result<RunId, Refusal> {
        self.requests.borrow_mut().push(request.clone());
        if let Some(refusal) = self.refuse.borrow_mut().take() {
            return Err(refusal);
        }
        let workflow = request.workflow.clone().unwrap_or_default();
        let task = request.task_id().map(str::to_string);
        if let Some(task) = &task
            && self
                .runs
                .borrow()
                .values()
                .any(|(_, other, status)| other.as_ref() == Some(task) && status.is_active())
        {
            return Err(Refusal::new(
                RefusalKind::ActiveRun,
                format!("task {task} has an active run"),
                "",
            ));
        }
        if let Some(limit) = self.limits.borrow().get(&workflow).copied() {
            let active = self.active_runs_of(&workflow);
            if active.len() >= limit as usize {
                return Err(Refusal::new(
                    RefusalKind::InstanceLimit,
                    format!(
                        "Workflow '{workflow}' already runs {} of its {limit} allowed in this \
                         project.",
                        active.len()
                    ),
                    "Start it again once a run of it ends.",
                ));
            }
        }
        let run = request.run_id.expect("a trigger reserves its run id");
        self.runs
            .borrow_mut()
            .insert(run.clone(), (workflow, task, RunStatus::Running));
        Ok(run)
    }

    fn start_async(&self, request: StartRequest, cx: &mut App) -> Task<Result<RunId, Refusal>> {
        let held = self.held.borrow_mut().pop_front().flatten();
        let started = self.start(request, cx);
        let Some(held) = held else {
            return Task::ready(started);
        };
        cx.foreground_executor().spawn(async move {
            let run = started?;
            match held.await {
                Ok(None) => Ok(run),
                Ok(Some(refusal)) => Err(refusal),
                Err(_) => futures::future::pending().await,
            }
        })
    }

    fn knows(&self, run: &str) -> bool {
        self.runs.borrow().contains_key(run)
    }

    fn has_record(&self, run: &str, _cx: &App) -> bool {
        self.knows(run)
    }

    fn run_status(&self, run: &str) -> Option<RunStatus> {
        self.runs.borrow().get(run).map(|(_, _, status)| *status)
    }

    fn active_runs_of(&self, workflow: &str) -> Vec<RunId> {
        self.runs
            .borrow()
            .iter()
            .filter(|(_, (name, _, status))| name == workflow && status.is_active())
            .map(|(run, _)| run.clone())
            .collect()
    }

    fn instance_limit(&self, workflow: &str) -> Option<u32> {
        self.limits.borrow().get(workflow).copied()
    }

    fn run_failure(&self, run: &str) -> Option<String> {
        self.failures.borrow().get(run).cloned()
    }

    fn failing_tests(&self, run: &str) -> Vec<String> {
        self.tests.borrow().get(run).cloned().unwrap_or_default()
    }

    fn cancel_reason(&self, run: &str) -> Option<bongos_workflow_model::FailureReason> {
        self.cancel_reasons.borrow().get(run).copied()
    }

    fn run_workflow(&self, run: &str) -> Option<String> {
        self.runs
            .borrow()
            .get(run)
            .map(|(workflow, _, _)| workflow.clone())
    }

    fn observe(&self, f: Box<dyn Fn(&WorkflowEvent, &mut App)>, _cx: &mut App) {
        self.observers.borrow_mut().push(Rc::from(f));
    }

    fn end_dispatcher(&self, _run: &str, _end: RunEnd, _note: &str, _cx: &mut App) {}

    fn cancel_run(&self, run: &str, _cx: &mut App) -> Result<(), String> {
        if let Some(error) = self.refuse_cancel.borrow_mut().take() {
            return Err(error);
        }
        self.set(run, RunStatus::Cancelled);
        Ok(())
    }

    fn interrupted(&self, _run: &str) -> bool {
        false
    }

    fn resume_run(&self, run: &str, _cx: &mut App) -> Result<(), String> {
        Err(format!("run {run} is not interrupted"))
    }

    fn interrupt_run(&self, _run: &str, _cx: &mut App) {}
}

/// The app around the triggers: one repository `app`, and the project's unattended default.
pub(crate) struct TestTriggerHost {
    pub(crate) repo: PathBuf,
    pub(crate) unattended: Cell<bool>,
    /// Each start of the lanes asked for: the project and the start's unattended override.
    pub(crate) lanes_started: RefCell<Vec<(String, Option<bool>)>>,
    /// The lanes refuse to start with this.
    pub(crate) lanes_refusal: RefCell<Option<String>>,
    /// The next start of the lanes answers only when the test sends its result here.
    pub(crate) lanes_hold: RefCell<Option<oneshot::Receiver<Result<(), String>>>>,
    /// What was sent to the writer of the moment, when this process no longer wrote.
    pub(crate) sent: RefCell<Vec<TriggersCommand>>,
    /// Where each declared repository's branch tips are asked for, by repository name.
    pub(crate) push_remotes: RefCell<BTreeMap<String, crate::trigger_push::PushRemote>>,
    /// How many times a push trigger asked for a repository's remote.
    pub(crate) push_asked: Cell<u32>,
    /// The scrub of an item's text this host's app has; none by default, as on the desktop.
    pub(crate) item_scrub: RefCell<Option<Arc<dyn bongos_pools_model::ItemScrub>>>,
}

impl TestTriggerHost {
    /// The app with repository `app` at `repo`, unattended by default, whose lanes start.
    pub(crate) fn new(repo: PathBuf) -> TestTriggerHost {
        TestTriggerHost {
            repo,
            unattended: Cell::new(true),
            lanes_started: RefCell::default(),
            lanes_refusal: RefCell::default(),
            lanes_hold: RefCell::default(),
            sent: RefCell::default(),
            push_remotes: RefCell::default(),
            push_asked: Cell::new(0),
            item_scrub: RefCell::default(),
        }
    }
}

impl TriggerHost for TestTriggerHost {
    fn project_repository(&self, name: Option<&str>, _cx: &App) -> Option<PathBuf> {
        match name {
            None | Some("app") => Some(self.repo.clone()),
            Some(_) => None,
        }
    }

    fn project_unattended(&self, _cx: &App) -> bool {
        self.unattended.get()
    }

    fn item_scrub(&self, _cx: &App) -> Option<Arc<dyn bongos_pools_model::ItemScrub>> {
        self.item_scrub.borrow().clone()
    }

    fn push_remote(&self, repository: &str, _cx: &App) -> Option<crate::trigger_push::PushRemote> {
        self.push_asked.set(self.push_asked.get() + 1);
        self.push_remotes.borrow().get(repository).cloned()
    }

    fn start_lanes(
        &self,
        project: &str,
        unattended: Option<bool>,
        cx: &mut App,
    ) -> Task<Result<(), String>> {
        self.lanes_started
            .borrow_mut()
            .push((project.to_string(), unattended));
        if let Some(held) = self.lanes_hold.borrow_mut().take() {
            return cx
                .foreground_executor()
                .spawn(async move { held.await.unwrap_or(Err("dropped".to_string())) });
        }
        match self.lanes_refusal.borrow().clone() {
            Some(why) => Task::ready(Err(why)),
            None => Task::ready(Ok(())),
        }
    }

    fn send_to_writer(
        &self,
        _project: &str,
        command: TriggersCommand,
        _cx: &mut App,
    ) -> Task<Result<(), String>> {
        self.sent.borrow_mut().push(command);
        Task::ready(Ok(()))
    }
}

/// One project's triggers over a store in a temporary directory, the fake engine and the
/// test's clock.
pub(crate) struct Bench {
    root: TempDir,
    pub(crate) writer: Arc<StateWriter>,
    pub(crate) engine: Rc<RunEngine>,
    pub(crate) host: Rc<TestTriggerHost>,
    pub(crate) now: Rc<Cell<DateTime<Utc>>>,
    pub(crate) triggers: Triggers,
    pub(crate) heard: UnboundedReceiver<TriggerEvent>,
}

impl Bench {
    pub(crate) fn new(project: &str, text: &str, cx: &mut TestAppContext) -> Bench {
        Bench::with_profile(project, text, None, cx)
    }

    /// A bench whose machine profile is `profile`.
    pub(crate) fn with_profile(
        project: &str,
        text: &str,
        profile: Option<Rc<dyn crate::PoolsProfileSource>>,
        cx: &mut TestAppContext,
    ) -> Bench {
        let root = TempDir::new().unwrap();
        let writer = writer(&location(root.path(), project));
        let engine = Rc::new(RunEngine::default());
        let host = Rc::new(TestTriggerHost::new(root.path().join("app")));
        let now = Rc::new(Cell::new(base()));
        let clock = now.clone();
        let events = TriggerEvents::default();
        let heard = events.subscribe();
        let triggers = cx.update(|cx| {
            Triggers::new(TriggersParts {
                project: project.to_string(),
                writer: Arc::downgrade(&writer),
                engine: engine.clone(),
                host: host.clone(),
                profile,
                clock: Rc::new(move || clock.get()),
                zone: utc_zone(),
                limits: TriggerLimits::default(),
                starts: InFlightStarts::default(),
                events,
                foreground: cx.foreground_executor().clone(),
                background: cx.background_executor().clone(),
            })
        });
        triggers.set_text(text);
        Bench {
            root,
            writer,
            engine,
            host,
            now,
            triggers,
            heard,
        }
    }

    pub(crate) fn root(&self) -> &std::path::Path {
        self.root.path()
    }

    /// Sets the clock to `offset` after the origin.
    pub(crate) fn at(&self, offset: chrono::Duration) {
        self.now.set(base() + offset);
    }

    /// Fires `name` and lets its start finish.
    pub(crate) fn fire(&self, name: &str, firing: Firing, cx: &mut TestAppContext) -> FireOutcome {
        let outcome = cx.update(|cx| self.triggers.fire(name, firing, cx));
        cx.run_until_parked();
        outcome
    }

    /// Sweeps the timers once and lets the starts finish.
    pub(crate) fn sweep(&self, cx: &mut TestAppContext) {
        cx.update(|cx| self.triggers.sweep(cx));
        cx.run_until_parked();
    }

    pub(crate) fn record(&self, name: &str) -> TriggerRecord {
        read_trigger(&self.writer, name)
            .unwrap()
            .unwrap_or_default()
    }

    /// The events heard since the last call.
    pub(crate) fn events(&mut self) -> Vec<TriggerEvent> {
        let mut events = Vec::new();
        while let Ok(event) = self.heard.try_recv() {
            events.push(event);
        }
        events
    }

    /// The last run the trigger reserved.
    pub(crate) fn last_run(&self, name: &str) -> String {
        self.record(name).last_run.expect("a run was reserved")
    }
}

pub(crate) fn slot(offset: chrono::Duration) -> Firing {
    Firing::Scheduled {
        slot: base() + offset,
    }
}

pub(crate) fn manual() -> Firing {
    Firing::Manual {
        by: "kim".to_string(),
    }
}

fn claimed(outcome: FireOutcome) -> String {
    match outcome {
        FireOutcome::Claimed { run } => run,
        other => panic!("not claimed: {other:?}"),
    }
}

fn stamp_of(offset: chrono::Duration) -> Option<String> {
    Some(crate::triggers::stamp(&(base() + offset)))
}

// Scenario: a timer starts its workflow once at its slot; a second scheduled firing of the same
// slot is a duplicate, skipped silently: nothing is written and nothing is told.
#[gpui::test]
fn a_timer_starts_its_workflow_once_at_its_slot(cx: &mut TestAppContext) {
    let mut bench = Bench::new("p", &file(&[nightly("")]), cx);
    bench.at(hours(3));
    bench.sweep(cx);

    let record = bench.record("nightly");
    let run = bench.last_run("nightly");
    assert_eq!(record.last_slot, stamp_of(hours(3)));
    assert_eq!(record.last_fired, stamp_of(hours(3)));
    assert_eq!(
        record.last_result,
        Some(FiringResult::Started { run: run.clone() })
    );
    assert_eq!(record.firing, None);
    assert!(bench.triggers.starts().is_empty());
    let requests = bench.engine.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(
        request.subject,
        StartSubject::Project {
            id: "p".to_string()
        }
    );
    assert_eq!(request.workflow.as_deref(), Some("check"));
    assert_eq!(request.started_by, StartedBy::Trigger);
    assert_eq!(request.run_id.as_deref(), Some(run.as_str()));
    assert!(bongos_workflow_model::record::is_uuid_v7(&run));
    assert_eq!(
        request.tree,
        RunTree::Fresh {
            repo: None,
            base: None,
            merge_into: None
        }
    );
    assert_eq!(
        request.origin,
        Some(RunOrigin {
            trigger: "nightly".to_string(),
            item: None
        })
    );
    assert!(!request.queue);
    assert_eq!(
        bench.events(),
        [TriggerEvent::Fired {
            project: "p".to_string(),
            trigger: "nightly".to_string(),
            run
        }]
    );

    let before = bench.record("nightly");
    assert_eq!(
        bench.fire("nightly", slot(hours(3)), cx),
        FireOutcome::Duplicate
    );
    bench.at(hours(3) + minutes(5));
    bench.sweep(cx);
    assert_eq!(bench.engine.requests().len(), 1);
    assert_eq!(
        bench.record("nightly"),
        before,
        "a duplicate writes nothing"
    );
    assert!(bench.events().is_empty(), "a duplicate is not told");
}

// A failed run is not active at the skip check, so the next slot fires; with `instances = 1`
// the start is refused at the instance limit and recorded skipped with the failed run named,
// never queued.
#[gpui::test]
fn a_failed_run_does_not_stop_the_next_firing(cx: &mut TestAppContext) {
    let mut bench = Bench::new("p", &file(&[nightly("")]), cx);
    bench.at(hours(3));
    bench.sweep(cx);
    let first = bench.last_run("nightly");
    bench.engine.set(&first, RunStatus::Failed);

    bench.at(days(1) + hours(3));
    bench.sweep(cx);
    let second = bench.last_run("nightly");
    assert_ne!(second, first);
    assert_eq!(
        bench.record("nightly").last_result,
        Some(FiringResult::Started {
            run: second.clone()
        })
    );

    bench.engine.set(&second, RunStatus::Failed);
    bench
        .engine
        .limits
        .borrow_mut()
        .insert("check".to_string(), 1);
    bench.events();
    bench.at(days(2) + hours(3));
    bench.sweep(cx);
    let record = bench.record("nightly");
    let third = record.last_run.clone().unwrap();
    let why = format!(
        "instance limit (run {} failed and is not closed)",
        bongos_lanes_model::short_run(&first)
    );
    assert_eq!(
        record.last_result,
        Some(FiringResult::Skipped { why: why.clone() })
    );
    assert_eq!(
        record.last_result.as_ref().unwrap().text(),
        format!("skipped: {why}")
    );
    assert_eq!(record.firing, None);
    assert_eq!(record.last_slot, stamp_of(days(2) + hours(3)));
    assert!(!bench.engine.knows(&third), "the refused start made no run");
    assert_eq!(bench.engine.requests().len(), 3);
    assert!(bench.engine.requests().iter().all(|request| !request.queue));
    assert_eq!(
        bench.events(),
        [TriggerEvent::Skipped {
            project: "p".to_string(),
            trigger: "nightly".to_string(),
            why
        }]
    );
}

// PRD 14: a firing while the trigger's last run is active starts nothing and records why; its
// slot is dealt with.
#[gpui::test]
fn a_firing_while_its_last_run_is_active_is_skipped(cx: &mut TestAppContext) {
    let mut bench = Bench::new("p", &file(&[nightly("")]), cx);
    bench.at(hours(3));
    bench.sweep(cx);
    let run = bench.last_run("nightly");
    for status in [
        RunStatus::Running,
        RunStatus::Halted,
        RunStatus::WaitingOnYou,
    ] {
        bench.engine.set(&run, status);
        bench.events();
        let offset = match status {
            RunStatus::Running => days(1),
            RunStatus::Halted => days(2),
            _ => days(3),
        } + hours(3);
        bench.at(offset);
        bench.sweep(cx);
        let why = format!("run {} still active", bongos_lanes_model::short_run(&run));
        let record = bench.record("nightly");
        assert_eq!(
            record.last_result,
            Some(FiringResult::Skipped { why: why.clone() })
        );
        assert_eq!(
            record.last_result.as_ref().unwrap().text(),
            format!("skipped: run {} still active", &run[..8])
        );
        assert_eq!(record.last_run.as_deref(), Some(run.as_str()));
        assert_eq!(record.last_slot, stamp_of(offset));
        assert_eq!(record.last_fired, stamp_of(hours(3)), "it did not fire");
        assert_eq!(bench.engine.requests().len(), 1);
        assert_eq!(
            bench.events(),
            [TriggerEvent::Skipped {
                project: "p".to_string(),
                trigger: "nightly".to_string(),
                why
            }]
        );
    }
    // Ended or cancelled runs do not block.
    bench.engine.set(&run, RunStatus::Cancelled);
    bench.at(days(4) + hours(3));
    bench.sweep(cx);
    assert_eq!(bench.engine.requests().len(), 2);
}

// PRD 18: a trigger without `unattended` records the project's default with source `Project`;
// `unattended = false` records `false` with source `Trigger`.
#[gpui::test]
fn the_unattended_choice_is_the_triggers_else_the_projects(cx: &mut TestAppContext) {
    let text = file(&[
        nightly(""),
        entry(
            "watched",
            "{ timer = { at = [\"03:00\"] } }",
            "{ workflow = \"check\" }",
            "unattended = false",
        ),
    ]);
    let bench = Bench::new("p", &text, cx);
    bench.host.unattended.set(false);
    bench.at(hours(3));
    bench.sweep(cx);
    let requests = bench.engine.requests();
    let of = |trigger: &str| {
        requests
            .iter()
            .find(|request| request.origin.as_ref().unwrap().trigger == trigger)
            .unwrap()
            .unattended
    };
    assert_eq!(
        of("nightly"),
        Some(UnattendedChoice {
            value: false,
            source: UnattendedSource::Project
        })
    );
    assert_eq!(
        of("watched"),
        Some(UnattendedChoice {
            value: false,
            source: UnattendedSource::Trigger
        })
    );

    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    bench.at(hours(3));
    bench.sweep(cx);
    assert_eq!(
        bench.engine.requests()[0].unattended,
        Some(UnattendedChoice {
            value: true,
            source: UnattendedSource::Project
        })
    );
}

// A manual firing of an `every "6h"` timer writes neither `last_slot` nor `last_fired`, so the
// timer's next slot stays where it was.
#[gpui::test]
fn a_manual_firing_leaves_the_schedule_alone(cx: &mut TestAppContext) {
    let text = file(&[entry(
        "sixhourly",
        "{ timer = { every = \"6h\" } }",
        "{ workflow = \"check\" }",
        "",
    )]);
    let bench = Bench::new("p", &text, cx);
    bench.sweep(cx);
    assert!(
        bench.engine.requests().is_empty(),
        "the first evaluation fires nothing"
    );
    bench.at(hours(6));
    bench.sweep(cx);
    let scheduled = bench.last_run("sixhourly");
    bench.engine.set(&scheduled, RunStatus::Succeeded);
    let before = bench.record("sixhourly");
    assert_eq!(before.last_slot, stamp_of(hours(6)));
    assert_eq!(before.last_fired, stamp_of(hours(6)));

    bench.at(hours(7));
    let run = claimed(bench.fire("sixhourly", manual(), cx));
    let record = bench.record("sixhourly");
    assert_eq!(record.last_slot, before.last_slot);
    assert_eq!(record.last_fired, before.last_fired);
    assert_eq!(record.last_run.as_deref(), Some(run.as_str()));
    assert_eq!(
        record.last_result,
        Some(FiringResult::Started { run: run.clone() })
    );
    let entry = record.history.last().unwrap();
    assert_eq!(entry.firing, FiringKind::Manual);
    assert_eq!(entry.by.as_deref(), Some("kim"));
    assert_eq!(entry.slot, None);

    bench.engine.set(&run, RunStatus::Succeeded);
    bench.at(hours(12));
    bench.sweep(cx);
    assert_eq!(
        bench.record("sixhourly").last_slot,
        stamp_of(hours(12)),
        "the next slot is six hours after the last scheduled one"
    );
    assert_eq!(bench.engine.requests().len(), 3);
}

// With nothing declared nothing fires and nothing is written.
#[gpui::test]
fn with_nothing_declared_nothing_fires(cx: &mut TestAppContext) {
    let bench = Bench::new("p", "", cx);
    bench.at(hours(3));
    bench.sweep(cx);
    assert!(bench.engine.requests().is_empty());
    assert_eq!(read_trigger(&bench.writer, "nightly").unwrap(), None);
    assert!(matches!(
        bench.fire("nightly", manual(), cx),
        FireOutcome::Refused { .. }
    ));
    assert!(bench.engine.requests().is_empty());
}

// A trigger with no record fires its first due slot.
#[gpui::test]
fn a_trigger_with_no_record_fires_its_first_due_slot(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    bench.at(hours(3) + minutes(10));
    bench.sweep(cx);
    assert_eq!(bench.engine.requests().len(), 1);
    assert_eq!(bench.record("nightly").last_slot, stamp_of(hours(3)));
}

// A `firing` marker counts as active: a firing beside it starts nothing ("a firing is in
// progress"), whether the marker is a start still in flight or one a dead writer left.
#[gpui::test]
fn a_firing_marker_counts_as_active(cx: &mut TestAppContext) {
    let mut bench = Bench::new("p", &file(&[nightly("")]), cx);
    let first = cx.update(|cx| bench.triggers.fire("nightly", manual(), cx));
    let second = cx.update(|cx| bench.triggers.fire("nightly", manual(), cx));
    assert!(matches!(first, FireOutcome::Claimed { .. }));
    assert_eq!(
        second,
        FireOutcome::Skipped {
            why: FIRING_IN_PROGRESS.to_string()
        }
    );
    cx.run_until_parked();
    assert_eq!(bench.engine.requests().len(), 1);
    let run = bench.last_run("nightly");
    bench.engine.set(&run, RunStatus::Succeeded);

    bench
        .writer
        .transact(|tx| {
            let mut record = crate::triggers::get_record(tx, "nightly")?.unwrap();
            record.firing = Some(FiringMarker {
                run: "0193dead-0000-7000-8000-000000000000".to_string(),
                since: crate::triggers::stamp(&base()),
                previous_slot: None,
                previous_fired: None,
                key: None,
                pending: None,
                previous_copied: None,
                tip: None,
                previous_tip: None,
            });
            put_record(tx, "nightly", &record)
        })
        .unwrap();
    bench.events();
    bench.at(hours(3));
    bench.sweep(cx);
    assert_eq!(bench.engine.requests().len(), 1);
    let record = bench.record("nightly");
    assert_eq!(
        record.last_result.unwrap().text(),
        "skipped: a firing is in progress"
    );
    assert!(record.firing.is_some(), "the marker is left for its settle");
    assert_eq!(
        bench.events(),
        [TriggerEvent::Skipped {
            project: "p".to_string(),
            trigger: "nightly".to_string(),
            why: FIRING_IN_PROGRESS.to_string()
        }]
    );
}

// A start the run engine refuses for the task's active run is recorded skipped with its reason,
// and never queued; a workflow action on a task starts on that task.
#[gpui::test]
fn a_refused_start_is_recorded_skipped_with_its_reason(cx: &mut TestAppContext) {
    let text = file(&[entry(
        "nightly",
        "{ timer = { at = [\"03:00\"] } }",
        "{ workflow = \"check\", task = \"0193abc\", inputs = { mode = \"literal:full\" } }",
        "",
    )]);
    let bench = Bench::new("p", &text, cx);
    *bench.engine.refuse.borrow_mut() = Some(Refusal::new(
        RefusalKind::ActiveRun,
        "task 0193abc has an active run",
        "",
    ));
    let run = claimed(bench.fire("nightly", manual(), cx));
    let record = bench.record("nightly");
    assert_eq!(
        record.last_result,
        Some(FiringResult::Skipped {
            why: "task 0193abc has an active run".to_string()
        })
    );
    assert_eq!(record.firing, None);
    assert!(!bench.engine.knows(&run));
    let request = &bench.engine.requests()[0];
    assert_eq!(
        request.subject,
        StartSubject::Task {
            id: "0193abc".to_string(),
            todo_index: None
        }
    );
    assert!(!request.queue);
    assert_eq!(
        request.overrides,
        BTreeMap::from([("mode".to_string(), InputValue::Text("full".to_string()))])
    );

    // Any other refusal is a failed firing.
    *bench.engine.refuse.borrow_mut() = Some(Refusal::new(
        RefusalKind::UnknownWorkflow,
        "No workflow check.",
        "",
    ));
    bench.fire("nightly", manual(), cx);
    assert!(matches!(
        bench.record("nightly").last_result,
        Some(FiringResult::Failed { .. })
    ));
}

// A refusal of the run's own state fails the firing with its text, as an I/O refusal does.
#[test]
fn a_runtime_refusal_fails_the_firing() {
    let engine = RunEngine::default();
    for kind in [
        RefusalKind::AlreadyLoaded,
        RefusalKind::Draining,
        RefusalKind::OverCap,
        RefusalKind::NoTry,
        RefusalKind::NotWaiting,
        RefusalKind::Io,
    ] {
        let refusal = Refusal::new(kind, "refused", "");
        assert_eq!(
            crate::triggers::refusal_result(&refusal, &engine, "check"),
            FiringResult::Failed {
                why: "refused".to_string()
            },
            "{kind:?}"
        );
    }
}

// A workflow action with a repo starts on the project with a fresh tree of that repository; one
// naming a repository the project does not have fails with no start.
#[gpui::test]
fn a_repo_action_starts_on_a_fresh_tree_of_its_repository(cx: &mut TestAppContext) {
    let text = file(&[
        entry(
            "build",
            "{ task_done = \"x\" }",
            "{ workflow = \"build\", repo = \"app\", base = \"main\", merge_into = \"release\" }",
            "",
        ),
        entry(
            "lost",
            "{ task_done = \"x\" }",
            "{ workflow = \"build\", repo = \"gone\" }",
            "",
        ),
    ]);
    let bench = Bench::new("p", &text, cx);
    bench.fire(
        "build",
        Firing::Event {
            key: "x/done".to_string(),
        },
        cx,
    );
    assert_eq!(
        bench.engine.requests()[0].tree,
        RunTree::Fresh {
            repo: Some(bench.root().join("app")),
            base: Some("main".to_string()),
            merge_into: Some("release".to_string())
        }
    );
    // The same event key again is a duplicate.
    assert_eq!(
        bench.fire(
            "build",
            Firing::Event {
                key: "x/done".to_string()
            },
            cx
        ),
        FireOutcome::Duplicate
    );

    bench.fire("lost", manual(), cx);
    assert_eq!(bench.engine.requests().len(), 1);
    assert_eq!(
        bench.record("lost").last_result,
        Some(FiringResult::Failed {
            why: "the project has no repository gone".to_string()
        })
    );
    assert_eq!(bench.record("lost").firing, None);
}

// The history keeps the last `triggers.history_limit` firings.
#[gpui::test]
fn the_history_keeps_the_last_firings(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    bench.triggers.set_limits(TriggerLimits {
        history_limit: 3,
        ..TriggerLimits::default()
    });
    let mut runs = Vec::new();
    for _ in 0..5 {
        let run = claimed(bench.fire("nightly", manual(), cx));
        bench.engine.set(&run, RunStatus::Succeeded);
        runs.push(run);
    }
    let history: Vec<Option<String>> = bench
        .record("nightly")
        .history
        .into_iter()
        .map(|entry| entry.run)
        .collect();
    assert_eq!(
        history,
        runs[2..].iter().cloned().map(Some).collect::<Vec<_>>()
    );
}

// A claim that cannot be written leaves nothing half-written and starts nothing.
#[gpui::test]
fn a_failed_claim_writes_nothing(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    let garbage = toml::Value::String("not a record".to_string());
    bench
        .writer
        .transact(|tx| tx.kv(TRIGGERS_NAMESPACE).put("nightly", garbage.clone()))
        .unwrap();
    let outcome = bench.fire("nightly", slot(hours(3)), cx);
    assert!(matches!(outcome, FireOutcome::Failed { .. }), "{outcome:?}");
    let stored = bench
        .writer
        .read(|read| read.kv(TRIGGERS_NAMESPACE).get("nightly"))
        .unwrap();
    assert_eq!(stored, Some(garbage));
    assert!(bench.engine.requests().is_empty());
    assert!(bench.triggers.starts().is_empty());
}

// Halt and alert triggers: `fire_stop` reads a stop's `run.*` sources, pushes through the
// de-duplicating push and files only to the queue the trigger names.
mod stop_triggers {
    use bongos_hosted_model::healing::{StopFacts, StopSource};
    use bongos_pools_model::{TriggerDecl, parse_triggers};
    use gpui::TestAppContext;

    use crate::lanes_tests::LaneBench;
    use crate::queues_tests::{book, items, pulls_table, queues};
    use crate::triggers::fire_stop;

    /// `fixes` de-duplicates on `sig`; `other` takes whatever a trigger sends it.
    const QUEUES: &str = "schema = 1\n[[queue]]\nname = \"fixes\"\nitem = { test = { type = \"text\" }, sig = { type = \"text\" }, run = { type = \"text\", optional = true }, why = { type = \"text\", optional = true } }\ndedupe = \"sig\"\n[[queue]]\nname = \"other\"\nitem = { test = { type = \"text\" } }\n";

    fn decls(entries: &str) -> Vec<TriggerDecl> {
        let parsed = parse_triggers(&format!("schema = 1\n{entries}")).unwrap();
        assert_eq!(parsed.diagnostics, vec![]);
        parsed.decls
    }

    const HALT: &str = "[[trigger]]\nname = \"on-halt\"\non = \"halt\"\naction = { push = { queue = \"fixes\", fields = { test = \"literal:x\", sig = \"run.signature\", run = \"run.id\", why = \"run.failure\" }, after = [\"literal:fixes#1\"] } }\n";

    fn stop(source: StopSource, reason: &str, run: &str) -> StopFacts {
        StopFacts {
            run: Some(run.to_string()),
            workflow: Some("build".to_string()),
            task: Some("t1".to_string()),
            reason: reason.to_string(),
            class: "task".to_string(),
            source,
            evidence: None,
            extra: bongos_hosted_model::healing::StopExtra::default(),
        }
    }

    fn bench() -> LaneBench {
        LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[])
    }

    #[gpui::test]
    async fn a_halt_fires_a_trigger_whose_item_carries_the_run_fields(_cx: &mut TestAppContext) {
        let bench = bench();
        let book = book("p", QUEUES);
        let queues = queues("p", &bench.writer, &book).with_links(true);
        // Item 1 is what the pushed item comes after.
        let first = stop(StopSource::Halt, "seed", "run-0");
        let seed = decls(&HALT.replace(", after = [\"literal:fixes#1\"]", ""));
        fire_stop(&seed, &queues, &first).await.unwrap();
        let halt = stop(StopSource::Halt, "node_output_invalid", "run-1");
        let fired = fire_stop(&decls(HALT), &queues, &halt).await.unwrap();
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].trigger, "on-halt");
        assert!(!fired[0].folded);
        let mut all = items_of(&bench, "fixes");
        let item = all.pop().unwrap();
        let first_id = all.pop().unwrap().id;
        assert_eq!(item.fields.get("run").map(String::as_str), Some("run-1"));
        assert_eq!(
            item.fields.get("why").map(String::as_str),
            Some("node_output_invalid")
        );
        assert_eq!(item.fields.get("sig"), Some(&halt.signature()));
        assert_eq!(
            item.after
                .iter()
                .map(|link| link.id.as_str())
                .collect::<Vec<_>>(),
            vec![first_id.as_str()]
        );
    }

    #[gpui::test]
    async fn a_halt_trigger_with_a_before_link_resolves_it_into_the_item(_cx: &mut TestAppContext) {
        let bench = bench();
        let book = book("p", QUEUES);
        let queues = queues("p", &bench.writer, &book).with_links(true);
        let first = stop(StopSource::Halt, "seed", "run-0");
        let seed = decls(&HALT.replace(", after = [\"literal:fixes#1\"]", ""));
        fire_stop(&seed, &queues, &first).await.unwrap();
        let halt = stop(StopSource::Halt, "node_output_invalid", "run-1");
        let before = HALT.replace(
            "after = [\"literal:fixes#1\"]",
            "before = [\"literal:fixes#1\"]",
        );
        let fired = fire_stop(&decls(&before), &queues, &halt).await.unwrap();
        assert_eq!(fired.len(), 1);
        let mut all = items_of(&bench, "fixes");
        let item = all.pop().unwrap();
        let first_id = all.pop().unwrap().id;
        assert_eq!(
            item.before
                .iter()
                .map(|link| link.id.as_str())
                .collect::<Vec<_>>(),
            vec![first_id.as_str()]
        );
        assert!(item.after.is_empty());
    }

    fn items_of(bench: &LaneBench, queue: &str) -> Vec<bongos_pools_model::Item> {
        if queue == "fixes" {
            return items(&bench.writer);
        }
        bench
            .writer
            .read(|read| {
                crate::queues::read_items(&read.kv(bongos_pools_model::QUEUES_NAMESPACE), queue)
            })
            .unwrap()
    }

    #[gpui::test]
    async fn two_halts_with_one_signature_give_one_item(_cx: &mut TestAppContext) {
        let bench = bench();
        let book = book("p", QUEUES);
        let queues = queues("p", &bench.writer, &book);
        let decls = decls(&HALT.replace(", after = [\"literal:fixes#1\"]", ""));
        let first = fire_stop(&decls, &queues, &stop(StopSource::Halt, "boom", "run-1"))
            .await
            .unwrap();
        let again = fire_stop(&decls, &queues, &stop(StopSource::Halt, "boom", "run-2"))
            .await
            .unwrap();
        assert!(!first[0].folded);
        assert!(again[0].folded);
        assert_eq!(first[0].item, again[0].item);
        assert_eq!(items_of(&bench, "fixes").len(), 1);
    }

    #[gpui::test]
    async fn a_named_watcher_fires_only_for_that_watcher(_cx: &mut TestAppContext) {
        let bench = bench();
        let book = book("p", QUEUES);
        let queues = queues("p", &bench.writer, &book);
        let entries = "[[trigger]]\nname = \"starved-alert\"\non = { alert = { watcher = \"starved\" } }\naction = { push = { queue = \"other\", fields = { test = \"run.class\" } } }\n\n[[trigger]]\nname = \"any-alert\"\non = \"alert\"\naction = { push = { queue = \"fixes\", fields = { test = \"literal:any\", sig = \"run.signature\" } } }\n";
        let decls = decls(entries);
        let stuck = fire_stop(
            &decls,
            &queues,
            &stop(
                StopSource::Watcher("stuck".to_string()),
                "stuck:t1:x",
                "run-1",
            ),
        )
        .await
        .unwrap();
        assert_eq!(
            stuck
                .iter()
                .map(|fired| fired.trigger.as_str())
                .collect::<Vec<_>>(),
            vec!["any-alert"]
        );
        assert!(items_of(&bench, "other").is_empty());
        let starved = fire_stop(
            &decls,
            &queues,
            &stop(
                StopSource::Watcher("starved".to_string()),
                "starved:t1",
                "run-1",
            ),
        )
        .await
        .unwrap();
        assert_eq!(starved.len(), 2);
        assert_eq!(items_of(&bench, "other").len(), 1);
        // A halt fires no alert trigger.
        let halt = fire_stop(&decls, &queues, &stop(StopSource::Halt, "boom", "run-1"))
            .await
            .unwrap();
        assert!(halt.is_empty());
    }

    #[gpui::test]
    async fn no_stop_trigger_fires_nothing(_cx: &mut TestAppContext) {
        let bench = bench();
        let book = book("p", QUEUES);
        let queues = queues("p", &bench.writer, &book);
        let fired = fire_stop(&[], &queues, &stop(StopSource::Halt, "boom", "run-1"))
            .await
            .unwrap();
        assert!(fired.is_empty());
        assert!(items_of(&bench, "fixes").is_empty());
    }

    #[gpui::test]
    async fn an_unknown_source_is_refused(_cx: &mut TestAppContext) {
        let bench = bench();
        let book = book("p", QUEUES);
        let queues = queues("p", &bench.writer, &book);
        let mut decls = decls(HALT);
        if let bongos_pools_model::Action::Push { fields, .. } = &mut decls[0].action {
            fields.insert("why".to_string(), "item.x".to_string());
        }
        let error = fire_stop(&decls, &queues, &stop(StopSource::Halt, "boom", "run-1"))
            .await
            .unwrap_err();
        assert!(error.contains("item.x"), "{error}");
    }
}

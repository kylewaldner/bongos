//! Trigger and dispatcher waits over a fake project profile preflight, fake triggers and a state
//! store in a fresh temporary directory; the clock is pinned and moved by hand. Nothing sleeps.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use bongos_lanes::{LaneWaitHandler as _, Problem};
use bongos_lanes_model::{LaneId, WaitReason};
use bongos_pools::{FireOutcome, FiringKind, FiringResult, HistoryEntry, TriggerRecord};
use bongos_project_profile::{PreflightScope, ProfileEvent};
use bongos_project_repo::StateWriter;
use bongos_unattended_model::usage::rfc3339;
use chrono::{DateTime, Duration, TimeZone as _, Utc};
use gpui::{App, Task, TestAppContext};
use tempfile::TempDir;

use crate::env_tests::{
    Bench, FakeSources, PROJECT, handler, lane_row, lane_waits, setup, waiting, writer,
};
use crate::lane_waits::{LANE_WAIT_PREFIX, UNATTENDED_NAMESPACE};
use crate::participant::{Asked, ProbeTarget, WaitProbes as _};
use crate::trigger_waits::{
    DISPATCHER_WAIT_KEY, DispatcherWaitRow, FIRED_BY, TRIGGER_WAIT_PREFIX, TriggerSources,
    TriggerWaitRow, TriggerWaits, fire_result, read_trigger_row,
};

const NIGHTLY: &str = "nightly";

/// 03:00 on a fixed day: the slot the fake preflight refuses.
fn three() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2033, 5, 18, 3, 0, 0).unwrap()
}

fn problem(message: &str) -> Problem {
    Problem {
        requirement: "drive fast".to_string(),
        message: message.to_string(),
        hint: None,
    }
}

/// A trigger's history entry.
fn entry(at: DateTime<Utc>, firing: FiringKind, result: Option<FiringResult>) -> HistoryEntry {
    HistoryEntry {
        at: rfc3339(at),
        firing,
        slot: (firing == FiringKind::Scheduled).then(|| rfc3339(at)),
        key: None,
        by: None,
        run: None,
        result,
        note: None,
    }
}

/// A firing by hand by `by`, claimed and not answered yet.
fn manual(at: DateTime<Utc>, by: &str) -> HistoryEntry {
    HistoryEntry {
        by: Some(by.to_string()),
        ..entry(at, FiringKind::Manual, None)
    }
}

struct FakeTriggers {
    now: Cell<DateTime<Utc>>,
    writer: Arc<StateWriter>,
    preflight: RefCell<Result<(), Vec<Problem>>>,
    preflights: RefCell<Vec<PreflightScope>>,
    record: RefCell<TriggerRecord>,
    next_slot: Cell<bool>,
    declared: Cell<Option<bool>>,
    /// Why a firing cannot be made, while set.
    fire_fails: RefCell<Option<String>>,
    /// What [`Triggers::fire`](bongos_pools::Triggers::fire) comes to without claiming, while
    /// set.
    fire_outcome: RefCell<Option<FireOutcome>>,
    fired: RefCell<Vec<(String, String)>>,
    dispatcher_running: Cell<bool>,
    notices: RefCell<Vec<String>>,
}

impl FakeTriggers {
    fn new(writer: Arc<StateWriter>) -> Rc<Self> {
        // The scheduler claimed the 03:00 slot; its preflight refused it.
        let record = TriggerRecord {
            last_slot: Some(rfc3339(three())),
            history: vec![entry(three(), FiringKind::Scheduled, None)],
            ..TriggerRecord::default()
        };
        Rc::new(Self {
            now: Cell::new(three() + Duration::seconds(2)),
            writer,
            preflight: RefCell::new(Err(vec![problem("drive 'fast' is not mounted")])),
            preflights: RefCell::default(),
            record: RefCell::new(record),
            next_slot: Cell::new(true),
            declared: Cell::new(Some(true)),
            fire_fails: RefCell::default(),
            fire_outcome: RefCell::default(),
            fired: RefCell::default(),
            dispatcher_running: Cell::new(false),
            notices: RefCell::default(),
        })
    }

    fn advance(&self, by: Duration) {
        self.now.set(self.now.get() + by);
    }
}

impl TriggerSources for FakeTriggers {
    fn now(&self) -> DateTime<Utc> {
        self.now.get()
    }

    fn writer(&self, _project: &str, _cx: &App) -> Option<Arc<StateWriter>> {
        Some(self.writer.clone())
    }

    fn preflight(
        &self,
        _project: &str,
        scope: PreflightScope,
        _cx: &mut App,
    ) -> Task<Result<(), Vec<Problem>>> {
        self.preflights.borrow_mut().push(scope);
        Task::ready(self.preflight.borrow().clone())
    }

    fn record(&self, _project: &str, _name: &str, _cx: &App) -> Option<TriggerRecord> {
        Some(self.record.borrow().clone())
    }

    fn has_next_slot(&self, _project: &str, _name: &str, _cx: &App) -> bool {
        self.next_slot.get()
    }

    fn declared(&self, _project: &str, _name: &str, _cx: &mut App) -> Task<Option<bool>> {
        Task::ready(self.declared.get())
    }

    fn fire(&self, _project: &str, name: &str, by: &str, _cx: &mut App) -> Result<String, String> {
        if let Some(why) = self.fire_fails.borrow().clone() {
            return Err(why);
        }
        // An outcome that wrote nothing, mapped as the app maps it.
        if let Some(outcome) = self.fire_outcome.borrow().clone() {
            return fire_result(outcome);
        }
        self.fired
            .borrow_mut()
            .push((name.to_string(), by.to_string()));
        // As the claim does, the firing goes into the trigger's history.
        self.record
            .borrow_mut()
            .history
            .push(manual(self.now.get(), by));
        Ok("Claimed".to_string())
    }

    fn dispatcher_running(&self, _project: &str, _cx: &App) -> bool {
        self.dispatcher_running.get()
    }

    fn notify(&self, title: &str, _body: &str, _cx: &mut App) {
        self.notices.borrow_mut().push(title.to_string());
    }
}

struct World {
    _root: TempDir,
    state: Arc<StateWriter>,
    triggers: Rc<FakeTriggers>,
    waits: TriggerWaits,
}

fn world(cx: &mut TestAppContext) -> World {
    setup(cx);
    let root = TempDir::new().unwrap();
    let state = writer(&root);
    let triggers = FakeTriggers::new(state.clone());
    let waits = TriggerWaits::new(triggers.clone());
    cx.update(|cx| crate::trigger_waits::install(waits.clone(), cx));
    World {
        _root: root,
        state,
        triggers,
        waits,
    }
}

fn refused(scope: PreflightScope, message: &str) -> ProfileEvent {
    ProfileEvent::Refused {
        project: PROJECT.to_string(),
        scope,
        problems: vec![problem(message)],
    }
}

fn trigger_rows(state: &StateWriter) -> Vec<String> {
    state
        .read(|read| read.kv(UNATTENDED_NAMESPACE).scan(TRIGGER_WAIT_PREFIX))
        .unwrap()
        .into_iter()
        .map(|(key, _)| key)
        .collect()
}

fn row(world: &World) -> Option<TriggerWaitRow> {
    read_trigger_row(&world.state, NIGHTLY).unwrap()
}

async fn recheck(world: &World, cx: &mut TestAppContext) {
    let checking = cx.update(|cx| world.waits.recheck_trigger(PROJECT, NIGHTLY, cx));
    checking.await;
}

fn refuse(world: &World, cx: &mut TestAppContext) {
    let event = refused(
        PreflightScope::Trigger(NIGHTLY.to_string()),
        "drive 'fast' is not mounted",
    );
    cx.update(|cx| world.waits.on_event(&event, cx));
}

// A trigger refused at 03:00 by the preflight writes one `trigger-wait/<trigger>` row however
// often the refusal is told; rechecks that still fail keep it; once the preflight passes the
// trigger fires exactly once, by hand, by the environment handler, and the row goes.
#[gpui::test]
async fn a_trigger_refused_at_three_fires_exactly_once_when_the_profile_verifies(
    cx: &mut TestAppContext,
) {
    let world = world(cx);
    refuse(&world, cx);
    refuse(&world, cx);
    assert_eq!(
        trigger_rows(&world.state),
        [format!("{TRIGGER_WAIT_PREFIX}{NIGHTLY}")]
    );
    let first = row(&world).unwrap();
    assert_eq!(first.slot, "2033-05-18T03:00:00Z");
    assert_eq!(first.since, rfc3339(three() + Duration::seconds(2)));
    assert_eq!(first.problems, ["drive 'fast' is not mounted"]);
    assert_eq!(
        first.text,
        "Waiting on environment: trigger nightly did not fire at 2033-05-18T03:00:00Z: drive \
         'fast' is not mounted; fires once the profile verifies"
    );
    assert_eq!(*world.triggers.notices.borrow(), ["Waiting on environment"]);

    // The rechecks every `wait.recheck_seconds` still fail: the row stays, with the latest
    // problem.
    for n in 1..=3 {
        world.triggers.advance(Duration::seconds(30));
        *world.triggers.preflight.borrow_mut() = Err(vec![problem(&format!("still {n}"))]);
        recheck(&world, cx).await;
        let kept = row(&world).unwrap();
        assert_eq!(
            (kept.since.as_str(), kept.problems.clone()),
            (first.since.as_str(), vec![format!("still {n}")])
        );
    }
    assert_eq!(
        *world.triggers.preflights.borrow(),
        vec![PreflightScope::Trigger(NIGHTLY.to_string()); 3]
    );
    assert!(world.triggers.fired.borrow().is_empty());

    // It passes: one firing, and the row goes.
    *world.triggers.preflight.borrow_mut() = Ok(());
    recheck(&world, cx).await;
    assert_eq!(
        *world.triggers.fired.borrow(),
        [(NIGHTLY.to_string(), FIRED_BY.to_string())]
    );
    assert_eq!(row(&world), None);
    recheck(&world, cx).await;
    assert_eq!(world.triggers.fired.borrow().len(), 1, "fired exactly once");

    // `wait: probe now` on the trigger goes the same way.
    refuse(&world, cx);
    *world.triggers.preflight.borrow_mut() = Ok(());
    let probing = cx.update(|cx| {
        crate::EngineWaits.recheck(
            PROJECT,
            &ProbeTarget::Trigger(NIGHTLY.to_string()),
            Asked::Command,
            cx,
        )
    });
    probing.unwrap().await;
    assert_eq!(world.triggers.fired.borrow().len(), 2);
    assert_eq!(row(&world), None);
}

// When the trigger's next slot fires by itself first, the wait is dropped as superseded and the
// trigger is not fired again.
#[gpui::test]
async fn a_trigger_wait_is_dropped_when_its_next_slot_fires_first(cx: &mut TestAppContext) {
    let world = world(cx);
    refuse(&world, cx);
    let four = three() + Duration::hours(1);
    world.triggers.record.borrow_mut().history.push(entry(
        four,
        FiringKind::Scheduled,
        Some(FiringResult::Started {
            run: "01890a5d-ac96-774b-bcce-b30200000004".to_string(),
        }),
    ));
    world.triggers.advance(Duration::hours(1));
    *world.triggers.preflight.borrow_mut() = Ok(());
    recheck(&world, cx).await;
    assert_eq!(row(&world), None);
    assert!(world.triggers.fired.borrow().is_empty());
    assert!(world.triggers.preflights.borrow().is_empty());
    assert_eq!(
        world.waits.status(PROJECT, "trigger nightly").as_deref(),
        Some("superseded by the 2033-05-18T04:00:00Z firing")
    );
}

// A trigger removed by a landing while it waits is dropped with "trigger removed" once the
// profile verifies, and never fired.
#[gpui::test]
async fn a_trigger_removed_while_it_waits_is_dropped_and_never_fired(cx: &mut TestAppContext) {
    let world = world(cx);
    refuse(&world, cx);
    world.triggers.declared.set(Some(false));
    *world.triggers.preflight.borrow_mut() = Ok(());
    recheck(&world, cx).await;
    assert_eq!(row(&world), None);
    assert!(world.triggers.fired.borrow().is_empty());
    assert_eq!(
        world.waits.status(PROJECT, "trigger nightly").as_deref(),
        Some("trigger removed")
    );
}

// When the trigger's declaration cannot be read (no verified commit, or its file does not read
// or parse), the trigger is not taken for removed: the row stays and it is read again at the
// next recheck, which fires it once it reads.
#[gpui::test]
async fn a_trigger_whose_declaration_cannot_be_read_keeps_waiting(cx: &mut TestAppContext) {
    let world = world(cx);
    refuse(&world, cx);
    world.triggers.declared.set(None);
    *world.triggers.preflight.borrow_mut() = Ok(());
    recheck(&world, cx).await;
    assert!(row(&world).is_some(), "kept");
    assert!(world.triggers.fired.borrow().is_empty());
    assert_eq!(
        world.waits.status(PROJECT, "trigger nightly").as_deref(),
        Some("the trigger's declaration could not be read; rechecked later")
    );
    world.triggers.declared.set(Some(true));
    world.triggers.advance(Duration::seconds(30));
    recheck(&world, cx).await;
    assert_eq!(world.triggers.fired.borrow().len(), 1);
    assert_eq!(row(&world), None);
}

// A crash between the handler's firing and the removal of the row leaves the row: after the
// restart its recheck finds the handler's own firing in the trigger's history and drops the row
// without firing again. A firing that could not be made keeps the row for the next recheck.
#[gpui::test]
async fn a_trigger_fired_before_a_crash_is_not_fired_again(cx: &mut TestAppContext) {
    let world = world(cx);
    refuse(&world, cx);
    *world.triggers.preflight.borrow_mut() = Ok(());

    *world.triggers.fire_fails.borrow_mut() = Some("the triggers do not run here".to_string());
    world.triggers.advance(Duration::seconds(30));
    recheck(&world, cx).await;
    assert!(row(&world).is_some(), "kept for the next recheck");
    assert!(world.triggers.fired.borrow().is_empty());
    *world.triggers.fire_fails.borrow_mut() = None;

    // The handler fired, and the process died before the row went.
    world.triggers.advance(Duration::seconds(30));
    let at = world.triggers.now.get();
    world
        .triggers
        .record
        .borrow_mut()
        .history
        .push(manual(at, FIRED_BY));
    let restarted = TriggerWaits::new(world.triggers.clone());
    world.triggers.advance(Duration::seconds(30));
    let checking = cx.update(|cx| restarted.recheck_trigger(PROJECT, NIGHTLY, cx));
    checking.await;
    assert!(world.triggers.fired.borrow().is_empty(), "not fired again");
    assert_eq!(row(&world), None);
    assert_eq!(
        restarted.status(PROJECT, "trigger nightly").as_deref(),
        Some("fired once already by the environment handler")
    );
}

// A firing by hand that wrote nothing (refused, or its claim could not be written) is not a
// firing: the row is kept and tried again at the next recheck. Every other outcome is in the
// trigger's record and drops the row.
#[test]
fn only_a_firing_that_wrote_nothing_keeps_the_wait() {
    let why = "the writer drained".to_string();
    assert_eq!(
        fire_result(FireOutcome::Refused { why: why.clone() }),
        Err("refused: the writer drained".to_string())
    );
    assert_eq!(
        fire_result(FireOutcome::Failed { why }),
        Err("the claim could not be written: the writer drained".to_string())
    );
    for outcome in [
        FireOutcome::NothingToTake,
        FireOutcome::Duplicate,
        FireOutcome::Skipped {
            why: "paused".to_string(),
        },
        FireOutcome::Claimed {
            run: "01890a5d-ac96-774b-bcce-b30200000004".to_string(),
        },
    ] {
        assert_eq!(fire_result(outcome.clone()), Ok(format!("{outcome:?}")));
    }
}

#[gpui::test]
async fn a_refused_or_failed_firing_keeps_the_trigger_wait(cx: &mut TestAppContext) {
    let world = world(cx);
    refuse(&world, cx);
    *world.triggers.preflight.borrow_mut() = Ok(());
    for outcome in [
        FireOutcome::Refused {
            why: "the writer drained".to_string(),
        },
        FireOutcome::Failed {
            why: "disk full".to_string(),
        },
    ] {
        *world.triggers.fire_outcome.borrow_mut() = Some(outcome);
        world.triggers.advance(Duration::seconds(30));
        recheck(&world, cx).await;
        assert!(row(&world).is_some(), "kept for the next recheck");
        assert!(
            world
                .waits
                .status(PROJECT, "trigger nightly")
                .is_some_and(|text| text.starts_with("not fired: ")),
        );
    }
    *world.triggers.fire_outcome.borrow_mut() = None;
    world.triggers.advance(Duration::seconds(30));
    recheck(&world, cx).await;
    assert_eq!(world.triggers.fired.borrow().len(), 1);
    assert_eq!(row(&world), None);
}

// A wait handed to a person goes once the person fires the trigger by hand, or once the trigger
// is removed; it is never preflighted nor fired by the handler.
#[gpui::test]
async fn an_asked_trigger_wait_goes_when_a_person_fires_it(cx: &mut TestAppContext) {
    let world = world(cx);
    world.triggers.next_slot.set(false);
    refuse(&world, cx);
    world.triggers.advance(Duration::hours(6));
    recheck(&world, cx).await;
    assert!(row(&world).unwrap().ask.is_some());
    let checks = world.triggers.preflights.borrow().len();

    world.triggers.advance(Duration::minutes(5));
    let at = world.triggers.now.get();
    world
        .triggers
        .record
        .borrow_mut()
        .history
        .push(HistoryEntry {
            result: Some(FiringResult::Started {
                run: "01890a5d-ac96-774b-bcce-b30200000005".to_string(),
            }),
            ..manual(at, "pat")
        });
    world.triggers.advance(Duration::seconds(30));
    recheck(&world, cx).await;
    assert_eq!(row(&world), None);
    assert_eq!(
        world.waits.status(PROJECT, "trigger nightly").as_deref(),
        Some("superseded by the manual (pat) firing")
    );
    assert_eq!(world.triggers.preflights.borrow().len(), checks);
    assert!(world.triggers.fired.borrow().is_empty());

    // Asked again, then removed by a landing: it goes as removed.
    refuse(&world, cx);
    world.triggers.advance(Duration::hours(7));
    recheck(&world, cx).await;
    assert!(row(&world).unwrap().ask.is_some());
    world.triggers.declared.set(Some(false));
    world.triggers.advance(Duration::seconds(30));
    recheck(&world, cx).await;
    assert_eq!(row(&world), None);
    assert_eq!(
        world.waits.status(PROJECT, "trigger nightly").as_deref(),
        Some("trigger removed")
    );
    assert!(world.triggers.fired.borrow().is_empty());
}

// An event trigger has no next slot: it keeps trying for `wait.long_hours`, then is handed to a
// person (one more notice) and stays listed, no longer rechecked, until a person fires or
// dismisses it.
#[gpui::test]
async fn an_event_trigger_with_no_next_slot_asks_after_the_long_hours(cx: &mut TestAppContext) {
    let world = world(cx);
    world.triggers.next_slot.set(false);
    refuse(&world, cx);
    world.triggers.advance(Duration::hours(5));
    recheck(&world, cx).await;
    assert_eq!(row(&world).unwrap().ask, None);
    world.triggers.advance(Duration::hours(1));
    recheck(&world, cx).await;
    let asked = row(&world).unwrap();
    assert!(
        asked
            .ask
            .as_deref()
            .is_some_and(|text| text.ends_with("fire it or dismiss it")),
        "{asked:?}"
    );
    assert_eq!(
        *world.triggers.notices.borrow(),
        ["Waiting on environment", "Needs you"]
    );
    let checks = world.triggers.preflights.borrow().len();
    world.triggers.advance(Duration::hours(1));
    *world.triggers.preflight.borrow_mut() = Ok(());
    recheck(&world, cx).await;
    assert_eq!(world.triggers.preflights.borrow().len(), checks);
    assert!(world.triggers.fired.borrow().is_empty());
    assert!(row(&world).is_some(), "still listed");
    assert_eq!(world.triggers.notices.borrow().len(), 2);

    cx.update(|cx| world.waits.dismiss(PROJECT, NIGHTLY, cx));
    assert_eq!(row(&world), None);
}

// A lane's refusal is listed once, as the lanes' wait handler's `lane-wait/<lane id>` row,
// though the profile also announces it; a run's refusal is the start refusal policy's. Only the
// trigger and dispatcher scopes are taken from the announcements.
#[gpui::test]
async fn a_lane_refusal_is_one_lane_wait_row_though_the_profile_announces_it(
    cx: &mut TestAppContext,
) {
    let world = world(cx);
    let sources = FakeSources::new();
    *sources.writer.borrow_mut() = Some(world.state.clone());
    let bench = Bench::new();
    let handler = handler(&sources, bench.log(), cx);
    cx.update(|cx| crate::env::install(handler.clone(), cx));
    let lane = LaneId::new("build", 1);
    let reason = WaitReason::Environment("drive 'fast' is not mounted".into());
    waiting(&world.state, &lane, &reason);
    let lanes = lane_waits(&world.state);
    let answer = cx.update(|cx| lanes.on_wait(&lane, &reason, cx));
    answer.await;
    cx.update(|cx| {
        world.waits.on_event(
            &refused(
                PreflightScope::Lane(lane.clone()),
                "drive 'fast' is not mounted",
            ),
            cx,
        );
        world.waits.on_event(
            &refused(PreflightScope::Run, "drive 'fast' is not mounted"),
            cx,
        );
    });
    cx.executor().advance_clock(StdDuration::from_secs(1));
    let rows: Vec<String> = world
        .state
        .read(|read| read.kv(UNATTENDED_NAMESPACE).scan(""))
        .unwrap()
        .into_iter()
        .map(|(key, _)| key)
        .collect();
    assert_eq!(rows, [format!("{LANE_WAIT_PREFIX}{lane}")]);
    assert_eq!(lane_row(&world.state, &lane).unwrap().tries, 1);
    assert!(world.triggers.notices.borrow().is_empty());
}

// The dispatcher's refusal reads "lanes did not start: <first problem>" until the lanes run or a
// recheck of its preflight passes.
#[gpui::test]
async fn lanes_that_did_not_start_wait_until_they_run_or_the_profile_verifies(
    cx: &mut TestAppContext,
) {
    let world = world(cx);
    let dispatcher = |world: &World| -> Option<DispatcherWaitRow> {
        crate::wait_keeping::read_row(&world.state, DISPATCHER_WAIT_KEY).unwrap()
    };
    let event = refused(PreflightScope::Dispatcher, "drive 'fast' is not mounted");
    cx.update(|cx| world.waits.on_event(&event, cx));
    assert_eq!(
        dispatcher(&world).unwrap().text,
        "lanes did not start: drive 'fast' is not mounted"
    );
    let probing = cx.update(|cx| world.waits.recheck_dispatcher(PROJECT, cx));
    probing.await;
    assert!(dispatcher(&world).is_some(), "still refused");
    *world.triggers.preflight.borrow_mut() = Ok(());
    let probing = cx.update(|cx| world.waits.recheck_dispatcher(PROJECT, cx));
    probing.await;
    assert_eq!(dispatcher(&world), None);

    // The next `lanes: start` runs the lanes: the item goes without a recheck of the profile.
    *world.triggers.preflight.borrow_mut() = Err(vec![problem("drive 'fast' is not mounted")]);
    cx.update(|cx| world.waits.on_event(&event, cx));
    world.triggers.dispatcher_running.set(true);
    let checks = world.triggers.preflights.borrow().len();
    let probing = cx.update(|cx| world.waits.recheck_dispatcher(PROJECT, cx));
    probing.await;
    assert_eq!(dispatcher(&world), None);
    assert_eq!(world.triggers.preflights.borrow().len(), checks);
}

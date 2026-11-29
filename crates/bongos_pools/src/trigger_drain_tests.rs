//! The firings in a handover drain: once the timers are stopped, a firing in its preflight gives
//! its slot back, a start whose run engine call has begun is awaited (for at most
//! `lanes.host.handover_timeout_seconds`) and records its own result, and one still going at the
//! bound keeps its marker for the next writer's step 0. The next writer is new triggers over the
//! same store, started through the book. The clock is the test's and the bound runs on the test
//! executor's fake clock; every store is in its own temporary directory; nothing sleeps.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::time::Duration;

use bongos_lanes::{JobEngine as _, Problem};
use bongos_workflow::Refusal;
use bongos_workflow::lifecycle::RefusalKind;
use gpui::{App, Task, TestAppContext};

use crate::trigger_settle_tests::{next_writer, start_writer};
use crate::triggers::{TRIGGERS_NAMESPACE, stamp};
use crate::triggers_tests::{Bench, base, entry, file, hours, minutes, nightly};
use crate::{
    FireOutcome, FiringResult, SettledMarkers, TriggerBook, TriggerEvent, TriggerPreflight,
};

/// The test's `lanes.host.handover_timeout_seconds`.
const BOUND: Duration = Duration::from_secs(1);

fn stamp_of(offset: chrono::Duration) -> Option<String> {
    Some(stamp(&(base() + offset)))
}

/// A trigger `name` at 03:00 every day that runs `check` on the project.
fn at_three(name: &str) -> String {
    entry(
        name,
        "{ timer = { at = [\"03:00\"] } }",
        "{ workflow = \"check\" }",
        "",
    )
}

/// The `(project, trigger)` pairs whose preflight never answers; every other firing passes it.
type Hanging = Rc<RefCell<BTreeSet<(String, String)>>>;

fn hanging_preflight(cx: &mut TestAppContext) -> Hanging {
    let hanging: Hanging = Rc::default();
    let read = hanging.clone();
    cx.update(|cx| {
        TriggerPreflight::register(
            move |project, trigger, cx: &mut App| {
                if read
                    .borrow()
                    .contains(&(project.to_string(), trigger.to_string()))
                {
                    cx.spawn(async move |_| {
                        futures::future::pending::<Result<(), Vec<Problem>>>().await
                    })
                } else {
                    Task::ready(Ok(()))
                }
            },
            cx,
        )
    });
    hanging
}

fn hang(hanging: &Hanging, project: &str, trigger: &str) {
    hanging
        .borrow_mut()
        .insert((project.to_string(), trigger.to_string()));
}

/// Starts the writer of `bench` through `book` at 03:01, after a sweep at 02:00 evaluated the
/// timers: the first sweep claims the 03:00 slot of each trigger.
fn claim_at_three(bench: &Bench, cx: &mut TestAppContext) -> TriggerBook {
    bench.at(hours(2));
    bench.sweep(cx);
    bench.at(hours(3) + minutes(1));
    let book = TriggerBook::default();
    cx.update(|cx| book.start(bench.triggers.clone(), cx));
    cx.run_until_parked();
    book
}

/// The drain's firings part, as the participant runs it: the timers stopped first.
fn drain(
    bench: &Bench,
    book: &TriggerBook,
    cx: &mut TestAppContext,
) -> Rc<RefCell<Option<SettledMarkers>>> {
    let project = bench.triggers.project().to_string();
    assert!(book.stop(&project));
    let task = cx
        .update(|cx| bench.triggers.drain_firings(BOUND, cx))
        .expect("a firing is in flight");
    watch(task, cx)
}

/// The output of `task` once it ends.
fn watch<T: 'static>(task: Task<T>, cx: &mut TestAppContext) -> Rc<RefCell<Option<T>>> {
    let out: Rc<RefCell<Option<T>>> = Rc::default();
    let into = out.clone();
    cx.foreground_executor()
        .spawn(async move {
            let value = task.await;
            *into.borrow_mut() = Some(value);
        })
        .detach();
    out
}

fn fired_runs(events: &[TriggerEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            TriggerEvent::Fired { run, .. } => Some(run.clone()),
            _ => None,
        })
        .collect()
}

// A handover while a firing has claimed its slot and is in its preflight: the drain cancels the
// preflight and gives the slot back, and the host's start-up sweep fires it once.
#[gpui::test]
fn a_firing_in_its_preflight_is_handed_back_and_the_host_fires_it_once(cx: &mut TestAppContext) {
    let hanging = hanging_preflight(cx);
    hang(&hanging, "p", "nightly");
    let mut bench = Bench::new("p", &file(&[nightly("")]), cx);
    let book = claim_at_three(&bench, cx);
    let claimed = bench.record("nightly");
    let reserved = claimed.firing.clone().expect("claimed").run;
    assert_eq!(claimed.last_slot, stamp_of(hours(3)));
    assert_eq!(bench.triggers.starts().len(), 1);
    assert!(bench.engine.requests().is_empty(), "still in its preflight");

    let settled = drain(&bench, &book, cx);
    cx.run_until_parked();
    assert_eq!(
        settled.borrow_mut().take(),
        Some(SettledMarkers {
            started: Vec::new(),
            handed_back: vec!["nightly".to_string()],
        })
    );
    assert!(bench.triggers.starts().is_empty());
    let record = bench.record("nightly");
    assert_eq!(record.firing, None);
    assert_ne!(
        record.last_slot,
        stamp_of(hours(3)),
        "the slot is given back"
    );
    assert_eq!(record.last_run, None);
    assert!(
        record
            .history
            .iter()
            .all(|entry| entry.run.as_deref() != Some(reserved.as_str()))
    );
    assert!(bench.engine.requests().is_empty(), "nothing was started");
    assert!(bench.events().is_empty());

    // The host, within the tolerance.
    hanging.borrow_mut().clear();
    bench.at(hours(3) + minutes(5));
    let host = next_writer(&bench, cx);
    let _host_book = start_writer(&host, cx);
    assert_eq!(bench.engine.requests().len(), 1, "the slot fired once");
    let record = bench.record("nightly");
    let run = record.last_run.clone().unwrap();
    assert_ne!(run, reserved);
    assert_eq!(record.last_result, Some(FiringResult::Started { run }));
    assert_eq!(record.last_slot, stamp_of(hours(3)));
    assert_eq!(record.firing, None);
    cx.update(|cx| host.sweep(cx));
    cx.run_until_parked();
    assert_eq!(bench.engine.requests().len(), 1);
}

// A firing whose run engine call is in flight when the drain begins gives exactly one run: the
// drain waits for the call, the run is recorded started, and the host's sweep does not refire.
#[gpui::test]
fn a_start_in_flight_is_awaited_and_gives_one_run(cx: &mut TestAppContext) {
    let mut bench = Bench::new("p", &file(&[nightly("")]), cx);
    let end = bench.engine.hold_next_start();
    let book = claim_at_three(&bench, cx);
    let run = bench.last_run("nightly");
    assert!(bench.engine.knows(&run), "the call wrote the run.toml");
    assert!(bench.record("nightly").firing.is_some());

    let settled = drain(&bench, &book, cx);
    cx.run_until_parked();
    assert!(settled.borrow().is_none(), "the drain waits for the call");
    end.send(None).unwrap();
    cx.run_until_parked();
    assert_eq!(settled.borrow_mut().take(), Some(SettledMarkers::default()));
    let record = bench.record("nightly");
    assert_eq!(record.firing, None);
    assert_eq!(
        record.last_result,
        Some(FiringResult::Started { run: run.clone() })
    );
    assert_eq!(record.last_slot, stamp_of(hours(3)));
    assert_eq!(fired_runs(&bench.events()), std::slice::from_ref(&run));

    bench.at(hours(3) + minutes(5));
    let host = next_writer(&bench, cx);
    let _host_book = start_writer(&host, cx);
    assert_eq!(bench.engine.requests().len(), 1, "the host does not refire");
    assert_eq!(bench.last_run("nightly"), run);
}

// A start awaited by the drain that wrote its run.toml and then failed (its worktree cannot be
// created) is recorded failed with the engine's reason, and its slot is not handed back.
#[gpui::test]
fn a_start_that_fails_after_its_run_toml_is_failed_not_handed_back(cx: &mut TestAppContext) {
    let mut bench = Bench::new("p", &file(&[nightly("")]), cx);
    let end = bench.engine.hold_next_start();
    let book = claim_at_three(&bench, cx);
    let run = bench.last_run("nightly");

    let settled = drain(&bench, &book, cx);
    cx.run_until_parked();
    let refusal = Refusal::new(
        RefusalKind::NoTaskWorktree,
        "the worktree cannot be created",
        "free some disk space",
    );
    end.send(Some(refusal.clone())).unwrap();
    cx.run_until_parked();
    assert_eq!(settled.borrow_mut().take(), Some(SettledMarkers::default()));
    let failed = FiringResult::Failed {
        why: refusal.to_string(),
    };
    let record = bench.record("nightly");
    assert_eq!(record.firing, None);
    assert_eq!(record.last_result, Some(failed.clone()));
    assert_eq!(record.last_slot, stamp_of(hours(3)), "not handed back");
    assert_eq!(record.last_run.as_deref(), Some(run.as_str()));
    let entry = record.history.last().unwrap();
    assert_eq!(entry.run.as_deref(), Some(run.as_str()));
    assert_eq!(entry.result, Some(failed));
    assert!(fired_runs(&bench.events()).is_empty());

    bench.at(hours(3) + minutes(5));
    let host = next_writer(&bench, cx);
    let _host_book = start_writer(&host, cx);
    assert_eq!(bench.engine.requests().len(), 1, "the slot does not refire");
}

// A start that hangs past `lanes.host.handover_timeout_seconds` (1 s here) does not stall the
// drain; it keeps its marker, and the next writer's step 0 settles it by the run.toml rule.
#[gpui::test]
fn a_start_that_hangs_past_the_bound_keeps_its_marker_for_step_0(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    // Kept and never sent: the call never returns.
    let _end = bench.engine.hold_next_start();
    let book = claim_at_three(&bench, cx);
    let run = bench.last_run("nightly");

    let settled = drain(&bench, &book, cx);
    cx.run_until_parked();
    assert!(settled.borrow().is_none());
    cx.executor().advance_clock(BOUND);
    cx.run_until_parked();
    assert_eq!(
        settled.borrow_mut().take(),
        Some(SettledMarkers::default()),
        "the drain ends at the bound and leaves the marker alone"
    );
    assert!(bench.triggers.starts().is_empty());
    let record = bench.record("nightly");
    assert_eq!(record.firing.map(|marker| marker.run), Some(run.clone()));
    assert_eq!(record.last_slot, stamp_of(hours(3)));

    bench.at(hours(3) + minutes(5));
    let host = next_writer(&bench, cx);
    let host_book = TriggerBook::default();
    cx.update(|cx| host_book.start(host.clone(), cx));
    cx.run_until_parked();
    let record = bench.record("nightly");
    assert_eq!(record.firing, None);
    assert_eq!(
        record.last_result,
        Some(FiringResult::Started { run }),
        "its run has a record: started"
    );
    assert_eq!(bench.engine.requests().len(), 1, "no refire");
}

// A take-back after a drain that left a marker at its bound settles the marker before the
// firings run again, so the next firing is not skipped as "a firing is in progress"; settling
// writes only the trigger's record, so a halted lane keeps its job (its after-job hook runs only
// when the lane releases it).
#[gpui::test]
fn a_take_back_settles_a_marker_left_at_the_bound_and_keeps_a_halted_job(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    let lane_id = bongos_lanes_model::LaneId::new("build", 1);
    let mut lane =
        bongos_lanes_model::LaneRecord::new(&lane_id, bongos_lanes_model::LaneState::Halted);
    lane.job = Some(bongos_lanes_model::JobRecord {
        run_id: "0193halt-0000-7000-8000-000000000000".to_string(),
        subject: bongos_lanes_model::RunSubject::Task(bongos_lanes_model::TaskId::new("t1")),
        workflow: "fix".to_string(),
        started: stamp(&base()),
        definition_commit: None,
        extension: None,
    });
    bench
        .writer
        .transact(|tx| bongos_lanes::put_lane(tx, &lane))
        .unwrap();
    let _end = bench.engine.hold_next_start();
    let book = claim_at_three(&bench, cx);
    let run = bench.last_run("nightly");
    let settled = drain(&bench, &book, cx);
    cx.executor().advance_clock(BOUND);
    cx.run_until_parked();
    assert_eq!(settled.borrow_mut().take(), Some(SettledMarkers::default()));
    assert!(
        bench.record("nightly").firing.is_some(),
        "left at the bound"
    );

    assert!(cx.update(|cx| book.take_back("p", cx)));
    cx.run_until_parked();
    let record = bench.record("nightly");
    assert_eq!(record.firing, None);
    assert_eq!(
        record.last_result,
        Some(FiringResult::Started { run: run.clone() })
    );
    assert!(book.is_scheduling("p"));
    let state = bench.writer.read(bongos_lanes::read_state).unwrap();
    assert_eq!(state.lanes[&lane_id], lane, "the halted lane keeps its job");

    // The next firing is not blocked by the settled marker.
    bench
        .engine
        .set(&run, bongos_workflow::RunStatus::Succeeded);
    let outcome = cx.update(|cx| {
        bench
            .triggers
            .fire("nightly", crate::triggers_tests::manual(), cx)
    });
    cx.run_until_parked();
    assert!(
        matches!(outcome, FireOutcome::Claimed { .. }),
        "{outcome:?}"
    );
}

// With no firing in flight the drain only stops the timers: it writes nothing.
#[gpui::test]
fn with_no_firing_in_flight_the_drain_only_stops_the_timers(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    let book = claim_at_three(&bench, cx);
    assert!(bench.triggers.starts().is_empty());
    let before = bench.record("nightly");
    let mut changes = bench.writer.subscribe();
    assert!(book.stop("p"));
    assert!(
        cx.update(|cx| bench.triggers.drain_firings(BOUND, cx))
            .is_none()
    );
    cx.run_until_parked();
    assert!(changes.try_recv().is_err(), "no transaction");
    assert_eq!(bench.record("nightly"), before);
    assert!(!book.is_scheduling("p"));
}

// A drain cancelled while it waits puts the start back on the list, where it records its own
// result; nothing is dropped or settled twice.
#[gpui::test]
fn a_drain_cancelled_while_it_waits_puts_the_start_back(cx: &mut TestAppContext) {
    let mut bench = Bench::new("p", &file(&[nightly("")]), cx);
    let end = bench.engine.hold_next_start();
    let book = claim_at_three(&bench, cx);
    let run = bench.last_run("nightly");
    assert!(book.stop("p"));
    let drained = cx
        .update(|cx| bench.triggers.drain_firings(BOUND, cx))
        .unwrap();
    cx.run_until_parked();
    assert!(bench.triggers.starts().is_empty(), "taken by the drain");
    drop(drained);
    // The cancelled drain's future is dropped when the executor next runs it.
    cx.run_until_parked();
    assert_eq!(
        bench.triggers.starts().runs(),
        [("nightly".to_string(), run.clone())]
    );
    cx.executor().advance_clock(BOUND * 2);
    cx.run_until_parked();
    assert!(bench.record("nightly").firing.is_some(), "still going");

    end.send(None).unwrap();
    cx.run_until_parked();
    assert!(bench.triggers.starts().is_empty());
    let record = bench.record("nightly");
    assert_eq!(record.firing, None);
    assert_eq!(
        record.last_result,
        Some(FiringResult::Started { run: run.clone() })
    );
    assert_eq!(fired_runs(&bench.events()), [run]);
}

// The drains of several projects are their own: one awaits its start, the other gives back its
// firing in its preflight at once.
#[gpui::test]
fn the_drains_of_several_projects_are_their_own(cx: &mut TestAppContext) {
    let hanging = hanging_preflight(cx);
    hang(&hanging, "q", "nightly");
    let p = Bench::new("p", &file(&[nightly("")]), cx);
    let q = Bench::new("q", &file(&[nightly("")]), cx);
    let end = p.engine.hold_next_start();
    let p_book = claim_at_three(&p, cx);
    let q_book = claim_at_three(&q, cx);

    let p_settled = drain(&p, &p_book, cx);
    let q_settled = drain(&q, &q_book, cx);
    cx.run_until_parked();
    assert!(p_settled.borrow().is_none());
    assert_eq!(
        q_settled.borrow_mut().take().unwrap().handed_back,
        ["nightly"]
    );
    assert_eq!(q.record("nightly").firing, None);
    assert!(p.record("nightly").firing.is_some());
    end.send(None).unwrap();
    cx.run_until_parked();
    assert_eq!(
        p_settled.borrow_mut().take(),
        Some(SettledMarkers::default())
    );
    let run = p.last_run("nightly");
    assert_eq!(
        p.record("nightly").last_result,
        Some(FiringResult::Started { run })
    );
    assert!(q.engine.requests().is_empty());
    assert_eq!(q.record("nightly").last_run, None);
}

// A result whose transaction failed is not recorded, and so it is not told either.
#[gpui::test]
fn a_result_that_was_not_recorded_is_not_told(cx: &mut TestAppContext) {
    let mut bench = Bench::new("p", &file(&[nightly("")]), cx);
    bench.at(hours(3));
    let outcome = cx.update(|cx| {
        let outcome = bench
            .triggers
            .fire("nightly", crate::triggers_tests::manual(), cx);
        // Before the start runs, the record turns into something that does not read.
        bench
            .writer
            .transact(|tx| {
                tx.kv(TRIGGERS_NAMESPACE)
                    .put("nightly", toml::Value::String("not a record".to_string()))
            })
            .unwrap();
        outcome
    });
    assert!(matches!(outcome, FireOutcome::Claimed { .. }));
    cx.run_until_parked();
    assert_eq!(bench.engine.requests().len(), 1);
    assert!(
        bench.events().is_empty(),
        "nothing told of an unrecorded result"
    );
}

/// How one trigger's firing is when the drain begins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    InPreflight,
    CallEndsStarted,
    CallEndsFailed,
    CallHangs,
    StartedBefore,
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

// A property test over seeded mixes of firings at the drain (in their preflight, calling and
// ending started or failed before the bound, hanging past it, started before the drain), with the
// bound reached or not: after the drain and the host's start every trigger has no marker, its
// 03:00 slot reached the engine exactly once, and its result is what its start came to.
#[gpui::test]
fn random_drains_never_run_a_slot_twice(cx: &mut TestAppContext) {
    const SEEDS: u64 = 40;
    const NAMES: [&str; 3] = ["a", "b", "c"];
    let hanging = hanging_preflight(cx);
    for seed in 0..SEEDS {
        let mut rng = Rng(seed);
        let project = format!("p{seed}");
        let text = file(&NAMES.map(at_three));
        let mut bench = Bench::new(&project, &text, cx);
        let states: Vec<State> = NAMES
            .iter()
            .map(|_| {
                [
                    State::InPreflight,
                    State::CallEndsStarted,
                    State::CallEndsFailed,
                    State::CallHangs,
                    State::StartedBefore,
                ][rng.below(5) as usize]
            })
            .collect();
        // The calls start in the order of the declarations; one in its preflight makes none.
        let mut ends = Vec::new();
        for (name, state) in NAMES.iter().zip(&states) {
            match state {
                State::InPreflight => hang(&hanging, &project, name),
                State::StartedBefore => bench.engine.pass_next_start(),
                _ => ends.push((*state, bench.engine.hold_next_start())),
            }
        }
        let book = claim_at_three(&bench, cx);
        let in_flight = states
            .iter()
            .filter(|state| **state != State::StartedBefore)
            .count();
        assert_eq!(bench.triggers.starts().len(), in_flight, "seed {seed}");
        let settled = (in_flight > 0).then(|| drain(&bench, &book, cx));
        if in_flight == 0 {
            assert!(book.stop(&project));
        }
        cx.run_until_parked();
        let reach_bound_first = rng.below(2) == 0;
        if reach_bound_first {
            cx.executor().advance_clock(BOUND);
            cx.run_until_parked();
        }
        let mut kept = Vec::new();
        for (state, end) in ends {
            match state {
                State::CallEndsStarted => end.send(None).ok(),
                State::CallEndsFailed => end
                    .send(Some(Refusal::new(
                        RefusalKind::NoTaskWorktree,
                        "no worktree",
                        "",
                    )))
                    .ok(),
                _ => {
                    kept.push(end);
                    None
                }
            };
        }
        cx.run_until_parked();
        cx.executor().advance_clock(BOUND);
        cx.run_until_parked();
        if let Some(settled) = settled {
            assert!(settled.borrow().is_some(), "seed {seed}: the drain ended");
        }
        assert!(bench.triggers.starts().is_empty(), "seed {seed}");

        // The host, within the tolerance.
        hanging.borrow_mut().clear();
        bench.at(hours(3) + minutes(5));
        let host = next_writer(&bench, cx);
        let _host_book = start_writer(&host, cx);
        drop(kept);
        let requests = bench.engine.requests();
        for (name, state) in NAMES.iter().zip(&states) {
            let at = format!("seed {seed} {name} {state:?} bound first {reach_bound_first}");
            let record = bench.record(name);
            assert_eq!(record.firing, None, "{at}");
            assert_eq!(record.last_slot, stamp_of(hours(3)), "{at}");
            let asked = requests
                .iter()
                .filter(|request| {
                    request
                        .origin
                        .as_ref()
                        .map(|origin| origin.trigger.as_str())
                        == Some(name)
                })
                .count();
            assert_eq!(asked, 1, "{at}: the slot reached the engine once");
            let run = record.last_run.clone().expect("a run");
            // A call that failed before the drain's bound is failed; after the bound the marker
            // was left and step 0 found the run's record.
            let expected = match state {
                State::CallEndsFailed if !reach_bound_first => FiringResult::Failed {
                    why: Refusal::new(RefusalKind::NoTaskWorktree, "no worktree", "").to_string(),
                },
                _ => FiringResult::Started { run },
            };
            assert_eq!(record.last_result, Some(expected), "{at}");
        }
        let unique: BTreeSet<_> = requests.iter().map(|request| &request.run_id).collect();
        assert_eq!(
            unique.len(),
            requests.len(),
            "seed {seed}: a run started twice"
        );
        assert_eq!(
            fired_runs(&bench.events()).len(),
            states
                .iter()
                .filter(|state| match state {
                    State::StartedBefore => true,
                    State::CallEndsStarted => !reach_bound_first,
                    _ => false,
                })
                .count(),
            "seed {seed}: the window told each run it recorded started"
        );
    }
}

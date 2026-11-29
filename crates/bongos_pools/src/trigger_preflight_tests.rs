//! The preflight of a firing, the profile's environment of a trigger's run and the engine host's
//! keep-alive, over the trigger tests' bench (a real store in a temporary directory and a fake
//! run engine). The preflight's timeout runs on the test executor's clock; nothing sleeps.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use bongos_engine_host::HostBusySources;
use bongos_lanes::{EnvEdit, Problem};
use futures::channel::oneshot;
use gpui::{App, BorrowAppContext as _, Task, TestAppContext};
use settings::{Settings as _, SettingsStore};

use crate::triggers_tests::{Bench, entry, file, hours, manual, nightly, slot};
use crate::{
    FIRING_IN_PROGRESS, FireOutcome, FiringResult, PoolsProfileSource, TriggerBook, TriggerEvent,
    TriggerLimits, TriggerPreflight, TriggersSettings, register_host_busy,
};

fn problem(message: &str) -> Problem {
    Problem {
        requirement: "the drive for target is mounted".to_string(),
        message: message.to_string(),
        hint: Some("mount it".to_string()),
    }
}

fn claimed(outcome: FireOutcome) -> String {
    match outcome {
        FireOutcome::Claimed { run } => run,
        other => panic!("not claimed: {other:?}"),
    }
}

/// Registers a preflight that waits for the test to answer it: each firing's answer is sent on
/// the channel it pushes to `answers`, and `dropped` counts the checks dropped before they
/// resolved.
fn waiting_preflight(cx: &mut TestAppContext) -> (WaitingAnswers, Rc<Cell<u32>>) {
    let answers: WaitingAnswers = Rc::new(RefCell::new(Vec::new()));
    let dropped = Rc::new(Cell::new(0));
    let pushed = answers.clone();
    let counter = dropped.clone();
    cx.update(|cx| {
        TriggerPreflight::register(
            move |project, trigger, cx: &mut App| {
                let (send, receive) = oneshot::channel();
                pushed
                    .borrow_mut()
                    .push((project.to_string(), trigger.to_string(), send));
                let guard = DropCount {
                    count: counter.clone(),
                    resolved: false,
                };
                cx.spawn(async move |_| {
                    // The whole guard moves in, so it drops with the check's task.
                    let mut guard = guard;
                    let answer = receive.await.unwrap_or(Ok(()));
                    guard.resolved = true;
                    answer
                })
            },
            cx,
        )
    });
    (answers, dropped)
}

type WaitingAnswers = Rc<
    RefCell<
        Vec<(
            String,
            String,
            oneshot::Sender<Result<(), Vec<Problem>>>,
        )>,
    >,
>;

/// Counts one drop of a preflight check that did not resolve.
struct DropCount {
    count: Rc<Cell<u32>>,
    resolved: bool,
}

impl Drop for DropCount {
    fn drop(&mut self) {
        if !self.resolved {
            self.count.set(self.count.get() + 1);
        }
    }
}

fn answer(answers: &WaitingAnswers, result: Result<(), Vec<Problem>>) {
    let (_, _, send) = answers.borrow_mut().remove(0);
    send.send(result).ok();
}

/// The default settings, with the trigger settings registered.
fn use_settings(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        TriggersSettings::register(cx);
    });
}

fn set_keep_host_alive(on: bool, cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.triggers.get_or_insert_default().keep_host_alive = Some(on);
            });
        });
    });
}

fn working(cx: &mut TestAppContext) -> bool {
    cx.update(|cx| HostBusySources::working(cx))
}

fn keeping_alive(cx: &mut TestAppContext) -> bool {
    cx.update(|cx| HostBusySources::keeping_alive(cx))
}

// With no preflight registered a firing passes it and starts its run; with no profile its run
// gets no environment edits.
#[gpui::test]
fn no_preflight_passes_and_no_profile_gives_no_env(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    let run = claimed(bench.fire("nightly", manual(), cx));
    let record = bench.record("nightly");
    assert_eq!(record.last_result, Some(FiringResult::Started { run }));
    assert_eq!(record.firing, None);
    let requests = bench.engine.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].env.is_empty());
}

// A refused preflight is recorded as one failed firing with the problem's message, in the
// transaction that clears the marker, and no run is started.
#[gpui::test]
fn a_refused_preflight_records_one_failed_firing(cx: &mut TestAppContext) {
    let mut bench = Bench::new("p", &file(&[nightly("")]), cx);
    cx.update(|cx| {
        TriggerPreflight::register(
            |_, _, _| {
                Task::ready(Err(vec![problem(
                    "project profile verify failed: drive for target not mounted",
                )]))
            },
            cx,
        )
    });
    bench.at(hours(3));
    bench.sweep(cx);

    let why = "project profile verify failed: drive for target not mounted".to_string();
    let record = bench.record("nightly");
    let run = record.last_run.clone().expect("a run was reserved");
    assert_eq!(record.firing, None);
    assert_eq!(
        record.last_result,
        Some(FiringResult::Failed { why: why.clone() })
    );
    assert_eq!(record.history.len(), 1);
    assert_eq!(record.history[0].run.as_deref(), Some(run.as_str()));
    assert_eq!(
        record.history[0].result,
        Some(FiringResult::Failed { why: why.clone() })
    );
    assert!(bench.engine.requests().is_empty(), "no run is started");
    assert!(bench.triggers.starts().is_empty());
    assert_eq!(
        bench.events(),
        [TriggerEvent::Failed {
            project: "p".to_string(),
            trigger: "nightly".to_string(),
            why
        }]
    );
}

// An asynchronous preflight that resolves to problems later records the failed firing with
// their messages; until then the marker stays set and nothing starts.
#[gpui::test]
fn an_async_preflight_problem_records_the_failed_firing(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    let (answers, dropped) = waiting_preflight(cx);
    let run = claimed(bench.fire("nightly", manual(), cx));
    {
        let asked = answers.borrow();
        assert_eq!(asked.len(), 1);
        assert_eq!((asked[0].0.as_str(), asked[0].1.as_str()), ("p", "nightly"));
    }
    assert_eq!(
        bench.record("nightly").firing.map(|marker| marker.run),
        Some(run.clone())
    );
    assert!(bench.engine.requests().is_empty());

    answer(
        &answers,
        Err(vec![problem("the disk is full"), problem("no network")]),
    );
    cx.run_until_parked();
    let record = bench.record("nightly");
    assert_eq!(record.firing, None);
    assert_eq!(
        record.last_result,
        Some(FiringResult::Failed {
            why: "the disk is full; no network".to_string()
        })
    );
    assert!(bench.engine.requests().is_empty());
    assert!(bench.triggers.starts().is_empty());
    assert_eq!(dropped.get(), 0, "a resolved check is not dropped");
}

// A preflight that never resolves is given up at `triggers.preflight_timeout_seconds` on the
// executor's clock: one failed firing, the marker cleared, the check dropped once and the host's
// keep-alive released.
#[gpui::test]
fn a_preflight_that_never_resolves_times_out(cx: &mut TestAppContext) {
    let mut bench = Bench::new("p", &file(&[nightly("")]), cx);
    bench.triggers.set_limits(TriggerLimits {
        preflight_timeout: Duration::from_secs(1),
        ..TriggerLimits::default()
    });
    let book = TriggerBook::default();
    cx.update(|cx| {
        book.start(bench.triggers.clone(), cx);
        register_host_busy(book.clone(), cx);
    });
    let (_answers, dropped) = waiting_preflight(cx);
    assert!(!working(cx));
    let run = claimed(bench.fire("nightly", manual(), cx));
    assert!(working(cx), "a firing in its preflight keeps the host");
    bench.events();

    cx.executor().advance_clock(Duration::from_millis(999));
    cx.run_until_parked();
    assert!(bench.record("nightly").firing.is_some());
    assert!(working(cx));
    assert_eq!(dropped.get(), 0);

    cx.executor().advance_clock(Duration::from_millis(1));
    cx.run_until_parked();
    let why = "preflight timed out after 1 s".to_string();
    let record = bench.record("nightly");
    assert_eq!(record.firing, None);
    assert_eq!(record.last_run.as_deref(), Some(run.as_str()));
    assert_eq!(
        record.last_result,
        Some(FiringResult::Failed { why: why.clone() })
    );
    assert_eq!(record.history.len(), 1);
    assert!(bench.engine.requests().is_empty(), "no run is started");
    assert_eq!(dropped.get(), 1, "the check is dropped once");
    assert!(!working(cx), "the keep-alive is released");
    assert_eq!(
        bench.events(),
        [TriggerEvent::Failed {
            project: "p".to_string(),
            trigger: "nightly".to_string(),
            why
        }]
    );

    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    assert_eq!(dropped.get(), 1, "nothing is dropped twice");
}

// The preflight runs after the claim, so a second firing of the trigger while it runs is skipped
// as "a firing is in progress"; the first then starts one run.
#[gpui::test]
fn a_second_firing_during_the_preflight_is_skipped(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    let (answers, _dropped) = waiting_preflight(cx);
    bench.at(hours(3));
    bench.sweep(cx);
    let first = bench.record("nightly").firing.expect("claimed").run;

    assert_eq!(
        bench.fire("nightly", manual(), cx),
        FireOutcome::Skipped {
            why: FIRING_IN_PROGRESS.to_string()
        }
    );
    assert_eq!(
        bench.fire("nightly", slot(hours(3)), cx),
        FireOutcome::Duplicate
    );
    assert_eq!(answers.borrow().len(), 1, "only the first is preflighted");

    answer(&answers, Ok(()));
    cx.run_until_parked();
    assert_eq!(bench.engine.started(), [first.clone()]);
    let record = bench.record("nightly");
    assert_eq!(record.firing, None);
    assert_eq!(
        record.last_result,
        Some(FiringResult::Started { run: first })
    );
}

// Dropping a start while it waits on its preflight (a drain that gives it up) drops the check
// once, writes nothing more and releases the keep-alive; the claim's marker is left for the next
// writer start to settle.
#[gpui::test]
fn a_start_dropped_during_its_preflight_leaves_only_the_marker(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    let book = TriggerBook::default();
    cx.update(|cx| {
        book.start(bench.triggers.clone(), cx);
        register_host_busy(book.clone(), cx);
    });
    let (_answers, dropped) = waiting_preflight(cx);
    let run = claimed(bench.fire("nightly", manual(), cx));
    let before = bench.record("nightly");
    assert!(working(cx));

    drop(bench.triggers.starts().take_all());
    cx.run_until_parked();
    assert_eq!(dropped.get(), 1);
    assert!(!working(cx));
    let after = bench.record("nightly");
    assert_eq!(after, before, "the preflight writes nothing");
    assert_eq!(after.firing.map(|marker| marker.run), Some(run));
    assert!(bench.engine.requests().is_empty());
}

/// A profile whose trigger environment sets `A=1` and unsets `B`, and asks which project and
/// trigger it was asked for.
#[derive(Default)]
struct EnvProfile {
    asked: RefCell<Vec<(String, String)>>,
}

impl PoolsProfileSource for EnvProfile {
    fn trigger_env(&self, project: &str, trigger: &str) -> Vec<EnvEdit> {
        self.asked
            .borrow_mut()
            .push((project.to_string(), trigger.to_string()));
        vec![
            EnvEdit::Set {
                name: "A".to_string(),
                value: "1".to_string(),
            },
            EnvEdit::Unset {
                name: "B".to_string(),
            },
        ]
    }
}

// The profile's environment for a trigger goes to every run it starts: a run with no code tree
// and a run on a fresh tree of the project's repository.
#[gpui::test]
fn the_profile_gives_a_trigger_run_its_environment(cx: &mut TestAppContext) {
    let profile = Rc::new(EnvProfile::default());
    let text = file(&[
        nightly(""),
        entry(
            "build",
            "{ timer = { at = [\"04:00\"] } }",
            "{ workflow = \"build\", repo = \"app\" }",
            "",
        ),
    ]);
    let bench = Bench::with_profile(
        "p",
        &text,
        Some(profile.clone() as Rc<dyn PoolsProfileSource>),
        cx,
    );
    claimed(bench.fire("nightly", manual(), cx));
    claimed(bench.fire("build", manual(), cx));

    let expected = vec![
        EnvEdit::Set {
            name: "A".to_string(),
            value: "1".to_string(),
        },
        EnvEdit::Unset {
            name: "B".to_string(),
        },
    ];
    let requests = bench.engine.requests();
    assert_eq!(requests.len(), 2);
    assert!(matches!(
        requests[0].tree,
        bongos_workflow::RunTree::Fresh { repo: None, .. }
    ));
    assert_eq!(requests[0].env, expected);
    assert!(matches!(
        requests[1].tree,
        bongos_workflow::RunTree::Fresh { repo: Some(_), .. }
    ));
    assert_eq!(requests[1].env, expected);
    assert_eq!(
        *profile.asked.borrow(),
        [
            ("p".to_string(), "nightly".to_string()),
            ("p".to_string(), "build".to_string())
        ]
    );
}

// The firing source keeps the host while a firing is in progress and lets it go once the run
// started; the timer source keeps it only with `triggers.keep_host_alive` on, and only while a
// project's scheduler runs a timer trigger.
#[gpui::test]
fn the_host_stays_for_firings_and_with_keep_host_alive_for_timers(cx: &mut TestAppContext) {
    use_settings(cx);
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    let other = Bench::new(
        "q",
        &file(&[entry(
            "on-demand",
            "{ queue = \"fixes\" }",
            "{ workflow = \"check\" }",
            "",
        )]),
        cx,
    );
    let book = TriggerBook::default();
    cx.update(|cx| {
        book.start(other.triggers.clone(), cx);
        register_host_busy(book.clone(), cx);
    });
    let (answers, _dropped) = waiting_preflight(cx);

    // Busy from the claim until the run started.
    cx.update(|cx| book.start(bench.triggers.clone(), cx));
    claimed(bench.fire("nightly", manual(), cx));
    assert!(working(cx));
    answer(&answers, Ok(()));
    cx.run_until_parked();
    assert_eq!(bench.engine.started().len(), 1);
    assert!(!working(cx), "a started run keeps the host by itself");

    // A timer trigger keeps an idle host only with the setting on.
    assert!(!keeping_alive(cx));
    set_keep_host_alive(true, cx);
    assert!(keeping_alive(cx));
    book.stop("p");
    assert!(!keeping_alive(cx), "a drained project's timers do not keep it");
    set_keep_host_alive(false, cx);
    cx.update(|cx| book.resume("p", cx));
    assert!(!keeping_alive(cx));
}

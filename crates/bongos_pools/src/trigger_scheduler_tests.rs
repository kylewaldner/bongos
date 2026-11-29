//! The timers of the triggers: due and missed slots, catching up, clock jumps, firings of one
//! slot that race, the scheduler task and its drop, the starts in flight of several projects,
//! and the writer participant that starts the scheduler. The clock is the test's (gpui's fake
//! timer wakes the scheduler); nothing sleeps.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use bongos_engine_host::WriterParticipant as _;
use bongos_pools_model::{ProfileSchedule, Schedule, TimeOfDay};
use bongos_project_repo::{Git, Identity, LoadedProject, MAIN_BRANCH, ProjectRepo, StateHandle};
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_work::OpenProjectRepos;
use bongos_workflow::RunStatus;
use futures::StreamExt as _;
use gpui::{App, TestAppContext};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::checks::PoolsForChecks;
use crate::participant::PoolsParticipant;
use crate::triggers_tests::{
    Bench, RunEngine, TestTriggerHost, base, days, entry, file, hours, manual, minutes, nightly,
    utc_zone,
};
use crate::{
    FireOutcome, Firing, FiringKind, PoolsProfileSource, PoolsSettings, TRIGGERS_FILE, TriggerBook,
    TriggerEvent, TriggerEvents, WAKE_AT_MOST,
};

fn stamp_of(offset: chrono::Duration) -> Option<String> {
    Some(crate::triggers::stamp(&(base() + offset)))
}

fn hourly(extra: &str) -> String {
    entry(
        "hourly",
        "{ timer = { every = \"1h\" } }",
        "{ workflow = \"check\" }",
        extra,
    )
}

/// Ends every run of `bench` that is still going.
fn end_runs(bench: &Bench) {
    for run in bench.engine.started() {
        bench.engine.set(&run, RunStatus::Succeeded);
    }
}

// A slot within the tolerance (30 minutes) is due and fires; an older one is missed, recorded
// "missed 03:00, not caught up", and `last_slot` moves past it.
#[gpui::test]
fn a_slot_older_than_the_tolerance_is_missed(cx: &mut TestAppContext) {
    let mut bench = Bench::new("p", &file(&[nightly("")]), cx);
    bench.at(hours(3));
    bench.sweep(cx);
    end_runs(&bench);
    bench.events();

    bench.at(days(1) + hours(3) + minutes(30));
    bench.sweep(cx);
    assert_eq!(
        bench.engine.requests().len(),
        2,
        "30 minutes late is still due"
    );
    end_runs(&bench);
    bench.events();

    bench.at(days(2) + hours(3) + minutes(31));
    bench.sweep(cx);
    assert_eq!(
        bench.engine.requests().len(),
        2,
        "31 minutes late is missed"
    );
    let record = bench.record("nightly");
    assert_eq!(record.last_slot, stamp_of(days(2) + hours(3)));
    assert_eq!(record.last_fired, stamp_of(days(1) + hours(3)));
    let missed = record.history.last().unwrap();
    assert_eq!(missed.firing, FiringKind::Missed);
    assert_eq!(missed.note.as_deref(), Some("missed 03:00, not caught up"));
    assert_eq!(
        bench.events(),
        [TriggerEvent::Missed {
            project: "p".to_string(),
            trigger: "nightly".to_string(),
            slot: stamp_of(days(2) + hours(3)).unwrap(),
            note: "missed 03:00, not caught up".to_string(),
        }]
    );
    bench.sweep(cx);
    assert_eq!(
        bench.record("nightly"),
        record,
        "a missed slot is recorded once"
    );
}

// With `catch_up` the latest missed slot fires once, however many were missed.
#[gpui::test]
fn catch_up_fires_the_latest_missed_slot_once(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &file(&[hourly("catch_up = true")]), cx);
    bench.sweep(cx);
    bench.at(hours(5) + minutes(45));
    bench.sweep(cx);
    assert_eq!(bench.engine.requests().len(), 1);
    let record = bench.record("hourly");
    assert_eq!(record.last_slot, stamp_of(hours(5)));
    assert_eq!(record.last_fired, stamp_of(hours(5)));
    assert!(
        record
            .history
            .iter()
            .all(|entry| entry.firing != FiringKind::Missed),
        "caught-up slots are not recorded missed"
    );
}

// Missed and due slots in one sweep: the due one fires, the missed ones are recorded, and
// `last_slot` never passes the due slot before it fires.
#[gpui::test]
fn missed_and_due_slots_in_one_sweep(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &file(&[hourly("")]), cx);
    bench.sweep(cx);
    bench.at(hours(3) + minutes(10));
    bench.sweep(cx);
    assert_eq!(bench.engine.requests().len(), 1);
    let record = bench.record("hourly");
    assert_eq!(record.last_slot, stamp_of(hours(3)));
    assert_eq!(record.last_fired, stamp_of(hours(3)));
    let missed: Vec<Option<String>> = record
        .history
        .iter()
        .filter(|entry| entry.firing == FiringKind::Missed)
        .map(|entry| entry.slot.clone())
        .collect();
    assert_eq!(missed, [stamp_of(hours(1)), stamp_of(hours(2))]);
}

// A clock that jumps back and forth moves the next slot; no slot fires twice.
#[gpui::test]
fn a_clock_jump_does_not_fire_a_slot_twice(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    bench.at(hours(3));
    bench.sweep(cx);
    end_runs(&bench);
    for offset in [
        hours(2) + minutes(50),
        hours(3) + minutes(5),
        minutes(-600),
        hours(3),
    ] {
        bench.at(offset);
        bench.sweep(cx);
    }
    assert_eq!(bench.engine.requests().len(), 1);
    bench.at(days(1) + hours(3));
    bench.sweep(cx);
    assert_eq!(bench.engine.requests().len(), 2);
}

// Two firings of one slot give one run: the start-up sweep and a scheduled call from outside,
// in either order, and two such calls on one host, also before any start returned.
#[gpui::test]
fn two_firings_of_one_slot_give_one_run(cx: &mut TestAppContext) {
    for order in 0..3 {
        let bench = Bench::new("p", &file(&[nightly("")]), cx);
        bench.at(hours(3) + minutes(1));
        let slot = bench.triggers.scheduled_slot("nightly").unwrap();
        assert_eq!(slot, base() + hours(3));
        let scheduled = Firing::Scheduled { slot };
        // Each pair runs before either start returns.
        let outcomes = cx.update(|cx| match order {
            0 => {
                bench.triggers.sweep(cx);
                vec![bench.triggers.fire("nightly", scheduled.clone(), cx)]
            }
            1 => {
                let first = bench.triggers.fire("nightly", scheduled.clone(), cx);
                bench.triggers.sweep(cx);
                vec![first]
            }
            _ => vec![
                bench.triggers.fire("nightly", scheduled.clone(), cx),
                bench.triggers.fire("nightly", scheduled.clone(), cx),
            ],
        });
        cx.run_until_parked();
        match order {
            0 => assert_eq!(outcomes, [FireOutcome::Duplicate]),
            1 => assert!(matches!(outcomes[0], FireOutcome::Claimed { .. })),
            _ => {
                assert!(matches!(outcomes[0], FireOutcome::Claimed { .. }));
                assert_eq!(outcomes[1], FireOutcome::Duplicate);
            }
        }
        // And once the start returned.
        assert_eq!(
            bench.fire("nightly", scheduled.clone(), cx),
            FireOutcome::Duplicate
        );
        bench.sweep(cx);
        assert_eq!(bench.engine.requests().len(), 1, "order {order}");
        assert_eq!(bench.engine.started().len(), 1, "order {order}");
        assert!(bench.triggers.starts().is_empty());
    }
}

// The scheduler sweeps at once, then wakes at most every 60 seconds with gpui's timer and reads
// the clock again; once its task is dropped no claim begins, and a resumed one fires again.
#[gpui::test]
fn the_scheduler_wakes_for_its_slot_and_stops_when_dropped(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    let book = TriggerBook::default();
    bench.at(hours(2) + minutes(59));
    cx.update(|cx| book.start(bench.triggers.clone(), cx));
    cx.run_until_parked();
    assert!(bench.engine.requests().is_empty());

    bench.at(hours(3));
    cx.executor().advance_clock(WAKE_AT_MOST);
    cx.run_until_parked();
    assert_eq!(bench.engine.requests().len(), 1);
    end_runs(&bench);

    assert!(book.stop("p"));
    assert!(!book.is_scheduling("p"));
    bench.at(days(1) + hours(3));
    cx.executor().advance_clock(WAKE_AT_MOST * 2);
    cx.run_until_parked();
    assert_eq!(
        bench.engine.requests().len(),
        1,
        "a stopped scheduler claims nothing"
    );
    assert_eq!(bench.record("nightly").last_slot, stamp_of(hours(3)));

    assert!(cx.update(|cx| book.resume("p", cx)));
    cx.run_until_parked();
    assert_eq!(bench.engine.requests().len(), 2);

    // Dropping the triggers ends the scheduler too.
    end_runs(&bench);
    drop(book.remove("p"));
    bench.at(days(2) + hours(3));
    cx.executor().advance_clock(WAKE_AT_MOST * 2);
    cx.run_until_parked();
    assert_eq!(bench.engine.requests().len(), 2);
}

// A start in flight leaves the list once its result is recorded; dropping its task cancels the
// start before it calls the engine, and its marker stays for the next writer start to settle.
#[gpui::test]
fn a_dropped_start_leaves_its_marker(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    let run = match cx.update(|cx| bench.triggers.fire("nightly", manual(), cx)) {
        FireOutcome::Claimed { run } => run,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        bench.triggers.starts().runs(),
        [("nightly".to_string(), run.clone())]
    );
    let taken = bench.triggers.starts().take_all();
    assert_eq!(taken.len(), 1);
    drop(taken);
    cx.run_until_parked();
    assert!(bench.engine.requests().is_empty());
    let record = bench.record("nightly");
    assert_eq!(record.firing.map(|marker| marker.run), Some(run));
    assert_eq!(record.last_result, None);
    assert!(bench.triggers.starts().is_empty());
}

// Several projects at once: each has its own triggers, records and starts in flight.
#[gpui::test]
fn several_projects_fire_on_their_own(cx: &mut TestAppContext) {
    let first = Bench::new("p", &file(&[nightly("")]), cx);
    let second = Bench::new("q", &file(&[nightly("")]), cx);
    let book = TriggerBook::default();
    for bench in [&first, &second] {
        bench.at(hours(3));
    }
    cx.update(|cx| {
        book.start(first.triggers.clone(), cx);
        book.start(second.triggers.clone(), cx);
        first.triggers.fire("nightly", manual(), cx);
        second.triggers.fire("nightly", manual(), cx);
    });
    assert_eq!(first.triggers.starts().len(), 1);
    assert_eq!(second.triggers.starts().len(), 1);
    cx.run_until_parked();
    assert_eq!(book.projects(), ["p", "q"]);
    for bench in [&first, &second] {
        // The manual firing, then the scheduler's sweep of the 03:00 slot skipped beside it,
        // or fired after it: never two runs at once.
        assert_eq!(bench.engine.started().len(), 1);
        assert!(bench.triggers.starts().is_empty());
        assert_eq!(bench.record("nightly").last_slot, stamp_of(hours(3)));
    }
    assert!(book.stop("p"));
    assert!(book.is_scheduling("q"));
}

/// A profile that gives `nightly` a schedule of its own, with its own `catch_up`.
struct Profile;

impl PoolsProfileSource for Profile {
    fn schedule(&self, _project: &str, trigger: &str) -> Option<ProfileSchedule> {
        (trigger == "nightly").then(|| ProfileSchedule {
            schedule: Schedule::At {
                times: vec![TimeOfDay { hour: 5, minute: 0 }],
                days: None,
            },
            catch_up: Some(true),
        })
    }
}

// The profile's schedule wins over the declaration's, with its own `catch_up`.
#[gpui::test]
fn the_profiles_schedule_wins(cx: &mut TestAppContext) {
    let bench = Bench::with_profile("p", &file(&[nightly("")]), Some(Rc::new(Profile)), cx);
    bench.at(hours(3));
    bench.sweep(cx);
    assert!(bench.engine.requests().is_empty());
    bench.at(hours(4));
    bench.sweep(cx);
    bench.at(days(1) + hours(1));
    bench.sweep(cx);
    assert_eq!(bench.engine.requests().len(), 1, "05:00 was caught up");
    assert_eq!(bench.record("nightly").last_slot, stamp_of(hours(5)));
}

/// A project repository `p` in `root` whose committed definitions hold `triggers` as
/// `triggers/triggers.toml`, that commit verified in its open state store.
async fn trigger_project(root: &std::path::Path, triggers: &str) -> ProjectRepo {
    project_with(root, &[(TRIGGERS_FILE, triggers)]).await
}

/// A project `p` whose one commit, the verified one, has `files` in its definitions.
async fn project_with(root: &std::path::Path, files: &[(&str, &str)]) -> ProjectRepo {
    let location = crate::broker_tests::location(root, "p");
    let definitions = location.repository.join(DEFINITIONS_DIR);
    let project = ("project.toml", "schema = 1\nid = \"p\"\ntitle = \"P\"\n");
    for (path, text) in std::iter::once(&project).chain(files) {
        let path = definitions.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    std::fs::create_dir_all(&location.files).unwrap();
    let git = Git::locate().expect("git is installed").isolated();
    git.init_repo(&location.repository, MAIN_BRANCH)
        .await
        .unwrap();
    git.commit_all(&location.repository, "create", &Identity::default())
        .await
        .unwrap();
    let commit = git
        .rev_parse(&location.repository, MAIN_BRANCH)
        .await
        .unwrap();
    let writer = crate::store_test_support::writer(&location);
    writer
        .transact(|tx| tx.set_verified_commit(&commit, Arc::new(crate::lanes_tests::definitions())))
        .unwrap();
    ProjectRepo::new(location, git).with_state(StateHandle::Writer(writer))
}

/// Pools on, the machine store in `machine`, and `repo` the only open project.
fn use_pools_settings(cx: &mut TestAppContext, machine: &std::path::Path, repo: &ProjectRepo) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        PoolsSettings::register(cx);
        PoolsSettings::override_global(
            PoolsSettings {
                enabled: true,
                machine_store_dir: Some(machine.to_path_buf()),
                poll_interval: std::time::Duration::from_millis(250),
                lock_timeout: std::time::Duration::from_secs(5),
                mixed_head: std::time::Duration::from_secs(5),
                guard_interval: std::time::Duration::from_secs(5),
                guard_settle: std::time::Duration::from_secs(5),
                guard_script_timeout: std::time::Duration::from_secs(30),
                max_hold: None,
            },
            cx,
        );
        OpenProjectRepos::list_for_test(LoadedProject::new(repo.clone()), cx);
    });
}

// A real writer start (the pinned verified commit's `triggers/triggers.toml`) opens the broker
// and starts the project's scheduler, whose first sweep fires the due slot; its starts go to the
// broker's list; a drain stops the scheduler and a take-back runs it again.
#[gpui::test]
async fn a_writer_start_runs_the_scheduler(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let machine = TempDir::new().unwrap();
    let repo = trigger_project(root.path(), &file(&[nightly("")])).await;
    let writer = repo
        .state()
        .and_then(|state| state.writer())
        .unwrap()
        .clone();
    use_pools_settings(cx, machine.path(), &repo);
    let engine = Rc::new(RunEngine::default());
    let now = Rc::new(Cell::new(base() + hours(3) + minutes(5)));
    let clock = now.clone();
    let book = TriggerBook::default();
    let events = TriggerEvents::default();
    let mut heard = events.subscribe();
    let checks = PoolsForChecks::new();
    let notices: Rc<RefCell<Vec<String>>> = Rc::default();
    let told = notices.clone();
    let participant = PoolsParticipant::new(checks.clone())
        .with_triggers(book.clone(), events)
        .with_engine(
            engine.clone(),
            Rc::new(move |_: &str, text: &str, _: &mut App| told.borrow_mut().push(text.into())),
        )
        .with_trigger_world(
            Rc::new(move || clock.get()),
            utc_zone(),
            Rc::new(TestTriggerHost {
                repo: root.path().join("app"),
                unattended: Cell::new(true),
            }),
        );

    cx.update(|cx| participant.started("p", cx));
    let fired = heard.next().await.expect("the scheduler fires");
    cx.run_until_parked();
    let run = crate::read_trigger(&writer, "nightly")
        .unwrap()
        .unwrap()
        .last_run
        .unwrap();
    assert_eq!(
        fired,
        TriggerEvent::Fired {
            project: "p".to_string(),
            trigger: "nightly".to_string(),
            run: run.clone(),
        }
    );
    assert_eq!(engine.started(), [run]);
    assert!(book.is_scheduling("p"));

    // The firings' starts are kept in the broker's list.
    let broker = checks.broker("p").expect("the broker opened");
    let triggers = book.get("p").unwrap();
    end_runs_of(&engine);
    cx.update(|cx| triggers.fire("nightly", manual(), cx));
    assert_eq!(broker.starts().len(), 1);
    cx.run_until_parked();
    assert!(broker.starts().is_empty());
    assert_eq!(engine.started().len(), 2);

    let drained = cx.update(|cx| participant.drain("p", cx));
    drained.await;
    assert!(!book.is_scheduling("p"));
    cx.update(|cx| participant.undrain("p", cx)).unwrap();
    assert!(book.is_scheduling("p"));
    assert!(notices.borrow().is_empty());
}

fn end_runs_of(engine: &RunEngine) {
    for run in engine.started() {
        engine.set(&run, RunStatus::Succeeded);
    }
}

/// The engine host's triggers of `bench`'s project: over the same store and clock (the writer
/// moved to it), with an engine and listeners of their own.
fn host_triggers(
    bench: &Bench,
    cx: &mut TestAppContext,
) -> (
    crate::Triggers,
    Rc<RunEngine>,
    futures::channel::mpsc::UnboundedReceiver<TriggerEvent>,
) {
    let engine = Rc::new(RunEngine::default());
    let events = TriggerEvents::default();
    let heard = events.subscribe();
    let clock = bench.now.clone();
    let triggers = cx.update(|cx| {
        crate::Triggers::new(crate::TriggersParts {
            project: "p".to_string(),
            writer: Arc::downgrade(&bench.writer),
            engine: engine.clone(),
            host: bench.host.clone(),
            profile: None,
            clock: Rc::new(move || clock.get()),
            zone: utc_zone(),
            limits: crate::TriggerLimits::default(),
            starts: crate::InFlightStarts::default(),
            events,
            foreground: cx.foreground_executor().clone(),
            background: cx.background_executor().clone(),
        })
    });
    triggers.set_text(&file(&[nightly("")]));
    (triggers, engine, heard)
}

fn heard_now(
    heard: &mut futures::channel::mpsc::UnboundedReceiver<TriggerEvent>,
) -> Vec<TriggerEvent> {
    let mut events = Vec::new();
    while let Ok(event) = heard.try_recv() {
        events.push(event);
    }
    events
}

// A window handing over to a host: the drain stops the window's timers and refuses every firing
// of its triggers before the host starts, so the next slot fires once, in the host.
#[gpui::test]
fn handover_stops_the_windows_timers_and_the_host_fires_the_next_slot(cx: &mut TestAppContext) {
    let mut window = Bench::new("p", &file(&[nightly("")]), cx);
    let window_book = TriggerBook::default();
    window.at(hours(1));
    cx.update(|cx| window_book.start(window.triggers.clone(), cx));
    cx.run_until_parked();

    // The drain, before the host's start.
    window.at(hours(2));
    assert!(window_book.stop("p"));
    assert!(!window_book.is_scheduling("p"));
    assert_eq!(
        cx.update(|cx| window.triggers.fire("nightly", manual(), cx)),
        FireOutcome::Refused {
            why: crate::triggers::DRAINING.to_string()
        },
        "no claim begins in the window once it drains"
    );
    let (host, host_engine, mut host_heard) = host_triggers(&window, cx);
    let host_book = TriggerBook::default();
    cx.update(|cx| host_book.start(host, cx));
    cx.run_until_parked();
    assert!(host_engine.requests().is_empty(), "no slot is due yet");

    window.at(hours(3));
    cx.executor().advance_clock(WAKE_AT_MOST * 2);
    cx.run_until_parked();
    assert!(
        window.engine.requests().is_empty(),
        "the window fired nothing"
    );
    assert!(window.events().is_empty());
    assert_eq!(host_engine.requests().len(), 1, "the host fired the slot");
    let run = crate::read_trigger(&window.writer, "nightly")
        .unwrap()
        .unwrap()
        .last_run
        .unwrap();
    assert_eq!(
        heard_now(&mut host_heard),
        [TriggerEvent::Fired {
            project: "p".to_string(),
            trigger: "nightly".to_string(),
            run,
        }]
    );
    assert_eq!(window.record("nightly").last_slot, stamp_of(hours(3)));
}

// A failed handover (the host dies before it starts): the take-back accepts firings again and
// runs the window's scheduler, which fires the next slot once.
#[gpui::test]
fn handover_take_back_starts_the_windows_timers_again(cx: &mut TestAppContext) {
    let window = Bench::new("p", &file(&[nightly("")]), cx);
    let book = TriggerBook::default();
    window.at(hours(1));
    cx.update(|cx| book.start(window.triggers.clone(), cx));
    cx.run_until_parked();
    assert!(book.stop("p"));
    assert!(window.triggers.is_drained());

    window.at(hours(3));
    cx.executor().advance_clock(WAKE_AT_MOST * 2);
    cx.run_until_parked();
    assert!(
        window.engine.requests().is_empty(),
        "nothing fires while drained"
    );

    assert!(cx.update(|cx| book.resume("p", cx)));
    assert!(!window.triggers.is_drained());
    cx.run_until_parked();
    assert_eq!(window.engine.requests().len(), 1, "the slot fires once");
    cx.executor().advance_clock(WAKE_AT_MOST * 2);
    cx.run_until_parked();
    assert_eq!(window.engine.requests().len(), 1);
}

// The production start of the participant: the broker opens over the pinned verified commit,
// declares the pools of its `pools/pools.toml` and runs guard scripts from that copy. A drain
// stops the scheduler and refuses firings; a start after a finished handover (the broker still
// drained) closes the drained broker and opens a fresh one, which declares the pools again and
// takes requests.
#[gpui::test]
async fn handover_a_start_after_a_finished_handover_opens_a_fresh_broker(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let machine = TempDir::new().unwrap();
    let pools = "schema = 1\n[[pool]]\nname = \"db\"\nkind = \"mutex\"\n";
    let repo = project_with(
        root.path(),
        &[
            (crate::POOLS_FILE, pools),
            (TRIGGERS_FILE, &file(&[nightly("")])),
        ],
    )
    .await;
    use_pools_settings(cx, machine.path(), &repo);
    let engine = Rc::new(RunEngine::default());
    let now = Rc::new(Cell::new(base() + hours(3)));
    let clock = now.clone();
    let book = TriggerBook::default();
    let events = TriggerEvents::default();
    let mut heard = events.subscribe();
    let checks = PoolsForChecks::new();
    let (opened, mut inserted) = futures::channel::mpsc::unbounded();
    checks.on_insert(move |broker| {
        opened.unbounded_send(broker.clone()).ok();
    });
    let participant = PoolsParticipant::new(checks.clone())
        .with_triggers(book.clone(), events)
        .with_engine(engine.clone(), Rc::new(|_: &str, _: &str, _: &mut App| {}))
        .with_trigger_world(
            Rc::new(move || clock.get()),
            utc_zone(),
            Rc::new(TestTriggerHost {
                repo: root.path().join("app"),
                unattended: Cell::new(true),
            }),
        );

    cx.update(|cx| participant.started("p", cx));
    let first = inserted.next().await.expect("the broker opens");
    // The scheduler starts once the verified commit's triggers are read: its first sweep fires.
    heard.next().await.expect("the 03:00 slot fires");
    cx.run_until_parked();
    end_runs_of(&engine);
    let definitions = first.definitions().expect("a pinned copy");
    assert!(definitions.join(crate::POOLS_FILE).is_file());
    assert!(first.tables().0.pools.contains_key("db"), "declared");
    let request = |owner: &str, pool: &str| {
        crate::broker_tests::ask(owner, &[crate::broker_tests::need(pool)])
    };
    let granted = crate::broker_tests::watch(cx, first.acquire(request("x", "db")));
    cx.run_until_parked();
    drop(crate::broker_tests::lease(&granted));
    assert!(book.is_scheduling("p"));

    cx.update(|cx| participant.drain("p", cx)).await;
    assert!(first.is_draining());
    assert!(!book.is_scheduling("p"));
    let triggers = book.get("p").unwrap();
    assert_eq!(
        cx.update(|cx| triggers.fire("nightly", manual(), cx)),
        FireOutcome::Refused {
            why: crate::triggers::DRAINING.to_string()
        }
    );

    // The host wrote and let the writer go; this process writes again, the next day.
    now.set(base() + days(1) + hours(3));
    cx.update(|cx| participant.started("p", cx));
    let fresh = inserted.next().await.expect("a fresh broker opens");
    heard
        .next()
        .await
        .expect("the next slot fires from the fresh start");
    cx.run_until_parked();
    assert_eq!(engine.started().len(), 2, "one firing per slot");
    assert!(!Rc::ptr_eq(&first, &fresh));
    assert!(first.is_draining(), "the drained broker is closed");
    assert!(first.given_up().is_empty());
    assert!(!fresh.is_draining());
    assert!(fresh.tables().0.pools.contains_key("db"));
    let granted = crate::broker_tests::watch(cx, fresh.acquire(request("y", "db")));
    cx.run_until_parked();
    drop(crate::broker_tests::lease(&granted));
    assert!(book.is_scheduling("p"), "the fresh start runs the timers");
    assert!(!book.get("p").unwrap().is_drained());
}

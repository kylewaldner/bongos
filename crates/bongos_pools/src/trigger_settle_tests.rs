//! The writer start's settle of the `firing` markers a dead writer left, and the `triggers`
//! state exporter. A writer killed between the claim and the start is a claim whose start task is
//! dropped before it ran; the next writer is new triggers over the same store, started through
//! the book (step 0, then the first sweep). The clock is the test's, pinned and moved by
//! offsets; every store is in its own temporary directory; nothing sleeps.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use bongos_lanes::JobEngine as _;
use bongos_pools_model::{Claim, ClaimBy, Item, ItemState, QUEUES_NAMESPACE, Stamp};
use bongos_project_repo::StateExporter as _;
use bongos_workflow::RunStatus;
use gpui::TestAppContext;

use crate::triggers::{get_record, put_record, stamp};
use crate::triggers_tests::{
    Bench, base, days, entry, file, hours, manual, minutes, nightly, utc_zone,
};
use crate::{
    FIRING_IN_PROGRESS, FireOutcome, Firing, FiringKind, FiringResult, InFlightStarts,
    SettledMarkers, TriggerBook, TriggerEvents, TriggerLimits, Triggers, TriggersExporter,
    TriggersParts, read_all_items, read_trigger,
};

fn stamp_of(offset: chrono::Duration) -> Option<String> {
    Some(stamp(&(base() + offset)))
}

fn at_slot(offset: chrono::Duration) -> Firing {
    Firing::Scheduled {
        slot: base() + offset,
    }
}

/// Claims `firing` of `name` and kills the writer before the start ran: the start task is
/// dropped unpolled, so the claim's marker is left. The reserved run.
fn claim_and_die(bench: &Bench, name: &str, firing: Firing, cx: &mut TestAppContext) -> String {
    let run = cx.update(|cx| match bench.triggers.fire(name, firing, cx) {
        FireOutcome::Claimed { run } => {
            drop(bench.triggers.starts().take_all());
            run
        }
        other => panic!("{other:?}"),
    });
    cx.run_until_parked();
    let marker = bench
        .record(name)
        .firing
        .expect("the claim's marker is left");
    assert_eq!(marker.run, run);
    run
}

/// The triggers of the next writer of `bench`'s store: the same store, engine, clock and
/// declarations, with a list of starts in flight of its own.
pub(crate) fn next_writer(bench: &Bench, cx: &mut TestAppContext) -> Triggers {
    let clock = bench.now.clone();
    let triggers = cx.update(|cx| {
        Triggers::new(TriggersParts {
            project: bench.triggers.project().to_string(),
            writer: Arc::downgrade(&bench.writer),
            engine: bench.engine.clone(),
            host: bench.host.clone(),
            profile: None,
            clock: Rc::new(move || clock.get()),
            zone: utc_zone(),
            limits: TriggerLimits::default(),
            starts: InFlightStarts::default(),
            events: TriggerEvents::default(),
            foreground: cx.foreground_executor().clone(),
            background: cx.background_executor().clone(),
        })
    });
    triggers.set_decls(bench.triggers.decls().as_ref().clone());
    triggers
}

/// Starts `triggers` as a writer start does, and lets the first sweep's starts finish.
pub(crate) fn start_writer(triggers: &Triggers, cx: &mut TestAppContext) -> TriggerBook {
    let book = TriggerBook::default();
    cx.update(|cx| book.start(triggers.clone(), cx));
    cx.run_until_parked();
    book
}

fn end_runs(bench: &Bench) {
    for run in bench.engine.started() {
        bench.engine.set(&run, RunStatus::Succeeded);
    }
}

/// Day 0's 03:00 fired and its run ended; day 1's 03:00 claimed at 03:01 by a writer that died
/// before the start.
fn killed_on_day_one(cx: &mut TestAppContext) -> (Bench, String, String) {
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    bench.at(hours(2));
    bench.sweep(cx);
    bench.at(hours(3) + minutes(1));
    bench.sweep(cx);
    let first = bench.last_run("nightly");
    end_runs(&bench);
    bench.at(days(1) + hours(3) + minutes(1));
    let dead = claim_and_die(&bench, "nightly", at_slot(days(1) + hours(3)), cx);
    let record = bench.record("nightly");
    assert_eq!(record.last_slot, stamp_of(days(1) + hours(3)));
    assert_eq!(bench.engine.requests().len(), 1);
    (bench, first, dead)
}

// A writer killed between the claim and the start leaves a marker; the next writer hands the
// slot back before its sweep, which fires it once while it is within the tolerance.
#[gpui::test]
fn a_handed_back_slot_fires_once_within_the_tolerance(cx: &mut TestAppContext) {
    let (bench, _first, dead) = killed_on_day_one(cx);
    bench.at(days(1) + hours(3) + minutes(10));
    let next = next_writer(&bench, cx);
    let book = start_writer(&next, cx);

    assert_eq!(
        bench.engine.requests().len(),
        2,
        "the slot fired once again"
    );
    let record = bench.record("nightly");
    assert_eq!(record.firing, None);
    let run = record.last_run.clone().unwrap();
    assert_ne!(run, dead, "the new firing reserved a new run");
    assert!(
        !bench.engine.knows(&dead),
        "the dead claim's run never started"
    );
    assert_eq!(
        record.last_result,
        Some(FiringResult::Started { run: run.clone() })
    );
    assert_eq!(record.last_slot, stamp_of(days(1) + hours(3)));
    assert_eq!(record.last_fired, stamp_of(days(1) + hours(3)));
    let day_one: Vec<_> = record
        .history
        .iter()
        .filter(|entry| entry.slot == stamp_of(days(1) + hours(3)))
        .collect();
    assert_eq!(day_one.len(), 1, "the handed-back entry is gone");
    assert_eq!(day_one[0].run.as_deref(), Some(run.as_str()));

    // A second writer start (or a later sweep) does not fire it again.
    drop(book);
    let again = next_writer(&bench, cx);
    start_writer(&again, cx);
    assert_eq!(bench.engine.requests().len(), 2);
}

// ... and records it missed once it is older than the tolerance; `last_fired` is the previous
// day's slot again.
#[gpui::test]
fn a_handed_back_slot_past_the_tolerance_is_missed(cx: &mut TestAppContext) {
    let (bench, first, _dead) = killed_on_day_one(cx);
    bench.at(days(1) + hours(3) + minutes(31));
    let next = next_writer(&bench, cx);
    start_writer(&next, cx);

    assert_eq!(bench.engine.requests().len(), 1, "nothing fired");
    let record = bench.record("nightly");
    assert_eq!(record.firing, None);
    assert_eq!(record.last_slot, stamp_of(days(1) + hours(3)));
    assert_eq!(record.last_fired, stamp_of(hours(3)));
    assert_eq!(record.last_run, Some(first));
    let last = record.history.last().unwrap();
    assert_eq!(last.firing, FiringKind::Missed);
    assert_eq!(last.note.as_deref(), Some("missed 03:00, not caught up"));
}

// Step 0 on its own: what it hands back, and that it writes the claim's state back exactly.
#[gpui::test]
fn step_zero_restores_what_the_claim_replaced(cx: &mut TestAppContext) {
    let (bench, first, _dead) = killed_on_day_one(cx);
    let before = bench.record("nightly");
    let next = next_writer(&bench, cx);
    let settled = cx.update(|cx| next.settle_markers(cx));
    assert_eq!(
        settled,
        SettledMarkers {
            started: Vec::new(),
            handed_back: vec!["nightly".to_string()],
        }
    );
    let record = bench.record("nightly");
    assert_eq!(record.last_slot, stamp_of(hours(3)));
    assert_eq!(record.last_fired, stamp_of(hours(3)));
    assert_eq!(record.last_run, Some(first));
    assert_eq!(record.firing, None);
    assert_eq!(record.history.len(), before.history.len() - 1);
    assert_eq!(record.last_result, before.last_result);
}

// A marker whose run exists (its run.toml was written before the writer died) is cleared as
// started at the next writer start: the slot is not fired again, and the next slot fires.
#[gpui::test]
fn a_marker_whose_run_exists_is_cleared_as_started(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    bench.at(hours(2));
    bench.sweep(cx);
    bench.at(hours(3) + minutes(1));
    let run = claim_and_die(&bench, "nightly", at_slot(hours(3)), cx);
    bench.engine.insert_run(&run, "check", RunStatus::Running);

    bench.at(hours(3) + minutes(5));
    let next = next_writer(&bench, cx);
    let mut heard = next.events().subscribe();
    let book = start_writer(&next, cx);
    assert!(
        bench.engine.requests().is_empty(),
        "the slot is not fired again"
    );
    let record = bench.record("nightly");
    assert_eq!(record.firing, None);
    assert_eq!(
        record.last_result,
        Some(FiringResult::Started { run: run.clone() })
    );
    assert_eq!(
        record.history.last().unwrap().result,
        Some(FiringResult::Started { run: run.clone() })
    );
    assert_eq!(record.last_slot, stamp_of(hours(3)));
    assert!(matches!(
        heard.try_recv(),
        Ok(crate::TriggerEvent::Fired { run: told, .. }) if told == run
    ));

    // The next slot fires normally once the run ended: the marker blocks nothing.
    bench.engine.set(&run, RunStatus::Succeeded);
    bench.at(days(1) + hours(3));
    cx.update(|cx| next.sweep(cx));
    cx.run_until_parked();
    assert_eq!(bench.engine.requests().len(), 1);
    let record = bench.record("nightly");
    assert_eq!(record.last_slot, stamp_of(days(1) + hours(3)));
    assert!(matches!(
        record.last_result,
        Some(FiringResult::Started { .. })
    ));
    drop(book);
}

// With no marker step 0 writes nothing, also over records of earlier firings.
#[gpui::test]
fn with_no_marker_step_zero_writes_nothing(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    let next = next_writer(&bench, cx);
    let generation = bench.writer.generation().unwrap();
    assert_eq!(
        cx.update(|cx| next.settle_markers(cx)),
        SettledMarkers::default()
    );
    assert_eq!(bench.writer.generation().unwrap(), generation);

    bench.at(hours(3));
    bench.sweep(cx);
    end_runs(&bench);
    let generation = bench.writer.generation().unwrap();
    let record = bench.record("nightly");
    assert_eq!(
        cx.update(|cx| next.settle_markers(cx)),
        SettledMarkers::default()
    );
    assert_eq!(bench.writer.generation().unwrap(), generation);
    assert_eq!(bench.record("nightly"), record);
}

// A marker whose start is in flight in this process is not a dead writer's: step 0 leaves it,
// and the start settles it.
#[gpui::test]
fn a_start_in_flight_here_is_left_to_its_task(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    let settled = cx.update(|cx| {
        let outcome = bench.triggers.fire("nightly", manual(), cx);
        assert!(matches!(outcome, FireOutcome::Claimed { .. }));
        bench.triggers.settle_markers(cx)
    });
    assert_eq!(settled, SettledMarkers::default());
    cx.run_until_parked();
    assert_eq!(bench.engine.requests().len(), 1);
    let record = bench.record("nightly");
    assert_eq!(record.firing, None);
    assert!(matches!(
        record.last_result,
        Some(FiringResult::Started { .. })
    ));
}

fn queue_item(seq: u64, state: ItemState, claim: Option<Claim>) -> Item {
    Item {
        scope: None,
        id: format!("0193item-0000-7000-8000-00000000000{seq}"),
        queue: "fixes".to_string(),
        seq,
        fields: BTreeMap::new(),
        state,
        attempts: 0,
        claim,
        failures: Vec::new(),
        pushed: Stamp {
            by: "kim".to_string(),
            at: stamp(&base()),
        },
        ended: None,
        unattended: None,
        refused: None,
        before: Vec::new(),
        after: Vec::new(),
        link_notes: Vec::new(),
        healing: None,
        areas: Vec::new(),
        paths: Vec::new(),
    }
}

fn put_item(bench: &Bench, item: &Item) {
    bench
        .writer
        .transact(|tx| {
            tx.kv(QUEUES_NAMESPACE)
                .put(&item.key(), toml::Value::try_from(item).unwrap())
        })
        .unwrap();
}

fn items(bench: &Bench) -> Vec<Item> {
    bench
        .writer
        .read(|read| read_all_items(&read.kv(QUEUES_NAMESPACE)))
        .unwrap()
}

// An event firing handed back removes its key from the history, so the event fires again, and
// reopens the queue item it consumed with no attempt; another claim is left alone.
#[gpui::test]
fn an_event_handed_back_reopens_its_item_and_fires_again(cx: &mut TestAppContext) {
    let text = file(&[entry(
        "build",
        "{ task_done = \"x\" }",
        "{ workflow = \"check\" }",
        "",
    )]);
    let bench = Bench::new("p", &text, cx);
    let key = Firing::Event {
        key: "x/done".to_string(),
    };
    let run = claim_and_die(&bench, "build", key.clone(), cx);
    put_item(
        &bench,
        &queue_item(
            1,
            ItemState::Claimed,
            Some(Claim {
                by: ClaimBy::Trigger("build".to_string()),
                run,
                since: stamp(&base()),
            }),
        ),
    );
    let lanes = Claim {
        by: ClaimBy::Lane("build-1".to_string()),
        run: "0193lane-0000-7000-8000-000000000000".to_string(),
        since: stamp(&base()),
    };
    put_item(
        &bench,
        &queue_item(2, ItemState::Claimed, Some(lanes.clone())),
    );

    let next = next_writer(&bench, cx);
    let settled = cx.update(|cx| next.settle_markers(cx));
    assert_eq!(settled.handed_back, ["build"]);
    let record = bench.record("build");
    assert_eq!(record.firing, None);
    assert_eq!(record.last_run, None);
    assert!(
        record
            .history
            .iter()
            .all(|entry| entry.key.as_deref() != Some("x/done"))
    );
    let items = items(&bench);
    assert_eq!(items[0].state, ItemState::Open);
    assert_eq!(items[0].claim, None);
    assert_eq!(items[0].attempts, 0, "no attempt is counted");
    assert!(items[0].failures.is_empty());
    assert_eq!(items[1].claim, Some(lanes));
    assert_eq!(items[1].state, ItemState::Claimed);

    // The event is not a duplicate any more: it fires, once.
    let outcome = cx.update(|cx| next.fire("build", key.clone(), cx));
    cx.run_until_parked();
    assert!(matches!(outcome, FireOutcome::Claimed { .. }));
    assert_eq!(bench.engine.requests().len(), 1);
    let again = cx.update(|cx| next.fire("build", key, cx));
    assert_eq!(again, FireOutcome::Duplicate);
}

// A manual firing handed back gives back only what it wrote (its run and history entry); the
// slot a sweep dealt with beside its marker stays dealt with, and is not fired again.
#[gpui::test]
fn a_manual_firing_handed_back_leaves_the_schedule_alone(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    bench.at(hours(3));
    bench.sweep(cx);
    let first = bench.last_run("nightly");
    end_runs(&bench);
    bench.at(days(1) + hours(2));
    claim_and_die(&bench, "nightly", manual(), cx);
    // The dead writer's sweep at 03:00 skipped the slot beside the marker.
    bench.at(days(1) + hours(3));
    bench.sweep(cx);
    let record = bench.record("nightly");
    assert_eq!(
        record.last_result,
        Some(FiringResult::Skipped {
            why: FIRING_IN_PROGRESS.to_string()
        })
    );

    bench.at(days(1) + hours(3) + minutes(5));
    let next = next_writer(&bench, cx);
    start_writer(&next, cx);
    let record = bench.record("nightly");
    assert_eq!(record.firing, None);
    assert_eq!(record.last_slot, stamp_of(days(1) + hours(3)));
    assert_eq!(record.last_fired, stamp_of(hours(3)));
    assert_eq!(record.last_run, Some(first));
    assert!(
        record
            .history
            .iter()
            .all(|entry| entry.firing != FiringKind::Manual)
    );
    assert_eq!(
        bench.engine.requests().len(),
        1,
        "the skipped slot stays skipped"
    );
}

// Markers of several triggers are settled each in its own transaction (a crash between two
// leaves the rest for the next start), one started and one handed back; several projects are
// settled each by its own writer.
#[gpui::test]
fn several_markers_each_in_its_own_transaction(cx: &mut TestAppContext) {
    let text = file(&[
        nightly(""),
        entry(
            "build",
            "{ task_done = \"x\" }",
            "{ workflow = \"check\" }",
            "",
        ),
    ]);
    let first = Bench::new("p", &text, cx);
    let second = Bench::new("q", &text, cx);
    for bench in [&first, &second] {
        let started = claim_and_die(bench, "nightly", manual(), cx);
        bench
            .engine
            .insert_run(&started, "check", RunStatus::Running);
        claim_and_die(
            bench,
            "build",
            Firing::Event {
                key: "x/done".to_string(),
            },
            cx,
        );
    }
    for bench in [&first, &second] {
        let next = next_writer(bench, cx);
        let generation = bench.writer.generation().unwrap();
        let settled = cx.update(|cx| next.settle_markers(cx));
        assert_eq!(
            settled,
            SettledMarkers {
                started: vec!["nightly".to_string()],
                handed_back: vec!["build".to_string()],
            }
        );
        assert_eq!(
            bench.writer.generation().unwrap(),
            generation + 2,
            "one transaction per marker"
        );
        for name in ["nightly", "build"] {
            assert_eq!(bench.record(name).firing, None);
        }
        // A settled store settles nothing at the next start.
        let generation = bench.writer.generation().unwrap();
        assert_eq!(
            cx.update(|cx| next.settle_markers(cx)),
            SettledMarkers::default()
        );
        assert_eq!(bench.writer.generation().unwrap(), generation);
    }
}

// A writer start drops the earlier writer's starts that never ran (their markers are then a
// dead writer's) before step 0, so such a start can never run after its slot was handed back.
#[gpui::test]
fn a_writer_start_drops_the_earlier_writers_unrun_starts(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    let book = TriggerBook::default();
    bench.at(hours(2));
    cx.update(|cx| book.start(bench.triggers.clone(), cx));
    cx.run_until_parked();
    bench.at(hours(3) + minutes(1));
    let next = next_writer(&bench, cx);
    cx.update(|cx| {
        let outcome = bench.triggers.fire("nightly", at_slot(hours(3)), cx);
        assert!(matches!(outcome, FireOutcome::Claimed { .. }));
        book.start(next.clone(), cx);
    });
    cx.run_until_parked();
    assert!(bench.triggers.starts().is_empty());
    assert_eq!(bench.engine.requests().len(), 1, "one run for the slot");
    let record = bench.record("nightly");
    assert_eq!(record.firing, None);
    assert_eq!(record.last_slot, stamp_of(hours(3)));
    assert!(matches!(
        record.last_result,
        Some(FiringResult::Started { .. })
    ));
}

fn export(bench: &Bench) -> Vec<(util::rel_path::RelPathBuf, String)> {
    bench
        .writer
        .read(|read| TriggersExporter.export(read))
        .unwrap()
}

// A restore does not refire a recorded slot, event or condition; an exported record holds no
// marker; a restore with no `triggers.toml` leaves every trigger unrecorded.
#[gpui::test]
fn a_restore_does_not_refire_a_recorded_slot(cx: &mut TestAppContext) {
    let text = file(&[
        nightly(""),
        entry(
            "build",
            "{ task_done = \"x\" }",
            "{ workflow = \"check\" }",
            "",
        ),
    ]);
    let bench = Bench::new("p", &text, cx);
    bench.at(hours(3) + minutes(2));
    bench.sweep(cx);
    end_runs(&bench);
    let event = Firing::Event {
        key: "x/done".to_string(),
    };
    bench.fire("build", event.clone(), cx);
    end_runs(&bench);
    bench
        .writer
        .transact(|tx| {
            let mut record = get_record(tx, "build")?.unwrap();
            record.condition = Some(true);
            put_record(tx, "build", &record)?;
            tx.kv(crate::TRIGGERS_NAMESPACE)
                .put("pending/build/1", toml::Value::Boolean(true))
        })
        .unwrap();
    // A firing in flight at the export: its marker is not exported, its claimed slot is.
    bench.at(days(1) + hours(3) + minutes(1));
    claim_and_die(&bench, "nightly", at_slot(days(1) + hours(3)), cx);
    let files = export(&bench);
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].0.as_unix_str(), "triggers.toml");
    let exported: toml::Table = toml::from_str(&files[0].1).unwrap();
    let records = exported["trigger"].as_table().unwrap();
    assert_eq!(
        records.keys().collect::<Vec<_>>(),
        ["build", "nightly"],
        "no row under a record (a pending condition) is exported"
    );
    for (name, record) in records {
        assert!(record.get("firing").is_none(), "{name}: {record}");
    }
    assert_eq!(
        records["nightly"]
            .get("last_slot")
            .and_then(|slot| slot.as_str()),
        stamp_of(days(1) + hours(3)).as_deref()
    );

    let restored = Bench::new("p", &text, cx);
    restored
        .writer
        .transact(|tx| TriggersExporter.import(tx, &files))
        .unwrap();
    for name in ["nightly", "build"] {
        let mut expected = bench.record(name);
        expected.firing = None;
        assert_eq!(restored.record(name), expected, "{name}");
    }
    assert_eq!(restored.record("build").condition, Some(true));
    restored.at(days(1) + hours(3) + minutes(5));
    let next = next_writer(&restored, cx);
    start_writer(&next, cx);
    assert_eq!(
        cx.update(|cx| next.fire("build", event, cx)),
        FireOutcome::Duplicate
    );
    assert!(
        restored.engine.requests().is_empty(),
        "no slot or event fired again"
    );
    assert_eq!(restored.record("nightly").firing, None);

    // Round trip: the restored state exports the same file.
    assert_eq!(export(&restored), files);

    // A restore with no `triggers.toml` leaves every trigger unrecorded, rows under them too.
    bench
        .writer
        .transact(|tx| TriggersExporter.import(tx, &[]))
        .unwrap();
    for name in ["nightly", "build"] {
        assert_eq!(read_trigger(&bench.writer, name).unwrap(), None);
    }
    assert!(export(&bench).is_empty());
    let left = bench
        .writer
        .read(|read| read.kv(crate::TRIGGERS_NAMESPACE).scan(""))
        .unwrap();
    assert!(left.is_empty(), "{left:?}");
}

// A malformed snapshot is refused and leaves the state alone.
#[gpui::test]
fn a_malformed_triggers_file_leaves_the_state_alone(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    bench.at(hours(3));
    bench.sweep(cx);
    let record = bench.record("nightly");
    let path = util::rel_path::RelPath::unix("triggers.toml")
        .unwrap()
        .to_rel_path_buf();
    for text in [
        "trigger = 3",
        "[trigger.nightly]\nlast_slot = 7",
        "other = 1",
        "[trigger.\"a/b\"]",
    ] {
        let imported = bench
            .writer
            .transact(|tx| TriggersExporter.import(tx, &[(path.clone(), text.to_string())]));
        assert!(imported.is_err(), "{text}");
        assert_eq!(bench.record("nightly"), record);
    }
}

// A merge adds only the triggers the state lacks (without a firing marker) and touches nothing
// else: a trigger the state has keeps its record, its firing in flight and its pending
// condition, whatever the file says of it. A malformed file is refused and adds nothing.
#[gpui::test]
fn a_merge_adds_missing_triggers_and_keeps_markers_and_pending_conditions(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    bench.at(hours(3) + minutes(1));
    claim_and_die(&bench, "nightly", at_slot(hours(3)), cx);
    bench
        .writer
        .transact(|tx| {
            tx.kv(crate::TRIGGERS_NAMESPACE)
                .put("pending/nightly/1", toml::Value::Boolean(true))
        })
        .unwrap();
    let kept = bench.record("nightly");
    assert!(kept.firing.is_some());
    let path = util::rel_path::RelPath::unix("triggers.toml")
        .unwrap()
        .to_rel_path_buf();

    let refused = bench.writer.transact(|tx| {
        TriggersExporter.import_missing(
            tx,
            &[(
                path.clone(),
                "[trigger.weekly]\nlast_slot = \"s\"\n[trigger.nightly]\nlast_slot = 7\n"
                    .to_string(),
            )],
        )
    });
    assert!(refused.is_err());
    assert_eq!(read_trigger(&bench.writer, "weekly").unwrap(), None);

    let text = "[trigger.nightly]\nlast_slot = \"remote\"\n\n\
                [trigger.weekly]\nlast_slot = \"slot-1\"\n\n\
                [trigger.weekly.firing]\nrun = \"run-2\"\nsince = \"slot-0\"\n";
    bench
        .writer
        .transact(|tx| TriggersExporter.import_missing(tx, &[(path.clone(), text.to_string())]))
        .unwrap();
    assert_eq!(bench.record("nightly"), kept, "the record it has is kept");
    let weekly = bench.record("weekly");
    assert_eq!(weekly.last_slot.as_deref(), Some("slot-1"));
    assert_eq!(weekly.firing, None, "an added record has no marker");
    let pending = bench
        .writer
        .read(|read| read.kv(crate::TRIGGERS_NAMESPACE).get("pending/nightly/1"))
        .unwrap();
    assert_eq!(pending, Some(toml::Value::Boolean(true)));
}

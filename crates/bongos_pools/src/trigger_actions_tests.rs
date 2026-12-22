//! The `push` and `dispatcher` actions of a trigger, over a real state store in a temporary
//! directory, the fake run engine of the trigger tests and a fake app whose lanes start (or
//! refuse) as the test says. The clock is the test's; nothing sleeps.

use std::rc::Rc;
use std::sync::Arc;

use futures::channel::oneshot;
use gpui::TestAppContext;

use crate::queues::{QueueBook, QueueLimits, read_all_items};
use crate::triggers_tests::{Bench, entry, file, manual};
use crate::{
    FireOutcome, FiringResult, RecordResult, TriggerEvent, TriggerQueues, TriggersCommand,
};
use bongos_pools_model::{ItemState, QUEUES_NAMESPACE};

const FIXES: &str =
    "schema = 1\n[[queue]]\nname = \"fixes\"\nitem = { test = { type = \"text\" } }\n";

/// Gives `bench`'s triggers the queue `fixes`.
pub(crate) fn with_fixes(bench: &Bench) -> QueueBook {
    let book = QueueBook::default();
    book.set_text(bench.triggers.project(), FIXES);
    bench.triggers.set_queues(TriggerQueues {
        book: book.clone(),
        limits: Rc::new(QueueLimits::default),
        repair: Rc::new(|| None),
        now: Arc::new(|| "2026-03-01T00:00:00Z".to_string()),
    });
    book
}

fn dispatcher(extra: &str) -> String {
    file(&[entry(
        "lanes",
        "{ timer = { at = [\"03:00\"] } }",
        "{ dispatcher = {} }",
        extra,
    )])
}

fn reserved(outcome: FireOutcome) -> String {
    match outcome {
        FireOutcome::Claimed { run } => run,
        other => panic!("not claimed: {other:?}"),
    }
}

// A dispatcher trigger fired in window mode: `StartedDispatcher` is recorded and the marker
// cleared, and the start is off the starts in flight, before the lanes are asked to start, so the
// handover drain that the start begins finds no firing to wait for. The lanes then start in the
// new host and the record stays.
#[gpui::test]
fn a_dispatcher_records_its_start_before_the_lanes_start(cx: &mut TestAppContext) {
    let mut bench = Bench::new("p", &dispatcher("unattended = false"), cx);
    let (answer, held) = oneshot::channel();
    *bench.host.lanes_hold.borrow_mut() = Some(held);
    let run = reserved(cx.update(|cx| bench.triggers.fire("lanes", manual(), cx)));
    cx.run_until_parked();

    assert_eq!(
        bench.host.lanes_started.borrow().as_slice(),
        [("p".to_string(), Some(false))]
    );
    let record = bench.record("lanes");
    assert_eq!(record.firing, None, "cleared before the start");
    assert_eq!(record.last_result, Some(FiringResult::StartedDispatcher));
    assert_eq!(record.last_run.as_deref(), Some(run.as_str()));
    assert!(
        bench.triggers.starts().is_empty(),
        "a drain waits for nothing"
    );
    assert!(
        cx.update(|cx| bench
            .triggers
            .drain_firings(std::time::Duration::from_secs(1), cx))
            .is_none()
    );
    assert!(bench.engine.requests().is_empty(), "no run of its own");

    answer.send(Ok(())).unwrap();
    cx.run_until_parked();
    assert_eq!(
        bench.record("lanes").last_result,
        Some(FiringResult::StartedDispatcher)
    );
    assert!(bench.host.sent.borrow().is_empty());
    assert!(bench.events().contains(&TriggerEvent::Acted {
        project: "p".to_string(),
        trigger: "lanes".to_string(),
        text: "started the lanes".to_string(),
    }));
}

// A dispatcher trigger whose lanes start is refused (lanes off) while this process still writes
// the project ends recorded `Failed` with the reason, in place of its started record.
#[gpui::test]
fn a_dispatcher_whose_lanes_are_off_ends_failed(cx: &mut TestAppContext) {
    let mut bench = Bench::new("p", &dispatcher(""), cx);
    let off = bongos_lanes::OFF_MESSAGE.to_string();
    *bench.host.lanes_refusal.borrow_mut() = Some(off.clone());
    let run = reserved(cx.update(|cx| bench.triggers.fire("lanes", manual(), cx)));
    cx.run_until_parked();

    let failed = FiringResult::Failed { why: off.clone() };
    let record = bench.record("lanes");
    assert_eq!(record.firing, None);
    assert_eq!(record.last_result, Some(failed.clone()));
    let entry = record.history.last().unwrap();
    assert_eq!(entry.run.as_deref(), Some(run.as_str()));
    assert_eq!(entry.result, Some(failed));
    assert!(bench.host.sent.borrow().is_empty(), "recorded here");
    assert!(bench.events().contains(&TriggerEvent::Failed {
        project: "p".to_string(),
        trigger: "lanes".to_string(),
        why: off,
    }));
}

// A dispatcher whose lanes start fails after its window handed the writer over (the host did not
// start the lanes) sends `RecordResult` to the writer of the moment, since this process no longer
// writes the project.
#[gpui::test]
fn a_dispatcher_failing_after_the_handover_records_through_the_new_writer(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &dispatcher(""), cx);
    let (answer, held) = oneshot::channel();
    *bench.host.lanes_hold.borrow_mut() = Some(held);
    let run = reserved(cx.update(|cx| bench.triggers.fire("lanes", manual(), cx)));
    cx.run_until_parked();
    // The handover moved the writer to the host.
    bench.writer.release();
    answer
        .send(Err("the host did not start".to_string()))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        bench.host.sent.borrow().as_slice(),
        [TriggersCommand::RecordResult(RecordResult {
            name: "lanes".to_string(),
            run: run.clone(),
            result: FiringResult::Failed {
                why: "the host did not start".to_string()
            },
        })]
    );

    // The new writer records it.
    bench.writer.retake().unwrap();
    let recorded = bench
        .triggers
        .record_result(
            "lanes",
            &run,
            &FiringResult::Failed {
                why: "the host did not start".to_string(),
            },
        )
        .unwrap();
    assert!(recorded);
    assert_eq!(
        bench.record("lanes").last_result,
        Some(FiringResult::Failed {
            why: "the host did not start".to_string()
        })
    );
}

// A push action pushes its item, by the trigger, in the transaction that records the firing.
#[gpui::test]
fn a_push_action_pushes_one_item_by_the_trigger(cx: &mut TestAppContext) {
    let text = file(&[entry(
        "requeue",
        "{ task_done = \"t1\" }",
        "{ push = { queue = \"fixes\", fields = { test = \"literal:see the release check\" } } }",
        "",
    )]);
    let bench = Bench::new("p", &text, cx);
    with_fixes(&bench);
    let run = reserved(cx.update(|cx| bench.triggers.fire("requeue", manual(), cx)));
    cx.run_until_parked();

    let items = bench
        .writer
        .read(|read| read_all_items(&read.kv(QUEUES_NAMESPACE)))
        .unwrap();
    assert_eq!(items.len(), 1);
    let item = &items[0];
    assert_eq!(item.queue, "fixes");
    assert_eq!(item.state, ItemState::Open);
    assert_eq!(item.pushed.by, "trigger requeue");
    assert_eq!(
        item.fields.get("test").map(String::as_str),
        Some("see the release check")
    );
    let record = bench.record("requeue");
    assert_eq!(record.firing, None);
    assert_eq!(
        record.last_result,
        Some(FiringResult::Pushed {
            queue: "fixes".to_string(),
            item: 1
        })
    );
    assert_eq!(record.last_run.as_deref(), Some(run.as_str()));
    assert!(bench.engine.requests().is_empty());
}

// A push the queue refuses (a field it does not declare) pushes nothing and is recorded failed.
#[gpui::test]
fn a_refused_push_pushes_nothing_and_fails(cx: &mut TestAppContext) {
    let text = file(&[entry(
        "requeue",
        "{ task_done = \"t1\" }",
        "{ push = { queue = \"fixes\", fields = { nope = \"literal:x\" } } }",
        "",
    )]);
    let bench = Bench::new("p", &text, cx);
    with_fixes(&bench);
    cx.update(|cx| bench.triggers.fire("requeue", manual(), cx));
    cx.run_until_parked();
    let items = bench
        .writer
        .read(|read| read_all_items(&read.kv(QUEUES_NAMESPACE)))
        .unwrap();
    assert!(items.is_empty());
    assert!(matches!(
        bench.record("requeue").last_result,
        Some(FiringResult::Failed { .. })
    ));
}

// A source a trigger cannot set (a task source) fails the firing with its name; nothing starts.
#[gpui::test]
fn a_task_source_in_a_trigger_fails_the_firing(cx: &mut TestAppContext) {
    let text = file(&[entry(
        "nightly",
        "{ timer = { at = [\"03:00\"] } }",
        "{ workflow = \"check\", inputs = { goal = \"task.goal\" } }",
        "",
    )]);
    let bench = Bench::new("p", &text, cx);
    cx.update(|cx| bench.triggers.fire("nightly", manual(), cx));
    cx.run_until_parked();
    assert!(bench.engine.requests().is_empty());
    match bench.record("nightly").last_result {
        Some(FiringResult::Failed { why }) => assert!(why.contains("task.goal"), "{why}"),
        other => panic!("{other:?}"),
    }
}

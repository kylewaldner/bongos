//! Queue-item triggers (consumers and copies), the job ends of a consumer's runs, and
//! `run_ended` triggers, over a real state store in a temporary directory and the fake run
//! engine of the trigger tests, which tells its observers of each change the test makes. The
//! writer is started through the book (its watch and its run observer); nothing sleeps.

use std::collections::BTreeMap;
use std::sync::Arc;

use bongos_lanes::JobEngine as _;
use bongos_pools_model::{Claim, ClaimBy, Item, ItemState, QUEUES_NAMESPACE};
use bongos_workflow::lifecycle::RefusalKind;
use bongos_workflow::{Refusal, RunStatus, StartSubject};
use bongos_workflow_model::{InputValue, UnattendedChoice, UnattendedSource};
use gpui::TestAppContext;

use crate::queues::{QueueBook, Queues, QueuesParts, push_in, read_all_items};
use crate::trigger_actions_tests::with_fixes;
use crate::trigger_settle_tests::start_writer;
use crate::triggers_tests::{Bench, entry, file};
use crate::{FiringResult, TriggerBook};

fn consumer(extra: &str) -> String {
    file(&[entry(
        "fixer",
        "{ queue = \"fixes\", consume = true }",
        "{ workflow = \"fix\", inputs = { failing = \"item.test\", mode = \"literal:quick\" } }",
        extra,
    )])
}

fn copier() -> String {
    file(&[entry(
        "watcher",
        "{ queue = \"fixes\", consume = false }",
        "{ workflow = \"note\", inputs = { failing = \"item.test\" } }",
        "",
    )])
}

fn push(bench: &Bench, test: &str) -> Item {
    bench
        .writer
        .transact(|tx| {
            push_in(
                tx,
                "fixes",
                BTreeMap::from([("test".to_string(), test.to_string())]),
                None,
                "kim",
                "2026-03-01T00:00:00Z".to_string(),
            )
        })
        .unwrap()
}

fn items(bench: &Bench) -> Vec<Item> {
    bench
        .writer
        .read(|read| read_all_items(&read.kv(QUEUES_NAMESPACE)))
        .unwrap()
}

fn queues(bench: &Bench, book: QueueBook) -> Queues {
    Queues::new(QueuesParts {
        project: "p".to_string(),
        writer: bench.writer.clone(),
        book,
        secret_patterns: Vec::new(),
        now: Arc::new(|| "2026-03-01T01:00:00Z".to_string()),
    })
}

/// The `failing` input of each start asked for, in order.
fn failing_inputs(bench: &Bench) -> Vec<String> {
    bench
        .engine
        .requests()
        .iter()
        .map(|request| match request.overrides.get("failing") {
            Some(InputValue::Text(text)) => text.clone(),
            other => panic!("{other:?}"),
        })
        .collect()
}

fn start(bench: &Bench, cx: &mut TestAppContext) -> TriggerBook {
    start_writer(&bench.triggers, cx)
}

fn change(bench: &Bench, run: &str, state: RunStatus, cx: &mut TestAppContext) {
    cx.update(|cx| bench.engine.change(run, state, cx));
    cx.run_until_parked();
}

// A consumer starts one run per item, the oldest first and one at a time, with the item's
// fields as inputs; a failed run is closed and adds an attempt with its failure, and the item is
// taken again; a success makes it done, and the next item is taken (PRD 16).
#[gpui::test]
fn a_consumer_starts_one_run_per_item_and_a_failed_run_adds_an_attempt(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &consumer("unattended = false"), cx);
    with_fixes(&bench);
    let _book = start(&bench, cx);
    assert!(
        bench.engine.requests().is_empty(),
        "no item: nothing starts"
    );
    let first = push(&bench, "parser::nested");
    push(&bench, "lexer::unicode");
    cx.run_until_parked();

    assert_eq!(failing_inputs(&bench), ["parser::nested"]);
    let request = &bench.engine.requests()[0];
    assert_eq!(
        request.subject,
        StartSubject::Project {
            id: "p".to_string()
        }
    );
    assert_eq!(
        request.overrides.get("mode"),
        Some(&InputValue::Text("quick".to_string()))
    );
    assert_eq!(
        request
            .origin
            .as_ref()
            .and_then(|origin| origin.item.clone()),
        Some(first.id.clone())
    );
    // The item's choice is unset: the trigger's wins over the queue's and the project's.
    assert_eq!(
        request.unattended,
        Some(UnattendedChoice {
            value: false,
            source: UnattendedSource::Trigger
        })
    );
    let run = request.run_id.clone().unwrap();
    let claimed = &items(&bench)[0];
    assert_eq!(claimed.state, ItemState::Claimed);
    assert_eq!(
        claimed.claim.as_ref().map(|claim| (&claim.by, &claim.run)),
        Some((&ClaimBy::Trigger("fixer".to_string()), &run))
    );
    assert_eq!(items(&bench)[1].state, ItemState::Open, "one at a time");

    change(&bench, &run, RunStatus::Failed, cx);
    assert_eq!(
        bench.engine.run_status(&run),
        Some(RunStatus::Cancelled),
        "the failed run is closed"
    );
    let retried = &items(&bench)[0];
    assert_eq!(retried.attempts, 1);
    assert_eq!(retried.failures.len(), 1);
    assert_eq!(retried.failures[0].run, run);
    assert_eq!(retried.failures[0].reason, "step failed: exit 1");
    assert_eq!(
        failing_inputs(&bench),
        ["parser::nested", "parser::nested"],
        "the reopened item is the oldest and is taken again"
    );
    // The engine's own change for the close settles nothing more.
    change(&bench, &run, RunStatus::Cancelled, cx);
    assert_eq!(items(&bench)[0].attempts, 1);
    assert_eq!(bench.engine.requests().len(), 2);

    let second = bench.engine.requests()[1].run_id.clone().unwrap();
    change(&bench, &second, RunStatus::Succeeded, cx);
    let after = items(&bench);
    assert_eq!(after[0].state, ItemState::Done);
    assert_eq!(after[0].claim, None);
    assert_eq!(
        failing_inputs(&bench),
        ["parser::nested", "parser::nested", "lexer::unicode"]
    );
    let third = bench.engine.requests()[2].run_id.clone().unwrap();
    change(&bench, &third, RunStatus::Succeeded, cx);
    assert!(
        items(&bench)
            .iter()
            .all(|item| item.state == ItemState::Done)
    );
    assert_eq!(
        bench.engine.requests().len(),
        3,
        "each item ran until it succeeded"
    );
}

// A consumer whose start is refused reopens the item with the refusal recorded and no attempt,
// and does not start on it again until the item is requeued.
#[gpui::test]
fn a_refused_consumer_start_reopens_the_item_until_it_is_requeued(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &consumer(""), cx);
    let book = with_fixes(&bench);
    let _book = start(&bench, cx);
    *bench.engine.refuse.borrow_mut() = Some(Refusal::new(
        RefusalKind::MissingInput,
        "Input `target` is missing.",
        "",
    ));
    push(&bench, "parser::nested");
    cx.run_until_parked();

    assert_eq!(bench.engine.requests().len(), 1);
    let item = &items(&bench)[0];
    assert_eq!(item.state, ItemState::Open);
    assert_eq!(item.claim, None);
    assert_eq!(item.attempts, 0);
    let refused = item.refused.as_ref().expect("the refusal is recorded");
    assert!(refused.reason.contains("Input `target` is missing."));
    assert_eq!(refused.workflow.as_deref(), Some("fix"));
    assert!(matches!(
        bench.record("fixer").last_result,
        Some(FiringResult::Failed { .. })
    ));

    // Another write of the queue does not take it again.
    push(&bench, "lexer::unicode");
    cx.run_until_parked();
    assert_eq!(failing_inputs(&bench), ["parser::nested", "lexer::unicode"]);
    let second = bench.engine.requests()[1].run_id.clone().unwrap();
    change(&bench, &second, RunStatus::Succeeded, cx);
    assert_eq!(bench.engine.requests().len(), 2, "the refused item waits");

    queues(&bench, book).requeue("fixes", 1, "kim").unwrap();
    cx.run_until_parked();
    assert_eq!(
        failing_inputs(&bench),
        ["parser::nested", "lexer::unicode", "parser::nested"]
    );
    assert_eq!(items(&bench)[0].state, ItemState::Claimed);
}

// A lane's claim and a consumer's are decided by the claim transaction: an item a lane claimed is
// not taken by the consumer; with no open item without a refused start, nothing starts and
// nothing is written.
#[gpui::test]
fn a_consumer_never_takes_an_item_a_lane_claimed(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &consumer(""), cx);
    with_fixes(&bench);
    let mut item = push(&bench, "parser::nested");
    item.state = ItemState::Claimed;
    item.claim = Some(Claim {
        by: ClaimBy::Lane("build-1".to_string()),
        run: "0193lane-0000-7000-8000-000000000000".to_string(),
        since: "2026-03-01T00:00:00Z".to_string(),
    });
    bench
        .writer
        .transact(|tx| {
            tx.kv(QUEUES_NAMESPACE)
                .put(&item.key(), toml::Value::try_from(&item)?)
        })
        .unwrap();
    let generation = bench.writer.generation().unwrap();
    let _book = start(&bench, cx);
    assert!(bench.engine.requests().is_empty());
    assert_eq!(
        bench.writer.generation().unwrap(),
        generation,
        "nothing written"
    );
    assert_eq!(items(&bench)[0].claim, item.claim);
}

// A copying trigger starts one run per item pushed after its first evaluation, on a copy of the
// fields, and leaves each item open for lanes; it copies one item at a time, each once.
#[gpui::test]
fn a_copying_trigger_starts_one_run_per_pushed_item_and_leaves_it(cx: &mut TestAppContext) {
    let bench = Bench::new("p", &copier(), cx);
    with_fixes(&bench);
    push(&bench, "before the trigger");
    let _book = start(&bench, cx);
    assert!(
        bench.engine.requests().is_empty(),
        "an older item is not copied"
    );
    assert_eq!(bench.record("watcher").copied_through, Some(1));

    let second = push(&bench, "parser::nested");
    push(&bench, "lexer::unicode");
    cx.run_until_parked();
    assert_eq!(failing_inputs(&bench), ["parser::nested"]);
    let request = &bench.engine.requests()[0];
    assert_eq!(
        request
            .origin
            .as_ref()
            .and_then(|origin| origin.item.clone()),
        None
    );
    assert!(
        items(&bench)
            .iter()
            .all(|item| item.state == ItemState::Open && item.claim.is_none())
    );
    let entry = bench.record("watcher").history.last().cloned().unwrap();
    assert_eq!(entry.key, Some(second.id));

    let run = request.run_id.clone().unwrap();
    change(&bench, &run, RunStatus::Succeeded, cx);
    assert_eq!(failing_inputs(&bench), ["parser::nested", "lexer::unicode"]);
    let run = bench.engine.requests()[1].run_id.clone().unwrap();
    change(&bench, &run, RunStatus::Failed, cx);
    cx.update(|cx| bench.triggers.evaluate_queues(cx));
    cx.run_until_parked();
    assert_eq!(bench.engine.requests().len(), 2, "each item is copied once");
    assert_eq!(
        bench.engine.run_status(&run),
        Some(RunStatus::Failed),
        "a copy's failed run is not the trigger's to close"
    );
}

// A `run_ended` trigger fires once per run of its workflow that ends with its result, keyed by
// the run: the same end told again does not fire it again.
#[gpui::test]
fn a_run_ended_trigger_fires_once_per_run(cx: &mut TestAppContext) {
    let text = file(&[entry(
        "after-check",
        "{ run_ended = { workflow = \"check\", result = \"failed\" } }",
        "{ workflow = \"report\" }",
        "",
    )]);
    let bench = Bench::new("p", &text, cx);
    let _book = start(&bench, cx);
    let run = "0193chek-0000-7000-8000-000000000001";
    bench.engine.insert_run(run, "check", RunStatus::Running);
    let other = "0193othr-0000-7000-8000-000000000002";
    bench.engine.insert_run(other, "other", RunStatus::Running);

    change(&bench, other, RunStatus::Failed, cx);
    change(&bench, run, RunStatus::Succeeded, cx);
    assert!(
        bench.engine.requests().is_empty(),
        "another workflow or result"
    );
    change(&bench, run, RunStatus::Failed, cx);
    assert_eq!(bench.engine.requests().len(), 1);
    assert_eq!(
        bench.engine.requests()[0].workflow.as_deref(),
        Some("report")
    );
    let started = bench.engine.requests()[0].run_id.clone().unwrap();
    bench.engine.set(&started, RunStatus::Succeeded);
    change(&bench, run, RunStatus::Failed, cx);
    assert_eq!(
        bench.engine.requests().len(),
        1,
        "a replayed end does not refire"
    );
    let keys: Vec<_> = bench
        .record("after-check")
        .history
        .iter()
        .filter_map(|entry| entry.key.clone())
        .collect();
    assert_eq!(keys, [format!("run {run}")]);
}

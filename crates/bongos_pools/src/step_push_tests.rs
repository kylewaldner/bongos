//! A workflow step's push over real queues, locally in a state store and on a remote authority
//! kept in memory. The clocks are injected; nothing sleeps, and each test has its own store.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use bongos_project_repo::StateWriter;
use bongos_project_repo_model::authority::RetryPolicy;
use bongos_workflow::project_writes::{QueuePushSink, StepPush, StepPushReceipt, StepPushRefusal};
use gpui::{App, TestAppContext};

use crate::queue_links_tests::bench;
use crate::queues::{Queues, QueuesParts, RemoteQueues};
use crate::queues_tests::{book, clock, items};
use crate::remote_queues::{RemoteQueueStore, queue_key};
use crate::remote_test_support::{Clock, FakeRemote, InstantWaiter, engine};
use crate::step_push::PoolsQueuePush;

/// `fixes` de-duplicating on `signature`, with a required `test` and an optional `run`.
const FIXES: &str = "schema = 1\n[[queue]]\nname = \"fixes\"\nitem = { test = { type = \"text\" }, signature = { type = \"text\" }, run = { type = \"text\", optional = true } }\ndedupe = \"signature\"\n";

const BY: &str = "workflow triage run r1 step push";

fn queues_of(writer: &Arc<StateWriter>) -> Queues {
    Queues::new(QueuesParts {
        project: "p".to_string(),
        writer: writer.clone(),
        book: book("p", FIXES),
        secret_patterns: vec!["token=[a-z]+".to_string()],
        now: clock(),
    })
    .with_links(true)
}

fn sink_over(make: impl Fn() -> Queues + 'static) -> PoolsQueuePush {
    PoolsQueuePush::new(Rc::new(move |_queue: &str, _cx: &App| Ok(make())))
}

fn local_sink(writer: &Arc<StateWriter>) -> PoolsQueuePush {
    let writer = writer.clone();
    sink_over(move || queues_of(&writer))
}

fn push_of(signature: &str, extra: &[(&str, &str)]) -> StepPush {
    let mut fields = BTreeMap::from([
        ("test".to_string(), "t".to_string()),
        ("signature".to_string(), signature.to_string()),
    ]);
    fields.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    StepPush {
        queue: "fixes".to_string(),
        fields,
        before: Vec::new(),
        after: Vec::new(),
        unattended: false,
        by: BY.to_string(),
    }
}

fn refusal(result: Result<StepPushReceipt, StepPushRefusal>) -> String {
    match result.unwrap_err() {
        StepPushRefusal::Refused { reason } => reason,
        StepPushRefusal::Off => panic!("the push was refused as off"),
    }
}

// A valid push adds one item, written by the step.
#[gpui::test]
async fn step_push_adds_a_valid_item(cx: &mut TestAppContext) {
    let bench = bench();
    let sink = local_sink(&bench.writer);

    let receipt = cx
        .update(|cx| sink.push(push_of("sig-a", &[]), cx))
        .await
        .unwrap();

    assert_eq!(
        receipt,
        StepPushReceipt::Added {
            item: "fixes#1".to_string()
        }
    );
    let stored = items(&bench.writer);
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].pushed.by, BY);
}

// An identical push folds into the original, and two at once give one item and one fold.
#[gpui::test]
async fn step_push_folds_a_duplicate(cx: &mut TestAppContext) {
    let bench = bench();
    let sink = local_sink(&bench.writer);
    let first = cx
        .update(|cx| sink.push(push_of("sig-a", &[]), cx))
        .await
        .unwrap();
    let again = cx
        .update(|cx| sink.push(push_of("sig-a", &[]), cx))
        .await
        .unwrap();
    assert!(matches!(first, StepPushReceipt::Added { .. }));
    assert_eq!(
        again,
        StepPushReceipt::Folded {
            item: "fixes#1".to_string()
        }
    );

    let racing = cx.update(|cx| {
        (
            sink.push(push_of("sig-b", &[]), cx),
            sink.push(push_of("sig-b", &[]), cx),
        )
    });
    cx.run_until_parked();
    let (one, two) = (racing.0.await.unwrap(), racing.1.await.unwrap());
    let added = [&one, &two]
        .iter()
        .filter(|r| matches!(r, StepPushReceipt::Added { .. }))
        .count();
    let folded = [&one, &two]
        .iter()
        .filter(|r| matches!(r, StepPushReceipt::Folded { .. }))
        .count();
    assert_eq!((added, folded), (1, 1));
    assert_eq!(items(&bench.writer).len(), 2, "one item per signature");
}

// An unknown field and a missing required one are refused with the reason the push gives.
#[gpui::test]
async fn step_push_refuses_unknown_and_missing_fields(cx: &mut TestAppContext) {
    let bench = bench();
    let queues = queues_of(&bench.writer);
    let sink = local_sink(&bench.writer);

    let unknown = push_of("sig-a", &[("surprise", "x")]);
    let expected = queues
        .check_push("fixes", &unknown.fields, &Default::default())
        .unwrap_err()
        .to_string();
    let reason = refusal(cx.update(|cx| sink.push(unknown, cx)).await);
    assert_eq!(reason, expected);
    assert!(reason.contains("surprise"), "{reason}");

    let mut missing = push_of("sig-a", &[]);
    missing.fields.remove("test");
    let expected = queues
        .check_push("fixes", &missing.fields, &Default::default())
        .unwrap_err()
        .to_string();
    let reason = refusal(cx.update(|cx| sink.push(missing, cx)).await);
    assert_eq!(reason, expected);
    assert!(reason.contains("test"), "{reason}");
    assert!(items(&bench.writer).is_empty());
}

// A link to an item that is not there is refused, and nothing is written.
#[gpui::test]
async fn step_push_refuses_a_bad_link(cx: &mut TestAppContext) {
    let bench = bench();
    let sink = local_sink(&bench.writer);

    let mut linked = push_of("sig-a", &[]);
    linked.before = vec!["fixes#9".to_string()];
    let reason = refusal(cx.update(|cx| sink.push(linked, cx)).await);
    assert!(reason.contains("fixes#9"), "{reason}");
    assert!(items(&bench.writer).is_empty(), "nothing was written");
}

// A queue the project does not declare is refused by name.
#[gpui::test]
async fn step_push_refuses_an_undeclared_queue(cx: &mut TestAppContext) {
    let bench = bench();
    let sink = local_sink(&bench.writer);

    let mut elsewhere = push_of("sig-a", &[]);
    elsewhere.queue = "heals".to_string();
    let reason = refusal(cx.update(|cx| sink.push(elsewhere, cx)).await);
    assert!(reason.contains("heals"), "{reason}");
    assert!(items(&bench.writer).is_empty());
}

fn remote_sink(writer: &Arc<StateWriter>, remote: &Arc<FakeRemote>, name: &str) -> PoolsQueuePush {
    let clock_of = Clock::new();
    let store = Arc::new(RemoteQueueStore::new(
        engine(name),
        remote.clone(),
        Arc::new(move || clock_of.seconds()),
        RetryPolicy::default(),
        Arc::new(InstantWaiter),
        600,
    ));
    let remotes = RemoteQueues::default();
    remotes.set("p", Some(store));
    let writer = writer.clone();
    sink_over(move || queues_of(&writer).with_remote(remotes.get("p")))
}

// On a remote queue the item lands in the remote and not in the local store, and an unreachable
// remote is refused after the store's own retries, with nothing written.
#[gpui::test]
async fn step_push_writes_a_remote_queue_through_push_shared(cx: &mut TestAppContext) {
    let bench = bench();
    let remote = Arc::new(FakeRemote::default());
    let sink = remote_sink(&bench.writer, &remote, "desk");

    let receipt = cx
        .update(|cx| sink.push(push_of("sig-a", &[]), cx))
        .await
        .unwrap();
    assert_eq!(
        receipt,
        StepPushReceipt::Added {
            item: "fixes#1".to_string()
        }
    );
    assert!(remote.body(&queue_key("fixes").unwrap()).is_some());
    assert!(items(&bench.writer).is_empty(), "nothing went local");

    remote.set_unreachable(true);
    let reads = remote.reads();
    let reason = refusal(cx.update(|cx| sink.push(push_of("sig-b", &[]), cx)).await);
    assert!(!reason.is_empty());
    assert!(remote.reads() > reads, "the remote was tried");
    remote.set_unreachable(false);
    let again = cx
        .update(|cx| sink.push(push_of("sig-b", &[]), cx))
        .await
        .unwrap();
    assert_eq!(
        again,
        StepPushReceipt::Added {
            item: "fixes#2".to_string()
        },
        "the refused push wrote nothing"
    );
}

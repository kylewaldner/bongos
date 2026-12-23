//! The fix queue of the flaky test registry over real queues: locally in a state store, and on a
//! remote authority kept in memory. The clocks are injected; nothing sleeps, and each test has its
//! own store.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use bongos_checks::flaky_seams::{FlakyItemState, FlakyQueue, ItemRef, Sighting};
use bongos_pools_model::{ItemState, QUEUES_NAMESPACE, seq_key};
use bongos_project_repo::StateWriter;
use bongos_project_repo_model::authority::RetryPolicy;
use gpui::{App, TestAppContext};

use crate::flaky_queue::{FLAKY_KIND, NOT_YET_AVAILABLE, PoolsFlakyQueue};
use crate::queue_links_tests::bench;
use crate::queues::{Queues, QueuesParts, RemoteQueues};
use crate::queues_tests::{NOW, book, clock, items};
use crate::remote_queues::{QueueRecord, RemoteQueueStore, queue_key};
use crate::remote_test_support::{Clock, FakeRemote, InstantWaiter, engine};
use crate::self_healing::DEDUPE_REQUIRED;

/// A fix queue de-duplicating on `signature`, with the fields a sighting is filed with.
const FLAKY_FIXES: &str = "schema = 1\n[[queue]]\nname = \"fixes\"\nitem = { signature = { type = \"text\" }, kind = { type = \"text\" }, check = { type = \"text\" }, test = { type = \"text\" }, group = { type = \"text\", optional = true }, task = { type = \"text\" }, run = { type = \"text\", optional = true }, evidence = { type = \"text\" }, title = { type = \"text\" } }\ndedupe = \"signature\"\n";

/// The same queue without `dedupe`.
const PLAIN_FIXES: &str = "schema = 1\n[[queue]]\nname = \"fixes\"\nitem = { signature = { type = \"text\" }, kind = { type = \"text\" }, check = { type = \"text\" }, test = { type = \"text\" }, group = { type = \"text\", optional = true }, task = { type = \"text\" }, run = { type = \"text\", optional = true }, evidence = { type = \"text\" }, title = { type = \"text\" } }\n";

fn sighting(signature: &str, run: &str) -> Sighting {
    Sighting {
        check: "unit".to_string(),
        key: format!("crate::tests::{signature}"),
        group: Some("crate".to_string()),
        signature: signature.to_string(),
        task: "t1".to_string(),
        run: Some(run.to_string()),
        evidence: format!("checks/evidence-{run}"),
        first_time: true,
        note: None,
    }
}

fn local_queues(writer: &Arc<StateWriter>, text: &str) -> Queues {
    Queues::new(QueuesParts {
        project: "p".to_string(),
        writer: writer.clone(),
        book: book("p", text),
        secret_patterns: vec!["token=[a-z]+".to_string()],
        now: clock(),
    })
}

/// A fix queue over the local store of `writer`, declared by `text`.
fn local(
    writer: &Arc<StateWriter>,
    text: &'static str,
    cx: &mut TestAppContext,
) -> PoolsFlakyQueue {
    let writer = writer.clone();
    cx.update(|cx| {
        PoolsFlakyQueue::new(
            Rc::new(move |_queue: &str, _cx: &App| Ok(local_queues(&writer, text))),
            cx,
        )
    })
}

/// A fix queue of an engine named `name` over the remote `remote`.
fn remote_queue(
    writer: &Arc<StateWriter>,
    remote: &Arc<FakeRemote>,
    name: &str,
    clock_of: &Clock,
    cx: &mut TestAppContext,
) -> PoolsFlakyQueue {
    let clock_of = clock_of.clone();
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
    cx.update(|cx| {
        PoolsFlakyQueue::new(
            Rc::new(move |_queue: &str, _cx: &App| {
                Ok(local_queues(&writer, FLAKY_FIXES).with_remote(remotes.get("p")))
            }),
            cx,
        )
    })
}

fn record(remote: &FakeRemote) -> QueueRecord {
    let body = remote
        .body(&queue_key("fixes").unwrap())
        .expect("the remote queue was written");
    toml::from_str(&body).unwrap()
}

fn seq_of(writer: &StateWriter) -> Option<toml::Value> {
    writer
        .read(|read| read.kv(QUEUES_NAMESPACE).get(&seq_key("fixes")))
        .unwrap()
}

fn open_ref(id: &str, sightings: u32) -> ItemRef {
    ItemRef {
        queue: "fixes".to_string(),
        id: id.to_string(),
        state: FlakyItemState::Open,
        attempts: 0,
        sightings,
    }
}

// An empty queue gets one item for the first sighting, with every field, its sighting as its one
// stop, and no links: it is a free ticket.
#[gpui::test]
async fn a_first_sighting_files_one_item_with_no_links(cx: &mut TestAppContext) {
    let bench = bench();
    let queue = local(&bench.writer, FLAKY_FIXES, cx);

    let filed = queue
        .file("fixes", &sighting("sig-a", "run-1"))
        .await
        .unwrap();

    assert_eq!(filed, open_ref("fixes#1", 1));
    let stored = items(&bench.writer);
    assert_eq!(stored.len(), 1, "an empty queue got its first item");
    let item = &stored[0];
    let field = |name: &str| item.fields.get(name).map(String::as_str);
    assert_eq!(field("signature"), Some("sig-a"));
    assert_eq!(field("kind"), Some(FLAKY_KIND));
    assert_eq!(field("check"), Some("unit"));
    assert_eq!(field("test"), Some("crate::tests::sig-a"));
    assert_eq!(field("group"), Some("crate"));
    assert_eq!(field("task"), Some("t1"));
    assert_eq!(field("run"), Some("run-1"));
    assert_eq!(field("evidence"), Some("checks/evidence-run-1"));
    assert_eq!(field("title"), Some("flaky test crate::tests::sig-a"));
    assert_eq!(item.fields.len(), 9);
    assert!(item.before.is_empty() && item.after.is_empty(), "no links");
    let healing = item.healing.as_ref().unwrap();
    assert_eq!(healing.count, 1);
    assert_eq!(healing.stops.len(), 1);
    assert_eq!(
        (
            healing.stops[0].run.as_str(),
            healing.stops[0].task.as_str(),
            healing.stops[0].at.as_str(),
            healing.stops[0].evidence.as_deref(),
        ),
        ("run-1", "t1", NOW, Some("checks/evidence-run-1"))
    );
}

// A second sighting of the same signature folds: one item, two sightings, no new sequence; another
// signature is another item.
#[gpui::test]
async fn a_second_sighting_folds_into_the_item(cx: &mut TestAppContext) {
    let bench = bench();
    let queue = local(&bench.writer, FLAKY_FIXES, cx);
    queue
        .file("fixes", &sighting("sig-a", "run-1"))
        .await
        .unwrap();
    let seq_before = seq_of(&bench.writer);

    let second = queue
        .file("fixes", &sighting("sig-a", "run-2"))
        .await
        .unwrap();

    assert_eq!(second, open_ref("fixes#1", 2));
    let stored = items(&bench.writer);
    assert_eq!(stored.len(), 1);
    let healing = stored[0].healing.as_ref().unwrap();
    assert_eq!(
        healing
            .stops
            .iter()
            .map(|stop| stop.run.as_str())
            .collect::<Vec<_>>(),
        ["run-1", "run-2"]
    );
    assert!(stored[0].before.is_empty() && stored[0].after.is_empty());
    assert_eq!(
        seq_of(&bench.writer),
        seq_before,
        "a fold bumps no sequence"
    );
    let other = queue
        .file("fixes", &sighting("sig-b", "run-3"))
        .await
        .unwrap();
    assert_eq!(other, open_ref("fixes#2", 1));
}

// A queue that does not de-duplicate on `signature` is refused, as is an undeclared one, and
// nothing is written.
#[gpui::test]
async fn a_queue_without_dedupe_signature_is_refused(cx: &mut TestAppContext) {
    let bench = bench();
    let plain = local(&bench.writer, PLAIN_FIXES, cx);
    let error = plain
        .file("fixes", &sighting("sig-a", "run-1"))
        .await
        .unwrap_err();
    assert_eq!(error, DEDUPE_REQUIRED);
    assert_eq!(error, "the fix queue must declare dedupe = \"signature\"");

    let declared = local(&bench.writer, FLAKY_FIXES, cx);
    let error = declared
        .file("heals", &sighting("sig-a", "run-1"))
        .await
        .unwrap_err();
    assert!(error.contains("heals"), "{error}");
    assert!(items(&bench.writer).is_empty());
    assert_eq!(seq_of(&bench.writer), None);
}

// A failed write files nothing and says why: a field holding a secret is refused locally, and an
// unreachable remote refuses the swap. The `changed` callbacks are not called.
#[gpui::test]
async fn a_failed_write_files_nothing_and_says_why(cx: &mut TestAppContext) {
    let bench = bench();
    let queue = local(&bench.writer, FLAKY_FIXES, cx);
    let calls = Rc::new(Cell::new(0));
    queue.changed(Box::new({
        let calls = calls.clone();
        move |_cx| calls.set(calls.get() + 1)
    }));
    let mut secret = sighting("sig-a", "run-1");
    secret.evidence = "token=abc".to_string();

    let error = queue.file("fixes", &secret).await.unwrap_err();

    assert!(error.contains("evidence"), "{error}");
    assert!(items(&bench.writer).is_empty());
    assert_eq!(seq_of(&bench.writer), None);

    let remote = Arc::new(FakeRemote::default());
    let shared = remote_queue(&bench.writer, &remote, "desk", &Clock::new(), cx);
    remote.set_unreachable(true);
    let error = shared
        .file("fixes", &sighting("sig-a", "run-1"))
        .await
        .unwrap_err();
    assert!(!error.is_empty());
    remote.set_unreachable(false);
    assert!(remote.body(&queue_key("fixes").unwrap()).is_none());
    assert!(items(&bench.writer).is_empty());
    assert_eq!(calls.get(), 0);
}

// Two filings of one signature over one local store give one item with two sightings.
#[gpui::test]
async fn two_local_filings_of_one_signature_give_one_item(cx: &mut TestAppContext) {
    let bench = bench();
    let desk = local(&bench.writer, FLAKY_FIXES, cx);
    let laptop = local(&bench.writer, FLAKY_FIXES, cx);

    let first = desk.file("fixes", &sighting("sig-a", "run-desk"));
    let second = laptop.file("fixes", &sighting("sig-a", "run-laptop"));
    cx.run_until_parked();
    let (first, second) = (first.await.unwrap(), second.await.unwrap());

    assert_eq!(first.id, "fixes#1");
    assert_eq!(second.id, "fixes#1");
    let stored = items(&bench.writer);
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].healing.as_ref().unwrap().count, 2);
}

// Two engines filing one signature at once on a remote authority give one item: the laptop's swap
// is held until the desk's has landed, so it is lost, and the laptop re-reads and folds.
#[gpui::test]
async fn two_remote_filings_of_one_signature_give_one_item(cx: &mut TestAppContext) {
    let desk_bench = bench();
    let laptop_bench = bench();
    let remote = Arc::new(FakeRemote::default());
    let clock_of = Clock::new();
    let desk = remote_queue(&desk_bench.writer, &remote, "desk", &clock_of, cx);
    let laptop = remote_queue(&laptop_bench.writer, &remote, "laptop", &clock_of, cx);

    let open = remote.gate_next_swap(&cx.background_executor);
    let racing = laptop.file("fixes", &sighting("sig-a", "run-laptop"));
    cx.run_until_parked();
    let from_desk = desk
        .file("fixes", &sighting("sig-a", "run-desk"))
        .await
        .unwrap();
    open.send(()).unwrap();
    cx.run_until_parked();
    let from_laptop = racing.await.unwrap();

    assert_eq!(remote.lost_swaps(), 1);
    assert_eq!(from_desk, open_ref("fixes#1", 1));
    assert_eq!(from_laptop, open_ref("fixes#1", 2), "the loser folded");
    let record = record(&remote);
    assert_eq!(record.items.len(), 1);
    let item = &record.items[0].item;
    assert_eq!(item.healing.as_ref().unwrap().stops.len(), 2);
    assert!(item.before.is_empty() && item.after.is_empty(), "no links");
    assert!(items(&desk_bench.writer).is_empty(), "nothing went local");
    assert!(items(&laptop_bench.writer).is_empty());
    assert_eq!(
        laptop.item("fixes", "fixes#1").await.unwrap(),
        open_ref("fixes#1", 2),
        "the item is read from the remote"
    );
}

// Reopening a landed fix is not available yet.
#[gpui::test]
async fn reopen_counted_is_not_yet_available(cx: &mut TestAppContext) {
    let bench = bench();
    let queue = local(&bench.writer, FLAKY_FIXES, cx);
    queue
        .file("fixes", &sighting("sig-a", "run-1"))
        .await
        .unwrap();

    let error = queue
        .reopen_counted("fixes", "fixes#1", "flaked again")
        .await
        .unwrap_err();

    assert_eq!(error, NOT_YET_AVAILABLE);
    assert_eq!(error, "not yet available");
    assert_eq!(items(&bench.writer)[0].state, ItemState::Open);
}

/// Sets the state and attempts of item `seq` of `fixes` straight in the store.
fn set_state(writer: &StateWriter, seq: u64, state: ItemState, attempts: u32) {
    let mut item = items(writer)
        .into_iter()
        .find(|item| item.seq == seq)
        .unwrap();
    item.state = state;
    item.attempts = attempts;
    writer
        .transact(|tx| crate::queues::put_item(tx, &item))
        .unwrap();
}

// `item` maps every state, with the attempts and the sightings, and names an item that is not
// there `Missing`; `done_items` answers the Done items with their signatures.
#[gpui::test]
async fn item_and_done_items_map_the_states(cx: &mut TestAppContext) {
    let bench = bench();
    let queue = local(&bench.writer, FLAKY_FIXES, cx);
    for signature in ["sig-1", "sig-2", "sig-3", "sig-4", "sig-5"] {
        queue
            .file("fixes", &sighting(signature, "run-1"))
            .await
            .unwrap();
    }
    queue
        .file("fixes", &sighting("sig-1", "run-2"))
        .await
        .unwrap();
    set_state(&bench.writer, 1, ItemState::Done, 1);
    set_state(&bench.writer, 2, ItemState::Claimed, 0);
    set_state(&bench.writer, 3, ItemState::Exhausted, 3);
    set_state(&bench.writer, 4, ItemState::Closed, 2);

    let expected = [
        ("fixes#1", FlakyItemState::Done, 1, 2),
        ("fixes#2", FlakyItemState::Claimed, 0, 1),
        ("fixes#3", FlakyItemState::Exhausted, 3, 1),
        ("fixes#4", FlakyItemState::Closed, 2, 1),
        ("fixes#5", FlakyItemState::Open, 0, 1),
        ("fixes#9", FlakyItemState::Missing, 0, 0),
    ];
    for (id, state, attempts, sightings) in expected {
        assert_eq!(
            queue.item("fixes", id).await.unwrap(),
            ItemRef {
                queue: "fixes".to_string(),
                id: id.to_string(),
                state,
                attempts,
                sightings,
            },
            "{id}"
        );
    }
    assert!(queue.item("fixes", "heals#1").await.is_err());

    let done = queue.done_items("fixes").await.unwrap();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].0.id, "fixes#1");
    assert_eq!(done[0].0.state, FlakyItemState::Done);
    assert_eq!(done[0].1, "sig-1");
}

// A sighting of a Done item's signature is not folded into it and does not reopen it: until the
// reopen step, the push files a new item and the Done item stays as it is.
#[gpui::test]
async fn a_sighting_of_a_done_item_leaves_it_done(cx: &mut TestAppContext) {
    let bench = bench();
    let queue = local(&bench.writer, FLAKY_FIXES, cx);
    queue
        .file("fixes", &sighting("sig-a", "run-1"))
        .await
        .unwrap();
    set_state(&bench.writer, 1, ItemState::Done, 0);

    let filed = queue
        .file("fixes", &sighting("sig-a", "run-2"))
        .await
        .unwrap();

    assert_eq!(filed, open_ref("fixes#2", 1));
    let stored = items(&bench.writer);
    assert_eq!(stored[0].state, ItemState::Done);
    assert_eq!(stored[0].healing.as_ref().unwrap().count, 1);
}

// `close` closes an open item; an item the queues do not close (a Done one) is refused unchanged.
// Each write that lands calls the `changed` callbacks once; a read calls none.
#[gpui::test]
async fn close_closes_an_open_item_and_writes_call_changed(cx: &mut TestAppContext) {
    let bench = bench();
    let queue = local(&bench.writer, FLAKY_FIXES, cx);
    let calls = Rc::new(Cell::new(0));
    queue.changed(Box::new({
        let calls = calls.clone();
        move |_cx| calls.set(calls.get() + 1)
    }));
    queue
        .file("fixes", &sighting("sig-a", "run-1"))
        .await
        .unwrap();
    queue
        .file("fixes", &sighting("sig-b", "run-1"))
        .await
        .unwrap();
    assert_eq!(calls.get(), 2);

    let closed = queue
        .close("fixes", "fixes#1", "every repeat passed")
        .await
        .unwrap();

    assert_eq!(closed.state, FlakyItemState::Closed);
    assert_eq!(calls.get(), 3);
    let stored = items(&bench.writer);
    assert_eq!(stored[0].state, ItemState::Closed);
    assert_eq!(stored[0].ended.as_ref().unwrap().why, "every repeat passed");
    queue.item("fixes", "fixes#1").await.unwrap();
    queue.done_items("fixes").await.unwrap();
    assert_eq!(calls.get(), 3, "a read is no write");

    set_state(&bench.writer, 2, ItemState::Done, 0);
    let error = queue
        .close("fixes", "fixes#2", "every repeat passed")
        .await
        .unwrap_err();
    assert!(error.contains("done"), "{error}");
    assert_eq!(items(&bench.writer)[1].state, ItemState::Done);
    assert_eq!(calls.get(), 3);
}

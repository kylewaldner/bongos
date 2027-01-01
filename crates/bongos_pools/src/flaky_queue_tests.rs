//! The fix queue of the flaky test registry over real queues: locally in a state store, and on a
//! remote authority kept in memory. The clocks are injected; nothing sleeps, and each test has its
//! own store.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use bongos_checks::flaky_seams::{FlakyQueue, ItemRef, Sighting};
use bongos_pools_model::scope::ScopeSource;
use bongos_pools_model::{ItemState, QUEUES_NAMESPACE, seq_key};
use bongos_project_repo::StateWriter;
use bongos_project_repo_model::authority::RetryPolicy;
use gpui::{App, TestAppContext};

use crate::flaky_queue::{FLAKY_KIND, PoolsFlakyQueue};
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
        platform: bongos_checks_model::flaky::Platform::default(),
    }
}

fn local_queues(writer: &Arc<StateWriter>, text: &str) -> Queues {
    Queues::new(QueuesParts {
        project: "p".to_string(),
        writer: writer.clone(),
        book: book("p", text),
        secret_patterns: vec!["token=[a-z]+".to_string()],
        item_scrub: None,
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
        state: Some(ItemState::Open),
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
        .map_err(|error| error.to_string())
        .unwrap_err();
    assert_eq!(error, DEDUPE_REQUIRED);
    assert_eq!(error, "the fix queue must declare dedupe = \"signature\"");

    let declared = local(&bench.writer, FLAKY_FIXES, cx);
    let error = declared
        .file("heals", &sighting("sig-a", "run-1"))
        .await
        .map_err(|error| error.to_string())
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

    let error = queue
        .file("fixes", &secret)
        .await
        .map_err(|error| error.to_string())
        .unwrap_err();

    assert!(error.contains("evidence"), "{error}");
    assert!(items(&bench.writer).is_empty());
    assert_eq!(seq_of(&bench.writer), None);

    let remote = Arc::new(FakeRemote::default());
    let shared = remote_queue(&bench.writer, &remote, "desk", &Clock::new(), cx);
    remote.set_unreachable(true);
    let error = shared
        .file("fixes", &sighting("sig-a", "run-1"))
        .await
        .map_err(|error| error.to_string())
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

// Reopening a landed fix opens its done item again with one attempt counted and the failure
// recorded, and calls the `changed` callbacks.
#[gpui::test]
async fn reopen_counted_reopens_a_done_item_with_one_attempt(cx: &mut TestAppContext) {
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
    set_state(&bench.writer, 1, ItemState::Done, 1);

    let reopened = queue
        .reopen_counted("fixes", "fixes#1", "flaked again")
        .await
        .unwrap();

    assert_eq!(
        reopened,
        ItemRef {
            attempts: 2,
            ..open_ref("fixes#1", 1)
        }
    );
    let stored = items(&bench.writer);
    assert_eq!(stored.len(), 1);
    let failure = stored[0].failures.last().unwrap();
    assert_eq!(
        (
            failure.attempt,
            failure.run.as_str(),
            failure.reason.as_str()
        ),
        (2, "checks-flaky", "flaked again")
    );
    assert_eq!(calls.get(), 2);
}

// An item that is not done is refused and left as it is; a missing item is refused naming it.
#[gpui::test]
async fn reopen_counted_refuses_an_item_not_done_or_missing(cx: &mut TestAppContext) {
    let bench = bench();
    let queue = local(&bench.writer, FLAKY_FIXES, cx);
    queue
        .file("fixes", &sighting("sig-a", "run-1"))
        .await
        .unwrap();
    let before = items(&bench.writer);

    let error = queue
        .reopen_counted("fixes", "fixes#1", "flaked again")
        .await
        .map_err(|error| error.to_string())
        .unwrap_err();
    assert!(
        error.contains("fixes#1") && error.contains("open"),
        "{error}"
    );
    let error = queue
        .reopen_counted("fixes", "fixes#9", "flaked again")
        .await
        .map_err(|error| error.to_string())
        .unwrap_err();
    assert!(error.contains("fixes#9"), "{error}");

    assert_eq!(items(&bench.writer), before);
}

// A sighting of a Done item's signature reopens that item with an attempt counted and folds into
// it: one item, one more attempt, one more sighting, no new sequence.
#[gpui::test]
async fn a_sighting_of_a_done_item_reopens_it_and_folds(cx: &mut TestAppContext) {
    let bench = bench();
    let queue = local(&bench.writer, FLAKY_FIXES, cx);
    queue
        .file("fixes", &sighting("sig-a", "run-1"))
        .await
        .unwrap();
    set_state(&bench.writer, 1, ItemState::Done, 0);
    let seq_before = seq_of(&bench.writer);

    let filed = queue
        .file("fixes", &sighting("sig-a", "run-2"))
        .await
        .unwrap();

    assert_eq!(
        filed,
        ItemRef {
            attempts: 1,
            ..open_ref("fixes#1", 2)
        }
    );
    let stored = items(&bench.writer);
    assert_eq!(stored.len(), 1, "no second item");
    assert_eq!(stored[0].failures.len(), 1);
    assert_eq!(seq_of(&bench.writer), seq_before);
}

// The same on a remote authority: the reopen and the fold land in the one remote item.
#[gpui::test]
async fn a_remote_sighting_of_a_done_item_reopens_it_and_folds(cx: &mut TestAppContext) {
    let bench = bench();
    let remote = Arc::new(FakeRemote::default());
    let queue = remote_queue(&bench.writer, &remote, "desk", &Clock::new(), cx);
    queue
        .file("fixes", &sighting("sig-a", "run-1"))
        .await
        .unwrap();
    let mut done = record(&remote);
    done.items[0].item.state = ItemState::Done;
    remote.put(
        queue_key("fixes").unwrap(),
        &toml::to_string(&done).unwrap(),
    );

    let filed = queue
        .file("fixes", &sighting("sig-a", "run-2"))
        .await
        .unwrap();

    assert_eq!(
        filed,
        ItemRef {
            attempts: 1,
            ..open_ref("fixes#1", 2)
        }
    );
    let record = record(&remote);
    assert_eq!(record.items.len(), 1, "no second item");
    assert_eq!(record.items[0].item.failures.len(), 1);
    assert!(items(&bench.writer).is_empty(), "nothing went local");
}

// `close` and `note` on a remote authority write the one remote item, and a missing item is
// refused with nothing written.
#[gpui::test]
async fn a_remote_close_and_note_write_the_remote_item(cx: &mut TestAppContext) {
    let bench = bench();
    let remote = Arc::new(FakeRemote::default());
    let queue = remote_queue(&bench.writer, &remote, "desk", &Clock::new(), cx);
    queue
        .file("fixes", &sighting("sig-a", "run-1"))
        .await
        .unwrap();

    let noted = queue
        .note("fixes", "fixes#1", "waiting on the repeat runs")
        .await
        .unwrap();
    assert_eq!(noted.state, Some(ItemState::Open));
    assert_eq!(
        record(&remote).items[0]
            .item
            .fields
            .get("note")
            .map(String::as_str),
        Some("waiting on the repeat runs")
    );

    // Not done yet: refused, nothing written.
    let before = record(&remote);
    queue
        .close("fixes", "fixes#1", "every repeat passed")
        .await
        .map_err(|error| error.to_string())
        .unwrap_err();
    assert_eq!(
        record(&remote).items[0].item.state,
        before.items[0].item.state
    );

    let mut done = record(&remote);
    done.items[0].item.state = ItemState::Done;
    remote.put(
        queue_key("fixes").unwrap(),
        &toml::to_string(&done).unwrap(),
    );
    let closed = queue
        .close("fixes", "fixes#1", "every repeat passed")
        .await
        .unwrap();
    assert_eq!(closed.state, Some(ItemState::Closed));
    assert_eq!(record(&remote).items[0].item.state, ItemState::Closed);
    assert!(items(&bench.writer).is_empty(), "nothing went local");

    queue
        .note("fixes", "fixes#9", "x")
        .await
        .map_err(|error| error.to_string())
        .unwrap_err();
    assert_eq!(record(&remote).items.len(), 1);
}

// The reopen and the fold are two writes. After a crash between them (the reopen landed, the fold
// did not) the item is open, so the next filing only folds: no second reopen, no second attempt.
#[gpui::test]
async fn after_a_crash_between_the_reopen_and_the_fold_the_next_filing_folds(
    cx: &mut TestAppContext,
) {
    let bench = bench();
    let queue = local(&bench.writer, FLAKY_FIXES, cx);
    queue
        .file("fixes", &sighting("sig-a", "run-1"))
        .await
        .unwrap();
    set_state(&bench.writer, 1, ItemState::Done, 0);
    local_queues(&bench.writer, FLAKY_FIXES)
        .reopen_counted("fixes", 1, "flaky test seen failing again", "checks-flaky")
        .await
        .unwrap();

    let filed = queue
        .file("fixes", &sighting("sig-a", "run-2"))
        .await
        .unwrap();

    assert_eq!(
        filed,
        ItemRef {
            attempts: 1,
            ..open_ref("fixes#1", 2)
        }
    );
    let stored = items(&bench.writer);
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].failures.len(), 1, "one attempt counted");
}

// Two engines filing a Done item's signature at once count one attempt: the laptop's reopen swap
// is held until the desk has reopened and folded, so it is lost; on the new read the item is
// open, the laptop's reopen is refused and its sighting only folds.
#[gpui::test]
async fn two_remote_filings_on_a_done_item_count_one_attempt(cx: &mut TestAppContext) {
    let desk_bench = bench();
    let laptop_bench = bench();
    let remote = Arc::new(FakeRemote::default());
    let clock_of = Clock::new();
    let desk = remote_queue(&desk_bench.writer, &remote, "desk", &clock_of, cx);
    let laptop = remote_queue(&laptop_bench.writer, &remote, "laptop", &clock_of, cx);
    desk.file("fixes", &sighting("sig-a", "run-1"))
        .await
        .unwrap();
    let mut done = record(&remote);
    done.items[0].item.state = ItemState::Done;
    remote.put(
        queue_key("fixes").unwrap(),
        &toml::to_string(&done).unwrap(),
    );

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
    assert_eq!(
        from_desk,
        ItemRef {
            attempts: 1,
            ..open_ref("fixes#1", 2)
        }
    );
    assert_eq!(
        from_laptop,
        ItemRef {
            attempts: 1,
            ..open_ref("fixes#1", 3)
        }
    );
    let record = record(&remote);
    assert_eq!(record.items.len(), 1);
    assert_eq!(record.items[0].item.attempts, 1);
    assert_eq!(record.items[0].item.failures.len(), 1);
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
        ("fixes#1", Some(ItemState::Done), 1, 2),
        ("fixes#2", Some(ItemState::Claimed), 0, 1),
        ("fixes#3", Some(ItemState::Exhausted), 3, 1),
        ("fixes#4", Some(ItemState::Closed), 2, 1),
        ("fixes#5", Some(ItemState::Open), 0, 1),
        ("fixes#9", None, 0, 0),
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
    assert_eq!(done[0].0.state, Some(ItemState::Done));
    assert_eq!(done[0].1, "sig-1");
}

// `close` closes a done item (its fix job succeeded and its test passed the repeat runs) and calls
// the `changed` callbacks; an item that is not done (reopened by a sighting meanwhile) is refused
// and stays as it is.
#[gpui::test]
async fn close_closes_a_done_item_and_refuses_one_that_is_not_done(cx: &mut TestAppContext) {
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
    set_state(&bench.writer, 1, ItemState::Done, 0);

    let closed = queue
        .close("fixes", "fixes#1", "every repeat passed")
        .await
        .unwrap();

    assert_eq!(closed.state, Some(ItemState::Closed));
    assert_eq!(calls.get(), 3);
    let stored = items(&bench.writer);
    assert_eq!(stored[0].state, ItemState::Closed);
    assert_eq!(stored[0].ended.as_ref().unwrap().why, "every repeat passed");
    queue.item("fixes", "fixes#1").await.unwrap();
    queue.done_items("fixes").await.unwrap();
    assert_eq!(calls.get(), 3, "a read is no write");

    let error = queue
        .close("fixes", "fixes#2", "every repeat passed")
        .await
        .map_err(|error| error.to_string())
        .unwrap_err();
    assert!(error.contains("open"), "{error}");
    assert_eq!(items(&bench.writer)[1].state, ItemState::Open);
    assert_eq!(calls.get(), 3);
}

// `note` puts the text in the item's `note` field without changing its state, replaces an earlier
// note, calls the `changed` callbacks, and refuses a missing item.
#[gpui::test]
async fn note_writes_the_text_on_a_done_item_and_keeps_its_state(cx: &mut TestAppContext) {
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
    set_state(&bench.writer, 1, ItemState::Done, 0);

    let noted = queue
        .note("fixes", "fixes#1", "cannot verify: the check is gone")
        .await
        .unwrap();

    assert_eq!(noted.state, Some(ItemState::Done));
    assert_eq!(calls.get(), 2);
    let stored = items(&bench.writer);
    assert_eq!(stored[0].state, ItemState::Done);
    assert_eq!(
        stored[0].fields.get("note").map(String::as_str),
        Some("cannot verify: the check is gone")
    );

    queue.note("fixes", "fixes#1", "second").await.unwrap();
    assert_eq!(
        items(&bench.writer)[0]
            .fields
            .get("note")
            .map(String::as_str),
        Some("second")
    );

    let error = queue
        .note("fixes", "fixes#9", "x")
        .await
        .map_err(|error| error.to_string())
        .unwrap_err();
    assert!(error.contains("no item 9"), "{error}");
}

// A write of the queues by someone else (a fix job's run that ends makes its item `Done`) runs
// the `changed` callbacks of the app's fix queue, once installed, and of no other fix queue.
#[gpui::test]
async fn a_write_of_the_queues_by_another_runs_the_app_fix_queues_callbacks(
    cx: &mut TestAppContext,
) {
    let bench = bench();
    let installed = local(&bench.writer, FLAKY_FIXES, cx);
    let other = local(&bench.writer, FLAKY_FIXES, cx);
    let counter = |queue: &PoolsFlakyQueue| {
        let calls = Rc::new(Cell::new(0));
        queue.changed(Box::new({
            let calls = calls.clone();
            move |_cx| calls.set(calls.get() + 1)
        }));
        calls
    };
    let (app_calls, other_calls) = (counter(&installed), counter(&other));

    cx.update(crate::flaky_queue::queues_written);
    assert_eq!(app_calls.get(), 0, "no fix queue is installed yet");

    cx.update(|cx| crate::flaky_queue::install(&installed, cx));
    cx.update(crate::flaky_queue::queues_written);
    cx.update(crate::flaky_queue::queues_written);
    assert_eq!(app_calls.get(), 2);
    assert_eq!(other_calls.get(), 0);
}

const SCOPED_PROJECT: &str = r#"
[[landing.checks]]
name = "unit"
run = { check = { name = "unit", run = "unit.sh", key_inputs = ["Cargo.lock", "app/a.toml", "Cargo.lock"] } }

[[landing.checks]]
name = "bare"
run = { check = { name = "bare", run = "bare.sh" } }
"#;

/// A fix queue with the fix scope on, over a graph whose `t1` has the area `net` and a project
/// declaring the checks `unit` (with key inputs) and `bare` (with none).
fn scoped(writer: &Arc<StateWriter>, cx: &mut TestAppContext) -> PoolsFlakyQueue {
    let writer = writer.clone();
    cx.update(|cx| {
        PoolsFlakyQueue::new(
            Rc::new(move |_queue: &str, _cx: &App| {
                let mut leaf = bongos_lanes_model::PickTask::leaf("t1");
                leaf.name = "Build".to_string();
                leaf.areas = vec!["net".to_string()];
                let graph = Arc::new(bongos_lanes_model::PickGraph::new(
                    vec![bongos_lanes_model::TaskId::new("t1")],
                    vec![leaf],
                ));
                Ok(local_queues(&writer, FLAKY_FIXES)
                    .with_fix_scope(true)
                    .with_tasks(Some(Arc::new(move || Some(graph.clone()))))
                    .with_checks(Some(Arc::new(|| Some(SCOPED_PROJECT.to_string())))))
            }),
            cx,
        )
    })
}

fn sighting_of(check: &str, task: &str, signature: &str) -> Sighting {
    Sighting {
        check: check.to_string(),
        task: task.to_string(),
        ..sighting(signature, "run-1")
    }
}

fn derived(task: Option<&str>, areas: Option<&str>, check: Option<&str>) -> ScopeSource {
    ScopeSource::Derived {
        task: task.map(str::to_string),
        areas_from: areas.map(str::to_string),
        paths_from: check.map(str::to_string),
    }
}

#[gpui::test]
async fn a_sighting_of_a_check_with_key_inputs_files_its_paths_and_the_task_areas(
    cx: &mut TestAppContext,
) {
    let bench = bench();
    let queue = scoped(&bench.writer, cx);
    queue
        .file("fixes", &sighting_of("unit", "t1", "sig-a"))
        .await
        .unwrap();
    let stored = items(&bench.writer);
    assert_eq!(stored[0].areas, ["net"]);
    assert_eq!(stored[0].paths, ["Cargo.lock", "app/a.toml"]);
    assert_eq!(
        stored[0].scope,
        Some(derived(Some("t1"), Some("Build"), Some("unit")))
    );
}

#[gpui::test]
async fn a_sighting_of_a_check_without_key_inputs_files_areas_only(cx: &mut TestAppContext) {
    let bench = bench();
    let queue = scoped(&bench.writer, cx);
    queue
        .file("fixes", &sighting_of("bare", "t1", "sig-a"))
        .await
        .unwrap();
    let stored = items(&bench.writer);
    assert_eq!(stored[0].areas, ["net"]);
    assert!(stored[0].paths.is_empty());
    assert_eq!(
        stored[0].scope,
        Some(derived(Some("t1"), Some("Build"), None))
    );
}

#[gpui::test]
async fn a_sighting_of_an_unknown_check_files_the_task_areas_only(cx: &mut TestAppContext) {
    let bench = bench();
    let queue = scoped(&bench.writer, cx);
    queue
        .file("fixes", &sighting_of("nope", "t1", "sig-a"))
        .await
        .unwrap();
    let stored = items(&bench.writer);
    assert_eq!(stored[0].areas, ["net"]);
    assert!(stored[0].paths.is_empty());
    assert_eq!(
        stored[0].scope,
        Some(derived(Some("t1"), Some("Build"), None))
    );
}

// The task is a field of the item, not a link, so the push is not refused for a task the graph
// lacks (as one that links it would be); only the task's areas are missing.
#[gpui::test]
async fn a_sighting_naming_an_unknown_task_is_filed_with_the_check_paths_only(
    cx: &mut TestAppContext,
) {
    let bench = bench();
    let queue = scoped(&bench.writer, cx);
    queue
        .file("fixes", &sighting_of("unit", "gone", "sig-a"))
        .await
        .unwrap();
    let stored = items(&bench.writer);
    assert!(stored[0].areas.is_empty());
    assert_eq!(stored[0].paths, ["Cargo.lock", "app/a.toml"]);
    assert_eq!(stored[0].scope, Some(derived(None, None, Some("unit"))));
}

#[gpui::test]
async fn a_folded_sighting_keeps_the_note_of_the_first(cx: &mut TestAppContext) {
    let bench = bench();
    let queue = scoped(&bench.writer, cx);
    queue
        .file("fixes", &sighting_of("unit", "t1", "sig-a"))
        .await
        .unwrap();
    let second = queue
        .file("fixes", &sighting_of("bare", "gone", "sig-a"))
        .await
        .unwrap();
    assert_eq!(second.sightings, 2);
    let stored = items(&bench.writer);
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].areas, ["net"]);
    assert_eq!(stored[0].paths, ["Cargo.lock", "app/a.toml"]);
    assert_eq!(
        stored[0].scope,
        Some(derived(Some("t1"), Some("Build"), Some("unit")))
    );
}

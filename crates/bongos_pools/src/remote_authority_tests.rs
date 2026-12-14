//! The engine's queues and scheduled firings under a remote authority and under a local one,
//! over a shared state kept in memory. The clocks are the tests'; nothing sleeps.

use std::collections::BTreeMap;
use std::sync::Arc;

use bongos_lanes::PickExtensions;
use bongos_pools_model::{ClaimBy, ItemState};
use bongos_project_repo_model::authority::RetryPolicy;
use gpui::TestAppContext;

use crate::lanes_tests::LaneBench;
use crate::queues::{QueueBook, QueuePulls, RemoteQueues};
use crate::queues_tests::{FIXES, book, clock, items, pulls_table, queues};
use crate::remote_queues::{QueueRecord, RemoteQueueStore, queue_key};
use crate::remote_test_support::{Clock, FakeRemote, InstantWaiter, engine};
use crate::remote_triggers::{RemoteTriggerMarks, TriggerMark, trigger_key};
use crate::triggers_tests::{Bench, file, hours, nightly};

fn store(remote: &Arc<FakeRemote>, name: &str) -> Arc<RemoteQueueStore> {
    let clock = Clock::new();
    Arc::new(RemoteQueueStore::new(
        engine(name),
        remote.clone(),
        Arc::new(move || clock.seconds()),
        RetryPolicy::default(),
        Arc::new(InstantWaiter),
        600,
    ))
}

fn marks(remote: &Arc<FakeRemote>, name: &str) -> Arc<RemoteTriggerMarks> {
    let clock = Clock::new();
    Arc::new(RemoteTriggerMarks::new(
        engine(name),
        remote.clone(),
        Arc::new(move || clock.seconds()),
        RetryPolicy::default(),
        Arc::new(InstantWaiter),
    ))
}

fn text(title: &str) -> BTreeMap<String, String> {
    BTreeMap::from([("test".to_string(), title.to_string())])
}

fn remote_items(remote: &FakeRemote) -> Option<QueueRecord> {
    remote
        .body(&queue_key("fixes").unwrap())
        .map(|body| toml::from_str(&body).unwrap())
}

fn register(cx: &mut TestAppContext, book: &QueueBook, remotes: &RemoteQueues) {
    let pulls = Arc::new(QueuePulls::new(book.clone(), clock()).with_remotes(remotes.clone()));
    cx.update(|cx| PickExtensions::register(pulls, cx));
}

#[gpui::test]
async fn remote_authority_push_lands_in_the_remote_queue_only(_cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let remote = Arc::new(FakeRemote::default());
    let shared = queues("p", &bench.writer, &book).with_remote(Some(store(&remote, "desk")));

    let item = shared
        .push_shared("fixes", text("a"), Some(true), "kim")
        .await
        .unwrap();

    assert_eq!(item.seq, 1);
    let record = remote_items(&remote).unwrap();
    assert_eq!(record.items.len(), 1);
    assert_eq!(record.items[0].item, item);
    assert_eq!(item.unattended, Some(true));
    assert!(items(&bench.writer).is_empty(), "nothing in the local file");

    // A refused push writes nothing anywhere.
    shared
        .push_shared("fixes", BTreeMap::new(), None, "kim")
        .await
        .unwrap_err();
    assert_eq!(remote_items(&remote).unwrap().items.len(), 1);
}

#[gpui::test]
async fn local_authority_push_stays_in_the_local_file(_cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let remote = Arc::new(FakeRemote::default());
    let local = queues("p", &bench.writer, &book);

    local
        .push_shared("fixes", text("a"), None, "kim")
        .await
        .unwrap();

    assert_eq!(items(&bench.writer).len(), 1);
    assert!(remote_items(&remote).is_none());
    assert_eq!(remote.swaps(), 0);
}

#[gpui::test]
async fn remote_authority_pull_takes_from_the_remote_queue(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let remote = Arc::new(FakeRemote::default());
    let remotes = RemoteQueues::default();
    let desk = store(&remote, "desk");
    remotes.set("p", Some(desk.clone()));
    register(cx, &book, &remotes);
    desk.enqueue("fixes", "id-1", text("crates/a::b"), "kim")
        .await
        .unwrap();

    let _started = bench.start(cx).await;

    let record = remote_items(&remote).unwrap();
    assert_eq!(record.items[0].holder, Some(engine("desk")));
    assert_eq!(record.items[0].item.state, ItemState::Claimed);
    let local = items(&bench.writer);
    assert_eq!(local.len(), 1, "the claimed copy is kept to settle it");
    let ClaimBy::Lane(lane) = local[0].claim.clone().unwrap().by else {
        panic!("claimed by a trigger");
    };
    assert_eq!(lane, "build-1");
    assert_eq!(
        local[0].claim.as_ref().unwrap().run,
        record.items[0].item.claim.as_ref().unwrap().run
    );
}

#[gpui::test]
async fn local_authority_pull_never_touches_the_remote(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let remote = Arc::new(FakeRemote::default());
    register(cx, &book, &RemoteQueues::default());
    crate::queues_tests::put_item(&bench.writer, 1, &[("test", "t")]);

    let _started = bench.start(cx).await;

    assert_eq!(crate::queues_tests::claimed(&bench.writer).len(), 1);
    assert_eq!((remote.swaps(), remote.reads()), (0, 0));
}

fn nightly_bench(cx: &mut TestAppContext) -> Bench {
    Bench::new("p", &file(&[nightly("")]), cx)
}

#[gpui::test]
fn remote_authority_due_trigger_fires_once_through_its_mark(cx: &mut TestAppContext) {
    let bench = nightly_bench(cx);
    let remote = Arc::new(FakeRemote::default());
    bench.triggers.set_remote_marks(marks(&remote, "desk"));

    bench.at(hours(3));
    bench.sweep(cx);
    assert_eq!(bench.engine.requests().len(), 1);
    let mark: TriggerMark =
        toml::from_str(&remote.body(&trigger_key("nightly").unwrap()).unwrap()).unwrap();
    assert_eq!(mark.engine, engine("desk"));
    assert!(mark.last_slot().is_some());

    // The same due time on the next sweep: the mark is there, so nothing fires again.
    bench.sweep(cx);
    assert_eq!(bench.engine.requests().len(), 1);
}

#[gpui::test]
fn remote_authority_another_engines_mark_stops_this_engines_firing(cx: &mut TestAppContext) {
    let bench = nightly_bench(cx);
    let remote = Arc::new(FakeRemote::default());
    bench.triggers.set_remote_marks(marks(&remote, "desk"));
    bench.at(hours(3));
    let other = marks(&remote, "laptop");
    let won = futures::executor::block_on(
        other.mark("nightly", crate::triggers_tests::base() + hours(3)),
    );
    assert!(matches!(
        won.unwrap(),
        crate::remote_triggers::MarkOutcome::Won
    ));

    bench.sweep(cx);

    assert!(bench.engine.requests().is_empty(), "laptop fired that time");
}

#[gpui::test]
fn local_authority_due_trigger_fires_with_no_remote_mark(cx: &mut TestAppContext) {
    let bench = nightly_bench(cx);
    let remote = Arc::new(FakeRemote::default());

    bench.at(hours(3));
    bench.sweep(cx);

    assert_eq!(bench.engine.requests().len(), 1);
    assert!(remote.body(&trigger_key("nightly").unwrap()).is_none());
    assert_eq!((remote.swaps(), remote.reads()), (0, 0));
}

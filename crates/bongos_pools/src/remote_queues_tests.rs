use std::collections::BTreeMap;
use std::sync::Arc;

use bongos_pools_model::{ClaimBy, Item, ItemState, Link, LinkKind, Stamp};
use bongos_project_repo::StateError;
use bongos_project_repo_model::authority::{Provenance, RetryPolicy};
use gpui::TestAppContext;

use crate::remote_ledgers::ledger_key;
use crate::remote_queues::{QueueRecord, RemoteItem, RemoteQueueStore, RemoteQueueView, queue_key};
use crate::remote_test_support::{Clock, FakeRemote, InstantWaiter, engine};

const QUEUE: &str = "fixes";
const EXPIRY: u64 = 600;

fn store(remote: &Arc<FakeRemote>, name: &str, clock: &Clock) -> RemoteQueueStore {
    let clock = clock.clone();
    RemoteQueueStore::new(
        engine(name),
        remote.clone(),
        Arc::new(move || clock.seconds()),
        RetryPolicy::default(),
        Arc::new(InstantWaiter),
        EXPIRY,
    )
}

fn fields(text: &str) -> BTreeMap<String, String> {
    BTreeMap::from([("title".to_string(), text.to_string())])
}

/// The queue's record on the remote, if it has one.
fn record(remote: &FakeRemote) -> Option<QueueRecord> {
    remote
        .body(&queue_key(QUEUE).unwrap())
        .map(|body| toml::from_str(&body).unwrap())
}

/// The items of `view`: seq, title, holder and whether shown stale.
fn shown(view: &RemoteQueueView) -> Vec<(u64, String, Option<String>, bool)> {
    view.items
        .iter()
        .map(|item| {
            (
                item.item.seq,
                item.item.fields["title"].clone(),
                item.holder.as_ref().map(ToString::to_string),
                item.stale,
            )
        })
        .collect()
}

#[gpui::test]
async fn first_enqueue_creates_the_queue_ref_at_sequence_1_and_order_follows_commit_position(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = store(&remote, "desk", &clock);
    let laptop = store(&remote, "laptop", &clock);

    // No ref before the first use: the queue reads empty and nothing is written.
    assert!(record(&remote).is_none());
    let view = desk.view(QUEUE).await.unwrap();
    assert_eq!((view.sequence, view.items.len()), (0, 0));
    assert_eq!(remote.swaps(), 0);

    let first = desk
        .enqueue(QUEUE, "id-a", fields("a"), "desk")
        .await
        .unwrap();
    assert_eq!(first.seq, 1);
    assert_eq!(first.state, ItemState::Open);
    assert_eq!(
        record(&remote).unwrap().sequence,
        1,
        "created at sequence 1"
    );

    clock.advance(5);
    let second = laptop
        .enqueue(QUEUE, "id-b", fields("b"), "laptop")
        .await
        .unwrap();
    assert_eq!(second.seq, 2);
    // A take is a commit too; the next push takes the position after it.
    let taken = desk
        .take(QUEUE, ClaimBy::Lane("build-1".to_string()), "run-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(taken.seq, 1, "the oldest by commit position");
    let third = desk
        .enqueue(QUEUE, "id-c", fields("c"), "desk")
        .await
        .unwrap();
    assert_eq!(third.seq, 4);
    assert_eq!(record(&remote).unwrap().sequence, 4);

    let view = laptop.view(QUEUE).await.unwrap();
    assert_eq!(
        shown(&view),
        vec![
            (1, "a".to_string(), Some("desk".to_string()), false),
            (2, "b".to_string(), None, false),
            (4, "c".to_string(), None, false),
        ]
    );
    assert_eq!(
        view.provenance,
        Provenance::Remote {
            at: clock.seconds()
        }
    );
    assert_eq!(
        laptop
            .take(QUEUE, ClaimBy::Lane("build-2".to_string()), "run-2")
            .await
            .unwrap()
            .map(|item| item.seq),
        Some(2)
    );
}

#[gpui::test]
async fn two_engines_enqueue_at_once_and_the_items_follow_the_order_the_authority_committed(
    cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = store(&remote, "desk", &clock);
    let laptop = Arc::new(store(&remote, "laptop", &clock));

    // The laptop reads the empty queue first, but its swap is slow to reach the remote.
    let open = remote.gate_next_swap(&cx.background_executor);
    let racing = cx.foreground_executor().spawn({
        let laptop = laptop.clone();
        async move { laptop.enqueue(QUEUE, "id-l", fields("l"), "laptop").await }
    });
    cx.run_until_parked();
    let desk_item = desk
        .enqueue(QUEUE, "id-d", fields("d"), "desk")
        .await
        .unwrap();
    open.send(()).unwrap();
    cx.run_until_parked();
    let laptop_item = racing.await.unwrap();

    assert_eq!(remote.lost_swaps(), 1);
    assert_eq!((desk_item.seq, laptop_item.seq), (1, 2));
    let view = desk.view(QUEUE).await.unwrap();
    assert_eq!(
        shown(&view)
            .into_iter()
            .map(|(seq, title, _, _)| (seq, title))
            .collect::<Vec<_>>(),
        vec![(1, "d".to_string()), (2, "l".to_string())]
    );
}

#[gpui::test]
async fn an_unreachable_authority_fails_the_enqueue_with_the_reason_and_writes_nothing(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = store(&remote, "desk", &clock);
    desk.enqueue(QUEUE, "id-a", fields("a"), "desk")
        .await
        .unwrap();

    remote.set_unreachable(true);
    let error = desk
        .enqueue(QUEUE, "id-b", fields("b"), "desk")
        .await
        .unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<StateError>(),
            Some(StateError::RemoteUnreachable(_))
        ),
        "{error:#}"
    );
    let text = format!("{error:#}");
    assert!(text.contains("pushing onto queue fixes"), "{text}");
    assert!(text.contains("the remote did not answer"), "{text}");
    assert!(desk.view(QUEUE).await.is_err());
    assert!(
        desk.take(QUEUE, ClaimBy::Lane("build-1".to_string()), "run-1")
            .await
            .is_err()
    );

    remote.set_unreachable(false);
    let record = record(&remote).unwrap();
    assert_eq!(record.sequence, 1, "the failed push wrote nothing");
    assert_eq!(record.items.len(), 1);
    assert_eq!(
        desk.enqueue(QUEUE, "id-b", fields("b"), "desk")
            .await
            .unwrap()
            .seq,
        2
    );
}

#[gpui::test]
async fn an_item_taken_by_a_quiet_engine_is_shown_stale_with_its_holder_and_never_released_automatically(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = store(&remote, "desk", &clock);
    let laptop = store(&remote, "laptop", &clock);
    desk.enqueue(QUEUE, "id-a", fields("a"), "desk")
        .await
        .unwrap();
    desk.take(QUEUE, ClaimBy::Lane("build-1".to_string()), "run-1")
        .await
        .unwrap()
        .unwrap();
    remote.put(ledger_key(&engine("desk")), "row 1");

    let holder = Some("desk".to_string());
    assert_eq!(
        shown(&laptop.view(QUEUE).await.unwrap()),
        vec![(1, "a".to_string(), holder.clone(), false)]
    );
    clock.advance(EXPIRY - 1);
    assert_eq!(
        shown(&laptop.view(QUEUE).await.unwrap()),
        vec![(1, "a".to_string(), holder.clone(), false)]
    );
    clock.advance(1);
    assert_eq!(
        shown(&laptop.view(QUEUE).await.unwrap()),
        vec![(1, "a".to_string(), holder.clone(), true)]
    );
    // The desk never sees its own item as stale.
    assert!(!desk.view(QUEUE).await.unwrap().items[0].stale);

    // Stale is only shown: the item stays taken, however long it waits.
    clock.advance(10 * EXPIRY);
    assert!(
        laptop
            .take(QUEUE, ClaimBy::Lane("build-2".to_string()), "run-2")
            .await
            .unwrap()
            .is_none()
    );
    let view = laptop.view(QUEUE).await.unwrap();
    assert_eq!(view.items[0].item.state, ItemState::Claimed);
    assert_eq!(view.items[0].holder, Some(engine("desk")));

    // A new ledger row from the desk makes its item fresh again.
    remote.put(ledger_key(&engine("desk")), "row 2");
    assert!(!laptop.view(QUEUE).await.unwrap().items[0].stale);

    // A person releases it; then the laptop can take it.
    assert!(laptop.release_by_person(QUEUE, 1).await.unwrap());
    assert!(!laptop.release_by_person(QUEUE, 1).await.unwrap());
    let taken = laptop
        .take(QUEUE, ClaimBy::Lane("build-2".to_string()), "run-2")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(taken.claim.unwrap().run, "run-2");
    assert_eq!(
        laptop.view(QUEUE).await.unwrap().items[0].holder,
        Some(engine("laptop"))
    );
}

#[test]
fn a_record_round_trips_an_item_with_links() {
    let stamp = Stamp {
        by: "kim".to_string(),
        at: "2026-03-02T09:00:00Z".to_string(),
    };
    let link = |kind, id: &str, started| Link {
        kind,
        id: id.to_string(),
        name: id.to_string(),
        started,
        added: stamp.clone(),
    };
    let item = Item {
        id: "0190item".to_string(),
        queue: QUEUE.to_string(),
        seq: 1,
        fields: fields("t"),
        state: ItemState::Open,
        attempts: 0,
        claim: None,
        failures: Vec::new(),
        pushed: stamp.clone(),
        ended: None,
        unattended: None,
        refused: None,
        before: vec![
            link(LinkKind::Task, "0190task", true),
            link(LinkKind::Item, "0190other", false),
        ],
        after: vec![link(LinkKind::Task, "0190next", false)],
        link_notes: Vec::new(),
    };
    let mut item = item;
    item.push_note("linked", "2026-03-02T09:00:00Z");
    let record = QueueRecord {
        sequence: 2,
        items: vec![RemoteItem { holder: None, item }],
    };
    let body = toml::to_string(&record).unwrap();
    assert_eq!(body.matches("started").count(), 1);
    let back: QueueRecord = toml::from_str(&body).unwrap();
    assert_eq!(back, record);
}

use std::collections::BTreeMap;
use std::sync::Arc;

use bongos_lanes::remote_claims::{TaskClaim, task_key};
use bongos_lanes_model::{OwnerState, TaskId};
use bongos_pools_model::{ClaimBy, Healing, Item, ItemState, Link, LinkKind, Stamp};
use bongos_project_repo::{Fresh, LedgerAppend, RecordWrite, SharedState, StateError, Swapped};
use bongos_project_repo_model::authority::{Provenance, RecordKey, RetryPolicy};
use gpui::{Task, TestAppContext};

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
        stopped: false,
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
        healing: None,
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

/// Names the oldest takeable item `choose` was shown, and keeps every read it was shown.
fn oldest_takeable(seen: &mut Vec<Vec<String>>) -> impl FnMut(&[Item]) -> Option<String> + '_ {
    move |items| {
        seen.push(items.iter().map(|item| item.id.clone()).collect());
        items
            .iter()
            .filter(|item| item.is_takeable())
            .min_by_key(|item| item.seq)
            .map(|item| item.id.clone())
    }
}

#[gpui::test]
async fn take_planned_takes_the_item_chosen_from_the_record_it_swaps(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = store(&remote, "desk", &clock);

    // First use: a queue with no record is shown no item and nothing is taken or written.
    let mut seen = Vec::new();
    let planned = desk
        .take_planned(
            QUEUE,
            ClaimBy::Lane("build-1".to_string()),
            "run-0",
            oldest_takeable(&mut seen),
        )
        .await;
    assert_eq!(planned.taken.unwrap(), None);
    assert_eq!(planned.record, Some(QueueRecord::default()));
    assert_eq!(seen, vec![Vec::<String>::new()]);
    assert_eq!(remote.swaps(), 0);

    desk.enqueue(QUEUE, "id-a", fields("a"), "desk")
        .await
        .unwrap();
    desk.enqueue(QUEUE, "id-b", fields("b"), "desk")
        .await
        .unwrap();
    let planned = desk
        .take_planned(QUEUE, ClaimBy::Lane("build-1".to_string()), "run-1", |_| {
            Some("id-b".to_string())
        })
        .await;
    let taken = planned.taken.unwrap().unwrap();
    assert_eq!(
        (taken.id.as_str(), taken.state),
        ("id-b", ItemState::Claimed)
    );
    // The record answered is the one swapped in: the take applied, one sequence on.
    let answered = planned.record.unwrap();
    assert_eq!(answered, record(&remote).unwrap());
    assert_eq!(answered.sequence, 3);
    assert_eq!(answered.items[1].holder, Some(engine("desk")));

    // Naming a held item, or none, takes nothing and answers the record read.
    let planned = desk
        .take_planned(QUEUE, ClaimBy::Lane("build-2".to_string()), "run-2", |_| {
            Some("id-b".to_string())
        })
        .await;
    assert_eq!(planned.taken.unwrap(), None);
    assert_eq!(planned.record.unwrap().sequence, 3);
    assert_eq!(record(&remote).unwrap().sequence, 3, "nothing written");
}

#[gpui::test]
async fn a_lost_take_planned_swap_decides_again_from_the_new_read(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = store(&remote, "desk", &clock);
    let laptop = Arc::new(store(&remote, "laptop", &clock));
    desk.enqueue(QUEUE, "id-a", fields("a"), "desk")
        .await
        .unwrap();
    desk.enqueue(QUEUE, "id-b", fields("b"), "desk")
        .await
        .unwrap();

    // Between the desk's read and its swap the laptop takes the item the desk chose.
    remote.before_next_swap({
        let laptop = laptop.clone();
        move || {
            // Polled here, inside the desk's swap: the remote's answers are ready at once.
            futures::FutureExt::now_or_never(laptop.take(
                QUEUE,
                ClaimBy::Lane("build-9".to_string()),
                "far",
            ))
            .expect("the remote answers at once")
            .unwrap()
            .unwrap();
        }
    });
    let mut seen = Vec::new();
    let mut states = Vec::new();
    let planned = desk
        .take_planned(
            QUEUE,
            ClaimBy::Lane("build-1".to_string()),
            "run-1",
            |items| {
                states.push(
                    items
                        .iter()
                        .map(|item| (item.id.clone(), item.state))
                        .collect::<Vec<_>>(),
                );
                oldest_takeable(&mut seen)(items)
            },
        )
        .await;

    assert_eq!(remote.lost_swaps(), 1);
    assert_eq!(
        states,
        vec![
            vec![
                ("id-a".to_string(), ItemState::Open),
                ("id-b".to_string(), ItemState::Open)
            ],
            vec![
                ("id-a".to_string(), ItemState::Claimed),
                ("id-b".to_string(), ItemState::Open)
            ],
        ],
        "decided again from the new read"
    );
    assert_eq!(planned.taken.unwrap().unwrap().id, "id-b");
    let record = record(&remote).unwrap();
    assert_eq!(record.items[0].holder, Some(engine("laptop")));
    assert_eq!(record.items[1].holder, Some(engine("desk")));
    assert_eq!(planned.record.unwrap(), record);
}

#[gpui::test]
async fn a_failed_take_planned_swap_takes_nothing(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = store(&remote, "desk", &clock);
    desk.enqueue(QUEUE, "id-a", fields("a"), "desk")
        .await
        .unwrap();
    let before = record(&remote).unwrap();

    remote.set_unreachable(true);
    let mut seen = Vec::new();
    let planned = desk
        .take_planned(
            QUEUE,
            ClaimBy::Lane("build-1".to_string()),
            "run-1",
            oldest_takeable(&mut seen),
        )
        .await;
    assert!(planned.taken.is_err());
    assert_eq!(planned.record, None, "nothing was read");
    remote.set_unreachable(false);
    assert_eq!(record(&remote).unwrap(), before);
}

#[test]
fn a_record_round_trips_an_item_with_healing() {
    let mut item = Item {
        id: "0190item".to_string(),
        queue: QUEUE.to_string(),
        seq: 1,
        fields: fields("t"),
        state: ItemState::Open,
        attempts: 0,
        claim: None,
        failures: Vec::new(),
        pushed: Stamp {
            by: "kim".to_string(),
            at: "2026-03-02T09:00:00Z".to_string(),
        },
        ended: None,
        unattended: None,
        refused: None,
        before: Vec::new(),
        after: Vec::new(),
        link_notes: Vec::new(),
        healing: None,
    };
    let plain = QueueRecord {
        sequence: 1,
        items: vec![RemoteItem {
            holder: None,
            item: item.clone(),
        }],
    };
    assert!(!toml::to_string(&plain).unwrap().contains("healing"));
    item.healing = Some(bongos_pools_model::Healing {
        stops: vec![bongos_pools_model::StopEntry {
            run: "0190run".to_string(),
            task: "0190task".to_string(),
            at: "2026-03-02T10:00:00Z".to_string(),
            evidence: Some("exit 1".to_string()),
        }],
        count: 1,
        depth: 0,
        subject: None,
        person: Some("kim".to_string()),
        heals: 0,
    });
    let record = QueueRecord {
        sequence: 2,
        items: vec![RemoteItem { holder: None, item }],
    };
    let body = toml::to_string(&record).unwrap();
    let back: QueueRecord = toml::from_str(&body).unwrap();
    assert_eq!(back, record);
}

/// `fixes` de-duplicating on its `title`.
fn dedupe_decl() -> bongos_pools_model::QueueDecl {
    let text = "schema = 1\n[[queue]]\nname = \"fixes\"\nitem = { title = { type = \"text\" } }\ndedupe = \"title\"\n";
    bongos_pools_model::parse_queues(text)
        .unwrap()
        .decls
        .remove(0)
}

async fn push_deduped(
    store: &RemoteQueueStore,
    decl: &bongos_pools_model::QueueDecl,
    id: &str,
    title: &str,
) -> anyhow::Result<crate::queues::Pushed> {
    let dedupe = crate::queues::Dedupe {
        decl,
        kept: bongos_pools_model::STOPS_KEPT,
        seed: None,
        heal: None,
    };
    store
        .enqueue_folding(
            QUEUE,
            id,
            fields(title),
            None,
            "desk",
            Some(dedupe),
            |_, _, _| Ok(()),
        )
        .await
}

fn count_of(item: &Item) -> u32 {
    item.healing.as_ref().map_or(0, |healing| healing.count)
}

#[gpui::test]
async fn a_second_remote_push_with_the_same_title_folds_into_one_item(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = store(&remote, "desk", &clock);
    let decl = dedupe_decl();

    let first = push_deduped(&desk, &decl, "id-a", "a").await.unwrap();
    assert!(!first.folded);
    assert_eq!((first.item.seq, count_of(&first.item)), (1, 1));
    let swaps = remote.swaps();
    let second = push_deduped(&desk, &decl, "id-b", "a").await.unwrap();
    assert!(second.folded);
    assert_eq!(second.item.id, "id-a");
    assert_eq!((second.item.seq, count_of(&second.item)), (1, 2));
    assert_eq!(remote.swaps(), swaps + 1, "the fold is one swap");
    let record = record(&remote).unwrap();
    assert_eq!(record.items.len(), 1);
    assert_eq!(record.items[0].item, second.item);

    let other = push_deduped(&desk, &decl, "id-c", "c").await.unwrap();
    assert!(!other.folded);
    assert_eq!(record_items(&remote), 2);
}

fn record_items(remote: &FakeRemote) -> usize {
    record(remote).unwrap().items.len()
}

#[gpui::test]
async fn two_engines_pushing_one_title_with_a_lost_swap_give_one_item_with_two_stops(
    cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = store(&remote, "desk", &clock);
    let laptop = Arc::new(store(&remote, "laptop", &clock));
    let decl = Arc::new(dedupe_decl());

    // The laptop reads the empty queue first, but its swap is slow to reach the remote.
    let open = remote.gate_next_swap(&cx.background_executor);
    let racing = cx.foreground_executor().spawn({
        let laptop = laptop.clone();
        let decl = decl.clone();
        async move { push_deduped(&laptop, &decl, "id-l", "same").await }
    });
    cx.run_until_parked();
    let desk_pushed = push_deduped(&desk, &decl, "id-d", "same").await.unwrap();
    open.send(()).unwrap();
    cx.run_until_parked();
    let laptop_pushed = racing.await.unwrap();

    assert_eq!(remote.lost_swaps(), 1);
    assert!(!desk_pushed.folded);
    assert!(laptop_pushed.folded, "the loser re-read and folded");
    let record = record(&remote).unwrap();
    assert_eq!(record.items.len(), 1);
    let item = &record.items[0].item;
    assert_eq!(item.id, "id-d");
    assert_eq!(count_of(item), 2);
    assert_eq!(item.healing.as_ref().unwrap().stops.len(), 2);
}

#[gpui::test]
async fn a_remote_fold_onto_an_exhausted_item_keeps_it_exhausted(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = store(&remote, "desk", &clock);
    let decl = dedupe_decl();
    push_deduped(&desk, &decl, "id-a", "a").await.unwrap();
    desk.change_items(QUEUE, "exhausting", |items| {
        items[0].state = ItemState::Exhausted;
        Ok(Some(()))
    })
    .await
    .unwrap();

    let folded = push_deduped(&desk, &decl, "id-b", "a").await.unwrap();
    assert!(folded.folded);
    assert_eq!(folded.item.state, ItemState::Exhausted);
    assert_eq!(count_of(&folded.item), 2);
    assert_eq!(record_items(&remote), 1);
}

async fn push_deduped_linked(
    store: &RemoteQueueStore,
    decl: &bongos_pools_model::QueueDecl,
    id: &str,
    title: &str,
    before: &[&str],
    after: &[&str],
) -> anyhow::Result<crate::queues::Pushed> {
    let dedupe = crate::queues::Dedupe {
        decl,
        kept: bongos_pools_model::STOPS_KEPT,
        seed: None,
        heal: None,
    };
    let links = crate::queue_links::Links {
        before: before.iter().map(|link| link.to_string()).collect(),
        after: after.iter().map(|link| link.to_string()).collect(),
        stopped: false,
    };
    let tasks = crate::queue_links::LinkTasks::default();
    store
        .enqueue_folding(
            QUEUE,
            id,
            fields(title),
            None,
            "desk",
            Some(dedupe),
            |item, items, added| {
                crate::queue_links::add_links(item, &links, items, &tasks, added)
                    .map_err(|reason| anyhow::Error::new(crate::queue_links::LinkRefusal(reason)))
            },
        )
        .await
}

// A folded push's links are judged on the item folded into, in the swap: a self-link and a cycle
// through it refuse and write nothing; a clean link joins the item.
#[gpui::test]
async fn a_remote_folded_push_judges_its_links_on_the_target(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = store(&remote, "desk", &clock);
    let decl = dedupe_decl();
    push_deduped(&desk, &decl, "id-a", "a").await.unwrap();
    let second = push_deduped_linked(&desk, &decl, "id-b", "b", &["fixes#1"], &[])
        .await
        .unwrap();
    assert!(!second.folded);
    let before = record(&remote).unwrap();

    let error = push_deduped_linked(&desk, &decl, "id-c", "a", &[], &["fixes#1"])
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("itself"), "{error:#}");
    assert_eq!(
        record(&remote).unwrap(),
        before,
        "a self-link folds nothing"
    );

    push_deduped_linked(&desk, &decl, "id-d", "a", &["fixes#2"], &[])
        .await
        .unwrap_err();
    assert_eq!(record(&remote).unwrap(), before, "a cycle folds nothing");

    let both = push_deduped_linked(&desk, &decl, "id-e", "b", &[], &["fixes#1"])
        .await
        .unwrap_err();
    assert!(
        format!("{both:#}").contains("both before and after"),
        "{both:#}"
    );
    assert_eq!(record(&remote).unwrap(), before);

    push_deduped(&desk, &decl, "id-f", "c").await.unwrap();
    let joined = push_deduped_linked(&desk, &decl, "id-g", "a", &["fixes#3"], &[])
        .await
        .unwrap();
    assert!(joined.folded);
    assert_eq!(joined.item.id, "id-a");
    assert_eq!(
        joined
            .item
            .before
            .iter()
            .map(|link| link.id.as_str())
            .collect::<Vec<_>>(),
        ["id-f"]
    );
    assert_eq!(count_of(&joined.item), 2);
}

#[gpui::test]
async fn a_failed_swap_folds_nothing_and_says_why(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = store(&remote, "desk", &clock);
    let decl = dedupe_decl();
    push_deduped(&desk, &decl, "id-a", "a").await.unwrap();
    let before = record(&remote).unwrap();

    remote.set_unreachable(true);
    let error = push_deduped(&desk, &decl, "id-b", "a").await.unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<StateError>(),
            Some(StateError::RemoteUnreachable(_))
        ),
        "{error:#}"
    );
    assert!(format!("{error:#}").contains("pushing onto queue fixes"));
    remote.set_unreachable(false);
    assert_eq!(record(&remote).unwrap(), before, "nothing was folded");
}

#[gpui::test]
async fn a_remote_queue_without_dedupe_pushes_every_time(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = store(&remote, "desk", &clock);
    let mut decl = dedupe_decl();
    decl.dedupe = None;
    for seq in 1..=2 {
        let pushed = push_deduped(&desk, &decl, &format!("id-{seq}"), "a")
            .await
            .unwrap();
        assert!(!pushed.folded);
        assert_eq!(pushed.item.seq, seq);
        assert_eq!(pushed.item.healing, None);
    }
    assert_eq!(record_items(&remote), 2);
}

/// Puts on `remote` the record of `task`, kept halted after two tries with its note held by the
/// fix `item`.
pub(crate) fn put_halted_for(remote: &FakeRemote, task: &str, item: &str) {
    let body = format!(
        "state = \"halted\"\n\n[note]\nattempts = 2\nclass = \"job-time-limit\"\ntree = \"tree-a\"\ncancels = 0\nheld_by = \"{item}\"\n"
    );
    remote.put(task_key(&TaskId::new(task)).unwrap(), &body);
}

/// The record of `task` on `remote`.
pub(crate) fn task_record(remote: &FakeRemote, task: &str) -> Option<TaskClaim> {
    remote
        .body(&task_key(&TaskId::new(task)).unwrap())
        .map(|body| toml::from_str(&body).unwrap())
}

/// Whether `task` is still kept halted for a fix on `remote`, and by which fix.
pub(crate) fn held_for(remote: &FakeRemote, task: &str) -> Option<String> {
    let record = task_record(remote, task)?;
    if record.state != Some(OwnerState::Halted) {
        return None;
    }
    record.note?.held_by
}

/// Whether `task`'s record on `remote` was released by its fix: no kept state, a note held by
/// nobody with its tries counted from 0.
pub(crate) fn released_by_fix(remote: &FakeRemote, task: &str) -> bool {
    task_record(remote, task).is_some_and(|record| {
        record.state.is_none()
            && record
                .note
                .is_some_and(|note| note.held_by.is_none() && note.attempts == 0)
    })
}

/// A `before` link to task `task`, stopped when `stopped`, stamped `stamp`.
pub(crate) fn task_before(task: &str, stopped: bool, stamp: &Stamp) -> Link {
    Link {
        kind: LinkKind::Task,
        id: task.to_string(),
        name: task.to_string(),
        started: true,
        stopped,
        added: stamp.clone(),
    }
}

/// Enqueues on `desk` a fix whose `healing` is `healing` and that comes before each of the
/// tasks of `before` (stopped when its flag is set), and takes it for this engine.
async fn taken_fix(desk: &RemoteQueueStore, healing: bool, before: &[(&str, bool)]) -> Item {
    let pushed = desk
        .enqueue(QUEUE, "id-1", fields("fix"), "kim")
        .await
        .unwrap();
    let links: Vec<Link> = before
        .iter()
        .map(|(task, stopped)| task_before(task, *stopped, &pushed.pushed))
        .collect();
    desk.change_items(QUEUE, "linking", |items| {
        items[0].before = links.clone();
        items[0].healing = healing.then(Healing::default);
        Ok(Some(()))
    })
    .await
    .unwrap();
    desk.take(QUEUE, ClaimBy::Lane("build-1".to_string()), "run-1")
        .await
        .unwrap()
        .unwrap()
}

fn settled(item: &Item, state: ItemState) -> Item {
    Item {
        state,
        claim: None,
        ..item.clone()
    }
}

#[gpui::test]
async fn a_fix_settled_done_or_closed_releases_each_stopped_task_it_comes_before(
    _cx: &mut TestAppContext,
) {
    for state in [ItemState::Done, ItemState::Closed] {
        let remote = Arc::new(FakeRemote::default());
        let desk = store(&remote, "desk", &Clock::new());
        let fix = taken_fix(&desk, true, &[("t1", true), ("t2", false)]).await;
        put_halted_for(&remote, "t1", "fixes#1");
        put_halted_for(&remote, "t2", "fixes#1");

        assert!(desk.settle(&settled(&fix, state)).await.unwrap());

        assert_eq!(record(&remote).unwrap().items[0].item.state, state);
        assert!(released_by_fix(&remote, "t1"), "{state:?}");
        assert_eq!(
            held_for(&remote, "t2"),
            Some("fixes#1".to_string()),
            "a link that did not stop is left alone"
        );
    }
}

#[gpui::test]
async fn a_fix_that_reopens_or_is_exhausted_releases_nothing(_cx: &mut TestAppContext) {
    for state in [ItemState::Open, ItemState::Exhausted] {
        let remote = Arc::new(FakeRemote::default());
        let desk = store(&remote, "desk", &Clock::new());
        let fix = taken_fix(&desk, true, &[("t1", true)]).await;
        put_halted_for(&remote, "t1", "fixes#1");

        assert!(desk.settle(&settled(&fix, state)).await.unwrap());

        assert_eq!(held_for(&remote, "t1"), Some("fixes#1".to_string()));
    }
}

#[gpui::test]
async fn an_item_without_healing_or_without_stopped_links_releases_nothing(
    _cx: &mut TestAppContext,
) {
    // No healing record: self-healing never touched the item.
    let remote = Arc::new(FakeRemote::default());
    let desk = store(&remote, "desk", &Clock::new());
    let fix = taken_fix(&desk, false, &[("t1", true)]).await;
    put_halted_for(&remote, "t1", "fixes#1");
    let reads = remote.reads_of(&task_key(&TaskId::new("t1")).unwrap());
    assert!(desk.settle(&settled(&fix, ItemState::Done)).await.unwrap());
    assert_eq!(held_for(&remote, "t1"), Some("fixes#1".to_string()));
    assert_eq!(
        remote.reads_of(&task_key(&TaskId::new("t1")).unwrap()),
        reads,
        "the task is not even read"
    );

    // First use: a healing item with no links at all settles alone.
    let remote = Arc::new(FakeRemote::default());
    let desk = store(&remote, "desk", &Clock::new());
    let fix = taken_fix(&desk, true, &[]).await;
    let swaps = remote.swaps();
    assert!(desk.settle(&settled(&fix, ItemState::Done)).await.unwrap());
    assert_eq!(
        remote.swaps(),
        swaps + 1,
        "only the queue's record is written"
    );
}

#[gpui::test]
async fn a_stop_added_on_the_remote_after_the_take_is_released_when_the_fix_settles(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let desk = store(&remote, "desk", &Clock::new());
    // This engine's copy comes before t2 without having stopped it, and knows nothing of t1.
    let fix = taken_fix(&desk, true, &[("t2", false)]).await;
    desk.change_items(QUEUE, "stopping", |items| {
        let stamp = items[0].pushed.clone();
        items[0].before = vec![
            task_before("t1", true, &stamp),
            task_before("t2", true, &stamp),
        ];
        Ok(Some(()))
    })
    .await
    .unwrap();
    put_halted_for(&remote, "t1", "fixes#1");
    put_halted_for(&remote, "t2", "fixes#1");

    assert!(desk.settle(&settled(&fix, ItemState::Done)).await.unwrap());

    assert!(released_by_fix(&remote, "t1"), "a link the copy lacks");
    assert!(
        released_by_fix(&remote, "t2"),
        "a link the copy has not stopped"
    );
}

/// A shared state whose swaps of task refs fail as if the remote could not be reached.
struct TaskSwapsFail(Arc<FakeRemote>);

impl SharedState for TaskSwapsFail {
    fn read_fresh(&self, keys: &[RecordKey]) -> Task<anyhow::Result<Fresh>> {
        self.0.read_fresh(keys)
    }

    fn swap(&self, writes: Vec<RecordWrite>) -> Task<Result<Swapped, StateError>> {
        if writes
            .iter()
            .any(|write| matches!(write.key, RecordKey::Task(_)))
        {
            return Task::ready(Err(StateError::RemoteUnreachable(
                "the remote did not answer".to_string(),
            )));
        }
        self.0.swap(writes)
    }

    fn append(&self, append: LedgerAppend) -> Task<Result<(), StateError>> {
        self.0.append(append)
    }
}

#[gpui::test]
async fn a_failed_release_is_logged_and_the_settle_still_succeeds(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = RemoteQueueStore::new(
        engine("desk"),
        Arc::new(TaskSwapsFail(remote.clone())),
        Arc::new(move || clock.seconds()),
        RetryPolicy::default(),
        Arc::new(InstantWaiter),
        EXPIRY,
    );
    let fix = taken_fix(&desk, true, &[("t1", true)]).await;
    put_halted_for(&remote, "t1", "fixes#1");

    assert!(desk.settle(&settled(&fix, ItemState::Done)).await.unwrap());

    let item = &record(&remote).unwrap().items[0];
    assert_eq!(
        (item.item.state, item.holder.clone()),
        (ItemState::Done, None)
    );
    assert_eq!(
        held_for(&remote, "t1"),
        Some("fixes#1".to_string()),
        "the task stays held for a later pass"
    );
}

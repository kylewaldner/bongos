use std::collections::BTreeMap;
use std::sync::Arc;

use bongos_lanes::remote_claims::{TaskClaim, task_key};
use bongos_lanes_model::{OwnerState, TaskId};
use bongos_pools_model::{
    ClaimBy, ExhaustReason, Healing, Item, ItemState, Link, LinkKind, Retry, Stamp, Target, Under,
};
use bongos_project_repo::{Fresh, LedgerAppend, RecordWrite, SharedState, StateError, Swapped};
use bongos_project_repo_model::authority::{Provenance, RecordKey, RetryPolicy};
use gpui::{Task, TestAppContext};

use crate::queues::{RepairRule, RetryRule};
use crate::remote_ledgers::ledger_key;
use crate::remote_queues::{
    QueueRecord, RemoteItem, RemoteQueueStore, RemoteQueueView, hosted_release, queue_key,
};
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
        scope: None,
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
        areas: Vec::new(),
        paths: Vec::new(),
    };
    let mut item = item;
    item.push_note("linked", "2026-03-02T09:00:00Z");
    let record = QueueRecord {
        sequence: 2,
        items: vec![RemoteItem {
            holder: None,
            run: None,
            item,
        }],
        ..QueueRecord::default()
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
        scope: None,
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
        areas: Vec::new(),
        paths: Vec::new(),
    };
    let plain = QueueRecord {
        sequence: 1,
        items: vec![RemoteItem {
            holder: None,
            run: None,
            item: item.clone(),
        }],
        ..QueueRecord::default()
    };
    assert!(!toml::to_string(&plain).unwrap().contains("healing"));
    assert!(!toml::to_string(&plain).unwrap().contains("needs_you"));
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
        ..bongos_pools_model::Healing::default()
    });
    let record = QueueRecord {
        sequence: 2,
        items: vec![RemoteItem {
            holder: None,
            run: None,
            item,
        }],
        ..QueueRecord::default()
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
        ..Default::default()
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

/// Self-healing's repair rule over `fixes`, two repairs deep.
fn repair_rule() -> crate::queues::RepairRule {
    crate::queues::RepairRule {
        queue: QUEUE.to_string(),
        depth: 2,
        dedupe: Some("signature".to_string()),
        retry_rounds: None,
        retries: None,
    }
}

/// This engine's store over `state`, following the repair rule in project `p`.
fn repair_store(state: Arc<dyn SharedState>) -> RemoteQueueStore {
    let clock = Clock::new();
    let desk = RemoteQueueStore::new(
        engine("desk"),
        state,
        Arc::new(move || clock.seconds()),
        RetryPolicy::default(),
        Arc::new(InstantWaiter),
        EXPIRY,
    );
    desk.set_repair(Some(repair_rule()), "p");
    desk
}

/// Enqueues `id` on `queue` with a self-healing record at `depth` repairing `subject` (or no
/// record with `depth` 0); exhausted by hand when `taken` is unset, else taken by this engine.
async fn put_fix(
    desk: &RemoteQueueStore,
    queue: &str,
    id: &str,
    depth: u32,
    subject: Option<&str>,
    taken: bool,
) -> Item {
    desk.enqueue(queue, id, fields(id), "kim").await.unwrap();
    let item = desk
        .change_items(queue, "healing", |items| {
            let item = items.iter_mut().find(|item| item.id == id).unwrap();
            item.healing = (depth > 0).then(|| Healing {
                depth,
                subject: subject.map(str::to_string),
                ..Healing::default()
            });
            if !taken {
                item.state = ItemState::Exhausted;
                item.attempts = 3;
            }
            Ok(Some(item.clone()))
        })
        .await
        .unwrap()
        .unwrap();
    if !taken {
        return item;
    }
    desk.take_where(
        queue,
        ClaimBy::Lane("build-1".to_string()),
        "run-1",
        |item| item.id == id,
    )
    .await
    .unwrap()
    .unwrap()
}

/// This engine's copy of `item` exhausted on its last attempt.
fn exhausted(item: &Item) -> Item {
    Item {
        attempts: 3,
        ..settled(item, ItemState::Exhausted)
    }
}

/// The record of `queue` on `remote`.
fn record_of(remote: &FakeRemote, queue: &str) -> QueueRecord {
    toml::from_str(&remote.body(&queue_key(queue).unwrap()).unwrap()).unwrap()
}

/// The repairs on `record`: the items with a subject, as `(depth, subject)`.
fn repairs(record: &QueueRecord) -> Vec<(u32, String)> {
    record
        .items
        .iter()
        .filter_map(|remote| {
            let healing = remote.item.healing.as_ref()?;
            Some((healing.depth, healing.subject.clone()?))
        })
        .collect()
}

#[gpui::test]
async fn a_depth_1_fix_exhausted_on_the_remote_files_a_depth_2_repair_in_the_same_swap(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let desk = repair_store(remote.clone());
    let fix = put_fix(&desk, QUEUE, "id-1", 1, None, true).await;
    let swaps = remote.swaps();

    assert!(desk.settle(&exhausted(&fix)).await.unwrap());

    assert_eq!(
        remote.swaps(),
        swaps + 1,
        "the exhaustion and the repair are one swap"
    );
    let record = record(&remote).unwrap();
    assert_eq!(record.items.len(), 2);
    assert_eq!(record.items[0].item.state, ItemState::Exhausted);
    let repair = &record.items[1];
    assert_eq!(
        (repair.holder.clone(), repair.item.state),
        (None, ItemState::Open)
    );
    assert_eq!(
        repair.item.seq, record.sequence,
        "its seq is the swap's position"
    );
    assert_eq!(repairs(&record), [(2, "id-1".to_string())]);
    assert_eq!(
        repair
            .item
            .before
            .iter()
            .map(|link| (link.kind, link.id.as_str()))
            .collect::<Vec<_>>(),
        [(LinkKind::Item, "id-1")]
    );
    assert_eq!(repair.item.fields["title"], "id-1");
    assert!(repair.item.fields["reason"].contains("fixes#1"));
    assert!(record.needs_you.is_empty());
    assert_eq!(
        remote.body(&crate::remote_queues::needs_you_key("id-1").unwrap()),
        None,
        "below the repair depth nobody is told"
    );
}

#[gpui::test]
async fn a_depth_2_repair_exhausted_on_the_remote_writes_one_needs_you_item_naming_both(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let desk = repair_store(remote.clone());
    put_fix(&desk, QUEUE, "id-1", 1, None, false).await;
    let repair = put_fix(&desk, QUEUE, "id-2", 2, Some("id-1"), true).await;

    assert!(desk.settle(&exhausted(&repair)).await.unwrap());

    let record = record(&remote).unwrap();
    assert_eq!(record.items.len(), 2, "no deeper repair");
    assert!(
        record.needs_you.is_empty(),
        "the mark clears once the item is written"
    );
    let body = remote
        .body(&crate::remote_queues::needs_you_key("id-2").unwrap())
        .expect("the needs-you item");
    // `id-2` was pushed at the record's third swap.
    assert!(
        body.contains("fixes#3") && body.contains("fixes#1"),
        "{body}"
    );
    assert_eq!(
        remote.body(&crate::remote_queues::needs_you_key("id-1").unwrap()),
        None
    );

    // A second pass writes nothing more.
    let swaps = remote.swaps();
    assert_eq!(desk.deliver_needs_you(QUEUE).await.unwrap(), 0);
    assert!(!desk.settle(&exhausted(&repair)).await.unwrap());
    assert_eq!(remote.swaps(), swaps);
}

/// The needs-you inbox body of repair `id-2` of `id-1`, exhausted on a store whose rule carries
/// `retry_rounds`, the root holding `retry` when given.
async fn needs_you_body_under(
    retry_rounds: Option<u32>,
    retry: Option<bongos_pools_model::retry::Retry>,
) -> String {
    let remote = Arc::new(FakeRemote::default());
    let desk = repair_store(remote.clone());
    desk.set_repair(
        Some(crate::queues::RepairRule {
            retry_rounds,
            ..repair_rule()
        }),
        "p",
    );
    put_fix(&desk, QUEUE, "id-1", 1, None, false).await;
    let repair = put_fix(&desk, QUEUE, "id-2", 2, Some("id-1"), true).await;
    let repair = desk
        .change_items(QUEUE, "retry", |items| {
            // The retry record is written on the root of the repair chain.
            let root = items.iter_mut().find(|item| item.id == "id-1").unwrap();
            root.healing.get_or_insert_with(Default::default).retry = retry.clone();
            Ok(items.iter().find(|item| item.id == "id-2").cloned())
        })
        .await
        .unwrap()
        .unwrap_or(repair);
    assert!(desk.settle(&exhausted(&repair)).await.unwrap());
    remote
        .body(&crate::remote_queues::needs_you_key("id-2").unwrap())
        .expect("the needs-you item")
}

#[gpui::test]
async fn the_needs_you_item_names_the_retry_schedule_when_retries_are_on(_cx: &mut TestAppContext) {
    let retry = bongos_pools_model::retry::Retry {
        reason: bongos_pools_model::retry::ExhaustReason::Environment,
        next_at: Some(1_800_000_000),
        ..Default::default()
    };
    let body = needs_you_body_under(Some(4), Some(retry)).await;
    assert!(body.contains("round 1 of 4"), "{body}");
    assert!(body.contains("as of when it was exhausted"), "{body}");
    assert!(
        body.contains("`github: release task` (C-c f G l)"),
        "{body}"
    );
    assert!(body.contains("`bongos github release <task>`"), "{body}");
    assert!(body.contains("Requeue or close fixes#3 by hand."), "{body}");
}

#[gpui::test]
async fn the_needs_you_item_with_retries_off_is_the_plain_text(_cx: &mut TestAppContext) {
    let retry = bongos_pools_model::retry::Retry {
        reason: bongos_pools_model::retry::ExhaustReason::Environment,
        next_at: Some(1_800_000_000),
        ..Default::default()
    };
    let off = needs_you_body_under(None, Some(retry)).await;
    let none = needs_you_body_under(None, None).await;
    assert_eq!(off, none);
    assert!(!off.contains("Retry schedule"), "{off}");
    assert!(!off.contains("github release"), "{off}");
    let no_record = needs_you_body_under(Some(4), None).await;
    assert_eq!(no_record, none, "no retry record says nothing of one");
}

#[gpui::test]
async fn a_depth_2_repair_settled_done_on_the_remote_requeues_its_subject(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let desk = repair_store(remote.clone());
    put_fix(&desk, QUEUE, "id-1", 1, None, false).await;
    let repair = put_fix(&desk, QUEUE, "id-2", 2, Some("id-1"), true).await;

    assert!(
        desk.settle(&settled(&repair, ItemState::Done))
            .await
            .unwrap()
    );

    let record = record(&remote).unwrap();
    let subject = &record.items[0];
    assert_eq!(
        (
            subject.item.state,
            subject.item.attempts,
            subject.holder.clone()
        ),
        (ItemState::Open, 0, None)
    );
    assert_eq!(record.items[1].item.state, ItemState::Done);
    assert_eq!(record.items.len(), 2);
}

#[gpui::test]
async fn items_the_repair_rule_does_not_cover_settle_on_the_remote_as_before(
    _cx: &mut TestAppContext,
) {
    // No self-healing record on the fix queue; a self-healing record on another queue; and a
    // store with no rule (self-healing off).
    let remote = Arc::new(FakeRemote::default());
    let desk = repair_store(remote.clone());
    let plain = put_fix(&desk, QUEUE, "id-1", 0, None, true).await;
    assert!(desk.settle(&exhausted(&plain)).await.unwrap());
    let other = put_fix(&desk, "other", "id-2", 1, None, true).await;
    assert!(desk.settle(&exhausted(&other)).await.unwrap());
    let off_remote = Arc::new(FakeRemote::default());
    let off = store(&off_remote, "desk", &Clock::new());
    let fix = put_fix(&off, QUEUE, "id-3", 1, None, true).await;
    assert!(off.settle(&exhausted(&fix)).await.unwrap());

    for (remote, queue) in [(&remote, QUEUE), (&remote, "other"), (&off_remote, QUEUE)] {
        let record = record_of(remote, queue);
        assert_eq!(record.items.len(), 1, "{queue}: no repair");
        assert_eq!(record.items[0].item.state, ItemState::Exhausted);
        assert!(record.needs_you.is_empty());
    }
}

#[gpui::test]
async fn a_failed_settle_swap_marks_nothing_exhausted_and_the_retry_decides_again(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let desk = repair_store(remote.clone());
    let fix = put_fix(&desk, QUEUE, "id-1", 1, None, true).await;
    let cut = remote.clone();
    remote.before_next_swap(move || cut.set_unreachable(true));

    assert!(desk.settle(&exhausted(&fix)).await.is_err());

    remote.set_unreachable(false);
    let record = record(&remote).unwrap();
    assert_eq!(record.items.len(), 1, "no repair");
    assert_eq!(record.items[0].item.state, ItemState::Claimed);
    assert!(record.items[0].holder.is_some());

    assert!(desk.settle(&exhausted(&fix)).await.unwrap());
    assert_eq!(
        repairs(&record_of(&remote, QUEUE)),
        [(2, "id-1".to_string())]
    );
}

#[gpui::test]
async fn a_settle_swap_lost_to_another_engine_reads_again_and_files_one_repair(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let desk = repair_store(remote.clone());
    let fix = put_fix(&desk, QUEUE, "id-1", 1, None, true).await;
    // Another engine pushes between this engine's read and its swap.
    let other = remote.clone();
    remote.before_next_swap(move || {
        let key = queue_key(QUEUE).unwrap();
        let mut record: QueueRecord = toml::from_str(&other.body(&key).unwrap()).unwrap();
        record.sequence += 1;
        let mut pushed = record.items[0].item.clone();
        pushed.id = "id-9".to_string();
        pushed.seq = record.sequence;
        pushed.state = ItemState::Open;
        pushed.claim = None;
        pushed.healing = None;
        record.items.push(RemoteItem {
            holder: None,
            run: None,
            item: pushed,
        });
        other.put(key, &toml::to_string(&record).unwrap());
    });

    assert!(desk.settle(&exhausted(&fix)).await.unwrap());
    // A second settle of the same copy finds the item no longer held: nothing more.
    assert!(!desk.settle(&exhausted(&fix)).await.unwrap());

    assert_eq!(remote.lost_swaps(), 1);
    let record = record(&remote).unwrap();
    assert_eq!(record.items.len(), 3, "the other push is kept");
    assert_eq!(repairs(&record), [(2, "id-1".to_string())], "one repair");
    assert_eq!(record.items[2].item.seq, record.sequence);
}

/// A shared state whose writes of inbox records fail while `fail` is set, as a crash between the
/// queue's swap and the inbox write would leave things.
#[derive(Default)]
struct InboxWritesFail {
    remote: Arc<FakeRemote>,
    fail: std::sync::Mutex<bool>,
}

impl SharedState for InboxWritesFail {
    fn read_fresh(&self, keys: &[RecordKey]) -> Task<anyhow::Result<Fresh>> {
        self.remote.read_fresh(keys)
    }

    fn swap(&self, writes: Vec<RecordWrite>) -> Task<Result<Swapped, StateError>> {
        if *self.fail.lock().unwrap()
            && writes
                .iter()
                .any(|write| matches!(write.key, RecordKey::Inbox(_)))
        {
            return Task::ready(Err(StateError::RemoteUnreachable(
                "the remote did not answer".to_string(),
            )));
        }
        self.remote.swap(writes)
    }

    fn append(&self, append: LedgerAppend) -> Task<Result<(), StateError>> {
        self.remote.append(append)
    }
}

/// A depth 2 repair exhausted while its inbox item cannot be written: the item settles, the mark
/// stays on the record and no inbox item is written.
async fn exhausted_with_inbox_down() -> (Arc<InboxWritesFail>, RemoteQueueStore) {
    let state = Arc::new(InboxWritesFail::default());
    *state.fail.lock().unwrap() = true;
    let desk = repair_store(state.clone());
    put_fix(&desk, QUEUE, "id-1", 1, None, false).await;
    let repair = put_fix(&desk, QUEUE, "id-2", 2, Some("id-1"), true).await;
    assert!(desk.settle(&exhausted(&repair)).await.unwrap());
    let record = record(&state.remote).unwrap();
    assert_eq!(record.items[1].item.state, ItemState::Exhausted);
    assert_eq!(record.needs_you, ["id-2"]);
    assert_eq!(
        state
            .remote
            .body(&crate::remote_queues::needs_you_key("id-2").unwrap()),
        None
    );
    (state, desk)
}

#[gpui::test]
async fn a_needs_you_item_lost_after_the_swap_is_written_by_the_next_pass(
    _cx: &mut TestAppContext,
) {
    let (state, desk) = exhausted_with_inbox_down().await;
    *state.fail.lock().unwrap() = false;

    assert_eq!(desk.deliver_needs_you(QUEUE).await.unwrap(), 1);

    let key = crate::remote_queues::needs_you_key("id-2").unwrap();
    assert!(state.remote.body(&key).is_some());
    assert!(record(&state.remote).unwrap().needs_you.is_empty());
    assert_eq!(
        desk.deliver_needs_you(QUEUE).await.unwrap(),
        0,
        "written once"
    );
}

#[gpui::test]
async fn a_needs_you_item_already_written_is_not_written_again_and_its_mark_clears(
    _cx: &mut TestAppContext,
) {
    let (state, desk) = exhausted_with_inbox_down().await;
    *state.fail.lock().unwrap() = false;
    // The crash fell after the inbox write, before the mark was cleared.
    let key = crate::remote_queues::needs_you_key("id-2").unwrap();
    state.remote.put(key.clone(), "written before the crash");

    assert_eq!(desk.deliver_needs_you(QUEUE).await.unwrap(), 0);

    assert_eq!(
        state.remote.body(&key).as_deref(),
        Some("written before the crash")
    );
    assert!(record(&state.remote).unwrap().needs_you.is_empty());
}

/// The time a reopen is stamped with.
const REOPENED_AT: &str = "2026-03-01T10:00:00Z";

/// Enqueues `id` and makes it `state` with `attempts` by hand; a done or closed one has its end.
async fn put_in_state(desk: &RemoteQueueStore, id: &str, state: ItemState, attempts: u32) -> Item {
    desk.enqueue(QUEUE, id, fields(id), "kim").await.unwrap();
    desk.change_items(QUEUE, "setting up", |items| {
        let item = items.iter_mut().find(|item| item.id == id).unwrap();
        item.state = state;
        item.attempts = attempts;
        item.ended = matches!(state, ItemState::Done | ItemState::Closed).then(|| {
            bongos_pools_model::Ended {
                by: "queues".to_string(),
                at: REOPENED_AT.to_string(),
                why: "run r-1 succeeded".to_string(),
            }
        });
        Ok(Some(item.clone()))
    })
    .await
    .unwrap()
    .unwrap()
}

async fn reopen(desk: &RemoteQueueStore, seq: u64, max_attempts: u32) -> anyhow::Result<Item> {
    desk.reopen_counted(
        QUEUE,
        seq,
        "flaked again",
        "checks-flaky",
        crate::queues::QueueLimits::default(),
        max_attempts,
        REOPENED_AT,
    )
    .await
}

// A remote reopen of a done item counts exactly one attempt and records the failure, in one swap.
#[gpui::test]
async fn a_remote_reopen_counts_one_attempt_in_one_swap(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let desk = store(&remote, "desk", &Clock::new());
    let done = put_in_state(&desk, "id-1", ItemState::Done, 1).await;
    let swaps = remote.swaps();

    let reopened = reopen(&desk, done.seq, 3).await.unwrap();

    assert_eq!(remote.swaps(), swaps + 1, "one swap");
    assert_eq!(
        (reopened.state, reopened.attempts, reopened.ended.clone()),
        (ItemState::Open, 2, None)
    );
    assert_eq!(
        reopened.failures,
        vec![bongos_pools_model::Failure {
            attempt: 2,
            run: "checks-flaky".to_string(),
            reason: "flaked again".to_string(),
            at: REOPENED_AT.to_string(),
        }]
    );
    let record = record(&remote).unwrap();
    assert_eq!(record.items.len(), 1);
    assert_eq!(record.items[0].item, reopened);
    assert_eq!(record.items[0].holder, None);
}

// The remote reopen whose attempt reaches `max_attempts` exhausts the item in its one swap.
#[gpui::test]
async fn a_remote_reopen_on_the_last_attempt_exhausts_the_item(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let desk = store(&remote, "desk", &Clock::new());
    let done = put_in_state(&desk, "id-1", ItemState::Done, 2).await;

    let exhausted = reopen(&desk, done.seq, 3).await.unwrap();

    assert_eq!(
        (exhausted.state, exhausted.attempts),
        (ItemState::Exhausted, 3)
    );
    assert_eq!(
        exhausted.ended.as_ref().map(|ended| ended.why.as_str()),
        Some("attempt 3 of 3 failed")
    );
    assert_eq!(record(&remote).unwrap().items[0].item, exhausted);
}

// Through the queues of a project on the remote, the exhausting reopen is one swap and the
// exhaustion notice is owed in this engine's store.
#[gpui::test]
async fn a_remote_reopen_through_the_queues_owes_the_exhaustion_notice(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let desk = Arc::new(store(&remote, "desk", &Clock::new()));
    let done = put_in_state(&desk, "id-1", ItemState::Done, 0).await;
    let bench = crate::queue_links_tests::bench();
    let queues = crate::queues::Queues::new(crate::queues::QueuesParts {
        project: "p".to_string(),
        writer: bench.writer.clone(),
        book: crate::queues_tests::book(
            "p",
            "schema = 1\n[[queue]]\nname = \"fixes\"\nitem = { title = { type = \"text\" } }\nmax_attempts = 1\n",
        ),
        secret_patterns: Vec::new(),
        item_scrub: None,
        now: crate::queues_tests::clock(),
    })
    .with_remote(Some(desk.clone()));
    let swaps = remote.swaps();

    let exhausted = queues
        .reopen_counted(QUEUE, done.seq, "flaked again", "checks-flaky")
        .await
        .unwrap();

    assert_eq!(remote.swaps(), swaps + 1, "one swap");
    assert_eq!(
        (exhausted.state, exhausted.attempts),
        (ItemState::Exhausted, 1)
    );
    assert_eq!(record(&remote).unwrap().items[0].item, exhausted);
    let owed = bench
        .writer
        .read(|read| {
            read.kv(bongos_pools_model::QUEUES_NAMESPACE)
                .get(&format!("{}id-1", crate::queues::EXHAUSTED_PREFIX))
        })
        .unwrap()
        .expect("the notice is owed");
    assert_eq!(owed.get("item").and_then(toml::Value::as_integer), Some(1));
    let notices = crate::queues::take_exhausted_notices(&bench.writer).unwrap();
    assert_eq!(
        notices
            .iter()
            .map(|notice| (notice.queue.as_str(), notice.item))
            .collect::<Vec<_>>(),
        vec![(QUEUE, 1)]
    );
}

// An item that is not done (open, claimed, exhausted, closed) is refused on the remote and
// nothing is written; a missing item is refused naming it.
#[gpui::test]
async fn a_remote_reopen_refuses_an_item_that_is_not_done(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let desk = store(&remote, "desk", &Clock::new());
    let states = [
        ItemState::Open,
        ItemState::Claimed,
        ItemState::Exhausted,
        ItemState::Closed,
    ];
    let mut seqs = Vec::new();
    for (index, state) in states.into_iter().enumerate() {
        seqs.push(
            put_in_state(&desk, &format!("id-{index}"), state, 1)
                .await
                .seq,
        );
    }
    let before = record(&remote).unwrap();
    let swaps = remote.swaps();

    for (seq, state) in seqs.into_iter().zip(states) {
        let error = reopen(&desk, seq, 3).await.unwrap_err();
        let refused = error
            .downcast_ref::<crate::queues::NotDone>()
            .unwrap_or_else(|| panic!("{state:?}: {error:#}"));
        assert_eq!(refused.state, state);
    }
    let error = reopen(&desk, 99, 3).await.unwrap_err();
    assert_eq!(format!("{error:#}"), "queue fixes has no item 99");

    assert_eq!(remote.swaps(), swaps, "nothing was swapped");
    assert_eq!(record(&remote).unwrap(), before);
}

// A remote reopen whose swap fails changes nothing and says why.
#[gpui::test]
async fn a_failed_remote_reopen_swap_changes_nothing(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let desk = store(&remote, "desk", &Clock::new());
    let done = put_in_state(&desk, "id-1", ItemState::Done, 1).await;
    let before = record(&remote).unwrap();
    let cut = remote.clone();
    remote.before_next_swap(move || cut.set_unreachable(true));

    let error = reopen(&desk, done.seq, 3).await.unwrap_err();

    assert!(
        matches!(
            error.downcast_ref::<StateError>(),
            Some(StateError::RemoteUnreachable(_))
        ),
        "{error:#}"
    );
    assert!(
        format!("{error:#}").contains("reopening an item of queue fixes"),
        "{error:#}"
    );
    remote.set_unreachable(false);
    assert_eq!(record(&remote).unwrap(), before, "nothing changed");
}

// Two engines reopening one done item at once count one attempt: the laptop's swap is held until
// the desk's has landed, so it is lost, and on the new read the item is open and it is refused.
#[gpui::test]
async fn two_remote_reopens_of_one_done_item_count_one_attempt(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = store(&remote, "desk", &clock);
    let laptop = Arc::new(store(&remote, "laptop", &clock));
    let done = put_in_state(&desk, "id-1", ItemState::Done, 0).await;

    let open = remote.gate_next_swap(&cx.background_executor);
    let racing = cx.foreground_executor().spawn({
        let laptop = laptop.clone();
        async move { reopen(&laptop, done.seq, 3).await }
    });
    cx.run_until_parked();
    let reopened = reopen(&desk, done.seq, 3).await.unwrap();
    open.send(()).unwrap();
    cx.run_until_parked();
    let refused = racing.await.unwrap_err();

    assert_eq!(remote.lost_swaps(), 1);
    assert_eq!(
        refused
            .downcast_ref::<crate::queues::NotDone>()
            .map(|refused| refused.state),
        Some(ItemState::Open)
    );
    assert_eq!(reopened.attempts, 1);
    let record = record(&remote).unwrap();
    assert_eq!(record.items[0].item, reopened);
    assert_eq!(record.items[0].item.failures.len(), 1);
}

const LOST_HOLDER: &str = "hosted-build-1";
const LOST_RUN: &str = "6502";

fn hosted_run(id: &str) -> bongos_hosted_model::note::HostedRun {
    bongos_hosted_model::note::HostedRun {
        run_id: id.to_string(),
        attempt: 1,
        url: format!("https://example.invalid/runs/{id}"),
    }
}

/// Item 1 of the queue, taken by the hosted engine [`LOST_HOLDER`] in run `run`, with `attempts`
/// tries used already.
async fn taken_by_hosted(remote: &Arc<FakeRemote>, run: &str, attempts: u32) {
    let hosted = store(remote, LOST_HOLDER, &Clock::new());
    hosted
        .enqueue(QUEUE, "id-1", fields("one"), "kim")
        .await
        .unwrap();
    hosted
        .take(QUEUE, ClaimBy::Lane("build-1".to_string()), run)
        .await
        .unwrap()
        .unwrap();
    let mut changed = record(remote).unwrap();
    changed.items[0].run = Some(hosted_run(run));
    changed.items[0].item.attempts = attempts;
    remote.put(
        queue_key(QUEUE).unwrap(),
        &toml::to_string(&changed).unwrap(),
    );
}

async fn give_back(remote: &Arc<FakeRemote>, holder: &str, run: &str, max_attempts: u32) -> bool {
    store(remote, "dispatcher", &Clock::new())
        .give_back_lost(
            QUEUE,
            1,
            holder,
            run,
            "runner-lost",
            crate::queues::QueueLimits::default(),
            max_attempts,
            REOPENED_AT,
        )
        .await
        .unwrap()
}

// A claimed item held by a hosted engine whose run was lost is open again, one try used.
#[gpui::test]
async fn give_back_lost_opens_a_claimed_item_of_a_lost_hosted_run_with_one_try_used(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    taken_by_hosted(&remote, LOST_RUN, 0).await;
    let swaps = remote.swaps();

    assert!(give_back(&remote, LOST_HOLDER, LOST_RUN, 3).await);

    assert_eq!(remote.swaps(), swaps + 1, "one swap");
    let remote_item = &record(&remote).unwrap().items[0];
    assert_eq!(remote_item.holder, None);
    assert_eq!(remote_item.run, None);
    let item = &remote_item.item;
    assert_eq!((item.state, item.attempts), (ItemState::Open, 1));
    assert!(item.claim.is_none());
    assert_eq!(item.failures.len(), 1);
    assert_eq!(item.failures[0].run, LOST_RUN);
    assert!(item.failures[0].reason.contains("runner-lost"));
    // Given back already: a second give back finds nothing taken.
    assert!(!give_back(&remote, LOST_HOLDER, LOST_RUN, 3).await);
}

#[gpui::test]
async fn give_back_lost_on_the_last_attempt_exhausts_the_item(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    taken_by_hosted(&remote, LOST_RUN, 2).await;

    assert!(give_back(&remote, LOST_HOLDER, LOST_RUN, 3).await);

    let remote_item = &record(&remote).unwrap().items[0];
    assert_eq!(remote_item.holder, None);
    assert_eq!(
        (remote_item.item.state, remote_item.item.attempts),
        (ItemState::Exhausted, 3)
    );
}

#[gpui::test]
async fn give_back_lost_leaves_an_item_of_another_holder_or_run_alone(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    taken_by_hosted(&remote, LOST_RUN, 0).await;
    let before = record(&remote).unwrap();
    let swaps = remote.swaps();

    assert!(!give_back(&remote, "hosted-build-2", LOST_RUN, 3).await);
    assert!(!give_back(&remote, LOST_HOLDER, "7000", 3).await);

    assert_eq!(record(&remote).unwrap(), before, "nothing changed");
    assert_eq!(remote.swaps(), swaps, "nothing written");
}

#[gpui::test]
async fn release_by_person_still_releases_an_item_held_with_a_run(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    taken_by_hosted(&remote, LOST_RUN, 1).await;

    let person = store(&remote, "laptop", &Clock::new());
    assert!(person.release_by_person(QUEUE, 1).await.unwrap());
    assert!(!person.release_by_person(QUEUE, 1).await.unwrap());

    let remote_item = &record(&remote).unwrap().items[0];
    assert_eq!(remote_item.holder, None);
    assert_eq!(remote_item.run, None, "the run is cleared with the holder");
    assert_eq!(
        (remote_item.item.state, remote_item.item.attempts),
        (ItemState::Open, 1),
        "a person's release uses no try"
    );
}

const RELEASE: &str = "0.43.0";
const COMMIT: &str = "c0ffee0123456789";
const TREE: &str = "7ee7ee0123456789";

fn definitions() -> bongos_hosted_model::DefinitionsAt {
    bongos_hosted_model::DefinitionsAt {
        commit: COMMIT.to_string(),
        tree: TREE.to_string(),
    }
}

/// What a store of [`retry_store`] runs under.
fn known_under() -> Under {
    Under {
        release: Some(RELEASE.to_string()),
        commit: Some(COMMIT.to_string()),
        tree: Some(TREE.to_string()),
    }
}

/// Retry settings: two scheduled rounds 30 minutes apart and doubling, one change round, an
/// item exhausted by its first environment end; a release or changed definitions start rounds
/// as `on_release` and `on_definitions` say.
fn retries(on_release: bool, on_definitions: bool) -> RetryRule {
    RetryRule {
        environment_failures: 1,
        first_delay_minutes: 30,
        factor: 2,
        rounds: 2,
        on_release,
        on_definitions,
        change_rounds: 1,
        engine_queue: None,
    }
}

/// `name`'s store over `state` on `clock`, following the repair rule `depth` repairs deep with
/// `retries`, running release [`RELEASE`] at [`definitions`].
fn retry_store_over(
    state: Arc<dyn SharedState>,
    name: &str,
    clock: &Clock,
    depth: u32,
    retries: Option<RetryRule>,
) -> RemoteQueueStore {
    let clock = clock.clone();
    let desk = RemoteQueueStore::new(
        engine(name),
        state,
        Arc::new(move || clock.seconds()),
        RetryPolicy::default(),
        Arc::new(InstantWaiter),
        EXPIRY,
    )
    .with_release(Some(RELEASE.to_string()));
    desk.set_definitions(Some(definitions()));
    desk.set_repair(
        Some(RepairRule {
            depth,
            retry_rounds: retries.as_ref().map(|retries| retries.rounds),
            retries,
            ..repair_rule()
        }),
        "p",
    );
    desk
}

fn retry_store(
    remote: &Arc<FakeRemote>,
    clock: &Clock,
    depth: u32,
    retries: Option<RetryRule>,
) -> RemoteQueueStore {
    retry_store_over(remote.clone(), "desk", clock, depth, retries)
}

/// The retry record of item `id` on the remote.
fn retry_of(remote: &FakeRemote, id: &str) -> Option<Retry> {
    record(remote)
        .unwrap()
        .items
        .into_iter()
        .find(|remote| remote.item.id == id)?
        .item
        .healing?
        .retry
}

/// `item` with the retry record `retry`.
fn with_retry(item: &Item, retry: Retry) -> Item {
    let mut item = item.clone();
    item.healing.get_or_insert_with(Healing::default).retry = Some(retry);
    item
}

/// Makes the taken fix `id-1` of the queue `state`, with a retry record that retried when
/// `retried` is set, and puts an inbox item for it on the remote.
async fn settle_for_inbox(
    remote: &FakeRemote,
    desk: &RemoteQueueStore,
    state: ItemState,
    retried: bool,
) {
    desk.change_items(QUEUE, "settling", |items| {
        items[0].state = state;
        items[0].claim = None;
        let healing = items[0].healing.as_mut().unwrap();
        healing.retry = Some(Retry {
            retried: retried.then(|| bongos_pools_model::retry::Retried::Release {
                release: "r2".to_string(),
                at: "then".to_string(),
            }),
            ..diagnosed()
        });
        Ok(Some(()))
    })
    .await
    .unwrap();
    remote.put(
        crate::remote_queues::needs_you_key("id-1").unwrap(),
        "needs you",
    );
}

#[gpui::test]
async fn settle_healed_leaves_the_needs_you_item_of_a_fix_that_did_not_heal(
    _cx: &mut TestAppContext,
) {
    for (state, retried) in [(ItemState::Exhausted, true), (ItemState::Done, false)] {
        let remote = Arc::new(FakeRemote::default());
        let desk = store(&remote, "desk", &Clock::new());
        taken_fix(&desk, true, &[]).await;
        settle_for_inbox(&remote, &desk, state, retried).await;

        assert_eq!(desk.settle_healed(QUEUE).await.unwrap(), 0, "{state:?}");

        assert!(
            remote
                .body(&crate::remote_queues::needs_you_key("id-1").unwrap())
                .is_some(),
            "{state:?} retried {retried}"
        );
    }
}

#[gpui::test]
async fn a_second_settle_healed_pass_reads_the_held_tasks_once_and_writes_nothing(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let desk = store(&remote, "desk", &Clock::new());
    taken_fix(&desk, true, &[("t1", true)]).await;
    put_halted_for(&remote, "t1", "fixes#1");
    settle_for_inbox(&remote, &desk, ItemState::Done, true).await;
    let task = task_key(&TaskId::new("t1")).unwrap();

    assert_eq!(desk.settle_healed(QUEUE).await.unwrap(), 1);
    assert!(released_by_fix(&remote, "t1"));
    assert_eq!(
        remote.body(&crate::remote_queues::needs_you_key("id-1").unwrap()),
        None
    );

    let swaps = remote.swaps();
    let reads = remote.reads_of(&task);
    assert_eq!(desk.settle_healed(QUEUE).await.unwrap(), 0);
    assert_eq!(remote.swaps(), swaps, "nothing written");
    assert_eq!(
        remote.reads_of(&task),
        reads + 1,
        "the task is read once, in the batch, and not swapped"
    );
}

/// A retry record of an item a diagnosis exhausted.
fn diagnosed() -> Retry {
    Retry {
        reason: ExhaustReason::Diagnosis {
            target: Target::Engine,
            filed: None,
        },
        ..Retry::default()
    }
}

/// `minutes` from the clock's time now, in Unix seconds.
fn in_minutes(clock: &Clock, minutes: u64) -> u64 {
    clock.seconds() + minutes * 60
}

#[gpui::test]
async fn under_retries_a_settled_exhaustion_writes_the_roots_under_in_the_same_swap(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = retry_store(&remote, &clock, 2, Some(retries(true, true)));
    let fix = put_fix(&desk, QUEUE, "id-1", 1, None, true).await;
    let swaps = remote.swaps();

    assert!(desk.settle(&exhausted(&fix)).await.unwrap());

    assert_eq!(remote.swaps(), swaps + 1, "one swap");
    assert_eq!(
        repairs(&record(&remote).unwrap()),
        [(2, "id-1".to_string())]
    );
    assert_eq!(
        retry_of(&remote, "id-1"),
        Some(Retry {
            under: Some(known_under()),
            ..Retry::default()
        }),
        "a root with no record gets one; below the depth the chain has not ended"
    );

    // The repair exhausts at the depth: the chain ends, and the root's record says when the
    // next round runs. The repair keeps no record of its own.
    clock.advance(90);
    let repair = desk
        .take_where(
            QUEUE,
            ClaimBy::Lane("build-1".to_string()),
            "run-2",
            |item| item.id != "id-1",
        )
        .await
        .unwrap()
        .unwrap();
    let swaps = remote.swaps();
    assert!(desk.settle(&exhausted(&repair)).await.unwrap());
    assert_eq!(
        remote.swaps(),
        swaps + 1 + 2,
        "the exhaustion in one swap, then the inbox item and its mark cleared"
    );
    let root = retry_of(&remote, "id-1").unwrap();
    assert_eq!(root.under, Some(known_under()));
    assert_eq!(root.next_at, Some(in_minutes(&clock, 30)));
    assert!(!root.spent);
    assert_eq!(retry_of(&remote, &repair.id), None);
}

#[gpui::test]
async fn under_retries_a_lost_run_given_back_writes_the_roots_under_and_next_round(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    taken_by_hosted(&remote, LOST_RUN, 0).await;
    let mut changed = record(&remote).unwrap();
    changed.items[0].item.healing = Some(Healing {
        depth: 1,
        ..Healing::default()
    });
    remote.put(
        queue_key(QUEUE).unwrap(),
        &toml::to_string(&changed).unwrap(),
    );
    let clock = Clock::new();
    clock.advance(3_600);
    let dispatcher = retry_store(&remote, &clock, 1, Some(retries(false, false)));

    assert!(
        dispatcher
            .give_back_lost(
                QUEUE,
                1,
                LOST_HOLDER,
                LOST_RUN,
                "runner-lost: hosted run 6502 ended with the item still claimed",
                crate::queues::QueueLimits::default(),
                3,
                REOPENED_AT,
            )
            .await
            .unwrap()
    );

    let item = &record(&remote).unwrap().items[0].item;
    assert_eq!((item.state, item.attempts), (ItemState::Exhausted, 0));
    let retry = retry_of(&remote, "id-1").unwrap();
    assert_eq!(retry.reason, ExhaustReason::Environment);
    assert_eq!(retry.under, Some(known_under()));
    assert_eq!(
        retry.next_at,
        Some(in_minutes(&clock, 30)),
        "by the injected clock"
    );
    assert!(
        remote
            .body(&crate::remote_queues::needs_you_key("id-1").unwrap())
            .is_some()
    );
}

#[gpui::test]
async fn hosted_release_is_the_version_on_a_release_build_and_none_on_a_dev_build(
    _cx: &mut TestAppContext,
) {
    assert_eq!(
        hosted_release(bongos_version::Build::Release, "0.43.0"),
        Some("0.43.0".to_string())
    );
    assert_eq!(hosted_release(bongos_version::Build::Dev, "0.43.0"), None);

    // A dev build at unknown definitions records nothing it ran under.
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = store(&remote, "desk", &clock)
        .with_release(hosted_release(bongos_version::Build::Dev, "0.43.0"));
    desk.set_repair(
        Some(RepairRule {
            depth: 1,
            retry_rounds: Some(2),
            retries: Some(retries(true, true)),
            ..repair_rule()
        }),
        "p",
    );
    let fix = put_fix(&desk, QUEUE, "id-1", 1, None, true).await;
    assert!(desk.settle(&exhausted(&fix)).await.unwrap());
    assert_eq!(
        retry_of(&remote, "id-1").unwrap().under,
        Some(Under::default())
    );

    // Definitions set then cleared are unknown again.
    let desk = retry_store(&remote, &clock, 1, Some(retries(true, true)));
    desk.set_definitions(None);
    let fix = put_fix(&desk, QUEUE, "id-2", 1, None, true).await;
    assert!(desk.settle(&exhausted(&fix)).await.unwrap());
    assert_eq!(
        retry_of(&remote, "id-2").unwrap().under,
        Some(Under {
            release: Some(RELEASE.to_string()),
            ..Under::default()
        })
    );
}

#[gpui::test]
async fn the_next_round_comes_from_the_injected_clock_and_the_rounds_run(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = retry_store(&remote, &clock, 1, Some(retries(true, true)));
    let fix = put_fix(&desk, QUEUE, "id-1", 1, None, true).await;
    clock.advance(12_345);
    let ran_one = Retry {
        rounds: 1,
        ..Retry::default()
    };

    assert!(
        desk.settle(&with_retry(&exhausted(&fix), ran_one))
            .await
            .unwrap()
    );

    let retry = retry_of(&remote, "id-1").unwrap();
    assert_eq!(retry.next_at, Some(in_minutes(&clock, 60)), "30 * 2^1");
    assert!(!retry.spent);
}

#[gpui::test]
async fn after_the_last_round_with_the_change_rounds_spent_the_retries_are_spent(
    _cx: &mut TestAppContext,
) {
    for (change_rounds, spent) in [(1, true), (0, false)] {
        let remote = Arc::new(FakeRemote::default());
        let clock = Clock::new();
        let desk = retry_store(&remote, &clock, 1, Some(retries(true, false)));
        let fix = put_fix(&desk, QUEUE, "id-1", 1, None, true).await;
        let last = Retry {
            rounds: 2,
            change_rounds,
            next_at: Some(1),
            ..Retry::default()
        };

        assert!(
            desk.settle(&with_retry(&exhausted(&fix), last))
                .await
                .unwrap()
        );

        let retry = retry_of(&remote, "id-1").unwrap();
        assert_eq!(retry.next_at, None, "every scheduled round ran");
        assert_eq!(retry.spent, spent, "change rounds run: {change_rounds}");
    }
}

#[gpui::test]
async fn a_depth_1_diagnosis_park_files_no_repair_and_sets_the_needs_you_mark(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let state = Arc::new(InboxWritesFail {
        remote: remote.clone(),
        fail: std::sync::Mutex::new(true),
    });
    let clock = Clock::new();
    let desk = retry_store_over(state, "desk", &clock, 2, Some(retries(true, true)));
    let fix = put_fix(&desk, QUEUE, "id-1", 1, None, true).await;
    let swaps = remote.swaps();

    assert!(
        desk.settle(&with_retry(&exhausted(&fix), diagnosed()))
            .await
            .unwrap()
    );

    assert_eq!(remote.swaps(), swaps + 1, "one swap");
    let record = record(&remote).unwrap();
    assert_eq!(record.items.len(), 1, "no repair below the depth");
    assert_eq!(record.needs_you, ["id-1".to_string()]);
    let retry = retry_of(&remote, "id-1").unwrap();
    assert_eq!(retry.under, Some(known_under()));
    assert_eq!(retry.next_at, None, "a change wakes it instead");
    assert!(!retry.spent, "change rounds are left");
}

#[gpui::test]
async fn a_park_gets_a_next_round_only_with_both_change_switches_off(_cx: &mut TestAppContext) {
    for (on_release, on_definitions) in [(true, true), (true, false), (false, true), (false, false)]
    {
        let remote = Arc::new(FakeRemote::default());
        let clock = Clock::new();
        let desk = retry_store(
            &remote,
            &clock,
            2,
            Some(retries(on_release, on_definitions)),
        );
        let fix = put_fix(&desk, QUEUE, "id-1", 1, None, true).await;

        assert!(
            desk.settle(&with_retry(&exhausted(&fix), diagnosed()))
                .await
                .unwrap()
        );

        let retry = retry_of(&remote, "id-1").unwrap();
        let both_off = !on_release && !on_definitions;
        assert_eq!(
            retry.next_at,
            both_off.then(|| in_minutes(&clock, 30)),
            "release {on_release}, definitions {on_definitions}"
        );
        assert!(!retry.spent);
        assert_eq!(record(&remote).unwrap().items.len(), 1, "no repair");
    }
}

#[gpui::test]
async fn a_repair_that_parks_writes_the_diagnosis_on_the_root_in_the_same_swap(
    _cx: &mut TestAppContext,
) {
    for (on_release, on_definitions) in [(false, false), (true, false)] {
        let remote = Arc::new(FakeRemote::default());
        let state = Arc::new(InboxWritesFail {
            remote: remote.clone(),
            fail: std::sync::Mutex::new(true),
        });
        let clock = Clock::new();
        let desk = retry_store_over(
            state,
            "desk",
            &clock,
            2,
            Some(retries(on_release, on_definitions)),
        );
        // The root has no self-healing record; its depth 1 repair parks.
        put_fix(&desk, QUEUE, "id-1", 0, None, false).await;
        let repair = put_fix(&desk, QUEUE, "id-2", 1, Some("id-1"), true).await;
        let swaps = remote.swaps();

        assert!(
            desk.settle(&with_retry(&exhausted(&repair), diagnosed()))
                .await
                .unwrap()
        );

        let case = format!("release {on_release}, definitions {on_definitions}");
        assert_eq!(remote.swaps(), swaps + 1, "one swap: {case}");
        let record = record(&remote).unwrap();
        assert_eq!(record.items.len(), 2, "no repair filed: {case}");
        assert_eq!(record.needs_you, ["id-2".to_string()], "{case}");
        let root = retry_of(&remote, "id-1").unwrap();
        assert_eq!(root.reason, diagnosed().reason, "{case}");
        assert_eq!(root.under, Some(known_under()), "{case}");
        let both_off = !on_release && !on_definitions;
        assert_eq!(
            root.next_at,
            both_off.then(|| in_minutes(&clock, 30)),
            "{case}"
        );
        assert!(!root.spent, "{case}");
        assert_eq!(retry_of(&remote, "id-2"), Some(diagnosed()), "{case}");
    }
}

#[gpui::test]
async fn a_diagnosed_root_exhausted_by_a_verdict_gets_reason_fix_and_files_its_repair(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    taken_by_hosted(&remote, LOST_RUN, 2).await;
    let mut changed = record(&remote).unwrap();
    changed.items[0].item.healing = Some(Healing {
        depth: 1,
        retry: Some(diagnosed()),
        ..Healing::default()
    });
    remote.put(
        queue_key(QUEUE).unwrap(),
        &toml::to_string(&changed).unwrap(),
    );
    let clock = Clock::new();
    let dispatcher = retry_store(&remote, &clock, 2, Some(retries(true, true)));
    // A job time limit counts its try: a verdict, the last one.
    let why = format!(
        "{}: hosted run {LOST_RUN} ended with the item still claimed",
        bongos_hosted::finish::class_word(bongos_hosted_model::note::EndClass::JobTimeLimit)
    );

    assert!(
        dispatcher
            .give_back_lost(
                QUEUE,
                1,
                LOST_HOLDER,
                LOST_RUN,
                &why,
                crate::queues::QueueLimits::default(),
                3,
                REOPENED_AT,
            )
            .await
            .unwrap()
    );

    let record = record(&remote).unwrap();
    let item = &record.items[0].item;
    assert_eq!((item.state, item.attempts), (ItemState::Exhausted, 3));
    assert_eq!(
        retry_of(&remote, "id-1").unwrap().reason,
        ExhaustReason::Fix
    );
    assert_eq!(repairs(&record), [(2, "id-1".to_string())]);
    assert!(record.needs_you.is_empty());
}

#[gpui::test]
async fn with_retries_off_an_exhaustion_writes_no_retry_record(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = retry_store(&remote, &clock, 1, None);
    let fix = put_fix(&desk, QUEUE, "id-1", 1, None, true).await;
    // A diagnosis reason left from before counts for nothing while retries are off.
    let parked = put_fix(&desk, QUEUE, "id-2", 1, None, true).await;
    let parked = with_retry(&exhausted(&parked), diagnosed());

    assert!(desk.settle(&exhausted(&fix)).await.unwrap());
    assert!(desk.settle(&parked).await.unwrap());

    assert_eq!(retry_of(&remote, "id-1"), None);
    assert_eq!(retry_of(&remote, "id-2"), Some(diagnosed()), "as it was");
}

#[gpui::test]
async fn a_failed_swap_under_retries_writes_no_retry_record(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = retry_store(&remote, &clock, 1, Some(retries(true, true)));
    let fix = put_fix(&desk, QUEUE, "id-1", 1, None, true).await;
    let cut = remote.clone();
    remote.before_next_swap(move || cut.set_unreachable(true));

    assert!(desk.settle(&exhausted(&fix)).await.is_err());

    remote.set_unreachable(false);
    let record = record(&remote).unwrap();
    assert_eq!(record.items[0].item.state, ItemState::Claimed);
    assert_eq!(retry_of(&remote, "id-1"), None);
    assert!(record.needs_you.is_empty());
}

const DAY: u64 = 24 * 3600;

/// Enqueues `id` and makes it `state` by hand, repairing `subject` when given; a done or closed
/// one ended `ended_ago` seconds before the clock's now.
async fn put_settled(
    desk: &RemoteQueueStore,
    clock: &Clock,
    id: &str,
    state: ItemState,
    subject: Option<&str>,
    ended_ago: u64,
) {
    desk.enqueue(QUEUE, id, fields(id), "kim").await.unwrap();
    let at = crate::triggers::stamp(
        &chrono::DateTime::<chrono::Utc>::from_timestamp(
            i64::try_from(clock.seconds() - ended_ago).unwrap(),
            0,
        )
        .unwrap(),
    );
    desk.change_items(QUEUE, "setting up", |items| {
        let item = items.iter_mut().find(|item| item.id == id).unwrap();
        item.state = state;
        item.healing = subject.map(|subject| Healing {
            depth: 2,
            subject: Some(subject.to_string()),
            ..Healing::default()
        });
        item.ended = matches!(state, ItemState::Done | ItemState::Closed).then(|| {
            bongos_pools_model::Ended {
                by: "queues".to_string(),
                at: at.clone(),
                why: "run r-1 succeeded".to_string(),
            }
        });
        Ok(Some(()))
    })
    .await
    .unwrap();
}

fn ids(remote: &FakeRemote) -> Vec<String> {
    record(remote)
        .unwrap()
        .items
        .iter()
        .map(|remote| remote.item.id.clone())
        .collect()
}

#[gpui::test]
async fn prune_settled_removes_done_and_closed_items_settled_eight_days_ago(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = store(&remote, "desk", &clock);
    put_settled(&desk, &clock, "old-done", ItemState::Done, None, 8 * DAY).await;
    put_settled(&desk, &clock, "keep-open", ItemState::Open, None, 0).await;
    put_settled(
        &desk,
        &clock,
        "old-closed",
        ItemState::Closed,
        None,
        8 * DAY,
    )
    .await;
    put_settled(&desk, &clock, "keep-last", ItemState::Open, None, 0).await;
    let before = record(&remote).unwrap();

    assert_eq!(desk.prune_settled(QUEUE, 7 * DAY).await.unwrap(), 2);

    let after = record(&remote).unwrap();
    assert_eq!(ids(&remote), ["keep-open", "keep-last"]);
    assert_eq!(
        after.items,
        [before.items[1].clone(), before.items[3].clone()]
    );
    assert_eq!(after.sequence, before.sequence + 1);
}

#[gpui::test]
async fn prune_settled_keeps_done_and_closed_items_settled_six_days_ago(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = store(&remote, "desk", &clock);
    put_settled(&desk, &clock, "recent-done", ItemState::Done, None, 6 * DAY).await;
    put_settled(
        &desk,
        &clock,
        "recent-closed",
        ItemState::Closed,
        None,
        6 * DAY,
    )
    .await;

    assert_eq!(desk.prune_settled(QUEUE, 7 * DAY).await.unwrap(), 0);
    assert_eq!(ids(&remote), ["recent-done", "recent-closed"]);

    clock.advance(2 * DAY);
    assert_eq!(desk.prune_settled(QUEUE, 7 * DAY).await.unwrap(), 2);
    assert!(ids(&remote).is_empty());
}

#[gpui::test]
async fn prune_settled_keeps_open_claimed_and_exhausted_items_however_old(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = store(&remote, "desk", &clock);
    put_settled(&desk, &clock, "open", ItemState::Open, None, 0).await;
    put_settled(&desk, &clock, "claimed", ItemState::Open, None, 0).await;
    put_settled(&desk, &clock, "exhausted", ItemState::Exhausted, None, 0).await;
    put_settled(&desk, &clock, "gone", ItemState::Done, None, 30 * DAY).await;
    desk.take_where(
        QUEUE,
        ClaimBy::Lane("build-1".to_string()),
        "run-1",
        |item| item.id == "claimed",
    )
    .await
    .unwrap()
    .unwrap();
    clock.advance(30 * DAY);
    let kept = record(&remote).unwrap().items;
    assert_eq!(kept[1].item.state, ItemState::Claimed);

    assert_eq!(desk.prune_settled(QUEUE, 7 * DAY).await.unwrap(), 1);

    let after = record(&remote).unwrap().items;
    assert_eq!(after, [kept[0].clone(), kept[1].clone(), kept[2].clone()]);
}

#[gpui::test]
async fn prune_settled_keeps_a_settled_repair_whose_chain_root_is_kept(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = store(&remote, "desk", &clock);
    put_settled(&desk, &clock, "root", ItemState::Exhausted, None, 0).await;
    put_settled(
        &desk,
        &clock,
        "repair",
        ItemState::Done,
        Some("root"),
        9 * DAY,
    )
    .await;
    put_settled(&desk, &clock, "old-root", ItemState::Closed, None, 9 * DAY).await;
    put_settled(
        &desk,
        &clock,
        "old-repair",
        ItemState::Done,
        Some("old-root"),
        9 * DAY,
    )
    .await;
    put_settled(&desk, &clock, "new-root", ItemState::Done, None, DAY).await;
    put_settled(
        &desk,
        &clock,
        "new-repair",
        ItemState::Done,
        Some("new-root"),
        9 * DAY,
    )
    .await;

    assert_eq!(desk.prune_settled(QUEUE, 7 * DAY).await.unwrap(), 2);

    assert_eq!(ids(&remote), ["root", "repair", "new-root", "new-repair"]);
}

#[gpui::test]
async fn prune_settled_with_nothing_due_writes_nothing(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = store(&remote, "desk", &clock);
    put_settled(&desk, &clock, "open", ItemState::Open, None, 0).await;
    put_settled(&desk, &clock, "recent", ItemState::Done, None, DAY).await;
    let before = record(&remote).unwrap();

    assert_eq!(desk.prune_settled(QUEUE, 7 * DAY).await.unwrap(), 0);

    assert_eq!(record(&remote).unwrap(), before);
}

#[gpui::test]
async fn prune_settled_keeps_a_done_item_a_kept_item_is_linked_to(_cx: &mut TestAppContext) {
    for before in [false, true] {
        let remote = Arc::new(FakeRemote::default());
        let clock = Clock::new();
        let desk = store(&remote, "desk", &clock);
        put_settled(&desk, &clock, "old-done", ItemState::Done, None, 9 * DAY).await;
        put_settled(&desk, &clock, "other-done", ItemState::Done, None, 9 * DAY).await;
        put_settled(&desk, &clock, "waiting", ItemState::Open, None, 0).await;
        desk.change_items(QUEUE, "linking", |items| {
            let stamp = items[2].pushed.clone();
            let link = bongos_pools_model::Link {
                kind: bongos_pools_model::LinkKind::Item,
                id: "old-done".to_string(),
                name: "old".to_string(),
                started: false,
                stopped: true,
                added: stamp,
            };
            let item = &mut items[2];
            if before {
                item.before.push(link);
            } else {
                item.after.push(link);
            }
            Ok(Some(()))
        })
        .await
        .unwrap();

        assert_eq!(desk.prune_settled(QUEUE, 7 * DAY).await.unwrap(), 1);

        assert_eq!(ids(&remote), ["old-done", "waiting"], "before: {before}");
    }
}

#[gpui::test]
async fn prune_settled_keeps_a_needs_you_marked_done_item(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = store(&remote, "desk", &clock);
    put_settled(&desk, &clock, "marked", ItemState::Done, None, 9 * DAY).await;
    put_settled(&desk, &clock, "plain", ItemState::Done, None, 9 * DAY).await;
    desk.change(QUEUE, "marking", |record| {
        record.needs_you.push("marked".to_string());
        Ok(Some(()))
    })
    .await
    .unwrap();

    assert_eq!(desk.prune_settled(QUEUE, 7 * DAY).await.unwrap(), 1);

    assert_eq!(ids(&remote), ["marked"]);
}

#[gpui::test]
async fn prune_settled_keeps_a_held_done_item(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = store(&remote, "desk", &clock);
    put_settled(&desk, &clock, "held", ItemState::Done, None, 9 * DAY).await;
    put_settled(&desk, &clock, "free", ItemState::Done, None, 9 * DAY).await;
    desk.change(QUEUE, "holding", |record| {
        record.items[0].holder = Some(desk.engine().clone());
        Ok(Some(()))
    })
    .await
    .unwrap();

    assert_eq!(desk.prune_settled(QUEUE, 7 * DAY).await.unwrap(), 1);

    assert_eq!(ids(&remote), ["held"]);
}

#[gpui::test]
async fn prune_settled_removes_only_items_settled_more_than_the_keep_time_ago(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = store(&remote, "desk", &clock);
    put_settled(&desk, &clock, "exact", ItemState::Done, None, 7 * DAY).await;
    put_settled(&desk, &clock, "over", ItemState::Done, None, 7 * DAY + 1).await;

    assert_eq!(desk.prune_settled(QUEUE, 7 * DAY).await.unwrap(), 1);

    assert_eq!(ids(&remote), ["exact"]);
}

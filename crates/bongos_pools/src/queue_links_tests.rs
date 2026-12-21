//! Pushes with links and `queue: link`, locally over a real state store and on a remote
//! authority kept in memory. The task facts come from pick graphs built by hand; nothing sleeps.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use bongos_lanes_model::{EdgeKind, PickEdge, PickGraph, PickTask, TaskId};
use bongos_pools_model::{
    Claim, ClaimBy, Item, ItemState, LinkKind, LinkNote, QUEUES_NAMESPACE, Stamp,
};
use bongos_project_repo::StateWriter;
use bongos_project_repo_model::authority::RetryPolicy;
use gpui::TestAppContext;

use crate::lanes_tests::LaneBench;
use crate::queue_links::{LINKS_OFF, LinkTasks, Links, TasksSource, resolve};
use crate::queues::{PushRefused, Queues};
use crate::queues_tests::{FIXES, NOW, book, items, pulls_table, queues};
use crate::remote_queues::{QueueRecord, RemoteQueueStore, queue_key};
use crate::remote_test_support::{Clock, FakeRemote, InstantWaiter, engine};

pub(crate) fn text(title: &str) -> BTreeMap<String, String> {
    BTreeMap::from([("test".to_string(), title.to_string())])
}

pub(crate) fn links(before: &[&str], after: &[&str]) -> Links {
    Links {
        before: before.iter().map(|text| text.to_string()).collect(),
        after: after.iter().map(|text| text.to_string()).collect(),
    }
}

fn leaf(id: &str, name: &str, started: bool) -> PickTask {
    let mut task = PickTask::leaf(id);
    task.name = name.to_string();
    task.started = started;
    task
}

/// `t1` (Build, not started), `t2` (Ship, waits on t1) and `t3` (Docs, started).
fn graph() -> Arc<PickGraph> {
    let mut ship = leaf("t2", "Ship", false);
    ship.edges.push(PickEdge {
        kind: EdgeKind::After,
        target: TaskId::new("t1"),
        unblock: String::new(),
        reached: false,
        progress: String::new(),
    });
    let tasks = vec![leaf("t1", "Build", false), ship, leaf("t3", "Docs", true)];
    let top = tasks.iter().map(|task| task.id.clone()).collect();
    Arc::new(PickGraph::new(top, tasks))
}

pub(crate) fn source() -> TasksSource {
    let graph = graph();
    Arc::new(move || Some(graph.clone()))
}

/// The queues of project `p` with links on and the graph above.
fn linked(writer: &Arc<StateWriter>) -> Queues {
    queues("p", writer, &book("p", FIXES))
        .with_links(true)
        .with_tasks(Some(source()))
}

pub(crate) fn bench() -> LaneBench {
    LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[])
}

fn store(remote: &Arc<FakeRemote>) -> Arc<RemoteQueueStore> {
    let clock = Clock::new();
    Arc::new(RemoteQueueStore::new(
        engine("desk"),
        remote.clone(),
        Arc::new(move || clock.seconds()),
        RetryPolicy::default(),
        Arc::new(InstantWaiter),
        600,
    ))
}

fn record(remote: &FakeRemote) -> Option<QueueRecord> {
    remote
        .body(&queue_key("fixes").unwrap())
        .map(|body| toml::from_str(&body).unwrap())
}

fn linked_ids(links: &[bongos_pools_model::Link]) -> Vec<(LinkKind, String)> {
    links
        .iter()
        .map(|link| (link.kind, link.id.clone()))
        .collect()
}

fn refusal(refused: PushRefused) -> String {
    match refused {
        PushRefused::Links(reason) => reason,
        other => panic!("refused for another reason: {other:?}"),
    }
}

/// Writes `item` over its stored copy, as a claim would.
pub(crate) fn put(writer: &StateWriter, item: &Item) {
    writer
        .transact(|tx| {
            tx.kv(QUEUES_NAMESPACE)
                .put(&item.key(), toml::Value::try_from(item)?)
        })
        .unwrap();
}

// First use: an empty queue takes any links that make no cycle, as one write.
#[gpui::test]
async fn a_push_with_links_onto_an_empty_queue_is_one_write(_cx: &mut TestAppContext) {
    let bench = bench();
    let queues = linked(&bench.writer);
    let mut events = bench.writer.subscribe();

    let item = queues
        .push("fixes", text("a"), None, links(&["t2"], &["t1"]), "kim")
        .unwrap();

    assert_eq!(
        linked_ids(&item.before),
        vec![(LinkKind::Task, "t2".to_string())]
    );
    assert_eq!(item.before[0].name, "Ship");
    assert_eq!(
        item.before[0].added,
        Stamp {
            by: "kim".to_string(),
            at: NOW.to_string()
        }
    );
    assert_eq!(
        linked_ids(&item.after),
        vec![(LinkKind::Task, "t1".to_string())]
    );
    assert_eq!(items(&bench.writer), vec![item]);
    assert!(events.try_recv().is_ok(), "the push wrote");
    assert!(
        events.try_recv().is_err(),
        "the item and its links are one write"
    );
}

#[gpui::test]
async fn a_contradictory_push_refuses_with_the_reason_and_writes_nothing(_cx: &mut TestAppContext) {
    let bench = bench();
    let queues = linked(&bench.writer);
    let generation = bench.writer.generation().unwrap();

    let both = queues
        .push("fixes", text("a"), None, links(&["t1"], &["t1"]), "kim")
        .unwrap_err();
    assert_eq!(
        refusal(both),
        "fixes#1 cannot come both before and after Build"
    );
    // Ship waits on Build: coming after Ship and before Build is a cycle.
    let reason = refusal(
        queues
            .push("fixes", text("a"), None, links(&["t1"], &["t2"]), "kim")
            .unwrap_err(),
    );
    assert!(
        reason.starts_with("fixes#1 must come after Ship and before Build"),
        "{reason}"
    );
    assert!(
        items(&bench.writer).is_empty(),
        "the refused pushes queued nothing"
    );
    assert_eq!(bench.writer.generation().unwrap(), generation);
}

#[gpui::test]
async fn a_before_link_on_a_started_task_is_kept_with_its_note(_cx: &mut TestAppContext) {
    let bench = bench();
    let queues = linked(&bench.writer);

    let item = queues
        .push("fixes", text("a"), None, links(&["t3"], &[]), "kim")
        .unwrap();

    assert_eq!(item.before.len(), 1);
    assert!(item.before[0].started, "marked started");
    assert_eq!(
        item.link_notes,
        vec![LinkNote {
            text: "Docs had already started".to_string(),
            at: NOW.to_string(),
        }]
    );
    assert_eq!(items(&bench.writer), vec![item]);
}

// Concurrent callers, locally: each push checks the queue its transaction writes over, so the
// second of two pushes that together make a cycle is refused.
#[gpui::test]
async fn the_second_of_two_local_pushes_closing_a_cycle_is_refused(_cx: &mut TestAppContext) {
    let bench = bench();
    let queues = linked(&bench.writer);
    for title in ["one", "two"] {
        queues
            .push("fixes", text(title), None, Links::default(), "kim")
            .unwrap();
    }

    queues
        .push("fixes", text("a"), None, links(&["#1"], &["#2"]), "kim")
        .unwrap();
    let reason = refusal(
        queues
            .push(
                "fixes",
                text("b"),
                None,
                links(&["fixes#2"], &["#1"]),
                "kim",
            )
            .unwrap_err(),
    );
    assert!(
        reason.starts_with("fixes#4 must come after fixes#1"),
        "{reason}"
    );
    assert_eq!(items(&bench.writer).len(), 3);
}

#[gpui::test]
async fn links_while_the_setting_is_off_refuse_and_a_plain_push_is_unchanged(
    _cx: &mut TestAppContext,
) {
    let bench = bench();
    let queues = queues("p", &bench.writer, &book("p", FIXES)).with_tasks(Some(source()));

    let refused = queues
        .push("fixes", text("a"), None, links(&["t1"], &[]), "kim")
        .unwrap_err();
    assert_eq!(refused, PushRefused::Links(LINKS_OFF.to_string()));
    assert_eq!(refused.to_string(), "fix links are off (queues.links)");
    assert!(items(&bench.writer).is_empty());

    let item = queues
        .push("fixes", text("a"), None, Links::default(), "kim")
        .unwrap();
    assert!(item.before.is_empty() && item.after.is_empty());
    assert_eq!(
        queues
            .link("fixes#1", links(&[], &["t1"]), "kim")
            .unwrap_err(),
        PushRefused::Links(LINKS_OFF.to_string())
    );
    assert_eq!(items(&bench.writer), vec![item]);
}

#[gpui::test]
async fn unknown_and_foreign_references_refuse_with_their_text(_cx: &mut TestAppContext) {
    let bench = bench();
    let linked_queues = linked(&bench.writer);
    linked_queues
        .push("fixes", text("one"), None, Links::default(), "kim")
        .unwrap();

    let refuse = |before: &[&str]| {
        refusal(
            linked_queues
                .push("fixes", text("a"), None, links(before, &[]), "kim")
                .unwrap_err(),
        )
    };
    assert_eq!(refuse(&["#9"]), "`#9`: fixes has no item 9");
    assert_eq!(refuse(&["nope"]), "`nope` names no task or item");
    assert_eq!(
        refuse(&["builds#1"]),
        "`builds#1`: an item of fixes links only items of its own queue"
    );
    assert_eq!(items(&bench.writer).len(), 1);

    // With no graph open only items resolve.
    let no_graph = queues("p", &bench.writer, &book("p", FIXES)).with_links(true);
    let reason = refusal(
        no_graph
            .push("fixes", text("a"), None, links(&["t1"], &[]), "kim")
            .unwrap_err(),
    );
    assert_eq!(
        reason,
        "`t1`: no task graph is open here, so only items (like #3) can be linked"
    );
    let item = no_graph
        .push("fixes", text("a"), None, links(&["#1"], &[]), "kim")
        .unwrap();
    assert_eq!(item.before[0].name, "fixes#1");
}

#[test]
fn references_resolve_by_item_task_id_and_unique_slug() {
    let tasks = LinkTasks::with_slugs(
        Some(graph()),
        [
            ("52-graph-edits".to_string(), "t1".to_string()),
            ("docs".to_string(), "t2".to_string()),
            ("docs".to_string(), "t3".to_string()),
            ("gone".to_string(), "t9".to_string()),
        ],
    );
    let stamp = Stamp {
        by: "kim".to_string(),
        at: NOW.to_string(),
    };
    let mut one = Item {
        id: "item-1".to_string(),
        queue: "fixes".to_string(),
        seq: 1,
        fields: BTreeMap::new(),
        state: ItemState::Open,
        attempts: 0,
        claim: None,
        failures: Vec::new(),
        pushed: stamp.clone(),
        ended: None,
        unattended: None,
        refused: None,
        before: Vec::new(),
        after: Vec::new(),
        link_notes: Vec::new(),
    };
    let items = vec![one.clone(), {
        one.id = "item-3".to_string();
        one.seq = 3;
        one
    }];

    let (before, after) = resolve(
        &links(&["#1", "fixes#3", "#1"], &["52-graph-edits", "t2"]),
        "fixes",
        &items,
        &tasks,
        &stamp,
    )
    .unwrap();
    assert_eq!(
        linked_ids(&before),
        vec![
            (LinkKind::Item, "item-1".to_string()),
            (LinkKind::Item, "item-3".to_string())
        ],
        "each target once"
    );
    assert_eq!(
        before
            .iter()
            .map(|link| link.name.as_str())
            .collect::<Vec<_>>(),
        ["fixes#1", "fixes#3"]
    );
    assert_eq!(
        linked_ids(&after),
        vec![
            (LinkKind::Task, "t1".to_string()),
            (LinkKind::Task, "t2".to_string())
        ]
    );
    assert_eq!(after[0].name, "Build");
    assert!(after.iter().all(|link| link.added == stamp));

    let refuse = |reference: &str| {
        resolve(&links(&[reference], &[]), "fixes", &items, &tasks, &stamp).unwrap_err()
    };
    assert_eq!(refuse("docs"), "`docs` names 2 tasks; use a task id");
    assert_eq!(refuse("gone"), "`gone` names no task or item");
    assert_eq!(refuse("#2"), "`#2`: fixes has no item 2");
    assert_eq!(refuse("#x"), "`#x` names no item (like #3)");
}

#[gpui::test]
async fn link_adds_to_an_open_item_and_refuses_a_closed_one(_cx: &mut TestAppContext) {
    let bench = bench();
    let queues = linked(&bench.writer);
    for title in ["one", "two"] {
        queues
            .push("fixes", text(title), None, Links::default(), "kim")
            .unwrap();
    }

    let item = queues.link("fixes#1", links(&["t1"], &[]), "ana").unwrap();
    assert_eq!(item.before[0].added.by, "ana");
    // Links are only added: a second link keeps the first.
    let item = queues
        .link("fixes#1", links(&["t1"], &["#2"]), "ana")
        .unwrap();
    assert_eq!(item.before.len(), 1);
    assert_eq!(item.after[0].name, "fixes#2");
    assert_eq!(items(&bench.writer)[0], item);
    // Linked to itself.
    assert_eq!(
        refusal(
            queues
                .link("fixes#1", links(&["#1"], &[]), "ana")
                .unwrap_err()
        ),
        "fixes#1 cannot be linked to itself"
    );

    queues.close("fixes", 2, "ana", "not needed").unwrap();
    let before = items(&bench.writer);
    assert_eq!(
        refusal(
            queues
                .link("fixes#2", links(&["t1"], &[]), "ana")
                .unwrap_err()
        ),
        "fixes#2 is closed; only an open or claimed item takes links"
    );
    assert_eq!(
        items(&bench.writer),
        before,
        "a refused link writes nothing"
    );
}

#[gpui::test]
async fn link_own_finds_the_item_claimed_by_the_run(_cx: &mut TestAppContext) {
    let bench = bench();
    let queues = linked(&bench.writer);
    for title in ["one", "two"] {
        queues
            .push("fixes", text(title), None, Links::default(), "kim")
            .unwrap();
    }
    let mut claimed = items(&bench.writer)[1].clone();
    claimed.state = ItemState::Claimed;
    claimed.claim = Some(Claim {
        by: ClaimBy::Lane("build-1".to_string()),
        run: "run-7".to_string(),
        since: NOW.to_string(),
    });
    put(&bench.writer, &claimed);

    let item = queues
        .link_own("run-7", links(&["t1"], &[]), "run run-7")
        .unwrap();
    assert_eq!(item.seq, 2);
    assert_eq!(item.state, ItemState::Claimed);
    assert_eq!(
        linked_ids(&items(&bench.writer)[1].before),
        vec![(LinkKind::Task, "t1".to_string())]
    );
    assert_eq!(
        refusal(
            queues
                .link_own("run-8", links(&["t1"], &[]), "run run-8")
                .unwrap_err()
        ),
        "no queue item is claimed by run run-8"
    );
}

#[gpui::test]
async fn a_remote_push_with_links_is_one_swap_and_a_refused_one_writes_nothing(
    _cx: &mut TestAppContext,
) {
    let bench = bench();
    let remote = Arc::new(FakeRemote::default());
    let queues = linked(&bench.writer).with_remote(Some(store(&remote)));

    // First use: no record yet.
    let item = queues
        .push_shared("fixes", text("a"), None, links(&["t3"], &["t1"]), "kim")
        .await
        .unwrap();
    assert_eq!(remote.swaps(), 1, "the item and its links are one swap");
    assert!(item.before[0].started);
    assert_eq!(item.link_notes[0].text, "Docs had already started");
    assert_eq!(record(&remote).unwrap().items[0].item, item);

    let reason = refusal(
        queues
            .push_shared("fixes", text("b"), None, links(&["t1"], &["t1"]), "kim")
            .await
            .unwrap_err(),
    );
    assert_eq!(reason, "fixes#2 cannot come both before and after Build");
    assert_eq!(remote.swaps(), 1, "a refusal swaps nothing");
    let record = record(&remote).unwrap();
    assert_eq!((record.sequence, record.items.len()), (1, 1));
    assert!(
        items(&bench.writer).is_empty(),
        "nothing in the local store"
    );
}

// Transient failure: a swap that cannot reach the remote queues nothing and says why.
#[gpui::test]
async fn an_unreachable_remote_queues_nothing_and_says_why(_cx: &mut TestAppContext) {
    let bench = bench();
    let remote = Arc::new(FakeRemote::default());
    let queues = linked(&bench.writer).with_remote(Some(store(&remote)));
    queues
        .push_shared("fixes", text("a"), None, Links::default(), "kim")
        .await
        .unwrap();

    remote.set_unreachable(true);
    let refused = queues
        .push_shared("fixes", text("b"), None, links(&["#1"], &[]), "kim")
        .await
        .unwrap_err();
    let PushRefused::Store(why) = refused else {
        panic!("refused for another reason: {refused:?}");
    };
    assert!(why.contains("the remote did not answer"), "{why}");
    remote.set_unreachable(false);
    assert_eq!(record(&remote).unwrap().items.len(), 1);
}

// Concurrent callers on a remote: both pushes read the same version; the first swap wins and
// the second, lost, decides again on the new read and is refused, as the two would make a cycle.
#[gpui::test]
async fn of_two_remote_pushes_that_make_a_cycle_exactly_one_is_refused(cx: &mut TestAppContext) {
    let bench = bench();
    let remote = Arc::new(FakeRemote::default());
    let queues = Rc::new(linked(&bench.writer).with_remote(Some(store(&remote))));
    for title in ["one", "two"] {
        queues
            .push_shared("fixes", text(title), None, Links::default(), "kim")
            .await
            .unwrap();
    }

    // A comes before #1 and after #2; B after #1 and before #2. Either alone is fine.
    let open = remote.gate_next_swap(&cx.background_executor);
    let first = cx.foreground_executor().spawn({
        let queues = queues.clone();
        async move {
            queues
                .push_shared("fixes", text("a"), None, links(&["#1"], &["#2"]), "kim")
                .await
        }
    });
    cx.run_until_parked();
    let second = queues
        .push_shared("fixes", text("b"), None, links(&["#2"], &["#1"]), "kim")
        .await
        .unwrap();
    assert_eq!(second.seq, 3);
    open.send(()).unwrap();
    cx.run_until_parked();
    let reason = refusal(first.await.unwrap_err());

    assert!(reason.starts_with("fixes#4 must come after"), "{reason}");
    assert_eq!(remote.lost_swaps(), 1);
    let record = record(&remote).unwrap();
    assert_eq!(
        record
            .items
            .iter()
            .map(|remote| remote.item.seq)
            .collect::<Vec<_>>(),
        [1, 2, 3]
    );
}

#[gpui::test]
async fn remote_link_own_and_link_on_a_closed_item(_cx: &mut TestAppContext) {
    let bench = bench();
    let remote = Arc::new(FakeRemote::default());
    let shared = store(&remote);
    let queues = linked(&bench.writer).with_remote(Some(shared.clone()));
    for title in ["one", "two"] {
        queues
            .push_shared("fixes", text(title), None, Links::default(), "kim")
            .await
            .unwrap();
    }
    shared
        .take("fixes", ClaimBy::Lane("build-1".to_string()), "run-7")
        .await
        .unwrap()
        .unwrap();

    let swaps = remote.swaps();
    let item = queues
        .link_own_shared("run-7", links(&["t1"], &["#2"]), "run run-7")
        .await
        .unwrap();
    assert_eq!(remote.swaps(), swaps + 1, "one swap");
    assert_eq!(item.seq, 1);
    assert_eq!(record(&remote).unwrap().items[0].item, item);
    assert_eq!(
        refusal(
            queues
                .link_own_shared("run-8", links(&["t1"], &[]), "kim")
                .await
                .unwrap_err()
        ),
        "no queue item is claimed by run run-8"
    );

    let mut done = record(&remote).unwrap();
    done.items[1].item.state = ItemState::Done;
    remote.put(
        queue_key("fixes").unwrap(),
        &toml::to_string(&done).unwrap(),
    );
    assert_eq!(
        refusal(
            queues
                .link_shared("fixes#2", links(&["t1"], &[]), "kim")
                .await
                .unwrap_err()
        ),
        "fixes#2 is done; only an open or claimed item takes links"
    );
    assert_eq!(
        record(&remote).unwrap(),
        done,
        "a refused link writes nothing"
    );
}

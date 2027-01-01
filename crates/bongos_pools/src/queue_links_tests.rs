//! Pushes with links and `queue: link`, locally over a real state store and on a remote
//! authority kept in memory. The task facts come from pick graphs built by hand; nothing sleeps.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use bongos_lanes_model::{EdgeKind, PickEdge, PickGraph, PickTask, TaskId};
use bongos_pools_model::{
    Claim, ClaimBy, Item, ItemStanding, ItemState, LinkKind, LinkNote, QUEUES_NAMESPACE, Stamp,
};
use bongos_project_repo::StateWriter;
use bongos_project_repo_model::authority::RetryPolicy;
use gpui::TestAppContext;

use crate::lanes_tests::LaneBench;
use crate::queue_links::{
    LINKS_OFF, LinkTasks, Links, LinksReconciled, TasksSource, reconcile_local, reconcile_remote,
    resolve, trusted_graph,
};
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
        stopped: false,
        ..Default::default()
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
        scope: None,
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
        healing: None,
        areas: Vec::new(),
        paths: Vec::new(),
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

// The reconcile of the links with a new verified commit's task graph.

/// A graph of `tasks`, all at the top.
fn graph_of(tasks: Vec<PickTask>) -> Arc<PickGraph> {
    let top = tasks.iter().map(|task| task.id.clone()).collect();
    Arc::new(PickGraph::new(top, tasks))
}

fn tasks_of(graph: Arc<PickGraph>) -> LinkTasks {
    LinkTasks::with_slugs(Some(graph), [])
}

fn after_edge(target: &str) -> PickEdge {
    PickEdge {
        kind: EdgeKind::After,
        target: TaskId::new(target),
        unblock: String::new(),
        reached: false,
        progress: String::new(),
    }
}

fn fixes() -> Vec<String> {
    vec!["fixes".to_string()]
}

fn note_texts(item: &Item) -> Vec<&str> {
    item.link_notes
        .iter()
        .map(|note| note.text.as_str())
        .collect()
}

/// The watch of project `p`'s queues over `writer`, telling a person into the list it returns.
fn link_watch(
    writer: &Arc<StateWriter>,
) -> (
    crate::participant::QueueWatch,
    Rc<std::cell::RefCell<Vec<String>>>,
) {
    let told: Rc<std::cell::RefCell<Vec<String>>> = Rc::default();
    let watch = crate::participant::QueueWatch {
        project: "p".to_string(),
        writer: Arc::downgrade(writer),
        book: book("p", FIXES),
        claims: crate::queues::QueueClaims::default(),
        wake: Rc::new(|_: &str, _: &mut gpui::App| {}),
        pulls: None,
        engine: None,
        events: crate::queues::QueueEvents::default(),
        notices: Rc::new({
            let told = told.clone();
            move |_: &str, text: &str, _: &mut gpui::App| told.borrow_mut().push(text.to_string())
        }),
        booked: Rc::new(std::cell::Cell::new(true)),
    };
    (watch, told)
}

#[gpui::test]
async fn a_removed_task_drops_its_link_with_a_note_and_the_fix_becomes_pickable(
    _cx: &mut TestAppContext,
) {
    let bench = bench();
    let queues = linked(&bench.writer);
    queues
        .push("fixes", text("a"), None, links(&[], &["t1"]), "kim")
        .unwrap();
    let old = tasks_of(graph());
    let standing = |tasks: &LinkTasks| {
        let items = items(&bench.writer);
        bongos_pools_model::plan(&items, tasks).items[&items[0].id].clone()
    };
    assert!(matches!(standing(&old), ItemStanding::Waits(_)));

    let new = tasks_of(graph_of(vec![leaf("t3", "Docs", true)]));
    let reconciled = reconcile_local(&bench.writer, &fixes(), &new, NOW);

    let item = &items(&bench.writer)[0];
    assert_eq!(reconciled.changed, vec![item.id.clone()]);
    assert!(reconciled.notices.is_empty() && reconciled.failed.is_empty());
    assert!(item.after.is_empty(), "the entry is dropped");
    assert_eq!(
        item.link_notes,
        vec![LinkNote {
            text: "link to Build dropped: the task was removed".to_string(),
            at: NOW.to_string(),
        }]
    );
    assert_eq!(standing(&new), ItemStanding::Pickable);
}

#[gpui::test]
async fn a_goal_rename_updates_the_link_name_with_a_note(_cx: &mut TestAppContext) {
    let bench = bench();
    let queues = linked(&bench.writer);
    let pushed = queues
        .push("fixes", text("a"), None, links(&["t1"], &[]), "kim")
        .unwrap();

    let renamed = graph_of(vec![leaf("t1", "Build it", false)]);
    let reconciled = reconcile_local(&bench.writer, &fixes(), &tasks_of(renamed), NOW);

    let item = &items(&bench.writer)[0];
    assert_eq!(reconciled.changed.len(), 1);
    assert_eq!(item.before.len(), 1);
    assert_eq!(item.before[0].id, "t1", "the link keeps following its task");
    assert_eq!(item.before[0].name, "Build it");
    assert_eq!(item.before[0].added, pushed.before[0].added);
    assert_eq!(note_texts(item), ["link renamed: Build is now Build it"]);
}

// The participant's reconcile: a graph edit that makes a cycle drops the `before` entry closing
// it, with a note, and tells a person.
#[gpui::test]
async fn a_graph_edit_that_makes_a_cycle_drops_the_before_entry_and_notifies(
    cx: &mut TestAppContext,
) {
    let bench = bench();
    let queues = linked(&bench.writer);
    // After Docs and before Build: fine while Docs does not wait on Build.
    queues
        .push("fixes", text("a"), None, links(&["t1"], &["t3"]), "kim")
        .unwrap();
    let mut docs = leaf("t3", "Docs", true);
    docs.edges.push(after_edge("t1"));
    let edited = graph_of(vec![leaf("t1", "Build", false), docs]);
    let (watch, told) = link_watch(&bench.writer);

    cx.update(|cx| watch.reconcile_links_with(Some(edited), None, NOW.to_string(), cx))
        .await;

    let item = &items(&bench.writer)[0];
    assert!(item.before.is_empty(), "the before entry is dropped");
    assert_eq!(
        linked_ids(&item.after),
        vec![(LinkKind::Task, "t3".to_string())]
    );
    assert_eq!(
        note_texts(item),
        ["link to Build dropped: a graph edit made it a cycle"]
    );
    assert_eq!(
        *told.borrow(),
        ["fixes#1: link to Build dropped: a graph edit made it a cycle"]
    );
}

// Idempotent: a second reconcile with the same graph changes nothing and writes nothing.
#[gpui::test]
async fn reconciling_twice_changes_nothing_the_second_time(_cx: &mut TestAppContext) {
    let bench = bench();
    let queues = linked(&bench.writer);
    queues
        .push("fixes", text("a"), None, links(&["t2"], &["t1"]), "kim")
        .unwrap();
    let mut ship = leaf("t2", "Ship it", false);
    ship.edges.push(after_edge("t1"));
    let new = tasks_of(graph_of(vec![ship]));

    let first = reconcile_local(&bench.writer, &fixes(), &new, NOW);
    assert_eq!(first.changed.len(), 1);
    let after_first = items(&bench.writer);
    assert_eq!(
        note_texts(&after_first[0]),
        [
            "link renamed: Ship is now Ship it",
            "link to Build dropped: the task was removed"
        ]
    );
    let generation = bench.writer.generation().unwrap();

    let second = reconcile_local(&bench.writer, &fixes(), &new, NOW);
    assert_eq!(second, LinksReconciled::default());
    assert_eq!(bench.writer.generation().unwrap(), generation);
    assert_eq!(items(&bench.writer), after_first);
}

// First use: no item with links, and done items, are never written.
#[gpui::test]
async fn with_no_live_item_with_links_nothing_is_written(_cx: &mut TestAppContext) {
    let bench = bench();
    let queues = linked(&bench.writer);
    assert_eq!(
        reconcile_local(&bench.writer, &fixes(), &tasks_of(graph()), NOW),
        LinksReconciled::default(),
        "an empty queue"
    );
    queues
        .push("fixes", text("plain"), None, Links::default(), "kim")
        .unwrap();
    queues
        .push("fixes", text("a"), None, links(&["t1"], &[]), "kim")
        .unwrap();
    queues.close("fixes", 2, "kim", "not needed").unwrap();
    let before = items(&bench.writer);
    let generation = bench.writer.generation().unwrap();

    let gone = tasks_of(graph_of(vec![leaf("t3", "Docs", true)]));
    assert_eq!(
        reconcile_local(&bench.writer, &fixes(), &gone, NOW),
        LinksReconciled::default()
    );
    assert_eq!(bench.writer.generation().unwrap(), generation);
    assert_eq!(
        items(&bench.writer),
        before,
        "a closed item keeps its links"
    );

    // Remote: no record and a record without links swap nothing.
    let remote = Arc::new(FakeRemote::default());
    let shared = store(&remote);
    assert_eq!(
        reconcile_remote(&shared, &fixes(), &gone, NOW).await,
        LinksReconciled::default()
    );
    assert_eq!(remote.swaps(), 0);
    linked(&bench.writer)
        .with_remote(Some(shared.clone()))
        .push_shared("fixes", text("plain"), None, Links::default(), "kim")
        .await
        .unwrap();
    reconcile_remote(&shared, &fixes(), &gone, NOW).await;
    assert_eq!(remote.swaps(), 1);
    assert_eq!(record(&remote).unwrap().sequence, 1);
}

// Transient failure: no graph writes nothing; a swap that fails writes nothing and
// the next reconcile does it.
#[gpui::test]
async fn a_failed_graph_load_or_swap_writes_nothing_and_the_next_run_retries(
    cx: &mut TestAppContext,
) {
    let bench = bench();
    let queues = linked(&bench.writer);
    queues
        .push("fixes", text("a"), None, links(&[], &["t1"]), "kim")
        .unwrap();
    let before = items(&bench.writer);
    let generation = bench.writer.generation().unwrap();
    let (watch, told) = link_watch(&bench.writer);

    cx.update(|cx| watch.reconcile_links_with(None, None, NOW.to_string(), cx))
        .await;
    assert_eq!(bench.writer.generation().unwrap(), generation);
    assert_eq!(items(&bench.writer), before);

    let remote = Arc::new(FakeRemote::default());
    let shared = store(&remote);
    linked(&bench.writer)
        .with_remote(Some(shared.clone()))
        .push_shared("fixes", text("a"), None, links(&[], &["t1"]), "kim")
        .await
        .unwrap();
    let written = record(&remote).unwrap();
    let gone = graph_of(vec![leaf("t3", "Docs", true)]);
    remote.set_unreachable(true);
    let failed = reconcile_remote(&shared, &fixes(), &tasks_of(gone.clone()), NOW).await;
    assert!(failed.changed.is_empty());
    assert_eq!(failed.failed.len(), 1, "{failed:?}");
    remote.set_unreachable(false);
    assert_eq!(record(&remote).unwrap(), written);

    cx.update(|cx| watch.reconcile_links_with(Some(gone), Some(shared), NOW.to_string(), cx))
        .await;
    let record = record(&remote).unwrap();
    assert_eq!(record.sequence, written.sequence + 1, "one swap");
    assert!(record.items[0].item.after.is_empty());
    assert!(told.borrow().is_empty());
    assert_eq!(
        items(&bench.writer),
        before,
        "the local store is not the remote's"
    );
}

// Concurrent callers on a remote: both engines read the same version; the first swap wins and
// the second, lost, reads again and finds nothing left to change, so they agree.
#[gpui::test]
async fn a_remote_reconcile_by_two_engines_converges(cx: &mut TestAppContext) {
    let bench = bench();
    let remote = Arc::new(FakeRemote::default());
    let desk = store(&remote);
    let clock = Clock::new();
    let laptop = Arc::new(RemoteQueueStore::new(
        engine("laptop"),
        remote.clone(),
        Arc::new(move || clock.seconds()),
        RetryPolicy::default(),
        Arc::new(InstantWaiter),
        600,
    ));
    linked(&bench.writer)
        .with_remote(Some(desk.clone()))
        .push_shared("fixes", text("a"), None, links(&["t2"], &["t1"]), "kim")
        .await
        .unwrap();
    let mut ship = leaf("t2", "Ship it", false);
    ship.edges.push(after_edge("t1"));
    let new = tasks_of(graph_of(vec![ship]));
    let sequence = record(&remote).unwrap().sequence;

    let open = remote.gate_next_swap(&cx.background_executor);
    let first = cx.foreground_executor().spawn({
        let desk = desk.clone();
        let new = new.clone();
        async move { reconcile_remote(&desk, &fixes(), &new, NOW).await }
    });
    cx.run_until_parked();
    let second = reconcile_remote(&laptop, &fixes(), &new, NOW).await;
    assert_eq!(second.changed.len(), 1);
    let agreed = record(&remote).unwrap();
    open.send(()).unwrap();
    cx.run_until_parked();
    let first = first.await;

    assert_eq!(first, LinksReconciled::default(), "nothing left to change");
    assert_eq!(remote.lost_swaps(), 1);
    assert_eq!(agreed.sequence, sequence + 1, "one swap landed");
    assert_eq!(record(&remote).unwrap(), agreed);
    let item = &agreed.items[0].item;
    assert!(item.after.is_empty());
    assert_eq!(item.before[0].name, "Ship it");
    assert_eq!(
        note_texts(item),
        [
            "link renamed: Ship is now Ship it",
            "link to Build dropped: the task was removed"
        ]
    );
}

// The participant's reconcile end to end, over a real project repository.

const TOP: &str =
    "schema = 1\nid = \"top\"\ngoal = \"top\"\nkind = \"other\"\ncreated = 2026-01-01T10:00:00Z\n";

fn task_toml(id: &str, goal: &str) -> String {
    format!(
        "schema = 1\nid = \"{id}\"\ngoal = \"{goal}\"\nkind = \"other\"\ncreated = 2026-01-01T10:00:00Z\n"
    )
}

/// Writes `text` at `path` under the definitions of `repo`, commits it on master and answers the
/// new commit.
async fn commit_definition(
    repo: &bongos_project_repo::ProjectRepo,
    path: &str,
    text: &str,
) -> String {
    let repository = &repo.location().repository;
    std::fs::write(
        repository
            .join(bongos_project_repo_model::layout::DEFINITIONS_DIR)
            .join(path),
        text,
    )
    .unwrap();
    let git = bongos_project_repo::Git::locate().unwrap().isolated();
    git.commit_all(
        repository,
        "edit",
        &bongos_project_repo::Identity::default(),
    )
    .await
    .unwrap();
    git.rev_parse(repository, bongos_project_repo::MAIN_BRANCH)
        .await
        .unwrap()
}

/// A project repository `p` whose first commit has Build (`t1`) and Docs (`t3`), its state store
/// holding one `fixes` item that waits on Build, and the watch of its queues.
async fn linked_project(
    root: &std::path::Path,
) -> (
    bongos_project_repo::ProjectRepo,
    Arc<StateWriter>,
    crate::participant::QueueWatch,
    Rc<std::cell::RefCell<Vec<String>>>,
) {
    let build = task_toml("t1", "Build");
    let docs = task_toml("t3", "Docs");
    let repo = crate::test_support::project_with(
        root,
        &[
            ("task.toml", TOP),
            ("tasks/build/task.toml", &build),
            ("tasks/docs/task.toml", &docs),
        ],
    )
    .await;
    let writer = repo
        .state()
        .and_then(|state| state.writer())
        .unwrap()
        .clone();
    linked(&writer)
        .push("fixes", text("a"), None, links(&[], &["t1"]), "kim")
        .unwrap();
    let (watch, told) = link_watch(&writer);
    (repo, writer, watch, told)
}

fn links_setting(on: bool, cx: &mut TestAppContext) {
    use settings::Settings as _;
    cx.update(|cx| {
        if !cx.has_global::<settings::SettingsStore>() {
            let store = settings::SettingsStore::test(cx);
            cx.set_global(store);
            crate::QueuesSettings::register(cx);
        }
        crate::QueuesSettings::override_global(
            crate::QueuesSettings {
                fix_scope: false,
                max_attempts: 3,
                failures_kept: 5,
                links: on,
            },
            cx,
        );
    });
}

// With `queues.links` on, the graph is read from the repository at the new verified commit and
// a goal rename there renames the link; with it off nothing is read or written.
#[gpui::test]
async fn a_new_verified_commits_tree_reconciles_the_links_when_they_are_on(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let root = tempfile::TempDir::new().unwrap();
    let (repo, writer, watch, told) = linked_project(root.path()).await;
    let renamed =
        commit_definition(&repo, "tasks/build/task.toml", &task_toml("t1", "Build it")).await;
    let before = items(&writer);
    let generation = writer.generation().unwrap();

    cx.update(|cx| watch.reconcile_links(&repo, &renamed, cx))
        .await;
    links_setting(false, cx);
    cx.update(|cx| watch.reconcile_links(&repo, &renamed, cx))
        .await;
    assert_eq!(writer.generation().unwrap(), generation, "links are off");
    assert_eq!(items(&writer), before);

    links_setting(true, cx);
    cx.update(|cx| watch.reconcile_links(&repo, &renamed, cx))
        .await;
    let item = &items(&writer)[0];
    assert_eq!(
        linked_ids(&item.after),
        vec![(LinkKind::Task, "t1".to_string())]
    );
    assert_eq!(item.after[0].name, "Build it");
    assert_eq!(note_texts(item), ["link renamed: Build is now Build it"]);
    assert!(told.borrow().is_empty());
}

// A tree that cannot be trusted writes nothing: a commit whose Build `task.toml` does not parse
// (Build would look removed), and a commit the repository does not have.
#[gpui::test]
async fn an_untrusted_task_tree_writes_nothing(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = tempfile::TempDir::new().unwrap();
    let (repo, writer, watch, told) = linked_project(root.path()).await;
    links_setting(true, cx);
    let half = commit_definition(&repo, "tasks/build/task.toml", "schema = 1\nid = ").await;
    let before = items(&writer);
    let generation = writer.generation().unwrap();

    cx.update(|cx| watch.reconcile_links(&repo, &half, cx))
        .await;
    cx.update(|cx| watch.reconcile_links(&repo, &"0".repeat(40), cx))
        .await;

    assert_eq!(writer.generation().unwrap(), generation);
    assert_eq!(items(&writer), before);
    assert!(told.borrow().is_empty());
}

// The graph is trusted only when every task of the project parsed: a task with no parse, or a
// `task.toml` that failed to parse again (its last good parse is stale), refuses the graph.
#[gpui::test]
async fn a_task_that_did_not_parse_makes_the_graph_untrusted(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = tempfile::TempDir::new().unwrap();
    let (repo, _writer, _watch, _told) = linked_project(root.path()).await;
    let commit = repo.verified_commit().unwrap().unwrap();
    let tree = repo
        .load_work_tree_at(&bongos_project_repo::TreeRef::Commit(commit))
        .await
        .unwrap();
    let live = bongos_lanes_model::LiveFacts::default();
    let graph = trusted_graph(&tree, "p", &live).unwrap();
    assert!(graph.task(&TaskId::new("t1")).is_some());

    let mut never = tree.clone();
    never.projects[0].task.children[0].file = None;
    assert!(
        trusted_graph(&never, "p", &live)
            .unwrap_err()
            .contains("never parsed")
    );

    let mut stale = tree.clone();
    let child = &mut stale.projects[0].task.children[1];
    child.errors.push(bongos_work_model::store::FileError {
        path: child.dir.join("task.toml"),
        line: Some(2),
        reason: "expected a value".to_string(),
    });
    assert!(
        trusted_graph(&stale, "p", &live)
            .unwrap_err()
            .contains("did not parse")
    );

    // A bad `artifacts.toml` leaves the definition whole.
    let mut artifacts = tree.clone();
    let child = &mut artifacts.projects[0].task.children[0];
    child.errors.push(bongos_work_model::store::FileError {
        path: child.dir.join("artifacts.toml"),
        line: None,
        reason: "expected a table".to_string(),
    });
    assert!(trusted_graph(&artifacts, "p", &live).is_ok());
    assert!(trusted_graph(&tree, "q", &live).is_err());
}

fn plain_item() -> Item {
    Item {
        scope: None,
        id: "item-1".to_string(),
        queue: "fixes".to_string(),
        seq: 1,
        fields: BTreeMap::new(),
        state: ItemState::Open,
        attempts: 0,
        claim: None,
        failures: Vec::new(),
        pushed: Stamp {
            by: "kim".to_string(),
            at: NOW.to_string(),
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
    }
}

#[test]
fn an_old_item_record_without_a_scope_note_reads_as_none() {
    let mut value = serde_json::to_value(plain_item()).unwrap();
    assert!(value.as_object_mut().unwrap().remove("scope").is_none());
    let read: Item = serde_json::from_value(value).unwrap();
    assert_eq!(read.scope, None);
}

#[test]
fn a_scope_note_round_trips_and_none_is_left_out() {
    use bongos_pools_model::scope::ScopeSource;
    let mut noted = plain_item();
    noted.scope = Some(ScopeSource::Derived {
        task: Some("t1".to_string()),
        areas_from: Some("Build".to_string()),
        paths_from: None,
    });
    let text = serde_json::to_string(&noted).unwrap();
    assert!(text.contains("\"scope\""));
    let back: Item = serde_json::from_str(&text).unwrap();
    assert_eq!(back, noted);
}

#[test]
fn a_fold_keeps_the_first_scope_note() {
    use bongos_pools_model::scope::ScopeSource;
    let mut item = plain_item();
    let given = Links {
        scope: Some(ScopeSource::Given),
        ..Links::default()
    };
    let unknown = Links {
        scope: Some(ScopeSource::Unknown {
            why: "no task".to_string(),
        }),
        ..Links::default()
    };
    unknown.scope_onto(&mut item);
    assert_eq!(item.scope, unknown.scope);
    given.scope_onto(&mut item);
    assert_eq!(item.scope, unknown.scope, "the first note stays");
    Links::default().scope_onto(&mut item);
    assert_eq!(item.scope, unknown.scope, "no note leaves it alone");
}

// A lane pass never waits on the remote: a take or a settle in flight leaves the host's main
// thread free, so a status read answers while it is pending.

/// Ends the test's process if the test is still running after a generous bound: a pass blocked
/// on the remote parks the test thread for good instead of failing. Dropped at the test's end.
struct HangGuard(#[allow(dead_code)] std::sync::mpsc::Sender<()>);

fn hang_guard(test: &'static str) -> HangGuard {
    let (done, ended) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
            ended.recv_timeout(std::time::Duration::from_secs(120))
        {
            eprintln!("{test}: the test thread is blocked on the remote");
            std::process::exit(1);
        }
    });
    HangGuard(done)
}

/// Registers this engine's queue pulls of project `p` over `remote`, links on or off.
fn remote_pulls(
    remote: &Arc<FakeRemote>,
    links: bool,
    cx: &mut TestAppContext,
) -> Arc<crate::queues::QueuePulls> {
    let remotes = crate::queues::RemoteQueues::default();
    remotes.set("p", Some(store(remote)));
    let pulls = Arc::new(
        crate::queues::QueuePulls::new(book("p", FIXES), crate::queues_tests::clock())
            .with_remotes(remotes),
    );
    pulls.set_links(links);
    cx.update(|cx| bongos_lanes::PickExtensions::register(pulls.clone(), cx));
    pulls
}

fn status_answers(bench: &LaneBench) -> usize {
    bench
        .lanes
        .status()
        .expect("the status answers")
        .lanes
        .len()
}

fn holders(remote: &FakeRemote) -> Vec<Option<String>> {
    record(remote)
        .map(|record| {
            record
                .items
                .iter()
                .map(|item| item.holder.as_ref().map(ToString::to_string))
                .collect()
        })
        .unwrap_or_default()
}

// An idle lane whose take reads a slow queue: the pass returns while the read is held.
#[gpui::test]
async fn an_idle_lanes_pass_does_not_wait_on_a_held_queue_read(cx: &mut TestAppContext) {
    let _guard = hang_guard("an_idle_lanes_pass_does_not_wait_on_a_held_queue_read");
    let bench = bench();
    let remote = Arc::new(FakeRemote::default());
    remote_pulls(&remote, true, cx);
    let started = bench.start(cx).await;
    let dispatcher = started.dispatcher.clone().unwrap();
    let reads = remote.reads_of(&queue_key("fixes").unwrap());

    let open = remote.gate_next_read_of(queue_key("fixes").unwrap(), &cx.background_executor);
    crate::queue_ends_tests::pick_now(&dispatcher, cx);

    assert_eq!(
        status_answers(&bench),
        1,
        "the status answers while the read is held"
    );
    open.send(()).unwrap();
    cx.run_until_parked();
    assert!(remote.reads_of(&queue_key("fixes").unwrap()) > reads);
    assert!(bench.lane(1).job.is_none(), "nothing to take");
}

// One item whose take swaps slowly: the status answers while the take is in flight, and once it
// lands the lane holds the item and starts its job.
#[gpui::test]
async fn a_held_take_swap_leaves_the_status_answering_and_lands_once(cx: &mut TestAppContext) {
    let _guard = hang_guard("a_held_take_swap_leaves_the_status_answering_and_lands_once");
    let bench = bench();
    let remote = Arc::new(FakeRemote::default());
    remote_pulls(&remote, true, cx);
    let started = bench.start(cx).await;
    let dispatcher = started.dispatcher.clone().unwrap();
    store(&remote)
        .enqueue("fixes", "id-1", text("crates/a::b"), "kim")
        .await
        .unwrap();
    let open = remote.gate_next_swap(&cx.background_executor);
    crate::queue_ends_tests::pick_now(&dispatcher, cx);

    assert_eq!(
        status_answers(&bench),
        1,
        "the status answers while the take is held"
    );
    assert!(
        bench.engine.requests().is_empty(),
        "no job before the take lands"
    );
    open.send(()).unwrap();
    cx.run_until_parked();

    assert_eq!(holders(&remote), [Some("desk".to_string())]);
    assert_eq!(bench.engine.requests().len(), 1, "one job");
    let local = items(&bench.writer);
    assert_eq!(local.len(), 1);
    assert_eq!(local[0].state, ItemState::Claimed);
    assert_eq!(
        local[0].claim.as_ref().unwrap().run,
        crate::queue_ends_tests::job_run(&bench, 1)
    );
}

// Two free lanes and one item, the first take's swap held: the other lane's take wins and the
// held one takes nothing, so exactly one lane holds the item.
#[gpui::test]
async fn two_lanes_taking_at_once_never_both_claim_the_item(cx: &mut TestAppContext) {
    let _guard = hang_guard("two_lanes_taking_at_once_never_both_claim_the_item");
    let bench = LaneBench::new("p", &pulls_table(2, "before_picker", ""), &[]);
    let remote = Arc::new(FakeRemote::default());
    remote_pulls(&remote, false, cx);
    store(&remote)
        .enqueue("fixes", "id-1", text("crates/a::b"), "kim")
        .await
        .unwrap();
    let open = remote.gate_next_swap(&cx.background_executor);

    let task = cx.update(|cx| {
        bench.lanes.start(
            bongos_lanes::StartLanes {
                bound: None,
                max_jobs: None,
                unattended: None,
                only_kind: None,
                by: bongos_lanes_model::Author::Person("kim".to_string()),
            },
            cx,
        )
    });
    let _started = task.await.unwrap();
    cx.run_until_parked();
    assert_eq!(
        status_answers(&bench),
        2,
        "the status answers while a take is held"
    );
    open.send(()).unwrap();
    cx.run_until_parked();

    assert_eq!(holders(&remote), [Some("desk".to_string())]);
    assert_eq!(bench.engine.requests().len(), 1, "one job");
    let jobs = [bench.lane(1).job.is_some(), bench.lane(2).job.is_some()];
    assert_eq!(jobs.iter().filter(|job| **job).count(), 1, "{jobs:?}");
    assert_eq!(crate::queues_tests::claimed(&bench.writer).len(), 1);
}

// A job's end settles its item on the remote without waiting on the swap in the lanes'
// transaction; the settle lands once the swap goes through.
#[gpui::test]
async fn a_jobs_end_does_not_wait_on_a_held_settle_swap(cx: &mut TestAppContext) {
    let _guard = hang_guard("a_jobs_end_does_not_wait_on_a_held_settle_swap");
    let bench = bench();
    let remote = Arc::new(FakeRemote::default());
    remote_pulls(&remote, false, cx);
    store(&remote)
        .enqueue("fixes", "id-1", text("crates/a::b"), "kim")
        .await
        .unwrap();
    let _started = bench.start(cx).await;
    let run = crate::queue_ends_tests::job_run(&bench, 1);
    assert_eq!(holders(&remote), [Some("desk".to_string())]);

    let open = remote.gate_next_swap(&cx.background_executor);
    cx.update(|cx| {
        bench
            .engine
            .set(&run, bongos_workflow::RunStatus::Succeeded, cx)
    });
    cx.run_until_parked();

    assert_eq!(
        status_answers(&bench),
        1,
        "the status answers while the settle is held"
    );
    open.send(()).unwrap();
    cx.run_until_parked();
    let record = record(&remote).unwrap();
    assert_eq!(record.items[0].holder, None);
    assert_eq!(record.items[0].item.state, ItemState::Done);
    assert_eq!(items(&bench.writer)[0].state, ItemState::Done);
}

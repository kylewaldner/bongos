//! Queue items: pushes into a real state store, and claims in feature 48's picks over its
//! dispatcher with the fake host and run engine of the lane tests. The clock is the test's;
//! nothing sleeps.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use anyhow::bail;
use bongos_lanes::{
    ExtensionPick, LaneTarget, PickContext, PickExtension as _, PickExtensions, StartLanes,
    with_pick_context,
};
use bongos_lanes_model::{
    AssignedWork, Author, LaneId, LaneState, PickGraph, PickTask, parse_accepting,
};
use bongos_pools_model::{
    ClaimBy, Item, ItemState, QUEUES_NAMESPACE, QueueDecl, Stamp, item_key, parse_queues, seq_key,
};
use bongos_project_repo::{LiveSource as _, StateEvent, StateWriter};
use bongos_workflow::{StartRequest, StartSubject};
use bongos_workflow_model::{InputValue, UnattendedChoice, UnattendedSource};
use gpui::TestAppContext;

use crate::LANE_TABLE_KEYS;
use crate::lanes_tests::LaneBench;
use crate::queues::{
    Clock, PushRefused, QUEUE_WORK, QueueBook, QueueClaims, QueuePulls, Queues, QueuesParts,
    read_items,
};

pub(crate) const NOW: &str = "2026-03-01T10:00:00Z";

/// `fixes`: a text field `test` and an optional task, which the items run on.
pub(crate) const FIXES: &str = "schema = 1\n[[queue]]\nname = \"fixes\"\nitem = { test = { type = \"text\" }, task = { type = \"task\", optional = true } }\ntask_field = \"task\"\n";

pub(crate) fn clock() -> Clock {
    Arc::new(|| NOW.to_string())
}

pub(crate) fn book(project: &str, text: &str) -> QueueBook {
    let book = QueueBook::default();
    book.set_text(project, text);
    book
}

/// `count` build lanes pulling `fixes` with `priority`, running workflow `fix` with the item's
/// `test` as its `failing` input; `extra` is added to the entry.
pub(crate) fn pulls_table(count: u32, priority: &str, extra: &str) -> String {
    format!(
        "schema = 1\n[[kind]]\nname = \"build\"\ncount = {count}\npulls = [{{ queue = \"fixes\", priority = \"{priority}\", workflow = \"fix\", inputs = {{ failing = \"item.test\" }}{extra} }}]\n"
    )
}

pub(crate) fn fields(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(name, text)| (name.to_string(), text.to_string()))
        .collect()
}

pub(crate) fn queues(project: &str, writer: &Arc<StateWriter>, book: &QueueBook) -> Queues {
    Queues::new(QueuesParts {
        project: project.to_string(),
        writer: writer.clone(),
        book: book.clone(),
        secret_patterns: vec!["token=[a-z]+".to_string()],
        item_scrub: None,
        now: clock(),
    })
}

pub(crate) fn items(writer: &StateWriter) -> Vec<Item> {
    writer
        .read(|read| read_items(&read.kv(QUEUES_NAMESPACE), "fixes"))
        .unwrap()
}

/// Writes an item straight into the store, as a push of an earlier commit would have left it.
pub(crate) fn put_item(writer: &StateWriter, seq: u64, pairs: &[(&str, &str)]) {
    let item = Item {
        scope: None,
        id: format!("item-{seq}"),
        queue: "fixes".to_string(),
        seq,
        fields: fields(pairs),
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
    };
    writer
        .transact(|tx| {
            tx.kv(QUEUES_NAMESPACE)
                .put(&item_key("fixes", seq), toml::Value::try_from(&item)?)
        })
        .unwrap();
}

fn register(cx: &mut TestAppContext, book: &QueueBook) {
    let pulls = Arc::new(QueuePulls::new(book.clone(), clock()));
    cx.update(|cx| PickExtensions::register(pulls, cx));
}

/// The job starts of queue items, in order.
pub(crate) fn item_jobs(bench: &LaneBench) -> Vec<StartRequest> {
    bench
        .engine
        .requests()
        .into_iter()
        .filter(|request| request.workflow.as_deref() == Some("fix"))
        .collect()
}

pub(crate) fn claimed(writer: &StateWriter) -> Vec<(u64, String, String)> {
    items(writer)
        .into_iter()
        .filter(|item| item.state == ItemState::Claimed)
        .map(|item| {
            let claim = item.claim.unwrap();
            let ClaimBy::Lane(lane) = claim.by else {
                panic!("claimed by a trigger");
            };
            (item.seq, lane, claim.run)
        })
        .collect()
}

// PRD 9: a push appears in the store at once, as one write naming the `queues` namespace, and
// is no landing and makes no working copy.
#[gpui::test]
async fn a_push_is_in_the_store_at_once_and_makes_no_working_copy(_cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let queues = queues("p", &bench.writer, &book);
    let mut events = bench.writer.subscribe();

    let item = queues
        .push(
            "fixes",
            fields(&[("test", "crates/a::b"), ("task", "top")]),
            Some(false),
            crate::queue_links::Links::default(),
            "kim",
        )
        .unwrap();

    assert_eq!(item.seq, 1);
    assert_eq!(item.state, ItemState::Open);
    assert_eq!(item.pushed.at, NOW);
    assert_eq!(item.unattended, Some(false));
    assert_eq!(items(&bench.writer), vec![item]);
    let Ok(StateEvent::Changed { namespaces, .. }) = events.try_recv() else {
        panic!("the push sent no event");
    };
    assert_eq!(namespaces, vec![QUEUES_NAMESPACE.to_string()]);
    assert!(events.try_recv().is_err(), "one write, one event");
    assert!(
        bench
            .writer
            .read(|read| read.landings())
            .unwrap()
            .is_empty()
    );
    assert!(
        !bench.root().join("project/working-copies").exists(),
        "a push makes no working copy"
    );

    let second = queues
        .push(
            "fixes",
            fields(&[("test", "c")]),
            None,
            crate::queue_links::Links::default(),
            "a script",
        )
        .unwrap();
    assert_eq!(second.seq, 2);
    assert_eq!(
        items(&bench.writer)
            .iter()
            .map(|item| item.seq)
            .collect::<Vec<_>>(),
        [1, 2]
    );
}

#[gpui::test]
async fn a_refused_push_writes_nothing(_cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let queues = queues("p", &bench.writer, &book);
    let generation = bench.writer.generation().unwrap();

    let refused = |pairs: &[(&str, &str)], queue: &str| {
        queues
            .push(
                queue,
                fields(pairs),
                None,
                crate::queue_links::Links::default(),
                "kim",
            )
            .unwrap_err()
    };
    assert_eq!(
        refused(&[("test", "a")], "nope"),
        PushRefused::NoQueue("nope".to_string())
    );
    assert_eq!(
        refused(&[], "fixes"),
        PushRefused::Fields("queue `fixes`: item field `test` is required".to_string())
    );
    assert!(matches!(
        refused(&[("test", "a"), ("task", "no-such-task")], "fixes"),
        PushRefused::Fields(_)
    ));
    let secret = refused(&[("test", "see token=abc")], "fixes");
    assert_eq!(
        secret,
        PushRefused::Secret {
            field: "test".to_string()
        }
    );
    assert!(secret.to_string().starts_with("item fields hold no secret"));

    assert_eq!(bench.writer.generation().unwrap(), generation);
    assert!(items(&bench.writer).is_empty());
    let seq = bench
        .writer
        .read(|read| read.kv(QUEUES_NAMESPACE).get(&seq_key("fixes")))
        .unwrap();
    assert_eq!(seq, None);
}

#[gpui::test]
async fn concurrent_pushes_each_get_their_own_place(_cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let queues = queues("p", &bench.writer, &book);
    std::thread::scope(|scope| {
        for pusher in 0..4 {
            let queues = &queues;
            scope.spawn(move || {
                for n in 0..5 {
                    let test = format!("pusher {pusher} test {n}");
                    queues
                        .push(
                            "fixes",
                            fields(&[("test", &test)]),
                            None,
                            crate::queue_links::Links::default(),
                            "a script",
                        )
                        .unwrap();
                }
            });
        }
    });
    let pushed = items(&bench.writer);
    assert_eq!(
        pushed.iter().map(|item| item.seq).collect::<Vec<_>>(),
        (1..=20).collect::<Vec<u64>>()
    );
    let tests: BTreeSet<&String> = pushed.iter().map(|item| &item.fields["test"]).collect();
    assert_eq!(tests.len(), 20);
}

// PRD 10: a `before_picker` item is taken before a ready leaf, claimed with the run id of the
// job, whose inputs come from the item; the lane's owner record is left alone.
#[gpui::test]
async fn a_before_picker_item_is_taken_before_a_ready_leaf(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &["a"]);
    let book = book("p", FIXES);
    register(cx, &book);
    queues("p", &bench.writer, &book)
        .push(
            "fixes",
            fields(&[("test", "crates/a::b")]),
            None,
            crate::queue_links::Links::default(),
            "kim",
        )
        .unwrap();

    let _started = bench.start(cx).await;

    let jobs = item_jobs(&bench);
    assert_eq!(jobs.len(), 1);
    assert_eq!(
        bench.engine.job_tasks(),
        [""],
        "the leaf waits behind the item"
    );
    let job = &jobs[0];
    assert!(matches!(job.subject, StartSubject::Project { .. }));
    assert_eq!(
        job.overrides.get("failing"),
        Some(&InputValue::Text("crates/a::b".to_string()))
    );
    let lane = bench.lane(1);
    let record = lane.job.unwrap();
    assert_eq!(record.extension.as_deref(), Some(QUEUE_WORK));
    assert_eq!(job.run_id.as_ref(), Some(&record.run_id));
    assert_eq!(
        claimed(&bench.writer),
        vec![(1, "build-1".to_string(), record.run_id)]
    );
    let item = &items(&bench.writer)[0];
    assert_eq!(item.claim.as_ref().unwrap().since, NOW);
    assert!(
        bench.state().owners.is_empty(),
        "no owner record is written"
    );
}

// PRD 10: an `after_picker` item is taken only when the picker has nothing for the lane.
#[gpui::test]
async fn an_after_picker_item_waits_until_the_picker_has_nothing(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "after_picker", ""), &["a"]);
    let book = book("p", FIXES);
    register(cx, &book);
    queues("p", &bench.writer, &book)
        .push(
            "fixes",
            fields(&[("test", "t")]),
            None,
            crate::queue_links::Links::default(),
            "kim",
        )
        .unwrap();

    let _started = bench.start(cx).await;
    assert_eq!(bench.engine.job_tasks(), ["a"]);
    assert!(item_jobs(&bench).is_empty());
    assert_eq!(items(&bench.writer)[0].state, ItemState::Open);

    bench.finish("a", cx);
    assert_eq!(item_jobs(&bench).len(), 1);
    assert_eq!(claimed(&bench.writer).len(), 1);
}

// First use: a lane kind with no `pulls` entry, or no eligible open item, passes to the picker.
#[gpui::test]
async fn with_no_pulls_or_no_item_the_picker_decides(cx: &mut TestAppContext) {
    let plain = "schema = 1\n[[kind]]\nname = \"build\"\ncount = 1\n";
    let bench = LaneBench::new("p", plain, &["a"]);
    let book = book("p", FIXES);
    register(cx, &book);
    put_item(&bench.writer, 1, &[("test", "t")]);
    let _started = bench.start(cx).await;
    assert_eq!(bench.engine.job_tasks(), ["a"]);
    assert!(claimed(&bench.writer).is_empty());

    let empty = LaneBench::new("q", &pulls_table(1, "before_picker", ""), &["a"]);
    book.set_text("q", FIXES);
    let _started = empty.start(cx).await;
    assert_eq!(empty.engine.job_tasks(), ["a"]);
}

// PRD 13: two lanes free in one pass with one item: exactly one claims it.
#[gpui::test]
async fn two_free_lanes_and_one_item_make_one_claim(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(2, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    register(cx, &book);
    put_item(&bench.writer, 1, &[("test", "t")]);

    let _started = bench.start(cx).await;

    assert_eq!(item_jobs(&bench).len(), 1);
    let claims = claimed(&bench.writer);
    assert_eq!(claims.len(), 1);
    let holders: Vec<String> = bench
        .state()
        .lanes
        .values()
        .filter(|lane| lane.job.is_some())
        .map(|lane| lane.id().to_string())
        .collect();
    assert_eq!(holders, vec![claims[0].1.clone()]);
}

// The entry's workflow has room under its instances, counted in the pick's transaction: with
// one instance of `fix`, two lanes and two items make one claim.
#[gpui::test]
async fn an_item_waits_for_room_under_its_workflows_instances(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(2, "before_picker", ""), &[]);
    bench
        .engine
        .limits
        .borrow_mut()
        .insert("fix".to_string(), 1);
    let book = book("p", FIXES);
    register(cx, &book);
    put_item(&bench.writer, 1, &[("test", "t")]);
    put_item(&bench.writer, 2, &[("test", "u")]);

    let _started = bench.start(cx).await;

    let claims = claimed(&bench.writer);
    assert_eq!(claims.iter().map(|claim| claim.0).collect::<Vec<_>>(), [1]);
    assert_eq!(items(&bench.writer)[1].state, ItemState::Open);
}

// An item is taken only when its task is in master and no lane job or other claim is on it.
#[gpui::test]
async fn an_item_on_a_busy_or_missing_task_is_not_taken(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(2, "before_picker", ""), &["a"]);
    let book = book("p", FIXES);
    register(cx, &book);
    let started = bench.start(cx).await;
    // The first lane took leaf `a` before any item was pushed.
    assert_eq!(bench.engine.job_tasks(), ["a"]);

    put_item(&bench.writer, 1, &[("test", "t"), ("task", "gone")]);
    put_item(&bench.writer, 2, &[("test", "t"), ("task", "a")]);
    let dispatcher = started.dispatcher.unwrap();
    cx.update(|cx| dispatcher.pick_now(cx));
    cx.run_until_parked();
    assert!(claimed(&bench.writer).is_empty(), "a lane job is on task a");

    bench.finish("a", cx);
    let claims = claimed(&bench.writer);
    assert_eq!(claims.iter().map(|claim| claim.0).collect::<Vec<_>>(), [2]);
    let jobs = item_jobs(&bench);
    assert_eq!(jobs.len(), 1);
    assert!(
        matches!(&jobs[0].subject, StartSubject::Task { id, .. } if id == "a"),
        "the item's job runs on its task"
    );

    // A second item on the same task waits while the first is claimed.
    put_item(&bench.writer, 3, &[("test", "u"), ("task", "a")]);
    cx.update(|cx| dispatcher.pick_now(cx));
    cx.run_until_parked();
    assert_eq!(claimed(&bench.writer).len(), 1);
}

// A stopped lane takes no item.
#[gpui::test]
async fn a_stopped_lane_claims_nothing(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    register(cx, &book);
    let started = bench.start(cx).await;
    cx.update(|cx| {
        bench
            .lanes
            .stop(LaneTarget::All, Author::Person("kim".to_string()), cx)
            .unwrap()
    });
    cx.run_until_parked();
    put_item(&bench.writer, 1, &[("test", "t")]);
    cx.update(|cx| started.dispatcher.clone().unwrap().pick_now(cx));
    cx.run_until_parked();
    assert!(claimed(&bench.writer).is_empty());
    assert_eq!(bench.lane(1).state, LaneState::Stopped);
}

// Several projects: each lane takes items of its own project only.
#[gpui::test]
async fn lanes_take_items_of_their_own_project(cx: &mut TestAppContext) {
    let first = LaneBench::new("p1", &pulls_table(1, "before_picker", ""), &[]);
    let second = LaneBench::new("p2", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p1", FIXES);
    book.set_text("p2", FIXES);
    register(cx, &book);
    queues("p1", &first.writer, &book)
        .push(
            "fixes",
            fields(&[("test", "t")]),
            None,
            crate::queue_links::Links::default(),
            "kim",
        )
        .unwrap();

    let _first = first.start(cx).await;
    let _second = second.start(cx).await;

    assert_eq!(claimed(&first.writer).len(), 1);
    assert!(claimed(&second.writer).is_empty());
    assert!(item_jobs(&second).is_empty());
}

// The unattended choice, first that states it: the start's override, the item, the pulls entry,
// the queue, the lane kind, then the project, recorded with its source.
#[gpui::test]
async fn the_unattended_choice_follows_start_item_pulls_queue_kind_project(
    cx: &mut TestAppContext,
) {
    let queue_unattended = |value: &str| format!("{FIXES}unattended = {value}\n");
    struct Case {
        start: Option<bool>,
        item: Option<bool>,
        pulls: &'static str,
        queue: String,
        kind: &'static str,
        expected: UnattendedChoice,
    }
    let choice = |value, source| UnattendedChoice { value, source };
    let cases = [
        Case {
            start: Some(true),
            item: Some(false),
            pulls: ", unattended = false",
            queue: queue_unattended("false"),
            kind: "unattended = false\n",
            expected: choice(true, UnattendedSource::Start),
        },
        Case {
            start: None,
            item: Some(false),
            pulls: ", unattended = true",
            queue: queue_unattended("true"),
            kind: "unattended = true\n",
            expected: choice(false, UnattendedSource::Queue),
        },
        Case {
            start: None,
            item: None,
            pulls: ", unattended = false",
            queue: queue_unattended("true"),
            kind: "unattended = true\n",
            expected: choice(false, UnattendedSource::Queue),
        },
        Case {
            start: None,
            item: None,
            pulls: "",
            queue: queue_unattended("false"),
            kind: "unattended = true\n",
            expected: choice(false, UnattendedSource::Queue),
        },
        Case {
            start: None,
            item: None,
            pulls: "",
            queue: FIXES.to_string(),
            kind: "unattended = false\n",
            expected: choice(false, UnattendedSource::Lane),
        },
        Case {
            start: None,
            item: None,
            pulls: "",
            queue: FIXES.to_string(),
            kind: "",
            expected: choice(true, UnattendedSource::Project),
        },
    ];
    let book = QueueBook::default();
    register(cx, &book);
    for (index, case) in cases.iter().enumerate() {
        let project = format!("p{index}");
        let table = format!(
            "schema = 1\n[[kind]]\nname = \"build\"\ncount = 1\n{}pulls = [{{ queue = \"fixes\", priority = \"before_picker\", workflow = \"fix\"{} }}]\n",
            case.kind, case.pulls
        );
        let bench = LaneBench::new(&project, &table, &[]);
        book.set_text(&project, &case.queue);
        queues(&project, &bench.writer, &book)
            .push(
                "fixes",
                fields(&[("test", "t")]),
                case.item,
                crate::queue_links::Links::default(),
                "kim",
            )
            .unwrap();
        let request = StartLanes {
            bound: None,
            max_jobs: None,
            unattended: case.start,
            only_kind: None,
            by: Author::Person("kim".to_string()),
        };
        let starting = cx.update(|cx| bench.lanes.start(request, cx));
        let _started = starting.await.unwrap();
        cx.run_until_parked();
        let jobs = item_jobs(&bench);
        assert_eq!(jobs.len(), 1, "case {index}");
        assert_eq!(jobs[0].unattended, Some(case.expected), "case {index}");
    }
}

// While an item is claimed its task is started for the landings, and not once it is open again.
#[gpui::test]
async fn a_claimed_items_task_is_started_while_the_claim_lasts(cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &["a"]);
    let book = book("p", FIXES);
    register(cx, &book);
    put_item(&bench.writer, 1, &[("test", "t"), ("task", "a")]);
    let claims = QueueClaims::default();
    let source = claims.source();
    let refresh = || {
        bench
            .writer
            .read(|read| claims.refresh("p", read, &book))
            .unwrap()
    };
    refresh();
    assert!(!source.started("a"));

    let _started = bench.start(cx).await;
    refresh();
    assert_eq!(claimed(&bench.writer).len(), 1);
    assert!(source.started("a"));
    assert!(!source.started("b"));
    assert!(source.held("a").is_none(), "a claim is no move's hold");

    // The claim ends (the next step settles job ends; here the item is reopened by hand).
    put_item(&bench.writer, 1, &[("test", "t"), ("task", "a")]);
    refresh();
    assert!(!source.started("a"));
    claims.forget("p");
}

/// SplitMix64, seeded, so every run checks the same orderings.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// The namespace the property test keeps its stand-in lane records in.
const LANE_RECORDS: &str = "test-lanes";

// PRD 13, property: lanes freeing together over any ordering, with some of their transactions
// failing after the pick (a crash before the commit), never claim one item twice, and every
// claim committed with its lane's record or not at all.
#[gpui::test]
async fn lanes_in_any_order_never_claim_one_item_twice(_cx: &mut TestAppContext) {
    let decls: Vec<QueueDecl> = parse_queues(FIXES).unwrap().decls;
    let table =
        Arc::new(parse_accepting(&pulls_table(5, "before_picker", ""), &LANE_TABLE_KEYS).unwrap());
    for seed in 0..150 {
        let mut rng = Rng(seed);
        let bench = LaneBench::new("p", &pulls_table(5, "before_picker", ""), &[]);
        let book = QueueBook::default();
        book.set("p", decls.clone());
        let pulls = QueuePulls::new(book, clock());
        let item_count = rng.below(4);
        for seq in 1..=item_count {
            put_item(&bench.writer, seq, &[("test", "t")]);
        }
        let lane_count = 2 + rng.below(4) as u32;
        let mut order: Vec<u32> = (1..=lane_count).collect();
        for at in (1..order.len()).rev() {
            order.swap(at, rng.below(at as u64 + 1) as usize);
        }
        let context = PickContext {
            project: "p".to_string(),
            table: table.clone(),
            graph: Arc::new(PickGraph::new(Vec::new(), Vec::<PickTask>::new())),
            commit: Some("c1".to_string()),
        };
        let mut committed = Vec::new();
        // Each lane asks once in the order drawn; a lane whose transaction failed asks once
        // more after all the others.
        let mut asks: Vec<(u32, bool)> = order
            .iter()
            .map(|index| (*index, rng.below(3) == 0))
            .collect();
        let retries: Vec<(u32, bool)> = asks
            .iter()
            .filter(|(_, crash)| *crash)
            .map(|(index, _)| (*index, false))
            .collect();
        asks.extend(retries);
        for (index, crash) in asks {
            let lane = LaneId::new("build", index);
            let outcome = with_pick_context(context.clone(), || {
                bench.writer.transact(|tx| {
                    let pick = pulls.before_pick(tx, &lane);
                    if let ExtensionPick::Assign(assignment) = &pick {
                        let run = assignment.run_id.clone().unwrap();
                        tx.kv(LANE_RECORDS)
                            .put(&lane.to_string(), toml::Value::String(run))?;
                    }
                    if crash {
                        bail!("the host died before the commit");
                    }
                    Ok(pick)
                })
            });
            match outcome {
                Ok(ExtensionPick::Assign(assignment)) => {
                    let AssignedWork::Extension { kind, payload, .. } = &assignment.work else {
                        panic!("a queue job is extension work");
                    };
                    assert_eq!(kind, QUEUE_WORK);
                    committed.push((
                        payload["seq"].as_u64().unwrap(),
                        lane.to_string(),
                        assignment.run_id.clone().unwrap(),
                    ));
                }
                Ok(_) => {}
                Err(error) => assert!(crash, "seed {seed}: {error:#}"),
            }
        }
        let mut claims = claimed(&bench.writer);
        claims.sort();
        committed.sort();
        assert_eq!(claims, committed, "seed {seed}");
        let seqs: BTreeSet<u64> = claims.iter().map(|claim| claim.0).collect();
        assert_eq!(
            seqs.len(),
            claims.len(),
            "seed {seed}: an item claimed twice"
        );
        assert_eq!(
            claims.len() as u64,
            item_count.min(u64::from(lane_count)),
            "seed {seed}"
        );
        let records: BTreeMap<String, String> = bench
            .writer
            .read(|read| read.kv(LANE_RECORDS).scan(""))
            .unwrap()
            .into_iter()
            .map(|(lane, run)| (lane, run.as_str().unwrap().to_string()))
            .collect();
        let expected: BTreeMap<String, String> = claims
            .iter()
            .map(|(_, lane, run)| (lane.clone(), run.clone()))
            .collect();
        assert_eq!(
            records, expected,
            "seed {seed}: a claim without its lane record"
        );
        let open = items(&bench.writer)
            .iter()
            .filter(|item| item.state == ItemState::Open && item.claim.is_none())
            .count() as u64;
        assert_eq!(open + claims.len() as u64, item_count, "seed {seed}");
    }
}

/// `fixes` with a `signature` field that pushes de-duplicate on.
const DEDUPE_FIXES: &str = "schema = 1\n[[queue]]\nname = \"fixes\"\nitem = { test = { type = \"text\" }, signature = { type = \"text\" }, run = { type = \"text\", optional = true } }\ndedupe = \"signature\"\n";

fn push_signed(queues: &Queues, signature: &str, run: &str) -> crate::queues::Pushed {
    queues
        .push_folding(
            "fixes",
            fields(&[("test", "a::b"), ("signature", signature), ("run", run)]),
            None,
            crate::queue_links::Links::default(),
            "kim",
        )
        .unwrap()
}

fn last_seq(writer: &StateWriter) -> Option<toml::Value> {
    writer
        .read(|read| read.kv(QUEUES_NAMESPACE).get(&seq_key("fixes")))
        .unwrap()
}

// A second push with the same signature folds into the first item, as one write in one
// transaction: the item's count is 2, no second item is written and the sequence stays.
#[gpui::test]
async fn a_second_push_with_the_same_signature_folds_into_one_item(_cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", DEDUPE_FIXES);
    let queues = queues("p", &bench.writer, &book);

    let first = push_signed(&queues, "sig-1", "run-1");
    assert!(!first.folded);
    assert_eq!(first.item.seq, 1);
    assert_eq!(first.item.healing.as_ref().unwrap().count, 1);
    let seq_before = last_seq(&bench.writer);

    let mut events = bench.writer.subscribe();
    let second = push_signed(&queues, "sig-1", "run-2");
    assert!(second.folded);
    assert_eq!(second.item.seq, 1);
    assert_eq!(second.item.id, first.item.id);
    let healing = second.item.healing.clone().unwrap();
    assert_eq!(healing.count, 2);
    assert_eq!(
        healing
            .stops
            .iter()
            .map(|stop| stop.run.as_str())
            .collect::<Vec<_>>(),
        ["run-1", "run-2"]
    );
    assert_eq!(items(&bench.writer), vec![second.item]);
    assert_eq!(
        last_seq(&bench.writer),
        seq_before,
        "a fold bumps no sequence"
    );
    assert!(events.try_recv().is_ok(), "the fold is one write");
    assert!(events.try_recv().is_err(), "and no second one");
}

#[gpui::test]
async fn a_push_with_another_signature_adds_a_second_item(_cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", DEDUPE_FIXES);
    let queues = queues("p", &bench.writer, &book);

    push_signed(&queues, "sig-1", "run-1");
    let other = push_signed(&queues, "sig-2", "run-2");
    assert!(!other.folded);
    assert_eq!(other.item.seq, 2);
    assert_eq!(items(&bench.writer).len(), 2);
}

#[gpui::test]
async fn a_fold_onto_an_exhausted_item_keeps_it_exhausted(_cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", DEDUPE_FIXES);
    let queues = queues("p", &bench.writer, &book);
    let mut first = push_signed(&queues, "sig-1", "run-1").item;
    first.state = ItemState::Exhausted;
    first.attempts = 3;
    bench
        .writer
        .transact(|tx| crate::queues::put_item(tx, &first))
        .unwrap();

    let second = push_signed(&queues, "sig-1", "run-2");
    assert!(second.folded);
    assert_eq!(second.item.state, ItemState::Exhausted);
    assert_eq!(second.item.attempts, 3);
    assert_eq!(second.item.healing.as_ref().unwrap().count, 2);
    assert_eq!(items(&bench.writer), vec![second.item]);
}

// A closed item is no target: the push adds a new item.
#[gpui::test]
async fn a_push_after_the_item_ended_adds_a_new_item(_cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", DEDUPE_FIXES);
    let queues = queues("p", &bench.writer, &book);
    push_signed(&queues, "sig-1", "run-1");
    queues.close("fixes", 1, "kim", "done by hand").unwrap();

    let again = push_signed(&queues, "sig-1", "run-2");
    assert!(!again.folded);
    assert_eq!(again.item.seq, 2);
}

// The links of a folded push are checked against the item folded into and join it.
#[gpui::test]
async fn the_links_of_a_folded_push_join_the_item(_cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", DEDUPE_FIXES);
    let queues = queues("p", &bench.writer, &book).with_links(true);
    push_signed(&queues, "sig-1", "run-1");
    let other = push_signed(&queues, "sig-2", "run-2").item;

    let links = crate::queue_links::Links {
        before: Vec::new(),
        after: vec!["fixes#2".to_string()],
        stopped: false,
        ..Default::default()
    };
    let folded = queues
        .push_folding(
            "fixes",
            fields(&[("test", "a::b"), ("signature", "sig-1")]),
            None,
            links,
            "kim",
        )
        .unwrap();
    assert!(folded.folded);
    assert_eq!(folded.item.seq, 1);
    assert_eq!(
        folded
            .item
            .after
            .iter()
            .map(|link| link.id.as_str())
            .collect::<Vec<_>>(),
        [other.id.as_str()]
    );
    assert_eq!(items(&bench.writer).len(), 2);
}

fn push_signed_linked(
    queues: &Queues,
    signature: &str,
    before: &[&str],
    after: &[&str],
) -> Result<crate::queues::Pushed, crate::queues::PushRefused> {
    let links = crate::queue_links::Links {
        before: before.iter().map(|link| link.to_string()).collect(),
        after: after.iter().map(|link| link.to_string()).collect(),
        stopped: false,
        ..Default::default()
    };
    queues.push_folding(
        "fixes",
        fields(&[("test", "a::b"), ("signature", signature)]),
        None,
        links,
        "kim",
    )
}

// A folded push's links are judged on the item folded into: a link to that item itself refuses,
// and nothing is written.
#[gpui::test]
async fn a_folded_push_linking_its_target_is_refused(_cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", DEDUPE_FIXES);
    let queues = queues("p", &bench.writer, &book).with_links(true);
    push_signed(&queues, "sig-1", "run-1");
    let before = items(&bench.writer);

    let refused = push_signed_linked(&queues, "sig-1", &[], &["fixes#1"]).unwrap_err();
    assert!(
        matches!(&refused, crate::queues::PushRefused::Links(reason) if reason.contains("itself")),
        "{refused:?}"
    );
    assert_eq!(items(&bench.writer), before, "nothing was written");
}

// A folded push whose links close a cycle through the item folded into is refused.
#[gpui::test]
async fn a_folded_push_closing_a_cycle_is_refused(_cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", DEDUPE_FIXES);
    let queues = queues("p", &bench.writer, &book).with_links(true);
    push_signed(&queues, "sig-1", "run-1");
    // Item 2 is done before item 1 starts.
    push_signed_linked(&queues, "sig-2", &["fixes#1"], &[]).unwrap();
    let before = items(&bench.writer);

    // Item 1 done before item 2 would close the cycle.
    let refused = push_signed_linked(&queues, "sig-1", &["fixes#2"], &[]).unwrap_err();
    assert!(
        matches!(refused, crate::queues::PushRefused::Links(_)),
        "{refused:?}"
    );
    assert_eq!(items(&bench.writer), before, "nothing was written");
}

// An exhausted item takes no links, so a folded push with links onto one is refused.
#[gpui::test]
async fn a_folded_push_with_links_onto_an_exhausted_item_is_refused(_cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", DEDUPE_FIXES);
    let queues = queues("p", &bench.writer, &book).with_links(true);
    let mut first = push_signed(&queues, "sig-1", "run-1").item;
    push_signed(&queues, "sig-2", "run-2");
    first.state = ItemState::Exhausted;
    bench
        .writer
        .transact(|tx| crate::queues::put_item(tx, &first))
        .unwrap();
    let before = items(&bench.writer);

    let refused = push_signed_linked(&queues, "sig-1", &[], &["fixes#2"]).unwrap_err();
    assert!(
        matches!(refused, crate::queues::PushRefused::Links(_)),
        "{refused:?}"
    );
    assert_eq!(items(&bench.writer), before, "nothing was written");
}

// A queue that declares no dedupe pushes a new item every time, with no healing record.
#[gpui::test]
async fn a_queue_without_dedupe_pushes_every_time(_cx: &mut TestAppContext) {
    let bench = LaneBench::new("p", &pulls_table(1, "before_picker", ""), &[]);
    let book = book("p", FIXES);
    let queues = queues("p", &bench.writer, &book);
    for seq in 1..=2 {
        let pushed = queues
            .push_folding(
                "fixes",
                fields(&[("test", "same")]),
                None,
                crate::queue_links::Links::default(),
                "kim",
            )
            .unwrap();
        assert!(!pushed.folded);
        assert_eq!(pushed.item.seq, seq);
        assert_eq!(pushed.item.healing, None);
    }
    assert_eq!(items(&bench.writer).len(), 2);
}

/// `fixes` de-duplicating on `signature`, with two attempts at an item.
const TWO_ATTEMPT_FIXES: &str = "schema = 1\n[[queue]]\nname = \"fixes\"\nitem = { test = { type = \"text\" }, signature = { type = \"text\" }, run = { type = \"text\", optional = true } }\ndedupe = \"signature\"\nmax_attempts = 2\n";

/// Item `seq` of `fixes`, written straight into the store in `state` with `attempts`; a done or
/// closed item has its end.
fn set_item(writer: &StateWriter, seq: u64, state: ItemState, attempts: u32) -> Item {
    let mut item = items(writer)
        .into_iter()
        .find(|item| item.seq == seq)
        .unwrap();
    item.state = state;
    item.attempts = attempts;
    item.ended =
        matches!(state, ItemState::Done | ItemState::Closed).then(|| bongos_pools_model::Ended {
            by: "queues".to_string(),
            at: NOW.to_string(),
            why: "run r-1 succeeded".to_string(),
        });
    writer
        .transact(|tx| crate::queues::put_item(tx, &item))
        .unwrap();
    item
}

// Reopening a done item counts exactly one attempt and records the failure (`why`, `by`), in one
// write: the item is open again with no end.
#[gpui::test]
async fn reopen_counted_counts_one_attempt_and_records_the_failure(_cx: &mut TestAppContext) {
    let bench = crate::queue_links_tests::bench();
    let book = book("p", DEDUPE_FIXES);
    let queues = queues("p", &bench.writer, &book);
    push_signed(&queues, "sig-1", "run-1");
    set_item(&bench.writer, 1, ItemState::Done, 1);

    let mut events = bench.writer.subscribe();
    let reopened = queues
        .reopen_counted("fixes", 1, "flaked again", "checks-flaky")
        .await
        .unwrap();

    assert_eq!(reopened.state, ItemState::Open);
    assert_eq!(reopened.attempts, 2);
    assert_eq!(reopened.ended, None);
    assert_eq!(
        reopened.failures,
        vec![bongos_pools_model::Failure {
            attempt: 2,
            run: "checks-flaky".to_string(),
            reason: "flaked again".to_string(),
            at: NOW.to_string(),
        }]
    );
    assert_eq!(items(&bench.writer), vec![reopened]);
    assert!(events.try_recv().is_ok(), "the reopen is one write");
    assert!(events.try_recv().is_err(), "and no second one");
    assert!(
        crate::queues::take_exhausted_notices(&bench.writer)
            .unwrap()
            .is_empty()
    );
}

// The reopen whose attempt reaches the queue's `max_attempts` exhausts the item, and its
// exhaustion notice is owed.
#[gpui::test]
async fn reopen_counted_on_the_last_attempt_exhausts_with_the_notice_owed(
    _cx: &mut TestAppContext,
) {
    let bench = crate::queue_links_tests::bench();
    let book = book("p", TWO_ATTEMPT_FIXES);
    let queues = queues("p", &bench.writer, &book);
    push_signed(&queues, "sig-1", "run-1");
    set_item(&bench.writer, 1, ItemState::Done, 1);

    let exhausted = queues
        .reopen_counted("fixes", 1, "flaked again", "checks-flaky")
        .await
        .unwrap();

    assert_eq!(exhausted.state, ItemState::Exhausted);
    assert_eq!(exhausted.attempts, 2);
    let ended = exhausted.ended.clone().unwrap();
    assert_eq!(
        (ended.by.as_str(), ended.at.as_str(), ended.why.as_str()),
        ("checks-flaky", NOW, "attempt 2 of 2 failed")
    );
    assert_eq!(exhausted.failures.len(), 1);
    assert_eq!(items(&bench.writer), vec![exhausted]);
    assert_eq!(
        crate::queues::take_exhausted_notices(&bench.writer).unwrap(),
        vec![crate::queues::ExhaustedNotice {
            queue: "fixes".to_string(),
            item: 1,
            holds: Vec::new(),
        }]
    );
}

// An item that is not done (open, claimed, exhausted, closed) is refused and left as it is; a
// missing item is refused naming it.
#[gpui::test]
async fn reopen_counted_refuses_an_item_that_is_not_done(_cx: &mut TestAppContext) {
    let bench = crate::queue_links_tests::bench();
    let book = book("p", DEDUPE_FIXES);
    let queues = queues("p", &bench.writer, &book);
    let states = [
        ItemState::Open,
        ItemState::Claimed,
        ItemState::Exhausted,
        ItemState::Closed,
    ];
    for (index, state) in states.into_iter().enumerate() {
        push_signed(&queues, &format!("sig-{index}"), "run-1");
        set_item(&bench.writer, index as u64 + 1, state, 1);
    }
    let before = items(&bench.writer);

    for (index, state) in states.into_iter().enumerate() {
        let error = queues
            .reopen_counted("fixes", index as u64 + 1, "flaked again", "checks-flaky")
            .await
            .unwrap_err();
        let refused = error
            .downcast_ref::<crate::queues::NotDone>()
            .unwrap_or_else(|| panic!("{state:?}: {error:#}"));
        assert_eq!(refused.state, state);
    }
    let error = queues
        .reopen_counted("fixes", 9, "flaked again", "checks-flaky")
        .await
        .unwrap_err();
    assert!(error.downcast_ref::<crate::queues::NotDone>().is_none());
    assert_eq!(format!("{error:#}"), "queue fixes has no item 9");

    assert_eq!(items(&bench.writer), before, "nothing changed");
}

// Two reopens of one done item count one attempt: the second finds it open and is refused.
#[gpui::test]
async fn two_reopens_of_one_done_item_count_one_attempt(_cx: &mut TestAppContext) {
    let bench = crate::queue_links_tests::bench();
    let book = book("p", DEDUPE_FIXES);
    let desk = queues("p", &bench.writer, &book);
    let laptop = queues("p", &bench.writer, &book);
    push_signed(&desk, "sig-1", "run-1");
    set_item(&bench.writer, 1, ItemState::Done, 0);

    let (first, second) = futures::join!(
        desk.reopen_counted("fixes", 1, "flaked on the desk", "desk"),
        laptop.reopen_counted("fixes", 1, "flaked on the laptop", "laptop"),
    );

    let reopened = first.unwrap();
    let refused = second.unwrap_err();
    assert_eq!(
        refused
            .downcast_ref::<crate::queues::NotDone>()
            .map(|refused| refused.state),
        Some(ItemState::Open)
    );
    assert_eq!(reopened.attempts, 1);
    let stored = items(&bench.writer);
    assert_eq!(stored, vec![reopened]);
    assert_eq!(stored[0].failures.len(), 1, "one failure recorded");
}

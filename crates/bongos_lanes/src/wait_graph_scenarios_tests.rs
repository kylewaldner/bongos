//! The wait graph scenarios of a project with two lanes and two tasks that share the area
//! `editor`: a deadlock through the area rule and the leaves that can never run. Pure: the facts
//! come from the lanes' mapping and the verdicts from the classifier, at a time the test names.

use bongos_lanes_model::{
    Author, JobRecord, LaneId, LaneRecord, LaneState, LanesState, OwnerRecord, OwnerState,
    PickGraph, PickTask, RunSubject, TaskId, WaitReason, Waiting, parse,
};
use bongos_wait_graph::{arrival_line, explain};
use bongos_wait_graph_model::{
    ChainEnd, Edge, EdgeKind, Facts, GraphSnapshot, ItemRef, Mode, Target, WaitArrival, classify,
};

use crate::wait_graph_source::{WaitContext, facts_from};

const NOW: i64 = 1_000_000;

fn id(text: &str) -> TaskId {
    TaskId::new(text)
}

fn task(id: &str) -> ItemRef {
    ItemRef::Task(id.to_string())
}

fn table() -> bongos_lanes_model::LaneTable {
    parse("schema = 1\n[[kind]]\nname = \"build\"\ncount = 2\n").unwrap()
}

fn named(mut task: PickTask, name: &str, area: bool) -> PickTask {
    task.name = name.to_string();
    if area {
        task.areas = vec!["editor".to_string()];
    }
    task
}

/// Modal minibuffer (T1, leaf t1a) and Strip picker (T2, leaf t2a), both in area `editor`.
fn graph() -> PickGraph {
    PickGraph::new(
        vec![id("T1"), id("T2")],
        vec![
            named(PickTask::group("T1", &["t1a"]), "Modal minibuffer", false),
            named(PickTask::group("T2", &["t2a"]), "Strip picker", false),
            named(PickTask::leaf("t1a"), "Modal minibuffer step 2", true),
            named(PickTask::leaf("t2a"), "Strip picker step 1", true),
        ],
    )
}

/// Modal minibuffer's parked step is halted on lane build-2.
fn halted_on_build_2() -> LanesState {
    let lane = LaneId::new("build", 2);
    let mut record = LaneRecord::new(&lane, LaneState::Halted);
    record.job = Some(JobRecord {
        run_id: "run-modal".to_string(),
        subject: RunSubject::Task(id("t1a")),
        workflow: "w".to_string(),
        started: "t0".to_string(),
        definition_commit: None,
        extension: None,
    });
    let mut state = LanesState::default();
    state.lanes.insert(lane.clone(), record);
    state.owners.insert(
        id("T1"),
        OwnerRecord {
            lane: Some(lane),
            state: OwnerState::Halted,
            since: "t0".to_string(),
            by: Author::System,
            reason: Some("tests failed".to_string()),
            prepared_commit: None,
            refreshed: false,
        },
    );
    state
}

fn facts_of_lanes(graph: &PickGraph, state: &LanesState, waiting: &[Waiting]) -> Facts {
    let table = table();
    let ctx = WaitContext {
        graph,
        state,
        table: &table,
        lanes: ["build-1".to_string(), "build-2".to_string()]
            .into_iter()
            .collect(),
    };
    facts_from(waiting, &ctx)
}

/// The deadlock: Strip picker step 1 waits for area `editor`, held by Modal minibuffer, whose
/// step needs Strip picker, and Modal's run waits for you.
fn deadlock_facts() -> Facts {
    let waiting = [
        Waiting {
            task: id("t2a"),
            reason: WaitReason::Area {
                tag: "editor".to_string(),
                with: id("T1"),
                where_: "build-2".to_string(),
            },
        },
        Waiting {
            task: id("t1a"),
            reason: WaitReason::Dependency {
                on: id("T2"),
                progress: String::new(),
            },
        },
    ];
    let mut facts = facts_of_lanes(&graph(), &halted_on_build_2(), &waiting);
    facts.edges.push(Edge {
        from: ItemRef::Run("run-modal".to_string()),
        to: Target::Person {
            what: "resume the halted run".to_string(),
        },
        kind: EdgeKind::Question,
        mode: Mode::All,
        why: "halted".to_string(),
    });
    facts
}

fn verdict(snapshot: &GraphSnapshot, item: &ItemRef) -> WaitArrival {
    snapshot
        .get(item)
        .expect("the item is classified")
        .arrival
        .clone()
}

#[test]
fn a_deadlock_through_the_area_rule_cannot_arrive_and_explains_its_cycle() {
    let snapshot = classify(&deadlock_facts(), NOW, None);
    let strip = task("t2a");
    assert!(matches!(
        verdict(&snapshot, &strip),
        WaitArrival::CannotArrive { .. }
    ));
    let chain = &snapshot.get(&strip).unwrap().chain;
    let text = chain.text();
    assert!(
        text.starts_with("Strip picker step 1 waits for area"),
        "{text}"
    );
    assert!(
        text.contains("area `editor`, held by Modal minibuffer"),
        "{text}"
    );
    assert!(text.contains("Modal minibuffer"), "{text}");
    assert!(
        matches!(chain.end, ChainEnd::Cycle { .. }),
        "{:?}",
        chain.end
    );

    let explained = explain(Some(&snapshot), "task:t2a", NOW).text;
    assert!(explained.contains("Arrival: cannot arrive"), "{explained}");
    assert!(
        explained.contains("Ends at: a cycle back to"),
        "{explained}"
    );
    assert!(explained.contains("Ways to break the cycle"), "{explained}");
}

#[test]
fn the_cycle_alert_lists_only_the_commands_that_really_break_it() {
    let snapshot = classify(&deadlock_facts(), NOW, None);
    assert_eq!(snapshot.cycles.len(), 1, "{:?}", snapshot.cycles);
    let breakers = &snapshot.cycles[0].breakers;
    assert!(
        breakers
            .iter()
            .any(|line| line.starts_with("`task: drop` on Modal minibuffer")),
        "{breakers:?}"
    );
    assert!(
        breakers
            .iter()
            .any(|line| line.starts_with("an `[[exempt]]` entry for area `editor`")),
        "{breakers:?}"
    );
    let adopt: Vec<_> = breakers
        .iter()
        .filter(|line| line.starts_with("`lanes: adopt`"))
        .collect();
    assert!(!adopt.is_empty(), "{breakers:?}");
    // `lanes: adopt` is offered only as a rerun that leaves the row cannot arrive until it ends.
    for line in adopt {
        assert!(line.contains("reruns the holder"), "{line}");
        assert!(line.contains("stays cannot arrive"), "{line}");
    }
    for other in breakers {
        assert!(
            other.starts_with("`task: drop`")
                || other.starts_with("an `[[exempt]]`")
                || other.starts_with("`lanes: adopt`"),
            "{other}"
        );
    }
}

#[test]
fn dropping_the_holder_returns_the_rows_to_will_arrive() {
    let before = classify(&deadlock_facts(), NOW, None);
    assert!(matches!(
        verdict(&before, &task("t2a")),
        WaitArrival::CannotArrive { .. }
    ));

    // `task: drop` on Modal minibuffer: it leaves the graph and the lane record.
    let after_graph = PickGraph::new(
        vec![id("T2")],
        vec![
            named(PickTask::group("T2", &["t2a"]), "Strip picker", false),
            named(PickTask::leaf("t2a"), "Strip picker step 1", true),
        ],
    );
    let facts = facts_of_lanes(&after_graph, &LanesState::default(), &[]);
    let after = classify(&facts, NOW + 1, Some(&before));
    assert!(after.cycles.is_empty(), "{:?}", after.cycles);
    for item in [task("t2a"), task("T2")] {
        assert!(
            matches!(verdict(&after, &item), WaitArrival::WillArrive { .. }),
            "{item:?}"
        );
    }
}

#[test]
fn a_leaf_pinned_to_a_lane_outside_the_table_cannot_arrive() {
    let waiting = [Waiting {
        task: id("t2a"),
        reason: WaitReason::PinNotRunning {
            to: "build-9".to_string(),
        },
    }];
    let facts = facts_of_lanes(&graph(), &LanesState::default(), &waiting);
    let snapshot = classify(&facts, NOW, None);
    let arrival = verdict(&snapshot, &task("t2a"));
    assert_eq!(
        arrival_line(&arrival, &snapshot, NOW),
        "cannot arrive: pinned to build-9, which is not in the lane table (as of 0 s ago)"
    );
}

#[test]
fn a_leaf_with_no_dispatch_rule_cannot_arrive() {
    let waiting = [Waiting {
        task: id("t2a"),
        reason: WaitReason::NoWorkflow,
    }];
    let facts = facts_of_lanes(&graph(), &LanesState::default(), &waiting);
    let snapshot = classify(&facts, NOW, None);
    let arrival = verdict(&snapshot, &task("t2a"));
    assert_eq!(
        arrival_line(&arrival, &snapshot, NOW),
        "cannot arrive: no dispatch rule or todo workflow (as of 0 s ago)"
    );
}

#[test]
fn a_leaf_pinned_to_a_lane_in_the_table_needs_you_not_cannot_arrive() {
    let waiting = [Waiting {
        task: id("t2a"),
        reason: WaitReason::PinNotRunning {
            to: "build-2".to_string(),
        },
    }];
    let facts = facts_of_lanes(&graph(), &LanesState::default(), &waiting);
    let snapshot = classify(&facts, NOW, None);
    assert!(matches!(
        verdict(&snapshot, &task("t2a")),
        WaitArrival::NeedsYou { .. }
    ));
}

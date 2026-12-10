//! The area-order exemption: a unit in flight whose task depends on a later unit's task lets that
//! task's prerequisites in, and nothing else.

use crate::graph::*;
use crate::picker::*;
use crate::state::*;
use crate::table::{LaneTable, parse};

fn id(text: &str) -> TaskId {
    TaskId::new(text)
}

fn lane(index: u32) -> LaneId {
    LaneId::new("build", index)
}

fn builds(count: u32) -> LaneTable {
    parse(&format!(
        "schema = 1\n[[kind]]\nname = \"build\"\ncount = {count}\n"
    ))
    .unwrap()
}

fn leaf(name: &str) -> PickTask {
    let mut task = PickTask::leaf(name);
    task.open_todo = Some(OpenTodo {
        index: 0,
        name: "implement".to_string(),
        workflow: Some("w".to_string()),
    });
    task
}

fn done(name: &str) -> PickTask {
    let mut task = leaf(name);
    task.state = TaskState::Done;
    task
}

fn editor(mut task: PickTask, name: &str) -> PickTask {
    task.areas = vec!["editor".to_string()];
    task.name = name.to_string();
    task
}

fn edge(kind: EdgeKind, target: &str, reached: bool) -> PickEdge {
    PickEdge {
        kind,
        target: id(target),
        unblock: "merged".to_string(),
        reached,
        progress: if reached {
            String::new()
        } else {
            "ready; needs merged".to_string()
        },
    }
}

/// T1 "Modal minibuffer": a1, a2 done, a3 ("step 5") depends on b1. T2: `t2` leaves, b1 first.
/// T3: c1. All tagged `editor`; T1 first in order.
fn graph(t2: Vec<PickTask>, reached: bool) -> PickGraph {
    let mut a3 = leaf("a3");
    a3.name = "step 5".to_string();
    a3.depends_on.push(edge(EdgeKind::DependsOn, "b1", reached));
    let names: Vec<String> = t2.iter().map(|task| task.id.0.clone()).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut tasks = vec![
        editor(
            PickTask::group("T1", &["a1", "a2", "a3"]),
            "Modal minibuffer",
        ),
        done("a1"),
        done("a2"),
        a3,
        editor(PickTask::group("T2", &names), "Minibuffer history"),
        editor(PickTask::group("T3", &["c1"]), "Command palette"),
        leaf("c1"),
    ];
    tasks.extend(t2);
    PickGraph::new(vec![id("T1"), id("T2"), id("T3")], tasks)
}

fn open_graph() -> PickGraph {
    graph(vec![leaf("b1"), leaf("b2")], false)
}

fn owners(list: &[(&str, OwnerState, u32)]) -> LanesState {
    let mut state = LanesState::default();
    for (task, owner_state, on) in list {
        state.owners.insert(
            id(task),
            OwnerRecord {
                lane: Some(lane(*on)),
                state: *owner_state,
                since: "t0".to_string(),
                by: Author::System,
                reason: None,
                prepared_commit: None,
                refreshed: false,
            },
        );
    }
    state
}

fn t1(owner_state: OwnerState) -> LanesState {
    owners(&[("T1", owner_state, 1)])
}

fn exemption(target: &str) -> AreaExemption {
    AreaExemption {
        tag: "editor".to_string(),
        in_flight: id("T1"),
        dependent: id("a3"),
        target: id(target),
    }
}

fn area(with: &str, where_: &str) -> WaitReason {
    WaitReason::Area {
        tag: "editor".to_string(),
        with: id(with),
        where_: where_.to_string(),
    }
}

fn pick_on(graph: &PickGraph, state: &LanesState, table: &LaneTable, on: u32) -> PickOutcome {
    pick(graph, state, table, &lane(on), &PickOptions::default())
}

#[track_caller]
fn assigned(outcome: &PickOutcome) -> (&str, &[AreaExemption]) {
    match outcome {
        PickOutcome::Assign(Assignment {
            work: AssignedWork::Leaf { task, .. },
            exemptions,
            ..
        }) => (task.0.as_str(), exemptions),
        other => panic!("expected a leaf, got {other:?}"),
    }
}

#[track_caller]
fn reasons(outcome: &PickOutcome) -> Vec<(String, WaitReason)> {
    match outcome {
        PickOutcome::Nothing { reasons, .. } => reasons
            .iter()
            .map(|waiting| (waiting.task.0.clone(), waiting.reason.clone()))
            .collect(),
        other => panic!("expected nothing, got {other:?}"),
    }
}

fn dependency() -> WaitReason {
    WaitReason::Dependency {
        on: id("b1"),
        progress: "ready; needs merged".to_string(),
    }
}

#[test]
fn a_task_the_in_flight_unit_depends_on_is_let_into_its_area() {
    let graph = open_graph();
    let table = builds(2);
    for owner_state in [OwnerState::Active, OwnerState::Halted] {
        let state = t1(owner_state);
        let outcome = pick_on(&graph, &state, &table, 2);
        assert_eq!(
            assigned(&outcome),
            ("b1", &[exemption("b1")][..]),
            "{owner_state}"
        );
        assert_eq!(
            exemption("b1").text(&graph),
            "allowed in area `editor`: Modal minibuffer's step 5 waits for it"
        );
    }

    // T1's own lane: a3 waits on b1 while active, and the lane holds while halted.
    let own = pick_on(&graph, &t1(OwnerState::Active), &table, 1);
    assert_eq!(reasons(&own), vec![("a3".to_string(), dependency())]);
    assert!(matches!(
        pick_on(&graph, &t1(OwnerState::Halted), &table, 1),
        PickOutcome::Hold(_)
    ));

    // The dry run's per-lane outcome carries the exemption too.
    let dry = explain(
        &graph,
        &t1(OwnerState::Active),
        &table,
        &PickOptions::default(),
    );
    assert_eq!(dry.per_lane[1].0, lane(2));
    assert_eq!(assigned(&dry.per_lane[1].1), ("b1", &[exemption("b1")][..]));
}

#[test]
fn a_leaf_off_the_targets_path_still_waits() {
    let table = builds(2);
    let state = t1(OwnerState::Active);
    let mut b1 = leaf("b1");
    b1.state = TaskState::InProgress;
    b1.started = true;
    b1.active_run = Some("run-b1".to_string());
    let graph = graph(vec![b1, leaf("b2")], false);
    let found = reasons(&pick_on(&graph, &state, &table, 2));
    assert!(
        found.contains(&("b2".to_string(), area("T1", "in flight on build-1"))),
        "{found:?}"
    );

    // What b1 waits for inside T2 is let in: b0, which b1 is after.
    let mut b1 = leaf("b1");
    b1.edges.push(edge(EdgeKind::After, "b0", false));
    let graph = self::graph(vec![leaf("b0"), b1, leaf("b2")], false);
    let outcome = pick_on(&graph, &state, &table, 2);
    assert_eq!(assigned(&outcome), ("b0", &[exemption("b1")][..]));
}

#[test]
fn a_third_task_sharing_the_area_still_holds() {
    let graph = open_graph();
    let state = owners(&[("T1", OwnerState::Active, 1), ("T3", OwnerState::Active, 3)]);
    let found = reasons(&pick_on(&graph, &state, &builds(3), 2));
    assert!(
        found.contains(&("b1".to_string(), area("T3", "in flight on build-3"))),
        "{found:?}"
    );
}

#[test]
fn a_live_job_of_the_dependent_unit_still_holds_unless_parked() {
    let table = builds(2);
    let job = JobRecord {
        run_id: "run-a3".to_string(),
        subject: RunSubject::Task(id("a3")),
        workflow: "w".to_string(),
        started: "t0".to_string(),
        definition_commit: None,
        extension: None,
    };
    let mut state = t1(OwnerState::Active);
    let mut record = LaneRecord::new(&lane(1), LaneState::Running);
    record.job = Some(job);
    state.lanes.insert(lane(1), record);

    let graph = open_graph();
    let found = reasons(&pick_on(&graph, &state, &table, 2));
    assert!(
        found.contains(&("b1".to_string(), area("T1", "live job on build-1"))),
        "{found:?}"
    );

    // The same job on a parked leaf (with its run) is not live.
    let parked = |parked: bool| {
        let mut a3 = graph.task(&id("a3")).unwrap().clone();
        a3.active_run = Some("run-a3".to_string());
        a3.parked = parked;
        let mut tasks: Vec<PickTask> = graph
            .walk()
            .filter(|task| task.id != id("a3"))
            .cloned()
            .collect();
        tasks.push(a3);
        PickGraph::new(graph.top().to_vec(), tasks)
    };
    let outcome = pick_on(&parked(true), &state, &table, 2);
    assert_eq!(assigned(&outcome), ("b1", &[exemption("b1")][..]));

    // A run with no lane job: live unless parked.
    let idle = t1(OwnerState::Active);
    let found = reasons(&pick_on(&parked(false), &idle, &table, 2));
    assert!(
        found.iter().any(|(task, reason)| task == "b1"
            && matches!(reason, WaitReason::Area { with, where_, .. }
                if with == &id("T1") && where_.starts_with("run "))),
        "{found:?}"
    );
    let outcome = pick_on(&parked(true), &idle, &table, 2);
    assert_eq!(assigned(&outcome), ("b1", &[exemption("b1")][..]));
}

#[test]
fn the_exemption_ends_when_the_edge_is_reached() {
    let mut b1 = leaf("b1");
    b1.state = TaskState::Merged;
    let graph = graph(vec![b1, leaf("b2")], true);
    let table = builds(2);
    let state = t1(OwnerState::Active);
    let found = reasons(&pick_on(&graph, &state, &table, 2));
    assert!(
        found.contains(&("b2".to_string(), area("T1", "in flight on build-1"))),
        "{found:?}"
    );
    assert_eq!(
        assigned(&pick_on(&graph, &state, &table, 1)),
        ("a3", &[][..])
    );
}

#[test]
fn an_assignment_with_no_exemption_serializes_as_before() {
    let graph = PickGraph::new(vec![id("a")], vec![leaf("a")]);
    let outcome = pick_on(&graph, &LanesState::default(), &builds(1), 1);
    let PickOutcome::Assign(assignment) = outcome else {
        panic!("expected an assignment");
    };
    assert!(assignment.exemptions.is_empty());
    let json = serde_json::to_value(&assignment).unwrap();
    assert!(json.get("exemptions").is_none(), "{json}");
}

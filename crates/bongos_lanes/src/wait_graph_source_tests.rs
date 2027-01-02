//! The mapping of the lanes' waits to wait graph facts. Pure: no app, no clock.

use bongos_lanes_model::{
    JobRecord, LaneId, LaneRecord, LaneState, LanesState, OwnerRecord, OwnerState, PickGraph,
    PickTask, RunSubject, StampDiff, TaskId, WaitReason, Waiting, parse,
};
use bongos_wait_graph_model::{
    Edge, EdgeKind, Facts, ItemRef, Mode, Target, WaitArrival, classify,
};

use crate::wait_graph_source::{NO_WORKFLOW, WaitContext, facts_from, reason_edges};

fn id(text: &str) -> TaskId {
    TaskId::new(text)
}

fn table(body: &str) -> bongos_lanes_model::LaneTable {
    parse(&format!(
        "schema = 1\n[[kind]]\nname = \"build\"\ncount = 2\n{body}"
    ))
    .unwrap()
}

/// T1 (leaf t1a) and T2 (leaf t2a), both in area `editor`.
fn graph() -> PickGraph {
    let mut t1a = PickTask::leaf("t1a");
    t1a.areas = vec!["editor".to_string()];
    let mut t2a = PickTask::leaf("t2a");
    t2a.areas = vec!["editor".to_string()];
    PickGraph::new(
        vec![id("T1"), id("T2")],
        vec![
            PickTask::group("T1", &["t1a"]),
            PickTask::group("T2", &["t2a"]),
            t1a,
            t2a,
        ],
    )
}

fn with<R>(
    table: &bongos_lanes_model::LaneTable,
    state: &LanesState,
    f: impl FnOnce(&WaitContext) -> R,
) -> R {
    let graph = graph();
    let ctx = WaitContext {
        graph: &graph,
        state,
        table,
        lanes: ["build-1".to_string(), "build-2".to_string()]
            .into_iter()
            .collect(),
    };
    f(&ctx)
}

fn only(reason: WaitReason) -> Edge {
    let table = table("");
    let mut edges = with(&table, &LanesState::default(), |ctx| {
        reason_edges(&id("t1a"), &reason, ctx)
    });
    assert_eq!(edges.len(), 1, "{reason:?}");
    let edge = edges.remove(0);
    assert_eq!(edge.from, ItemRef::Task("t1a".to_string()));
    assert_eq!(edge.mode, Mode::All);
    edge
}

fn running(what: &str) -> Target {
    Target::Running {
        what: what.to_string(),
    }
}

fn never(reason: &str) -> Target {
    Target::Never {
        reason: reason.to_string(),
    }
}

fn person(what: &str) -> Target {
    Target::Person {
        what: what.to_string(),
    }
}

#[test]
fn a_dependency_waits_for_its_task() {
    let edge = only(WaitReason::Dependency {
        on: id("T2"),
        progress: String::new(),
    });
    assert_eq!(edge.to, Target::Item(ItemRef::Task("T2".to_string())));
    assert_eq!(edge.kind, EdgeKind::Dependency);
}

#[test]
fn an_area_waits_for_the_other_unit() {
    let edge = only(WaitReason::Area {
        tag: "editor".to_string(),
        with: id("T2"),
        where_: String::new(),
    });
    assert_eq!(edge.to, Target::Item(ItemRef::Task("T2".to_string())));
    assert_eq!(edge.kind, EdgeKind::Area);
}

#[test]
fn an_exempted_pair_yields_no_area_edge() {
    let reason = WaitReason::Area {
        tag: "editor".to_string(),
        with: id("T2"),
        where_: String::new(),
    };
    let plain = table("");
    let exempt = table("[[exempt]]\ntasks = [\"T1\", \"T2\"]\n");
    let edges = |table: &bongos_lanes_model::LaneTable| {
        with(table, &LanesState::default(), |ctx| {
            reason_edges(&id("t1a"), &reason, ctx)
        })
    };
    assert_eq!(edges(&plain).len(), 1);
    assert_eq!(edges(&exempt), Vec::new());
}

#[test]
fn pools_and_finished_leaves_wait_for_something_running() {
    let pool = only(WaitReason::Pool {
        name: "cargo".to_string(),
        detail: "release check holds it".to_string(),
    });
    assert_eq!(pool.to, running("pool `cargo`"));
    assert_eq!(pool.kind, EdgeKind::Capacity);
    let finished = only(WaitReason::Finished);
    assert_eq!(finished.to, running("finished; freed on the next pass"));
}

#[test]
fn an_owner_record_decides_between_a_person_and_running() {
    let lane = LaneId::new("build", 1);
    for (state, person_needed) in [
        (OwnerState::Halted, true),
        (OwnerState::Stopped, true),
        (OwnerState::Active, false),
        (OwnerState::Ahead, false),
    ] {
        let edge = only(WaitReason::Owner {
            lane: lane.clone(),
            state,
        });
        assert_eq!(edge.kind, EdgeKind::Owner);
        assert_eq!(
            matches!(edge.to, Target::Person { .. }),
            person_needed,
            "{state}"
        );
        assert_eq!(matches!(edge.to, Target::Running { .. }), !person_needed);
    }
}

#[test]
fn a_pin_to_a_lane_in_the_table_needs_it_started() {
    let edge = only(WaitReason::PinNotRunning {
        to: "build-2".to_string(),
    });
    assert_eq!(edge.to, person("start build-2"));
}

#[test]
fn a_pin_to_a_lane_not_in_the_table_can_never_be_served() {
    let edge = only(WaitReason::PinNotRunning {
        to: "build-9".to_string(),
    });
    assert_eq!(
        edge.to,
        never("pinned to build-9, which is not in the lane table")
    );
}

#[test]
fn no_workflow_can_never_run() {
    let edge = only(WaitReason::NoWorkflow);
    assert_eq!(edge.to, never("no dispatch rule or todo workflow"));
    assert_eq!(NO_WORKFLOW, "no dispatch rule or todo workflow");
}

#[test]
fn a_wrong_lane_kind_and_a_stale_graph_can_never_run_and_name_the_fix() {
    let kind = only(WaitReason::LaneKind {
        kind: "design".to_string(),
    });
    let Target::Never { reason } = kind.to else {
        panic!("expected never");
    };
    assert!(reason.contains("design"), "{reason}");
    assert!(reason.contains("lane table"), "{reason}");
    let stale = only(WaitReason::StaleGraph {
        diff: StampDiff::default(),
    });
    let Target::Never { reason } = stale.to else {
        panic!("expected never");
    };
    assert!(reason.contains("accept graph"), "{reason}");
}

#[test]
fn capacity_reasons_wait_for_something_running() {
    for reason in [
        WaitReason::AheadCap { n: 2, cap: 2 },
        WaitReason::InstanceLimit {
            workflow: "w".to_string(),
            active: 1,
            limit: 1,
            run: None,
        },
        WaitReason::ActiveRun {
            run: "r1".to_string(),
        },
        WaitReason::Bound,
        WaitReason::Pin {
            to: "build-1".to_string(),
        },
    ] {
        let edge = only(reason.clone());
        assert_eq!(edge.kind, EdgeKind::Capacity, "{reason:?}");
        assert!(matches!(edge.to, Target::Running { .. }), "{reason:?}");
    }
}

#[test]
fn held_hook_and_failed_need_a_person_and_the_environment_is_running() {
    for reason in [
        WaitReason::Held {
            reason: "hold".to_string(),
        },
        WaitReason::Hook {
            point: "before_job".to_string(),
            message: "failed".to_string(),
        },
        WaitReason::Failed("tests failed".to_string()),
    ] {
        let edge = only(reason.clone());
        assert!(matches!(edge.to, Target::Person { .. }), "{reason:?}");
    }
    let environment = only(WaitReason::Environment("the disk is full".to_string()));
    assert_eq!(environment.to, running("environment"));
    assert_eq!(environment.kind, EdgeKind::Environment);
}

fn halted_state() -> LanesState {
    let lane = LaneId::new("build", 1);
    let mut record = LaneRecord::new(&lane, LaneState::Halted);
    record.job = Some(JobRecord {
        run_id: "run-1".to_string(),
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
            by: bongos_lanes_model::Author::System,
            reason: Some("tests failed".to_string()),
            prepared_commit: None,
            refreshed: false,
        },
    );
    state
}

fn incident_facts(with_leaf_edges: bool) -> Facts {
    let table = table("");
    let state = halted_state();
    let waiting = [
        Waiting {
            task: id("t2a"),
            reason: WaitReason::Area {
                tag: "editor".to_string(),
                with: id("T1"),
                where_: String::new(),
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
    let mut facts = with(&table, &state, |ctx| facts_from(&waiting, ctx));
    if !with_leaf_edges {
        facts.edges.retain(|edge| {
            !(edge.kind == EdgeKind::Owner
                && matches!(&edge.to, Target::Item(ItemRef::Task(_)))
                && edge.from != ItemRef::Task("t1a".to_string()))
        });
    }
    // The run's own facts come from another source: the halted run waits for you.
    facts.edges.push(Edge {
        from: ItemRef::Run("run-1".to_string()),
        to: person("resume the halted run"),
        kind: EdgeKind::Question,
        mode: Mode::All,
        why: "halted".to_string(),
    });
    facts
}

fn arrival(facts: &Facts, task: &str) -> WaitArrival {
    classify(facts, 0, None)
        .get(&ItemRef::Task(task.to_string()))
        .expect("the task is in the snapshot")
        .arrival
        .clone()
}

#[test]
fn the_incident_chain_through_a_halted_owner_cannot_arrive() {
    let facts = incident_facts(true);
    assert!(matches!(
        arrival(&facts, "t2a"),
        WaitArrival::CannotArrive { .. }
    ));
    assert!(matches!(
        arrival(&facts, "T2"),
        WaitArrival::CannotArrive { .. }
    ));
}

#[test]
fn without_the_owner_edges_to_leaves_the_incident_chain_looks_like_waiting_for_a_person() {
    let facts = incident_facts(false);
    assert!(matches!(
        arrival(&facts, "t2a"),
        WaitArrival::NeedsYou { .. }
    ));
}

#[test]
fn every_item_has_a_label_and_a_task_in_flight_waits_for_its_run() {
    let table = table("");
    let state = halted_state();
    let facts = with(&table, &state, |ctx| facts_from(&[], ctx));
    assert!(facts.edges.contains(&Edge {
        from: ItemRef::Task("t1a".to_string()),
        to: Target::Item(ItemRef::Run("run-1".to_string())),
        kind: EdgeKind::Owner,
        mode: Mode::All,
        why: "job run run-1".to_string(),
    }));
    assert!(
        facts
            .edges
            .iter()
            .any(|edge| edge.from == ItemRef::Task("T1".to_string())
                && edge.to == Target::Item(ItemRef::Run("run-1".to_string())))
    );
    for edge in &facts.edges {
        for item in [
            Some(&edge.from),
            match &edge.to {
                Target::Item(item) => Some(item),
                _ => None,
            },
        ]
        .into_iter()
        .flatten()
        {
            assert!(
                facts
                    .items
                    .iter()
                    .any(|(labeled, label)| labeled == item && !label.is_empty()),
                "{item:?}"
            );
        }
    }
}

#[test]
fn a_fix_hold_runs_first_and_an_exhausted_one_needs_a_person() {
    let live = only(WaitReason::Fix {
        fix: "fixes#3".to_string(),
        exhausted: false,
        note: None,
    });
    assert_eq!(live.to, running("the fix runs first"));
    assert_eq!(live.kind, EdgeKind::Prerequisite);
    let exhausted = only(WaitReason::Fix {
        fix: "fixes#3".to_string(),
        exhausted: true,
        note: None,
    });
    assert_eq!(exhausted.to, person("close or requeue fix fixes#3"));
}

#[test]
fn the_work_ahead_waits_map_to_their_edges() {
    use bongos_lanes_model::{ParentChange, WorkAheadReason};

    let waits = only(WaitReason::WaitsForParent { parent: id("T2") });
    assert_eq!(waits.kind, EdgeKind::Dependency);
    assert_eq!(waits.to, Target::Item(ItemRef::Task("T2".to_string())));

    let changed = only(WaitReason::ParentChanged {
        parent: id("T2"),
        why: Some(ParentChange::Halted),
    });
    assert_eq!(changed.kind, EdgeKind::Gate);
    assert!(matches!(changed.to, Target::Person { .. }));

    let parked = only(WaitReason::Parked {
        parent: id("T2"),
        by: "Ada".to_string(),
    });
    assert_eq!(parked.kind, EdgeKind::Gate);
    assert!(matches!(parked.to, Target::Person { .. }));

    let refused = only(WaitReason::WorkAhead(WorkAheadReason::NoFreeLane));
    assert_eq!(refused.kind, EdgeKind::Capacity);
}

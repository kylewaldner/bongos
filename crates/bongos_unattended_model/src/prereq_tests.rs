use std::collections::BTreeMap;
use std::path::PathBuf;

use bongos_work_model::store::{Project, Task, WorkTree};
use bongos_work_model::{
    Edge, Kind, ResultKind, ResultState, Status, TaskFile, TaskResult, Todo, TodoState,
    UnblockPoint,
};
use bongos_workflow_model::{PrereqPoint, PrereqWait};

use crate::prereq::{
    ArrivalFacts, CannotArrive, Resolved, TargetRun, arrival_text, resolve, target_goal,
};

const PROJECT: &str = "00000000-0000-7000-8000-000000000001";
const OWN: &str = "00000000-0000-7000-8000-000000000002";
const TARGET: &str = "00000000-0000-7000-8000-000000000003";
const GROUP: &str = "00000000-0000-7000-8000-000000000004";
const LEAF_A: &str = "00000000-0000-7000-8000-000000000005";
const LEAF_B: &str = "00000000-0000-7000-8000-000000000006";
const TODO: &str = "00000000-0000-7000-8000-000000000007";

fn file(id: &str, goal: &str, kind: Kind) -> TaskFile {
    let mut file = TaskFile::new(goal, kind);
    file.id = id.to_string();
    file
}

fn task(dir: &str, file: TaskFile, children: Vec<Task>) -> Task {
    Task {
        slug: dir.rsplit('/').next().unwrap_or(dir).to_string(),
        dir: PathBuf::from(format!("/synthetic/{dir}")),
        definition: None,
        pending: None,
        needs_conversion: false,
        done_hold: None,
        file: Some(file),
        artifacts: None,
        errors: Vec::new(),
        broken_edges: Vec::new(),
        files: BTreeMap::new(),
        hashes: BTreeMap::new(),
        children,
    }
}

fn todo(state: TodoState) -> Todo {
    Todo {
        id: Some(TODO.to_string()),
        name: "write the parser".to_string(),
        role: None,
        workflow: None,
        state,
        started: None,
        extra: Default::default(),
    }
}

/// A pull request leaf, merged or not.
fn pr(id: &str, goal: &str, merged: bool) -> TaskFile {
    let mut file = file(id, goal, Kind::PrShip);
    file.todos = vec![todo(TodoState::Open)];
    if merged {
        file.result = Some(TaskResult {
            kind: ResultKind::Pr,
            url: Some("https://example.invalid/pr/7".to_string()),
            state: Some(ResultState::Merged),
            urls: Vec::new(),
            extra: Default::default(),
        });
    }
    file
}

/// The project: its own task, the target leaf and a group of two leaves. `edit` changes the
/// target's file, `leaves` the two leaves'.
struct Shape {
    target: TaskFile,
    leaf_a: TaskFile,
    leaf_b: TaskFile,
    own: TaskFile,
}

impl Default for Shape {
    fn default() -> Self {
        Self {
            target: pr(TARGET, "Add the parser", false),
            leaf_a: pr(LEAF_A, "Lexer", false),
            leaf_b: pr(LEAF_B, "Grammar", false),
            own: pr(OWN, "Use the parser", false),
        }
    }
}

fn tree(shape: Shape) -> WorkTree {
    let group = task(
        "app/tasks/group",
        file(GROUP, "Parser work", Kind::Other),
        vec![
            task("app/tasks/group/tasks/lexer", shape.leaf_a, Vec::new()),
            task("app/tasks/group/tasks/grammar", shape.leaf_b, Vec::new()),
        ],
    );
    let top = task(
        "app",
        file(PROJECT, "App", Kind::Other),
        vec![
            task("app/tasks/own", shape.own, Vec::new()),
            task("app/tasks/parser", shape.target, Vec::new()),
            group,
        ],
    );
    WorkTree {
        root: PathBuf::from("/synthetic"),
        projects: vec![Project {
            slug: "app".to_string(),
            file: None,
            task: top,
        }],
        ..WorkTree::default()
    }
}

fn wait(target: &str, todo: Option<&str>, point: PrereqPoint) -> PrereqWait {
    PrereqWait {
        target: target.to_string(),
        todo: todo.map(str::to_string),
        point,
        needs: "the parser module".to_string(),
        why: "the step calls it".to_string(),
        since: "2026-01-01T00:00:00Z".to_string(),
        goal: String::new(),
    }
}

fn merged(target: &str) -> PrereqWait {
    wait(target, None, PrereqPoint::Task(UnblockPoint::Merged))
}

fn facts() -> ArrivalFacts {
    ArrivalFacts {
        reports: 1,
        max_reports: 3,
        ..ArrivalFacts::default()
    }
}

fn run_of(target: &str, run: TargetRun) -> ArrivalFacts {
    ArrivalFacts {
        runs: BTreeMap::from([(target.to_string(), vec![run])]),
        ..facts()
    }
}

#[test]
fn an_open_target_waits() {
    let wait = merged(TARGET);
    assert_eq!(
        resolve(&wait, &tree(Shape::default()), OWN, &facts()),
        Resolved::Wait(wait)
    );
}

#[test]
fn a_missing_task_or_todo_is_unknown() {
    let shape = tree(Shape::default());
    let missing = "00000000-0000-7000-8000-0000000000ff";
    assert_eq!(
        resolve(&merged(missing), &shape, OWN, &facts()),
        Resolved::CannotArrive(CannotArrive::Unknown {
            target: missing.to_string()
        })
    );
    let todo_wait = wait(TARGET, Some(missing), PrereqPoint::TodoDone);
    assert!(matches!(
        resolve(&todo_wait, &shape, OWN, &facts()),
        Resolved::CannotArrive(CannotArrive::Unknown { .. })
    ));
}

#[test]
fn a_target_removed_by_a_landing_is_unknown_never_reached() {
    // The target merged, then a landing removed it from the tree.
    let mut shape = tree(Shape {
        target: pr(TARGET, "Add the parser", true),
        ..Shape::default()
    });
    assert_eq!(
        resolve(&merged(TARGET), &shape, OWN, &facts()),
        Resolved::Reached
    );
    shape.projects[0]
        .task
        .children
        .retain(|task| task.id() != Some(TARGET));
    assert_eq!(
        resolve(&merged(TARGET), &shape, OWN, &facts()),
        Resolved::CannotArrive(CannotArrive::Unknown {
            target: TARGET.to_string()
        })
    );
}

#[test]
fn the_own_task_its_ancestors_and_the_lane_top_task_are_own() {
    let shape = tree(Shape::default());
    for target in [OWN, PROJECT] {
        assert_eq!(
            resolve(&merged(target), &shape, OWN, &facts()),
            Resolved::CannotArrive(CannotArrive::OwnTask),
            "{target}"
        );
    }
    let lane_job = ArrivalFacts {
        lane_top: Some(GROUP.to_string()),
        ..facts()
    };
    assert_eq!(
        resolve(&merged(LEAF_A), &shape, OWN, &lane_job),
        Resolved::CannotArrive(CannotArrive::OwnTask)
    );
}

#[test]
fn a_cancelled_target_or_todo_is_cancelled() {
    let mut target = pr(TARGET, "Add the parser", true);
    target.status = Status::Cancelled;
    let shape = tree(Shape {
        target,
        ..Shape::default()
    });
    assert_eq!(
        resolve(&merged(TARGET), &shape, OWN, &facts()),
        Resolved::CannotArrive(CannotArrive::Cancelled {
            target: TARGET.to_string()
        })
    );
    for state in [TodoState::Skipped, TodoState::Cancelled] {
        let mut target = pr(TARGET, "Add the parser", false);
        target.todos = vec![todo(state)];
        let shape = tree(Shape {
            target,
            ..Shape::default()
        });
        let todo_wait = wait(TARGET, Some(TODO), PrereqPoint::TodoDone);
        assert!(matches!(
            resolve(&todo_wait, &shape, OWN, &facts()),
            Resolved::CannotArrive(CannotArrive::Cancelled { .. })
        ));
    }
}

#[test]
fn an_open_todo_under_a_cancelled_task_is_cancelled() {
    let mut target = pr(TARGET, "Add the parser", false);
    target.status = Status::Cancelled;
    let shape = tree(Shape {
        target,
        ..Shape::default()
    });
    let todo_wait = wait(TARGET, Some(TODO), PrereqPoint::TodoDone);
    assert_eq!(
        resolve(&todo_wait, &shape, OWN, &facts()),
        Resolved::CannotArrive(CannotArrive::Cancelled {
            target: todo_wait.target_ref()
        })
    );
}

#[test]
fn a_group_target_with_only_cancelled_leaves_never_resolves_reached() {
    let mut leaf_a = pr(LEAF_A, "Lexer", true);
    leaf_a.status = Status::Cancelled;
    let mut leaf_b = pr(LEAF_B, "Grammar", false);
    leaf_b.status = Status::Cancelled;
    let shape = tree(Shape {
        leaf_a,
        leaf_b,
        ..Shape::default()
    });
    for point in [
        UnblockPoint::Implemented,
        UnblockPoint::Review,
        UnblockPoint::Merged,
    ] {
        assert_eq!(
            resolve(
                &wait(GROUP, None, PrereqPoint::Task(point)),
                &shape,
                OWN,
                &facts()
            ),
            Resolved::CannotArrive(CannotArrive::Cancelled {
                target: GROUP.to_string()
            })
        );
    }
}

#[test]
fn a_group_is_reached_when_every_live_leaf_is() {
    let mut leaf_a = pr(LEAF_A, "Lexer", false);
    leaf_a.status = Status::Cancelled;
    let shape = tree(Shape {
        leaf_a,
        leaf_b: pr(LEAF_B, "Grammar", true),
        ..Shape::default()
    });
    assert_eq!(
        resolve(&merged(GROUP), &shape, OWN, &facts()),
        Resolved::Reached
    );
    let open = tree(Shape::default());
    assert!(matches!(
        resolve(&merged(GROUP), &open, OWN, &facts()),
        Resolved::Wait(_)
    ));
}

#[test]
fn a_merged_target_and_a_done_todo_are_reached() {
    let shape = tree(Shape {
        target: pr(TARGET, "Add the parser", true),
        ..Shape::default()
    });
    assert_eq!(
        resolve(&merged(TARGET), &shape, OWN, &facts()),
        Resolved::Reached
    );
    let mut target = pr(TARGET, "Add the parser", false);
    target.todos = vec![todo(TodoState::Done), {
        let mut second = todo(TodoState::Open);
        second.id = Some("00000000-0000-7000-8000-000000000008".to_string());
        second
    }];
    let shape = tree(Shape {
        target,
        ..Shape::default()
    });
    assert_eq!(
        resolve(
            &wait(TARGET, Some(TODO), PrereqPoint::TodoDone),
            &shape,
            OWN,
            &facts()
        ),
        Resolved::Reached
    );
}

#[test]
fn a_halted_owner_or_latest_run_is_halted() {
    let shape = tree(Shape::default());
    let owners = ArrivalFacts {
        halted_owners: BTreeMap::from([(PROJECT.to_string(), "build-2".to_string())]),
        ..facts()
    };
    assert_eq!(
        resolve(&merged(TARGET), &shape, OWN, &owners),
        Resolved::CannotArrive(CannotArrive::Halted {
            target: TARGET.to_string(),
            lane: "build-2".to_string()
        })
    );
    let halted_run = run_of(
        TARGET,
        TargetRun {
            run: "r1".to_string(),
            latest: true,
            halted: true,
            ..TargetRun::default()
        },
    );
    assert!(matches!(
        resolve(&merged(TARGET), &shape, OWN, &halted_run),
        Resolved::CannotArrive(CannotArrive::Halted { .. })
    ));
    // An older halted run is not the target's state.
    let older = run_of(
        TARGET,
        TargetRun {
            run: "r0".to_string(),
            latest: false,
            halted: true,
            ..TargetRun::default()
        },
    );
    assert!(matches!(
        resolve(&merged(TARGET), &shape, OWN, &older),
        Resolved::Wait(_)
    ));
}

#[test]
fn a_blocked_run_of_the_target_or_a_leaf_is_blocked() {
    let shape = tree(Shape::default());
    let blocked = |task: &str| {
        run_of(
            task,
            TargetRun {
                run: "r1".to_string(),
                latest: true,
                blocked: Some("secret".to_string()),
                ..TargetRun::default()
            },
        )
    };
    assert_eq!(
        resolve(&merged(TARGET), &shape, OWN, &blocked(TARGET)),
        Resolved::CannotArrive(CannotArrive::Blocked {
            target: TARGET.to_string(),
            item: "secret".to_string()
        })
    );
    assert!(matches!(
        resolve(&merged(GROUP), &shape, OWN, &blocked(LEAF_B)),
        Resolved::CannotArrive(CannotArrive::Blocked { .. })
    ));
}

#[test]
fn a_target_behind_an_edge_on_this_task_is_behind_own_edge() {
    let mut target = pr(TARGET, "Add the parser", false);
    target.after = vec![Edge {
        task: "own".to_string(),
        unblock: UnblockPoint::Merged,
        extra: Default::default(),
    }];
    let shape = tree(Shape {
        target,
        ..Shape::default()
    });
    assert_eq!(
        resolve(&merged(TARGET), &shape, OWN, &facts()),
        Resolved::CannotArrive(CannotArrive::BehindOwnEdge {
            target: TARGET.to_string()
        })
    );
}

#[test]
fn a_target_whose_run_waits_on_this_task_waits_on_this() {
    let shape = tree(Shape::default());
    for waits_on in [OWN, PROJECT] {
        let facts = run_of(
            TARGET,
            TargetRun {
                run: "r1".to_string(),
                latest: true,
                waits_on: vec![waits_on.to_string()],
                ..TargetRun::default()
            },
        );
        assert_eq!(
            resolve(&merged(TARGET), &shape, OWN, &facts),
            Resolved::CannotArrive(CannotArrive::WaitsOnThis {
                target: TARGET.to_string()
            })
        );
    }
}

#[test]
fn the_fourth_report_of_a_node_is_too_many() {
    let shape = tree(Shape::default());
    let third = ArrivalFacts {
        reports: 3,
        ..facts()
    };
    assert!(matches!(
        resolve(&merged(TARGET), &shape, OWN, &third),
        Resolved::Wait(_)
    ));
    let fourth = ArrivalFacts {
        reports: 4,
        ..facts()
    };
    assert_eq!(
        resolve(&merged(TARGET), &shape, OWN, &fourth),
        Resolved::CannotArrive(CannotArrive::TooManyReports { n: 4 })
    );
    // A target that arrived is still reached: the order puts Reached first.
    let arrived = tree(Shape {
        target: pr(TARGET, "Add the parser", true),
        ..Shape::default()
    });
    assert_eq!(
        resolve(&merged(TARGET), &arrived, OWN, &fourth),
        Resolved::Reached
    );
}

#[test]
fn the_arrival_text_names_the_goal_point_and_result() {
    let shape = tree(Shape {
        target: pr(TARGET, "Add the parser", true),
        ..Shape::default()
    });
    assert_eq!(
        arrival_text(&merged(TARGET), &shape),
        "The prerequisite Add the parser has reached merged; its result is \
         https://example.invalid/pr/7. Continue."
    );
    assert_eq!(
        arrival_text(&merged(GROUP), &shape),
        "The prerequisite Parser work has reached merged. Continue."
    );
    assert_eq!(
        target_goal(&shape, TARGET, Some(TODO)),
        "Add the parser: write the parser"
    );
    assert_eq!(target_goal(&shape, "nothing", None), "");
}

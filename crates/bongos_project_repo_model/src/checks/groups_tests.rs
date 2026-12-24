use std::collections::BTreeSet;
use std::sync::Arc;

use bongos_work_model::rules::{GROUP_BRANCH_STACKED_ON, group_branch_nested, group_branch_todos};

use crate::checks::{
    CheckOutcome, GROUP_BRANCHES_PHASE, GroupsInput, LiveFacts, LiveSource, StartedInput,
    group_branches, group_finish_has_started, group_started_child, started_unchanged,
};
use crate::test_trees::{after, todo, tree};
use crate::{Author, ChangeMeta, DefinitionTree, summarize};

/// A stand-in for the finish records and the started tasks.
#[derive(Default)]
struct FakeSource {
    started: BTreeSet<String>,
    finish_started: BTreeSet<String>,
}

impl FakeSource {
    fn started(ids: &[&str]) -> Self {
        Self {
            started: ids.iter().map(|id| id.to_string()).collect(),
            ..Self::default()
        }
    }

    fn finishing(ids: &[&str]) -> Self {
        Self {
            finish_started: ids.iter().map(|id| id.to_string()).collect(),
            ..Self::default()
        }
    }
}

impl LiveSource for FakeSource {
    fn name(&self) -> &str {
        "fake"
    }

    fn started(&self, task_id: &str) -> bool {
        self.started.contains(task_id)
    }

    fn group_finish_started(&self, group_id: &str) -> bool {
        self.finish_started.contains(group_id)
    }
}

fn live_with(source: FakeSource) -> LiveFacts {
    let mut live = LiveFacts::default();
    live.register(Arc::new(source));
    live
}

const BRANCH: &str = "[group_branch]\nname = \"feature\"\n";

fn check_with(master: &DefinitionTree, new: &DefinitionTree, live: &LiveFacts) -> CheckOutcome {
    group_branches(&GroupsInput { master, new, live })
}

fn check(new: &DefinitionTree) -> CheckOutcome {
    check_with(&tree(&[]), new, &LiveFacts::default())
}

/// The branch group `g` with leaves `a` and `b`.
fn grouped() -> DefinitionTree {
    tree(&[
        ("tasks/g", BRANCH),
        ("tasks/g/tasks/a", ""),
        ("tasks/g/tasks/b", ""),
    ])
}

#[test]
fn the_check_runs_before_the_queue() {
    assert_eq!(GROUP_BRANCHES_PHASE, crate::checks::CheckPhase::BeforeQueue);
}

#[test]
fn a_project_with_no_group_branch_passes() {
    let plain = tree(&[
        ("tasks/g", ""),
        ("tasks/g/tasks/a", ""),
        ("tasks/g/tasks/a/tasks/x", ""),
        (
            "tasks/g/tasks/b",
            "stacked_on = { task = \"a\", unblock = \"merged\" }\n",
        ),
    ]);
    assert_eq!(check(&plain), CheckOutcome::Pass);
    let live = live_with(FakeSource {
        started: ["a".to_string()].into(),
        finish_started: ["g".to_string()].into(),
    });
    assert_eq!(check_with(&tree(&[]), &plain, &live), CheckOutcome::Pass);
    assert_eq!(check(&grouped()), CheckOutcome::Pass);
}

#[test]
fn a_group_under_a_branch_group_is_refused() {
    let nested = tree(&[
        ("tasks/g", BRANCH),
        ("tasks/g/tasks/a", ""),
        ("tasks/g/tasks/a/tasks/x", ""),
    ]);
    assert_eq!(
        check(&nested).message(),
        Some(group_branch_nested("a", "g").as_str())
    );
    assert_eq!(
        check(&nested).message(),
        Some("branch-owning groups do not nest: a is a group under g")
    );

    let branch_leaf = tree(&[("tasks/g", BRANCH), ("tasks/g/tasks/a", BRANCH)]);
    assert_eq!(
        check(&branch_leaf).message(),
        Some(group_branch_nested("a", "g").as_str())
    );
}

#[test]
fn a_group_branch_under_a_branch_ancestor_names_the_ancestor() {
    let deep = tree(&[
        ("tasks/g", BRANCH),
        ("tasks/g/tasks/m", ""),
        ("tasks/g/tasks/m/tasks/n", BRANCH),
    ]);
    let message = check(&deep);
    let message = message.message().unwrap();
    assert!(
        message
            .lines()
            .any(|line| line == group_branch_nested("n", "g")),
        "{message}"
    );
}

#[test]
fn a_branch_group_with_todos_is_refused() {
    let with_todos = tree(&[
        ("tasks/g", &format!("{BRANCH}{}", todo("t1", "do it"))),
        ("tasks/g/tasks/a", ""),
    ]);
    assert_eq!(
        check(&with_todos).message(),
        Some(group_branch_todos("g").as_str())
    );
    assert_eq!(
        check(&with_todos).message(),
        Some("g owns a branch and has no todos")
    );
}

#[test]
fn stacked_on_under_a_branch_group_is_refused() {
    let stacked = tree(&[
        ("tasks/g", BRANCH),
        ("tasks/g/tasks/a", ""),
        (
            "tasks/g/tasks/b",
            "stacked_on = { task = \"a\", unblock = \"merged\" }\n",
        ),
    ]);
    assert_eq!(check(&stacked).message(), Some(GROUP_BRANCH_STACKED_ON));

    let after_edge = tree(&[
        ("tasks/g", BRANCH),
        ("tasks/g/tasks/a", ""),
        ("tasks/g/tasks/b", &after(&["a"])),
    ]);
    assert_eq!(check(&after_edge), CheckOutcome::Pass);

    let siblings = tree(&[
        ("tasks/g", BRANCH),
        ("tasks/g/tasks/a", ""),
        (
            "tasks/h",
            "stacked_on = { task = \"g\", unblock = \"merged\" }\n",
        ),
    ]);
    assert_eq!(check(&siblings), CheckOutcome::Pass);
}

#[test]
fn adding_a_group_branch_while_a_child_is_started_is_refused() {
    let master = tree(&[
        ("tasks/g", ""),
        ("tasks/g/tasks/a", ""),
        ("tasks/g/tasks/b", ""),
    ]);
    let started = live_with(FakeSource::started(&["b"]));
    assert_eq!(
        check_with(&master, &grouped(), &started).message(),
        Some("g has a started child b")
    );
    assert_eq!(
        check_with(&master, &grouped(), &started).message(),
        Some(group_started_child("g", "b").as_str())
    );
    let none_started = live_with(FakeSource::default());
    assert_eq!(
        check_with(&master, &grouped(), &none_started),
        CheckOutcome::Pass
    );
}

#[test]
fn changing_a_group_branch_while_a_child_is_started_is_refused() {
    let started = live_with(FakeSource::started(&["a"]));
    let unchanged = check_with(&grouped(), &grouped(), &started);
    assert_eq!(unchanged, CheckOutcome::Pass);

    let leaves = [("tasks/g/tasks/a", ""), ("tasks/g/tasks/b", "")];
    let renamed = tree(&[
        ("tasks/g", "[group_branch]\nname = \"other\"\n"),
        leaves[0],
        leaves[1],
    ]);
    assert_eq!(
        check_with(&grouped(), &renamed, &started).message(),
        Some(group_started_child("g", "a").as_str())
    );

    let moved = tree(&[
        (
            "tasks/g",
            "[group_branch]\nname = \"feature\"\nrepository = \"elsewhere\"\n",
        ),
        leaves[0],
        leaves[1],
    ]);
    assert_eq!(
        check_with(&grouped(), &moved, &started).message(),
        Some(group_started_child("g", "a").as_str())
    );

    let none_started = LiveFacts::default();
    assert_eq!(
        check_with(&grouped(), &renamed, &none_started),
        CheckOutcome::Pass
    );
}

#[test]
fn a_child_added_after_the_finish_started_is_refused() {
    let added = tree(&[
        ("tasks/g", BRANCH),
        ("tasks/g/tasks/a", ""),
        ("tasks/g/tasks/b", ""),
        ("tasks/g/tasks/c", ""),
    ]);
    let finishing = live_with(FakeSource::finishing(&["g"]));
    assert_eq!(
        check_with(&grouped(), &added, &finishing).message(),
        Some("the finish of g has started; stop it first")
    );
    assert_eq!(
        check_with(&grouped(), &added, &finishing).message(),
        Some(group_finish_has_started("g").as_str())
    );
    assert_eq!(
        check_with(&grouped(), &grouped(), &finishing),
        CheckOutcome::Pass
    );
    let not_finishing = live_with(FakeSource::finishing(&["other"]));
    assert_eq!(
        check_with(&grouped(), &added, &not_finishing),
        CheckOutcome::Pass
    );
}

#[test]
fn group_finish_started_asks_every_source() {
    assert!(!LiveFacts::default().group_finish_started("g"));

    let mut live = LiveFacts::default();
    live.register(Arc::new(FakeSource::default()));
    assert!(!live.group_finish_started("g"));
    live.register(Arc::new(FakeSource::finishing(&["g"])));
    assert!(live.group_finish_started("g"));
    assert!(!live.group_finish_started("h"));
}

fn started_check(master: &DefinitionTree, new: &DefinitionTree, live: &LiveFacts) -> CheckOutcome {
    let summary = summarize(master, new);
    let meta = ChangeMeta::new("change", Author::agent("agent"));
    started_unchanged(&StartedInput {
        master,
        new,
        summary: &summary,
        live,
        change_id: "c1",
        meta: &meta,
        staged_moves: &[],
    })
}

#[test]
fn removing_a_child_of_a_branch_group_is_refused_only_when_started() {
    let removed = tree(&[("tasks/g", BRANCH), ("tasks/g/tasks/a", "")]);
    let unstarted = live_with(FakeSource::started(&["a"]));
    assert_eq!(
        check_with(&grouped(), &removed, &unstarted),
        CheckOutcome::Pass
    );
    assert_eq!(
        started_check(&grouped(), &removed, &unstarted),
        CheckOutcome::Pass
    );

    let landed = live_with(FakeSource::started(&["b"]));
    assert_eq!(
        check_with(&grouped(), &removed, &landed),
        CheckOutcome::Pass
    );
    assert_eq!(
        started_check(&grouped(), &removed, &landed).message(),
        Some("started task b was removed")
    );
}

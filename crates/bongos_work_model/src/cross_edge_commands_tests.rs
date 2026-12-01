//! The edge and move commands with cross-task dependencies: target scope, the form an edge takes,
//! the raw `depends_on` list, and moves that keep, refuse or cross dependency edges.

use crate::commands::*;
use crate::fixtures::*;
use crate::rules::EdgeKind;
use crate::store::{Task, WorkTree};
use crate::*;

fn refusal(outcome: Outcome) -> String {
    outcome.expect_err("the command should be refused")
}

fn entry(id: &str, unblock: Option<&str>) -> toml::Value {
    let mut table = toml::Table::new();
    table.insert("id".to_string(), toml::Value::String(id.to_string()));
    if let Some(unblock) = unblock {
        table.insert(
            "unblock".to_string(),
            toml::Value::String(unblock.to_string()),
        );
    }
    toml::Value::Table(table)
}

fn set_raw(task: &mut Task, items: Vec<toml::Value>) {
    file_mut(task)
        .extra
        .insert("depends_on".to_string(), toml::Value::Array(items));
}

fn raw(file: &TaskFile) -> Option<Vec<toml::Value>> {
    file.extra
        .get("depends_on")
        .map(|value| value.as_array().unwrap().clone())
}

/// Groups `a` (a1, a2, a3) and `b` (b1, b2) in project `p`.
fn world() -> WorkTree {
    tree(vec![
        group("a", vec![pr_ship("a1"), pr_ship("a2"), pr_ship("a3")]),
        group("b", vec![pr_ship("b1"), pr_ship("b2")]),
    ])
}

fn written(change: &Change) -> &TaskFile {
    change.file().unwrap()
}

fn add_project(
    tree: &WorkTree,
    from: &str,
    to: &str,
    kind: EdgeKind,
    unblock: Option<UnblockPoint>,
) -> Outcome {
    add_edge(
        tree,
        &ctx(),
        &id_of(tree, from),
        &id_of(tree, to),
        kind,
        unblock,
        EdgeScope::Project,
    )
}

#[test]
fn project_scope_writes_depends_on_with_the_target_id_and_merged() {
    let t = world();
    let change = add_project(&t, "a3", "b1", EdgeKind::After, None).unwrap();
    let file = written(&change);
    assert!(file.after.is_empty());
    let edges = file.depends_on();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].id, id_of(&t, "b1"));
    assert_eq!(edges[0].unblock, UnblockPoint::Merged);
    assert_eq!(
        change.entry.detail.as_deref(),
        Some("depends on b / b1 (merged)")
    );

    let change = add_project(
        &t,
        "a3",
        "b1",
        EdgeKind::After,
        Some(UnblockPoint::Implemented),
    )
    .unwrap();
    assert_eq!(
        written(&change).depends_on()[0].unblock,
        UnblockPoint::Implemented
    );
}

#[test]
fn project_scope_to_a_sibling_keeps_the_slug_form() {
    let t = world();
    let change = add_project(&t, "a3", "a1", EdgeKind::After, None).unwrap();
    let file = written(&change);
    assert_eq!(file.after.len(), 1);
    assert_eq!(file.after[0].task, "a1");
    assert!(file.depends_on().is_empty());
    let change = add_project(&t, "a3", "a1", EdgeKind::StackedOn, None).unwrap();
    assert_eq!(written(&change).stacked_on.as_ref().unwrap().task, "a1");
}

#[test]
fn siblings_scope_keeps_its_refusal_text() {
    let t = world();
    let outcome = add_edge(
        &t,
        &ctx(),
        &id_of(&t, "a3"),
        &id_of(&t, "b1"),
        EdgeKind::After,
        None,
        EdgeScope::Siblings,
    );
    assert_eq!(
        refusal(outcome),
        "edges join siblings only: a3 and b1 have different parents"
    );
}

#[test]
fn started_task_gains_and_loses_a_depends_on_edge() {
    let mut a3 = done(pr_ship("a3"), &[0]);
    file_mut(&mut a3).worktree = Some("/w/wt".to_string());
    let t = tree(vec![group("a", vec![a3]), group("b", vec![pr_ship("b1")])]);
    let mut change = add_project(&t, "a3", "b1", EdgeKind::After, None).unwrap();
    assert_eq!(written(&change).depends_on().len(), 1);
    let mut t = t;
    update(&mut t, &change);
    change = remove_edge(
        &t,
        &ctx(),
        &id_of(&t, "a3"),
        &id_of(&t, "b1"),
        EdgeScope::Project,
    )
    .unwrap();
    assert!(written(&change).depends_on().is_empty());
}

#[test]
fn stacked_on_across_parents_is_refused() {
    let t = world();
    assert_eq!(
        refusal(add_project(&t, "a3", "b1", EdgeKind::StackedOn, None)),
        "stacked on joins siblings only: a / a3 and b / b1"
    );
}

#[test]
fn unknown_nested_and_duplicate_targets_are_refused() {
    let t = world();
    let outcome = add_edge(
        &t,
        &ctx(),
        &id_of(&t, "a3"),
        "no-such-id",
        EdgeKind::After,
        None,
        EdgeScope::Project,
    );
    assert_eq!(refusal(outcome), "unknown task");
    assert_eq!(
        refusal(add_project(&t, "a3", "a3", EdgeKind::After, None)),
        "a3 cannot have an edge to itself"
    );
    assert!(refusal(add_project(&t, "a3", "a", EdgeKind::After, None)).contains("nested"));
    assert!(refusal(add_project(&t, "a", "a3", EdgeKind::After, None)).contains("nested"));

    let mut t = world();
    let change = add_project(&t, "a3", "b1", EdgeKind::After, None).unwrap();
    update(&mut t, &change);
    assert_eq!(
        refusal(add_project(&t, "a3", "b1", EdgeKind::After, None)),
        "a / a3 already has an edge to b / b1"
    );
}

fn set_raw_in(tree: &mut WorkTree, slug: &str, items: Vec<toml::Value>) {
    for project in &mut tree.projects {
        project.task.walk_mut(&mut |task| {
            if task.slug == slug {
                set_raw(task, items.clone());
            }
        });
    }
}

#[test]
fn an_after_edge_and_a_depends_on_to_one_target_are_a_duplicate() {
    let mut t = world();
    let a1 = id_of(&t, "a1");
    set_raw_in(&mut t, "a3", vec![entry(&a1, Some("merged"))]);
    assert_eq!(
        refusal(add_project(&t, "a3", "a1", EdgeKind::After, None)),
        "a / a3 already has an edge to a / a1"
    );
}

#[test]
fn a_cycle_through_a_parents_sibling_edge_is_refused_naming_the_chain() {
    let t = tree(vec![
        group("a", vec![pr_ship("a1"), pr_ship("a3")]),
        after(group("b", vec![pr_ship("b1")]), "a", UnblockPoint::Merged),
    ]);
    assert_eq!(
        refusal(add_project(&t, "a3", "b1", EdgeKind::After, None)),
        "cycle: a / a3 needs b / b1, which is under b, which is after a, which contains a / a3"
    );
}

/// `a3` depends on `b1`; `c` is a group.
fn linked() -> WorkTree {
    let b1 = pr_ship("b1");
    let mut a3 = pr_ship("a3");
    set_raw(&mut a3, vec![entry(b1.id().unwrap(), Some("review"))]);
    tree(vec![
        group("a", vec![pr_ship("a1"), a3]),
        group("b", vec![b1]),
        group("c", vec![pr_ship("c1")]),
    ])
}

#[test]
fn moving_a_task_keeps_its_depends_on_edge() {
    let t = linked();
    let change = move_task(&t, &ctx(), &id_of(&t, "a3"), &id_of(&t, "c")).unwrap();
    let moved = written(&change);
    assert_eq!(moved.depends_on().len(), 1);
    assert_eq!(moved.depends_on()[0].id, id_of(&t, "b1"));
    assert_eq!(moved.depends_on()[0].unblock, UnblockPoint::Review);
}

#[test]
fn moving_a_depended_on_task_keeps_the_edges_that_name_it() {
    let t = linked();
    let change = move_task(&t, &ctx(), &id_of(&t, "b1"), &id_of(&t, "c")).unwrap();
    // Only the moved file and perhaps the new parent are written; a3's file is not touched.
    let a3_dir = find(&t, "a3").dir.clone();
    assert!(change.task_file(&a3_dir).is_none());
}

#[test]
fn moving_a_task_under_what_it_depends_on_is_refused() {
    let t = linked();
    let text = refusal(move_task(&t, &ctx(), &id_of(&t, "a3"), &id_of(&t, "b1")));
    assert!(text.starts_with("cycle: "), "{text}");
    assert!(text.contains("needs b / b1"), "{text}");
}

#[test]
fn moving_a_task_under_what_names_it_is_refused() {
    let t = linked();
    let text = refusal(move_task(&t, &ctx(), &id_of(&t, "b1"), &id_of(&t, "a3")));
    assert!(text.starts_with("cycle: "), "{text}");
}

fn two_projects(dependent: &str, target: &str) -> WorkTree {
    let mut t = world();
    t.projects.push(project("q", vec![]));
    let target_id = id_of(&t, target);
    set_raw_in(&mut t, dependent, vec![entry(&target_id, None)]);
    t
}

#[test]
fn move_to_project_refuses_a_crossing_edge_in_either_direction() {
    let t = two_projects("a3", "b1");
    assert_eq!(
        refusal(move_to_project(&t, &ctx(), &id_of(&t, "a3"), "q")),
        "remove the edge first: a / a3 depends on b / b1"
    );
    assert_eq!(
        refusal(move_to_project(&t, &ctx(), &id_of(&t, "b1"), "q")),
        "remove the edge first: a / a3 depends on b / b1"
    );
    // An edge inside the moved subtree does not cross.
    let t = two_projects("a3", "a1");
    let change = move_to_project(&t, &ctx(), &id_of(&t, "a"), "q").unwrap();
    assert!(!change.moves.is_empty());
    // A project without dependencies moves as before.
    let mut t = world();
    t.projects.push(project("q", vec![]));
    assert!(move_to_project(&t, &ctx(), &id_of(&t, "a3"), "q").is_ok());
}

#[test]
fn one_edit_changes_one_raw_entry_and_keeps_unreadable_ones() {
    let mut t = world();
    let (b1, b2) = (id_of(&t, "b1"), id_of(&t, "b2"));
    let junk = toml::Value::String("junk".to_string());
    let no_id = {
        let mut table = toml::Table::new();
        table.insert("unblock".to_string(), toml::Value::String("merged".into()));
        toml::Value::Table(table)
    };
    let unknown = entry(&b2, Some("someday"));
    let before = vec![junk, no_id, unknown];
    set_raw_in(&mut t, "a3", before.clone());
    let a3 = id_of(&t, "a3");

    let change = add_project(&t, "a3", "b1", EdgeKind::After, None).unwrap();
    let after_add = raw(written(&change)).unwrap();
    assert_eq!(after_add.len(), 4);
    assert_eq!(after_add[..3], before[..]);
    assert_eq!(after_add[3], entry(&b1, Some("merged")));
    update(&mut t, &change);

    let change = set_unblock_point(
        &t,
        &ctx(),
        &a3,
        &b1,
        UnblockPoint::Review,
        EdgeScope::Project,
    )
    .unwrap();
    let after_set = raw(written(&change)).unwrap();
    assert_eq!(after_set[..3], before[..]);
    assert_eq!(after_set[3], entry(&b1, Some("review")));
    update(&mut t, &change);

    assert_eq!(
        refusal(set_unblock_point(
            &t,
            &ctx(),
            &a3,
            &b1,
            UnblockPoint::Review,
            EdgeScope::Project
        )),
        format!("the edge to {b1} already unblocks at review")
    );

    let change = remove_edge(&t, &ctx(), &a3, &b1, EdgeScope::Project).unwrap();
    assert_eq!(raw(written(&change)).unwrap(), before);
    update(&mut t, &change);
    assert_eq!(
        refusal(remove_edge(&t, &ctx(), &a3, &b1, EdgeScope::Project)),
        format!("a3 has no edge to {b1}")
    );
    assert_eq!(
        refusal(set_unblock_point(
            &t,
            &ctx(),
            &a3,
            &b1,
            UnblockPoint::Review,
            EdgeScope::Project
        )),
        format!("a3 has no edge to {b1}")
    );
}

#[test]
fn removing_the_last_entry_removes_the_key() {
    let t = linked();
    let change = remove_edge(
        &t,
        &ctx(),
        &id_of(&t, "a3"),
        &id_of(&t, "b1"),
        EdgeScope::Project,
    )
    .unwrap();
    assert!(!written(&change).extra.contains_key("depends_on"));
    assert_eq!(
        change.entry.detail.as_deref(),
        Some(format!("depends on {}", id_of(&t, "b1")).as_str())
    );
}

fn edit_task_file(tree: &mut WorkTree, slug: &str, edit: impl Fn(&mut TaskFile)) {
    for project in &mut tree.projects {
        project.task.walk_mut(&mut |task| {
            if task.slug == slug {
                edit(file_mut(task));
            }
        });
    }
}

#[test]
fn todo_mark_not_a_dependency_lists_mentions_and_writes_the_mark() {
    let mut t = world();
    let b1 = id_of(&t, "b1");
    let a1 = id_of(&t, "a1");
    let a2 = id_of(&t, "a2");
    edit_task_file(&mut t, "a1", |file| {
        file.todos[0].name = "wait for b / b1 and a / a2".to_string();
    });
    let mentioned = todo_mentions(&t, &a1, 0);
    assert_eq!(
        mentioned
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>(),
        [b1.as_str(), a2.as_str()]
    );
    let change = todo_mark_not_a_dependency(&t, &ctx(), &a1, 0, &b1).unwrap();
    assert_eq!(
        written(&change).todos[0].not_a_dependency(),
        vec![b1.clone()]
    );
    assert!(written(&change).todos[1].not_a_dependency().is_empty());
    assert!(refusal(todo_mark_not_a_dependency(&t, &ctx(), &a1, 9, &b1)).contains("no todo"));

    let marked = {
        let mut marked = t.clone();
        edit_task_file(&mut marked, "a1", |file| {
            file.todos[0].set_not_a_dependency(std::slice::from_ref(&b1));
        });
        marked
    };
    assert_eq!(
        todo_mentions(&marked, &a1, 0)
            .into_iter()
            .map(|(id, _)| id)
            .collect::<Vec<_>>(),
        [a2]
    );
    assert!(
        refusal(todo_mark_not_a_dependency(&marked, &ctx(), &a1, 0, &b1))
            .contains("already marked")
    );
}

/// An entry that names `id` but does not read as an edge (its `unblock` is not a known point).
fn unreadable_entry(id: &str) -> toml::Value {
    entry(id, Some("someday"))
}

#[test]
fn an_unreadable_entry_for_the_target_is_a_duplicate() {
    let mut t = world();
    let b1 = id_of(&t, "b1");
    set_raw_in(&mut t, "a3", vec![unreadable_entry(&b1)]);
    assert!(
        find(&t, "a3")
            .file
            .as_ref()
            .unwrap()
            .depends_on()
            .is_empty()
    );
    assert_eq!(
        refusal(add_project(&t, "a3", "b1", EdgeKind::After, None)),
        "a / a3 already has an edge to b / b1"
    );
}

#[test]
fn move_to_project_sees_an_unreadable_crossing_entry() {
    let mut t = world();
    t.projects.push(project("q", vec![]));
    let b1 = id_of(&t, "b1");
    set_raw_in(&mut t, "a3", vec![unreadable_entry(&b1)]);
    assert_eq!(
        refusal(move_to_project(&t, &ctx(), &id_of(&t, "a3"), "q")),
        "remove the edge first: a / a3 depends on b / b1"
    );
}

#[test]
fn a_target_in_another_project_or_a_one_off_is_refused() {
    let mut t = world();
    t.projects.push(project("q", vec![pr_ship("q1")]));
    t.activities.push(activity("act", vec![pr_ship("o1")]));
    let text = refusal(add_project(&t, "a3", "q1", EdgeKind::After, None));
    assert!(text.contains("different projects"), "{text}");
    let text = refusal(add_project(&t, "a3", "o1", EdgeKind::After, None));
    assert!(text.contains("not both in a project"), "{text}");
    let text = refusal(add_project(&t, "o1", "a3", EdgeKind::After, None));
    assert!(text.contains("not both in a project"), "{text}");
}

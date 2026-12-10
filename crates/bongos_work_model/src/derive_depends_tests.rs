use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::derive::*;
use crate::store::{Project, Task, WorkTree};
use crate::*;

fn leaf(slug: &str) -> Task {
    let mut file = TaskFile::new(slug, Kind::PrShip);
    file.todos = ["implement", "review", "ship"]
        .into_iter()
        .zip([Some(TodoRole::ProducesBranch), None, Some(TodoRole::Ships)])
        .map(|(name, role)| Todo {
            id: None,
            name: name.to_string(),
            role,
            workflow: None,
            state: TodoState::Open,
            started: None,
            extra: Extra::new(),
        })
        .collect();
    task(slug, file)
}

fn task(slug: &str, file: TaskFile) -> Task {
    Task {
        slug: slug.to_string(),
        dir: PathBuf::from(slug),
        file: Some(file),
        artifacts: None,
        errors: Vec::new(),
        definition: None,
        pending: None,
        needs_conversion: false,
        done_hold: None,
        broken_edges: Vec::new(),
        files: BTreeMap::new(),
        hashes: BTreeMap::new(),
        children: Vec::new(),
    }
}

fn group(slug: &str, children: Vec<Task>) -> Task {
    let mut task = task(slug, TaskFile::new(slug, Kind::Other));
    task.children = children;
    task
}

fn file_mut(task: &mut Task) -> &mut TaskFile {
    task.file.as_mut().unwrap()
}

fn id_of(task: &Task) -> String {
    task.id().unwrap().to_string()
}

fn depends(task: &mut Task, target: &str, unblock: UnblockPoint) {
    let mut edges = file_mut(task).depends_on();
    edges.push(CrossEdge {
        id: target.to_string(),
        unblock,
        extra: Extra::new(),
    });
    file_mut(task).set_depends_on(&edges);
}

fn merge(task: &mut Task) {
    let file = file_mut(task);
    file.todos[0].state = TodoState::Done;
    file.result = Some(TaskResult {
        kind: ResultKind::Pr,
        url: Some("https://github.com/acme/invoicing/pull/1".to_string()),
        state: Some(ResultState::Merged),
        urls: Vec::new(),
        extra: Extra::new(),
    });
}

fn implement(task: &mut Task) {
    let file = file_mut(task);
    file.todos[0].state = TodoState::Done;
}

fn cancel(task: &mut Task) {
    file_mut(task).status = Status::Cancelled;
}

fn place(task: &mut Task, parent: &Path) {
    task.dir = parent.join(&task.slug);
    let dir = task.dir.clone();
    for child in &mut task.children {
        place(child, &dir.join("tasks"));
    }
}

fn tree(children: Vec<Task>) -> WorkTree {
    let mut top = group("p", children);
    place(&mut top, Path::new("/w/projects"));
    WorkTree {
        root: PathBuf::from("/w"),
        projects: vec![Project {
            slug: "p".to_string(),
            file: None,
            task: top,
        }],
        ..WorkTree::default()
    }
}

fn find<'a>(tree: &'a WorkTree, slug: &str) -> &'a Task {
    tree.tasks()
        .into_iter()
        .find(|task| task.slug == slug)
        .unwrap()
}

fn state_of(tree: &WorkTree, slug: &str) -> State {
    state(find(tree, slug), tree)
}

/// A group `g` holding `a3`, and a sibling group `h` holding `b1`; `a3` depends on `b1`.
fn cross_tree(unblock: UnblockPoint, edit_target: impl FnOnce(&mut Task)) -> WorkTree {
    let mut b1 = leaf("b1");
    edit_target(&mut b1);
    let mut a3 = leaf("a3");
    depends(&mut a3, &id_of(&b1), unblock);
    tree(vec![group("g", vec![a3]), group("h", vec![b1])])
}

#[test]
fn depends_on_blocks_until_the_target_is_merged() {
    let open = cross_tree(UnblockPoint::Merged, |_| {});
    assert_eq!(state_of(&open, "a3"), State::Blocked);
    assert!(blocked(find(&open, "a3"), &open));
    let targets = blocking_targets(find(&open, "a3"), &open);
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].slug, "b1");

    let implemented = cross_tree(UnblockPoint::Merged, implement);
    assert_eq!(state_of(&implemented, "a3"), State::Blocked);

    let merged = cross_tree(UnblockPoint::Merged, merge);
    assert_eq!(state_of(&merged, "a3"), State::Ready);
    assert!(blocking_targets(find(&merged, "a3"), &merged).is_empty());
}

#[test]
fn implemented_unblock_point_unblocks_at_implemented() {
    let open = cross_tree(UnblockPoint::Implemented, |_| {});
    assert_eq!(state_of(&open, "a3"), State::Blocked);
    let implemented = cross_tree(UnblockPoint::Implemented, implement);
    assert_eq!(state_of(&implemented, "a3"), State::Ready);
}

#[test]
fn cancelled_depends_on_target_keeps_the_dependent_blocked() {
    let tree = cross_tree(UnblockPoint::Merged, cancel);
    assert_eq!(state_of(&tree, "a3"), State::Blocked);
    assert_eq!(blocking_targets(find(&tree, "a3"), &tree).len(), 1);
}

#[test]
fn cancelled_sibling_after_target_still_counts_as_reached() {
    let mut sibling = leaf("s");
    cancel(&mut sibling);
    let mut dependent = leaf("d");
    file_mut(&mut dependent).after = vec![Edge {
        task: "s".to_string(),
        unblock: UnblockPoint::Merged,
        extra: Extra::new(),
    }];
    let tree = tree(vec![sibling, dependent]);
    assert_eq!(state_of(&tree, "d"), State::Ready);
    assert!(edge_reached(find(&tree, "s"), UnblockPoint::Merged));
}

#[test]
fn unknown_depends_on_id_does_not_block() {
    let mut a3 = leaf("a3");
    depends(&mut a3, "no-such-task", UnblockPoint::Merged);
    let tree = tree(vec![a3]);
    assert_eq!(state_of(&tree, "a3"), State::Ready);
    assert!(blocking_targets(find(&tree, "a3"), &tree).is_empty());
}

#[test]
fn depends_on_of_a_group_blocks_its_children() {
    let b1 = leaf("b1");
    let mut g = group("g", vec![leaf("c1")]);
    depends(&mut g, &id_of(&b1), UnblockPoint::Merged);
    let open = tree(vec![g.clone(), group("h", vec![b1.clone()])]);
    assert_eq!(state_of(&open, "g"), State::Blocked);
    assert_eq!(state_of(&open, "c1"), State::Blocked);
    let targets = blocking_targets(find(&open, "c1"), &open);
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].slug, "b1");

    let mut merged = b1;
    merge(&mut merged);
    let done = tree(vec![g, group("h", vec![merged])]);
    assert_eq!(state_of(&done, "c1"), State::Ready);
}

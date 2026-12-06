//! Tests of `resolve`: the scopes of a leaf, a group, a project top group and a one-off, and
//! which scope each prefix argument picks.

use std::path::PathBuf;

use bongos_emacs_model::prefix_arg::PrefixArg;
use bongos_work_model::Status;
use bongos_work_model::fixtures::{activity, group, id_of, leaf, project, tree};
use bongos_work_model::store::WorkTree;

use crate::scope::{NO_PROJECT_MESSAGE, ScopeKind, resolve};

/// Project `p` holds group `g` holding leaves `a` (open) and `b` (done); a one-off `o` sits in
/// activity `act`.
fn sample() -> WorkTree {
    let mut sample = tree(vec![group(
        "g",
        vec![leaf("a", Status::Open), leaf("b", Status::Done)],
    )]);
    sample.activities = vec![activity("act", vec![leaf("o", Status::Open)])];
    sample
}

fn c_u() -> PrefixArg {
    PrefixArg::universal()
}

fn c_u_c_u() -> PrefixArg {
    let mut prefix = PrefixArg::universal();
    assert!(prefix.press_universal());
    prefix
}

#[test]
fn scopes_of_a_leaf_a_group_a_project_and_a_one_off() {
    let tree = sample();

    let leaf_scopes = resolve(&tree, Some(&id_of(&tree, "a")), None);
    let task = leaf_scopes.task.clone().expect("a leaf has a task scope");
    assert_eq!(task.kind, ScopeKind::Task);
    assert_eq!(
        task.directory,
        PathBuf::from("/w/projects/p/tasks/g/tasks/a/notes")
    );
    assert_eq!(task.id, id_of(&tree, "a"));
    assert!(!task.archived);
    assert_eq!(leaf_scopes.projects.len(), 1);
    assert_eq!(leaf_scopes.projects[0].kind, ScopeKind::Project);
    assert_eq!(
        leaf_scopes.projects[0].directory,
        PathBuf::from("/w/projects/p/notes")
    );
    assert_eq!(leaf_scopes.chosen, vec![task]);

    let closed = resolve(&tree, Some(&id_of(&tree, "b")), None);
    assert!(closed.task.expect("a task scope").archived);

    let group_scopes = resolve(&tree, Some(&id_of(&tree, "g")), None);
    let group_task = group_scopes.task.expect("a group has a task scope");
    assert_eq!(
        group_task.directory,
        PathBuf::from("/w/projects/p/tasks/g/notes")
    );
    assert_eq!(group_scopes.projects.len(), 1);

    let top = resolve(&tree, Some(&id_of(&tree, "p")), None);
    assert_eq!(top.task, None);
    assert_eq!(top.chosen.len(), 1);
    assert_eq!(top.chosen[0].kind, ScopeKind::Project);
    assert_eq!(
        top.chosen[0].directory,
        PathBuf::from("/w/projects/p/notes")
    );
    assert_eq!(
        top.chosen,
        resolve(&tree, Some(&id_of(&tree, "p")), Some(c_u())).chosen
    );

    let oneoff = resolve(&tree, Some(&id_of(&tree, "o")), None);
    assert!(oneoff.projects.is_empty());
    assert_eq!(
        oneoff.task.expect("a one-off has a task scope").directory,
        PathBuf::from("/w/oneoffs/act/o/notes")
    );
}

#[test]
fn prefix_arguments_choose_the_scopes() {
    let mut tree = sample();
    let mut archived = project("old", vec![leaf("x", Status::Open)]);
    archived.file.as_mut().expect("a project file").archived = true;
    tree.projects.push(archived);
    let leaf_id = id_of(&tree, "a");

    let none = resolve(&tree, Some(&leaf_id), None);
    assert_eq!(none.chosen.len(), 1);
    assert_eq!(none.chosen[0].kind, ScopeKind::Task);

    // C-u picks the project scope.
    let one = resolve(&tree, Some(&leaf_id), Some(c_u()));
    assert_eq!(one.chosen.len(), 1);
    assert_eq!(one.chosen[0].kind, ScopeKind::Project);
    assert_eq!(
        one.chosen[0].directory,
        PathBuf::from("/w/projects/p/notes")
    );

    // C-u C-u picks the project scope too: a note lives only in a task or a project.
    let two = resolve(&tree, Some(&leaf_id), Some(c_u_c_u()));
    assert_eq!(two.chosen, one.chosen);

    // C-u on a one-off, which has no project, is an error.
    let oneoff = resolve(&tree, Some(&id_of(&tree, "o")), Some(c_u()));
    assert!(oneoff.chosen.is_empty());
    assert_eq!(oneoff.error, Some(NO_PROJECT_MESSAGE));
    assert_eq!(NO_PROJECT_MESSAGE, "This task is in no project.");

    // With no focused task every project is chosen, archived ones marked.
    let all = resolve(&tree, None, None);
    assert_eq!(all.chosen.len(), 2);
    assert!(
        all.chosen
            .iter()
            .all(|scope| scope.kind == ScopeKind::Project)
    );
    assert_eq!(all.chosen.iter().filter(|scope| scope.archived).count(), 1);
}

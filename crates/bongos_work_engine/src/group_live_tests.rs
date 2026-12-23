use std::sync::Arc;

use bongos_project_repo::{Location, StateApplyHooks, StateStore, StateWriter};
use bongos_project_repo_model::checks::{
    CheckOutcome, GroupsInput, LiveFacts, group_branches, group_finish_has_started,
};
use bongos_project_repo_model::{DefinitionTree, RelPath};
use bongos_work_model::groups::{self, GroupRunId, PhaseEnd};
use tempfile::TempDir;

use super::GroupFinishes;
use crate::group_store::{GroupStore, KV_NAMESPACE, group_key};

const GROUP: &str = "g";

fn store(root: &TempDir) -> Arc<GroupStore> {
    GroupStore::local(writer(root)).into()
}

fn writer(root: &TempDir) -> Arc<StateWriter> {
    let folder = root.path().join("project");
    let state = folder.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let location = Location {
        id: "project-1".to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state,
        folder,
        remote: None,
        converted_from: None,
    };
    Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap())
}

fn task_toml(id: &str, extra: &str) -> String {
    format!(
        "schema = 1\nid = \"{id}\"\ngoal = \"{id}\"\nkind = \"other\"\ncreated = 2026-01-01T10:00:00Z\n{extra}"
    )
}

/// The top group and a branch group `g` with the children `ids`.
fn tree(ids: &[&str]) -> DefinitionTree {
    let mut files = vec![
        (
            "project.toml".to_string(),
            "schema = 1\nid = \"p\"\ntitle = \"P\"\n".to_string(),
        ),
        ("task.toml".to_string(), task_toml("top", "")),
        (
            "tasks/g/task.toml".to_string(),
            task_toml(GROUP, "[group_branch]\nname = \"feature\"\n"),
        ),
    ];
    for id in ids {
        files.push((format!("tasks/g/tasks/{id}/task.toml"), task_toml(id, "")));
    }
    DefinitionTree::parse_files(
        files
            .into_iter()
            .map(|(path, text)| (RelPath::new(path).unwrap(), text.into_bytes())),
    )
    .unwrap()
}

/// The live facts a landing of `new` reads: the group records read before the checks run.
fn live(store: &GroupStore, new: &DefinitionTree) -> LiveFacts {
    let finishes = smol::block_on(GroupFinishes::read(store, new)).unwrap();
    let mut live = LiveFacts::default();
    live.register(Arc::new(finishes));
    live
}

fn land(store: &Arc<GroupStore>, master: &DefinitionTree, new: &DefinitionTree) -> CheckOutcome {
    group_branches(&GroupsInput {
        master,
        new,
        live: &live(store, new),
    })
}

fn apply(store: &GroupStore, transition: impl FnMut(&groups::GroupRecord) -> groups::Transition) {
    smol::block_on(store.apply(GROUP, transition))
        .unwrap()
        .unwrap();
}

#[test]
fn a_group_with_no_record_has_not_started_its_finish() {
    let root = TempDir::new().unwrap();
    let store = store(&root);
    assert!(!live(&store, &tree(&["a"])).group_finish_started(GROUP));
    assert_eq!(
        land(&store, &tree(&["a"]), &tree(&["a", "b"])),
        CheckOutcome::Pass
    );
}

#[test]
fn a_child_created_after_the_finish_started_is_refused_at_landing() {
    let root = TempDir::new().unwrap();
    let store = store(&root);
    apply(&store, |record| {
        groups::finish_started(record, GroupRunId("r1".to_string()))
    });
    assert!(live(&store, &tree(&["a"])).group_finish_started(GROUP));
    let refused = land(&store, &tree(&["a"]), &tree(&["a", "b"]));
    assert_eq!(
        refused.message(),
        Some(group_finish_has_started("g").as_str())
    );
    // Nothing is added: the same children land.
    assert_eq!(
        land(&store, &tree(&["a"]), &tree(&["a"])),
        CheckOutcome::Pass
    );
}

#[test]
fn a_finished_group_refuses_new_children_and_a_failed_finish_does_not() {
    let root = TempDir::new().unwrap();
    let store = store(&root);
    apply(&store, |record| {
        groups::finish_started(record, GroupRunId("r1".to_string()))
    });
    apply(&store, |record| {
        groups::finish_ended(
            record,
            &GroupRunId("r1".to_string()),
            PhaseEnd::Done { created: 0 },
        )
    });
    assert!(live(&store, &tree(&["a"])).group_finish_started(GROUP));

    let other = TempDir::new().unwrap();
    let failed = self::store(&other);
    apply(&failed, |record| {
        groups::finish_started(record, GroupRunId("r2".to_string()))
    });
    apply(&failed, |record| {
        groups::finish_ended(
            record,
            &GroupRunId("r2".to_string()),
            PhaseEnd::Failed {
                reason: "no".to_string(),
            },
        )
    });
    assert!(!live(&failed, &tree(&["a"])).group_finish_started(GROUP));
}

#[test]
fn a_record_that_cannot_be_read_fails_the_read_before_the_checks() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    writer
        .transact(|tx| {
            tx.kv(KV_NAMESPACE)
                .put(&group_key(GROUP), toml::Value::Integer(1))
        })
        .unwrap();
    let store = GroupStore::local(writer);
    let error = smol::block_on(GroupFinishes::read(&store, &tree(&["a", "b"]))).unwrap_err();
    assert!(
        format!("{error:#}").contains("reading the run records of the branch groups"),
        "{error:#}"
    );
}

#[test]
fn a_tree_without_branch_groups_reads_no_record() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    // A record that cannot be read is never read: no task of the tree owns a branch.
    writer
        .transact(|tx| {
            tx.kv(KV_NAMESPACE)
                .put(&group_key(GROUP), toml::Value::Integer(1))
        })
        .unwrap();
    let store = GroupStore::local(writer);
    let plain = DefinitionTree::parse_files([
        (
            RelPath::new("project.toml".to_string()).unwrap(),
            b"schema = 1\nid = \"p\"\ntitle = \"P\"\n".to_vec(),
        ),
        (
            RelPath::new("task.toml".to_string()).unwrap(),
            task_toml("top", "").into_bytes(),
        ),
    ])
    .unwrap();
    assert_eq!(
        smol::block_on(GroupFinishes::read(&store, &plain)).unwrap(),
        GroupFinishes::default()
    );
}

use std::sync::Arc;

use bongos_project_repo::{Location, StateApplyHooks, StateStore, StateWriter};
use bongos_project_repo_model::checks::{
    CheckOutcome, GroupsInput, LiveFacts, group_branches, group_finish_has_started,
};
use bongos_project_repo_model::{DefinitionTree, RelPath};
use bongos_work_model::groups::{self, GroupRunId, PhaseEnd};
use tempfile::TempDir;

use super::GroupLiveSource;
use crate::group_store::GroupStore;

const GROUP: &str = "g";

fn store(root: &TempDir) -> Arc<GroupStore> {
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
    let writer: Arc<StateWriter> =
        Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap());
    Arc::new(GroupStore::local(writer))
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

fn live(store: &Arc<GroupStore>) -> LiveFacts {
    let mut live = LiveFacts::default();
    live.register(Arc::new(GroupLiveSource::over(store.clone())));
    live
}

fn land(store: &Arc<GroupStore>, master: &DefinitionTree, new: &DefinitionTree) -> CheckOutcome {
    group_branches(&GroupsInput {
        master,
        new,
        live: &live(store),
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
    assert!(!live(&store).group_finish_started(GROUP));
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
    assert!(live(&store).group_finish_started(GROUP));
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
    assert!(live(&store).group_finish_started(GROUP));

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
    assert!(!live(&failed).group_finish_started(GROUP));
}

#[test]
fn a_group_source_with_no_store_reads_as_not_started() {
    let mut facts = LiveFacts::default();
    facts.register(Arc::new(GroupLiveSource::lazy(|| None)));
    assert!(!facts.group_finish_started(GROUP));
}

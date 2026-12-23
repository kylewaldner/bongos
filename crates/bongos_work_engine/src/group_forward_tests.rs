use std::sync::Arc;

use bongos_project_repo::{Location, StateApplyHooks, StateStore};
use bongos_work_model::groups::{GroupJob, GroupOp, GroupRecord, GroupRefusal, Phase};
use tempfile::TempDir;

use super::{GroupCall, GroupReply, GroupRequest, serve};
use crate::group_store::GroupStore;

const GROUP: &str = "01890a5d-0000-7000-8000-000000000001";

fn store(root: &TempDir) -> GroupStore {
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
    GroupStore::local(Arc::new(
        StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap(),
    ))
}

/// Sends `call` through its JSON form, as a client does, and reads the answer the same way.
async fn over_the_wire(store: &GroupStore, call: GroupCall) -> GroupReply {
    let request = GroupRequest {
        project: "project-1".to_string(),
        group: GROUP.to_string(),
        call,
    };
    let sent: GroupRequest =
        serde_json::from_value(serde_json::to_value(&request).unwrap()).unwrap();
    let answer = serve(store, &sent.group, sent.call).await.unwrap();
    GroupReply::from_value(answer.to_value().unwrap()).unwrap()
}

#[test]
fn an_update_request_is_written_by_the_writer_and_read_back() {
    let root = TempDir::new().unwrap();
    let store = store(&root);
    smol::block_on(async {
        let applied = over_the_wire(
            &store,
            GroupCall::Apply {
                op: GroupOp::update_requested_now(),
            },
        )
        .await
        .into_transition()
        .unwrap()
        .unwrap();
        assert!(applied.update.is_some());
        let read = over_the_wire(&store, GroupCall::Read)
            .await
            .into_record()
            .unwrap();
        assert_eq!(read, applied);
    });
}

#[test]
fn a_refusal_crosses_the_wire_and_writes_nothing() {
    let root = TempDir::new().unwrap();
    let store = store(&root);
    smol::block_on(async {
        let refused = over_the_wire(
            &store,
            GroupCall::Apply {
                op: GroupOp::Retake {
                    job: GroupJob::Design,
                },
            },
        )
        .await
        .into_transition()
        .unwrap();
        assert_eq!(
            refused,
            Err(GroupRefusal::NotFailed {
                job: GroupJob::Design
            })
        );
        assert_eq!(store.read(GROUP).await.unwrap(), GroupRecord::default());
    });
}

#[test]
fn retake_or_finish_is_decided_on_the_record_the_writer_holds() {
    let root = TempDir::new().unwrap();
    let store = store(&root);
    smol::block_on(async {
        let first = over_the_wire(
            &store,
            GroupCall::Apply {
                op: GroupOp::RetakeOrFinish,
            },
        )
        .await
        .into_transition()
        .unwrap()
        .unwrap();
        assert!(first.finish_requested);
        assert_eq!(first.finish, Phase::NotRun);
    });
}

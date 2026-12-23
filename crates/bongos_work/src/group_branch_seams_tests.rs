//! The production seams of the group branch commands: the group-store-backed records, the
//! remote that needs a checkout, and what `install_production_seams` puts in place.

use std::sync::Arc;

use anyhow::Result;
use bongos_project_repo::{Location, StateApplyHooks, StateStore};
use bongos_work_engine::group_store::GroupStore;
use bongos_work_model::groups::{self, GroupJob, GroupRecord, GroupRunId, Phase, Transition};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::TestAppContext;
use tempfile::TempDir;

use crate::group_branch_commands::{
    FinishStarted, FinishStarter, GitRemote, GroupRecords, RemoteBranches, StoreRecords,
    install_production_seams, seams,
};

const GROUP: &str = "01890a5d-0000-7000-8000-000000000001";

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
    let writer = StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap();
    Arc::new(GroupStore::local(Arc::new(writer)))
}

fn start_r1(record: &GroupRecord) -> Transition {
    groups::finish_started(record, GroupRunId("r1".to_string()))
}

#[gpui::test]
async fn the_store_records_read_the_default_and_keep_what_a_transition_writes(
    _cx: &mut TestAppContext,
) {
    let root = TempDir::new().unwrap();
    let records = StoreRecords(store(&root));

    let before = records.read(GROUP.to_string()).await.unwrap();
    assert!(matches!(before.phase(GroupJob::Finish), Phase::NotRun));

    let applied = records
        .apply(GROUP.to_string(), Box::new(groups::finish_requested))
        .await
        .unwrap();
    assert!(applied.is_ok());
    assert!(
        records
            .read(GROUP.to_string())
            .await
            .unwrap()
            .finish_requested
    );

    let started = records
        .apply(GROUP.to_string(), Box::new(start_r1))
        .await
        .unwrap();
    assert!(started.is_ok());
    assert!(matches!(
        records
            .read(GROUP.to_string())
            .await
            .unwrap()
            .phase(GroupJob::Finish),
        Phase::Running { .. }
    ));

    // A refusal is the answer, not an error, and writes nothing.
    let refused = records
        .apply(GROUP.to_string(), Box::new(groups::finish_requested))
        .await
        .unwrap();
    assert!(refused.is_err());
}

#[gpui::test]
async fn the_git_remote_needs_a_checkout(_cx: &mut TestAppContext) {
    let asked = GitRemote.exists(None, "group/x".to_string()).await;
    assert!(asked.is_err());
}

struct Counting;

impl FinishStarter for Counting {
    fn start(&self, _group: String) -> BoxFuture<'static, Result<FinishStarted>> {
        async { Ok(FinishStarted::Started) }.boxed()
    }
}

#[gpui::test]
fn production_seams_install_the_remote_and_the_starter(cx: &mut TestAppContext) {
    cx.update(|cx| {
        install_production_seams(Some(Arc::new(Counting)), cx);
        let installed = seams(cx);
        assert!(
            installed.records.is_none(),
            "records are opened per project"
        );
        assert!(installed.remote.is_some());
        assert!(installed.starter.is_some());
    });
}

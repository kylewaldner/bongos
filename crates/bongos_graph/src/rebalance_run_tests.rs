//! `GraphRebalance::run` against a real engine: the rebalancer workflow of the open project
//! starts as a project run on a snapshot of master's verified commit, started by the asker's
//! kind, with no inputs; a project that is not open is refused.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use bongos_project_repo::{LoadedProject, ProjectRepositorySettings};
use bongos_work_model::store::{Project, Task, WorkTree};
use bongos_work_model::{Kind, TaskFile};
use bongos_workflow::WorkflowEngine;
use bongos_workflow::lifecycle::{Lifecycle, RunWorktrees};
use bongos_workflow::runtime::fake::FakeRunner;
use bongos_workflow::task_link::{TaskWrites, WriteCommand};
use bongos_workflow::worktrees::{RunWorktree, TaskCheckout, WorktreeError};
use bongos_workflow::{EngineRunner, WorkflowsSettings};
use bongos_workflow_model::LayerDirs;
use bongos_workflow_model::record::{RunSubject, RunTreeRecord, StartedBy};
use gpui::TestAppContext;
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::rebalance_run::{GraphRebalance, RebalanceBy};
use crate::test_support::*;

/// A rebalancer: its verify node uses the built-in; the project's own copy of `rebalance`, with
/// none of the inputs only a landing check fills.
const REBALANCER: &str = r#"schema = 1
name = "rebalance"
start = "verify"

[nodes.verify]
kind = "program"
use = "rebalance-verify"
output = { result = { type = "choice", values = ["ok", "revise"] }, problems = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

/// No run here has a task, so no worktree is ever made.
struct NoWorktrees;

impl RunWorktrees for NoWorktrees {
    fn create(
        &mut self,
        _: &TaskCheckout,
        _: &str,
        _: u32,
        _: &WorkflowsSettings,
    ) -> Result<RunWorktree, WorktreeError> {
        Err(WorktreeError::NotStarted)
    }
}

/// The tree the engine reads, never written.
struct FixedTree(Arc<WorkTree>);

impl TaskWrites for FixedTree {
    fn tree(&self, _: &gpui::App) -> Option<Arc<WorkTree>> {
        Some(self.0.clone())
    }

    fn write(
        &self,
        _: bongos_work_model::commands::Context,
        _: WriteCommand,
        _: &mut gpui::App,
    ) -> gpui::Task<Result<bongos_work_model::commands::Change, bongos_work_engine::WriteError>>
    {
        gpui::Task::ready(Err(bongos_work_engine::WriteError::Off))
    }

    fn merge_is_ship(&self, _: &Task, _: &gpui::App) -> bool {
        true
    }
}

/// An engine over a tree whose one project is the repository `repo`, which is open in the app.
fn engine_over(repo: &bongos_project_repo::ProjectRepo, cx: &mut TestAppContext) -> WorkflowEngine {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        WorkflowsSettings::register(cx);
    });
    let mut top = TaskFile::new("Invoicing", Kind::Other);
    top.id = "top".to_string();
    let task = Task {
        slug: "invoicing".to_string(),
        dir: repo.location().files.clone(),
        file: Some(top),
        artifacts: None,
        errors: Vec::new(),
        definition: Some(PathBuf::from(".")),
        pending: None,
        needs_conversion: false,
        done_hold: None,
        broken_edges: Vec::new(),
        files: BTreeMap::<PathBuf, SystemTime>::new(),
        hashes: BTreeMap::new(),
        children: Vec::new(),
    };
    let tree = WorkTree {
        projects: vec![Project {
            slug: "invoicing".to_string(),
            file: None,
            task,
        }],
        ..WorkTree::default()
    };
    let settings = WorkflowsSettings {
        enabled: true,
        min_free_disk_mb: 0,
        ..WorkflowsSettings::default()
    };
    let lifecycle = Lifecycle::new(
        Box::new(FakeRunner::new()) as EngineRunner,
        Box::new(NoWorktrees),
        settings,
    );
    WorkflowEngine::with_lifecycle(LayerDirs::default(), lifecycle)
        .with_task_writes(Arc::new(FixedTree(Arc::new(tree))))
}

// D10 step 1: the command starts the project's rebalancer through the engine, on a snapshot of
// master's verified commit, by the asker's kind, and returns the run.
#[gpui::test]
async fn graph_rebalance_starts_the_project_rebalancer_on_a_snapshot_of_master(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let repo = project_with(&root, &[("workflows/rebalance/workflow.toml", REBALANCER)]);
    let engine = engine_over(&repo, cx);
    let _open = cx.update(|cx| {
        cx.set_global(engine.clone());
        ProjectRepositorySettings::register(cx);
        bongos_work_engine::project_repos::register_project_repo(
            LoadedProject::new(repo.clone()),
            cx,
        )
    });
    cx.run_until_parked();

    for (by, started_by) in [
        (RebalanceBy::Person, StartedBy::Person),
        (RebalanceBy::Host, StartedBy::Host),
    ] {
        let outcome = cx
            .update(|cx| GraphRebalance::run(PROJECT_ID, by, cx))
            .await
            .unwrap();
        assert_eq!(outcome.workflow, "rebalance");
        let lifecycle = engine.test_lifecycle();
        let record = lifecycle.record(&outcome.run_id).unwrap();
        assert_eq!(record.started_by, started_by);
        assert_eq!(
            record.subject,
            RunSubject::Project {
                id: "top".to_string()
            }
        );
        let Some(RunTreeRecord::Snapshot { path }) = &record.tree else {
            panic!("expected a snapshot, got {:?}", record.tree);
        };
        assert!(path.join("definitions/project.toml").is_file());
        assert!(path.starts_with(repo.location().state.join("pins")));
        assert_eq!(record.definitions.as_ref(), Some(path));
    }

    let refused = cx
        .update(|cx| GraphRebalance::run("no-such-project", RebalanceBy::Host, cx))
        .await
        .unwrap_err();
    assert!(
        format!("{refused:#}").contains("is not open"),
        "{refused:#}"
    );
}

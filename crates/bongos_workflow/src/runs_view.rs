//! A read-only view of the engine's runs, lent to the closure of [`WorkflowEngine::read`] while
//! it holds the runs lock. It only reads: nothing here hands out the lifecycle or its runtime.
//!
//! [`WorkflowEngine::read`]: crate::WorkflowEngine::read

use std::path::{Path, PathBuf};

use bongos_workflow_model::{Definition, Event, NodeKey, RunState, RunToml};

use crate::consent::Grant;
use crate::engine::EngineRunner;
use crate::lifecycle::{Lifecycle, ProjectRunFacts, RunId, RunStatus, ShownRun};
use crate::runtime::{GivenBack, RunBinding};
use crate::worktrees::RunWorktree;

/// The runs as [`crate::WorkflowEngine::read`] shows them; each method reads the lifecycle's
/// method of the same name.
pub struct RunsView<'a> {
    lifecycle: &'a Lifecycle<EngineRunner>,
}

impl<'a> RunsView<'a> {
    pub(crate) fn new(lifecycle: &'a Lifecycle<EngineRunner>) -> Self {
        Self { lifecycle }
    }

    /// The lifecycle behind the view, for the crate's generic readers.
    pub(crate) fn lifecycle(&self) -> &'a Lifecycle<EngineRunner> {
        self.lifecycle
    }

    /// The replayed state of the current attempt of `run`.
    pub fn state(&self, run: &str) -> Option<RunState> {
        self.lifecycle.state(run)
    }

    /// The record of `run` as written to `run.toml`.
    pub fn record(&self, run: &str) -> Option<&RunToml> {
        self.lifecycle.record(run)
    }

    pub fn status(&self, run: &str) -> Option<RunStatus> {
        self.lifecycle.status(run)
    }

    /// The directory of the current attempt of `run`.
    pub fn current_attempt_dir(&self, run: &str) -> Option<PathBuf> {
        self.lifecycle.current_attempt_dir(run)
    }

    pub fn consent_grant(&self, run: &str) -> Option<Grant> {
        self.lifecycle.consent_grant(run)
    }

    pub fn consent_question(&self, run: &str) -> Option<String> {
        self.lifecycle.consent_question(run)
    }

    /// The run worktree of the current attempt of `run`.
    pub fn worktree(&self, run: &str) -> Option<&RunWorktree> {
        self.lifecycle.worktree(run)
    }

    /// The directory of `run`'s record.
    pub fn run_dir(&self, run: &str) -> Option<&Path> {
        self.lifecycle.run_dir(run)
    }

    /// The task `run` belongs to.
    pub fn task_of(&self, run: &str) -> Option<&str> {
        self.lifecycle.task_of(run)
    }

    /// Every run this process drives, active or over, in start order.
    pub fn all_runs(&self) -> Vec<RunId> {
        self.lifecycle.all_runs()
    }

    /// Every active run, in start order.
    pub fn active_runs(&self) -> Vec<RunId> {
        self.lifecycle.active_runs()
    }

    /// The active runs a lane may see, pick or count: every active run but a test-mode one.
    pub fn lane_runs(&self) -> Vec<RunId> {
        self.lifecycle.lane_runs()
    }

    pub fn is_test_run(&self, run: &str) -> bool {
        self.lifecycle.is_test_run(run)
    }

    /// The active run of `task_id`, if any.
    pub fn active_run_id(&self, task_id: &str) -> Option<RunId> {
        self.lifecycle.active_run_id(task_id)
    }

    pub fn open_gates(&self, run: &str) -> Vec<NodeKey> {
        self.lifecycle.open_gates(run)
    }

    /// What a project run works on and where; `None` for a task run.
    pub fn project_run(&self, run: &str) -> Option<ProjectRunFacts> {
        self.lifecycle.project_run(run)
    }

    /// The runs whose directory is under `dir` (a project's files), in start order.
    pub fn runs_under(&self, dir: &Path) -> Vec<RunId> {
        self.lifecycle.runs_under(dir)
    }

    pub fn binding(&self, run: &str) -> Option<RunBinding> {
        self.lifecycle.binding(run)
    }

    /// A run this process drives; `None` for an observed one.
    pub fn run(&self, run: &str) -> Option<ShownRun<'_>> {
        self.lifecycle.run(run)
    }

    /// A run shown in the views, driven here or observed.
    pub fn shown(&self, run: &str) -> Option<ShownRun<'_>> {
        self.lifecycle.shown(run)
    }

    /// Every run shown in the views, in start order.
    pub fn shown_runs(&self) -> Vec<RunId> {
        self.lifecycle.shown_runs()
    }

    /// Every active run of [`Self::shown_runs`], in that order.
    pub fn shown_active_runs(&self) -> Vec<RunId> {
        self.lifecycle.shown_active_runs()
    }

    /// The event log of the current attempt of `run`.
    pub fn events(&self, run: &str) -> Option<&[Event]> {
        self.lifecycle.runtime().events(run)
    }

    /// The definition `run` runs.
    pub fn definition(&self, run: &str) -> Option<&Definition> {
        self.lifecycle.runtime().definition(run)
    }

    /// What `run` was given back, while it is not over.
    pub fn given_back(&self, run: &str) -> Option<&GivenBack> {
        self.lifecycle.runtime().given_back(run)
    }
}

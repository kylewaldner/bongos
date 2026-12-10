//! A real [`WorkflowEngine`] over a scripted runner, for the tests of other crates (with the
//! `test-support` feature). Nodes finish with the results the test scripted; run worktrees are
//! plain directories; tasks are the ones of the app's work store. The test moves the engine on with
//! [`ScriptedEngine::step`] and writes the files a node would have written itself.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bongos_workflow_model::LayerDirs;
use bongos_workflow_model::layers::DEFINITION_FILE;
use gpui::App;
use settings::Settings as _;

use crate::WorkflowsSettings;
use crate::builtin_merge::{MergeRefusal, MergeRequest};
use crate::engine::{EngineRunner, WorkflowEngine};
use crate::lifecycle::{Lifecycle, Refusal, RunId, RunWorktrees, StartRequest};
use crate::runtime::Runner;
use crate::runtime::fake::FakeRunner;
use crate::shipped::{Template, files_of};
use crate::task_link::{MERGE_GATE, gate_key};
use crate::worktrees::{RunWorktree, TaskCheckout, WorktreeError};

/// Run worktrees as plain directories under `root`.
struct DirWorktrees {
    root: PathBuf,
}

impl RunWorktrees for DirWorktrees {
    fn create(
        &mut self,
        task: &TaskCheckout,
        run_id: &str,
        attempt: u32,
        _settings: &WorkflowsSettings,
    ) -> Result<RunWorktree, WorktreeError> {
        let run_dir = self.root.join(format!("{}-{run_id}-{attempt}", task.slug));
        let path = run_dir.join("run");
        fs::create_dir_all(&path).map_err(|_| WorktreeError::NotStarted)?;
        Ok(RunWorktree {
            git_dir: run_dir.join("git"),
            run_dir,
            path,
            branch: format!("run-{attempt}"),
        })
    }
}

/// The scripted runner, shared so a test can still script it once the engine boxed it.
struct SharedRunner(Arc<Mutex<FakeRunner>>);

impl Runner for SharedRunner {
    fn start(
        &mut self,
        run: &str,
        definition: &bongos_workflow_model::Definition,
        key: &bongos_workflow_model::NodeKey,
        try_number: u32,
    ) -> Result<crate::process::ProcessRecord, bongos_workflow_model::Failure> {
        self.0
            .lock()
            .unwrap()
            .start(run, definition, key, try_number)
    }

    fn start_process(
        &mut self,
        run: &str,
        key: &bongos_workflow_model::NodeKey,
        try_number: u32,
        request: &crate::runtime::ProcessRequest,
    ) -> Result<crate::process::ProcessRecord, bongos_workflow_model::Failure> {
        self.0
            .lock()
            .unwrap()
            .start_process(run, key, try_number, request)
    }

    fn poll(&mut self) -> Vec<crate::runtime::Finish> {
        self.0.lock().unwrap().poll()
    }

    fn stop(&mut self, tries: &[(String, bongos_workflow_model::NodeKey)]) {
        self.0.lock().unwrap().stop(tries)
    }

    fn merge_branch(
        &mut self,
        run: &str,
        join: &str,
        branch: &bongos_workflow_model::scheduler::Branch,
    ) -> Result<String, bongos_workflow_model::Failure> {
        self.0.lock().unwrap().merge_branch(run, join, branch)
    }
}

/// A real engine, the app's global, whose nodes finish as scripted.
pub struct ScriptedEngine {
    pub engine: WorkflowEngine,
}

impl ScriptedEngine {
    /// Makes the engine the app's global. `root` holds the run worktrees and the definitions of
    /// `shipped` (the shipped templates the test wants to run). Every try finishes at the next
    /// step with the result scripted for its node (`script`). Registers and turns on the
    /// workflows settings when the app has none.
    pub fn install(
        root: &Path,
        shipped: &[&Template],
        script: impl FnOnce(&mut FakeRunner),
        cx: &mut App,
    ) -> Self {
        if cx.try_global::<settings::SettingsStore>().is_none() {
            let store = settings::SettingsStore::test(cx);
            cx.set_global(store);
        }
        WorkflowsSettings::register(cx);
        let profile = root.join("workflows");
        for template in shipped {
            let dir = profile.join(template.dir);
            for (relative, contents) in files_of(template) {
                let path = dir.join(relative);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, contents).unwrap();
            }
            assert!(dir.join(DEFINITION_FILE).is_file());
        }
        let mut runner = FakeRunner::new();
        runner.auto_finish = true;
        script(&mut runner);
        let runner = Arc::new(Mutex::new(runner));
        let mut settings = WorkflowsSettings {
            enabled: true,
            min_free_disk_mb: 0,
            ..WorkflowsSettings::default()
        };
        settings.limits.retries = 0;
        let lifecycle = Lifecycle::new(
            Box::new(SharedRunner(runner)) as EngineRunner,
            Box::new(DirWorktrees {
                root: root.join("runs"),
            }),
            settings,
        );
        let engine = WorkflowEngine::with_lifecycle(
            LayerDirs {
                profile: Some(profile),
                ..LayerDirs::default()
            },
            lifecycle,
        )
        .with_merger(Arc::new(|_: &MergeRequest| {
            Ok::<String, MergeRefusal>("abc123".to_string())
        }));
        cx.set_global(engine.clone());
        Self { engine }
    }

    /// Starts a run.
    pub fn start(&self, request: StartRequest, cx: &mut App) -> Result<RunId, Refusal> {
        self.engine.start(request, cx)
    }

    /// Approves the merge of `run`, which a run in its own worktree waits at once its nodes are
    /// done; the merge itself is not made.
    pub fn approve_merge(&self, run: &RunId, cx: &mut App) {
        self.engine
            .approve(run, &gate_key(MERGE_GATE), None, cx)
            .expect("the run waits at the merge gate");
    }

    /// One pass of the engine: nodes advance and the events reach the observers. Whether
    /// anything changed.
    pub fn step(&self, cx: &mut App) -> bool {
        let changed = self.engine.lifecycle().tick();
        self.engine.publish(cx);
        changed
    }
}

//! The real sides of the hooks: the host that reads the app's repositories, settings and lane
//! locations, and the runner that starts a hook as feature 20's program step.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use bongos_confine::{HostGit, TreeAccess, TreeGit};
use bongos_lanes::{CurrentJobTrees, LaneProfiles, LocationInputs, resolve_lane, table_lane_ids};
use bongos_lanes_model::{LaneId, LaneTable, TokenValues, parse_accepting};
use bongos_project_repo::StateWriter;
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_work_engine::project_repos::OpenProjectRepos;
use bongos_workflow::WorkflowsSettings;
use bongos_workflow::process::ProcessRecord;
use bongos_workflow::runner_program::{
    Interpreter, NO_RESULT, ProgramCaps, ProgramNode, ProgramRunner,
};
use bongos_workflow_model::state_doc::{Paths, RunInfo, StateDoc};
use bongos_workflow_model::unsandboxed::{AllowedBy, Mode, Permit};
use bongos_workflow_model::{FailureReason, NodeKey, OutputSchema};
use futures::channel::oneshot;
use gpui::{App, AppContext as _, Task};
use serde_json::Value;
use settings::Settings as _;

use crate::hooks::{
    Definitions, HookConfig, HookExit, HookHost, HookLaunch, HookRunner, Started, Surroundings,
};
use crate::references::LANE_TABLE_KEYS;
use crate::settings::HooksSettings;

/// How often a running hook's process is looked at.
const POLL: Duration = Duration::from_millis(200);

/// The hooks' host in the app.
#[derive(Default)]
pub struct SystemHookHost;

fn repository(project: &str, cx: &App) -> Option<bongos_project_repo::ProjectRepo> {
    OpenProjectRepos::listed(cx)
        .into_iter()
        .map(|loaded| loaded.repo().clone())
        .find(|repo| repo.location().id == project)
}

impl HookHost for SystemHookHost {
    fn definitions(
        &self,
        project: &str,
        commit: Option<&str>,
        cx: &mut App,
    ) -> Task<Result<Option<Rc<Definitions>>, String>> {
        let Some(repo) = repository(project, cx) else {
            return Task::ready(Err(format!("project {project} has no open repository")));
        };
        let commit = match commit {
            Some(commit) => commit.to_string(),
            None => match repo.verified_commit() {
                Ok(Some(commit)) => commit.0,
                Ok(None) => return Task::ready(Ok(None)),
                Err(error) => return Task::ready(Err(format!("{error:#}"))),
            },
        };
        cx.spawn(async move |cx| {
            let pin = repo
                .materialize(&commit)
                .await
                .map_err(|error| format!("{error:#}"))?;
            let dir = pin.path().join(DEFINITIONS_DIR);
            let table = dir
                .join(bongos_lanes::LANES_FOLDER)
                .join(bongos_lanes::LANES_FILE);
            let lanes_toml = cx
                .background_spawn(async move { std::fs::read_to_string(table).ok() })
                .await;
            Ok(Some(Rc::new(Definitions {
                lanes_toml,
                dir,
                keep: Some(Box::new(pin)),
            })))
        })
    }

    fn surroundings(
        &self,
        project: &str,
        lane: &LaneId,
        lanes_toml: &str,
        cx: &App,
    ) -> Surroundings {
        let Ok(table) = parse_accepting(lanes_toml, &LANE_TABLE_KEYS) else {
            return Surroundings::default();
        };
        let Ok(inputs) = LocationInputs::from_app(project, cx) else {
            return Surroundings::default();
        };
        let profile = LaneProfiles::source(cx);
        let binding = bongos_lanes::binding_of(&table, lane);
        let Ok(locations) =
            resolve_lane(&inputs, &table.locations, binding, lane, profile.as_deref())
        else {
            return Surroundings::default();
        };
        let dirs: BTreeMap<String, PathBuf> = locations
            .dir_values(&[])
            .into_iter()
            .map(|(name, path)| (name, PathBuf::from(path)))
            .collect();
        let current = CurrentJobTrees::of(lane, cx);
        let (tree, other_trees) = match current {
            Some(trees) => (
                Some(trees.primary().to_path_buf()),
                trees
                    .iter()
                    .filter(|(_, path)| *path != trees.primary())
                    .map(|(_, path)| path.to_path_buf())
                    .collect(),
            ),
            None => {
                let mut trees: Vec<PathBuf> = binding
                    .into_iter()
                    .flat_map(|binding| binding.trees.iter())
                    .filter_map(|tree| {
                        locations
                            .get(&bongos_lanes::tree_name(&tree.repo, false))
                            .map(|location| location.path.clone())
                    })
                    .collect();
                let first = (!trees.is_empty()).then(|| trees.remove(0));
                (first, trees)
            }
        };
        let values = TokenValues {
            lane: lane.to_string(),
            kind: lane.kind.clone(),
            lane_index: lane.index,
            project: project
                .chars()
                .filter(char::is_ascii_hexdigit)
                .take(12)
                .collect(),
            repo: String::new(),
            live_lanes: 1,
            cpus: std::thread::available_parallelism().map_or(1, |cpus| cpus.get() as u32),
            dirs: dirs
                .iter()
                .map(|(name, path)| (name.clone(), path.to_string_lossy().into_owned()))
                .collect(),
        };
        let profile_env = profile
            .as_ref()
            .map(|profile| profile.env(project, lane))
            .unwrap_or_default();
        let env = binding
            .and_then(|binding| bongos_lanes::tip_env(binding, &values, &profile_env).ok())
            .unwrap_or(profile_env);
        Surroundings {
            tree,
            other_trees,
            dirs,
            env,
        }
    }

    fn effective_lanes(
        &self,
        project: &str,
        lanes_toml: Option<&str>,
        cx: &App,
    ) -> Option<Vec<LaneId>> {
        let table = match lanes_toml {
            Some(text) => parse_accepting(text, &LANE_TABLE_KEYS).ok()?,
            None => LaneTable::implicit(),
        };
        let profile = LaneProfiles::source(cx);
        let scope = bongos_lanes::EngineScope::current(cx);
        Some(table_lane_ids(&table, project, profile.as_deref(), &scope))
    }

    fn files_dir(&self, project: &str) -> Option<PathBuf> {
        bongos_project_repo::RepositoryLocations::load(
            bongos_project_repo::RepositoryLocations::default_path(),
        )
        .ok()?
        .location(project)
        .map(|location| location.files.clone())
    }

    fn logs_dir(&self) -> PathBuf {
        paths::logs_dir().clone()
    }

    fn writer(&self, project: &str, cx: &App) -> Option<Arc<StateWriter>> {
        repository(project, cx)?
            .state()
            .and_then(|state| state.writer())
            .cloned()
    }

    fn config(&self, cx: &App) -> HookConfig {
        let settings = HooksSettings::get_global(cx);
        HookConfig {
            timeout: settings.timeout,
            output_tail_bytes: usize::try_from(settings.output_tail_bytes).unwrap_or(usize::MAX),
        }
    }

    fn now(&self) -> String {
        chrono::Utc::now().to_rfc3339()
    }
}

/// Stops a hook's program when dropped.
struct StopOnDrop {
    runner: ProgramRunner,
    run: String,
    key: NodeKey,
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.runner.stop(&[(self.run.clone(), self.key.clone())]);
    }
}

/// Runs a hook as feature 20's program step.
#[derive(Default)]
pub struct ProgramHookRunner {
    interpreter: RefCell<Option<Result<Interpreter, String>>>,
}

fn read_output(dir: &std::path::Path) -> String {
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap_or_default();
    let mut output = read(bongos_workflow::runner_program::STDOUT_FILE);
    output.push_str(&read(bongos_workflow::runner_program::STDERR_FILE));
    output
}

fn read_exit(dir: &std::path::Path) -> Option<i32> {
    let text =
        std::fs::read_to_string(dir.join(bongos_workflow::runner_program::SUMMARY_FILE)).ok()?;
    let summary: Value = serde_json::from_str(&text).ok()?;
    i32::try_from(summary.get("exit")?.as_i64()?).ok()
}

impl HookRunner for ProgramHookRunner {
    fn start(&self, launch: HookLaunch, cx: &mut App) -> Result<Started, String> {
        let settings = WorkflowsSettings::get_global(cx).programs.clone();
        let base_env: BTreeMap<String, String> = std::env::vars().collect();
        let interpreter = self
            .interpreter
            .borrow_mut()
            .get_or_insert_with(|| {
                Interpreter::find(settings.python.as_deref(), &base_env)
                    .map_err(|failure| failure.detail)
            })
            .clone()?;
        for dir in [&launch.record_dir, &launch.scratch] {
            std::fs::create_dir_all(dir)
                .map_err(|error| format!("making {}: {error}", dir.display()))?;
        }
        let key = NodeKey::new(&launch.point, 1);
        let mut node = program_node(&launch, &settings.unsandboxed)?;
        node.host_git.protected = bongos_project_repo::project_hooks_or_install(cx)
            .protected_locations
            .clone();
        let mut runner = ProgramRunner::new(interpreter, base_env);
        let record = runner
            .start(&launch.owner, &key, 1, node)
            .map_err(|failure| failure.detail)?;
        let (sender, receiver) = oneshot::channel();
        let dir = launch.record_dir.clone();
        let partial_dir = dir.clone();
        let background = cx.background_executor().clone();
        let run = launch.owner.clone();
        let task = cx.foreground_executor().spawn(async move {
            let mut guard = StopOnDrop { runner, run, key };
            loop {
                background.timer(POLL).await;
                let Some(finish) = guard.runner.poll().pop() else {
                    continue;
                };
                let exit = read_exit(&dir);
                let output = read_output(&dir);
                let failure = failure_of(finish.outcome);
                sender
                    .send(HookExit {
                        exit,
                        failure,
                        output,
                    })
                    .ok();
                return;
            }
        });
        Ok(Started {
            process: Some(ProcessRecord {
                pid: record.pid,
                start_time: record.start_time,
            }),
            done: receiver,
            partial_output: Box::new(move || read_output(&partial_dir)),
            guard: Box::new(task),
        })
    }
}

/// The program step of a hook: its script in its working directory, writable there and in the
/// directories it was given, with no result to give back.
fn program_node(launch: &HookLaunch, mode: &Mode) -> Result<ProgramNode, String> {
    let schema = OutputSchema::from_fields(&[])?;
    let state = StateDoc {
        inputs: BTreeMap::new(),
        results: BTreeMap::new(),
        run: RunInfo {
            id: launch.owner.clone(),
            workflow: format!("hook {}", launch.point),
            todo: None,
            task_id: String::new(),
            task_dir: launch.cwd.clone(),
            branch: String::new(),
            run_branch: String::new(),
            passes: BTreeMap::new(),
            cost_usd: 0.0,
        },
        graph_edits: BTreeMap::new(),
        settings: Value::Null,
        paths: Paths {
            worktree: launch.cwd.clone(),
            scratch: launch.scratch.clone(),
            trees: BTreeMap::new(),
            files_dir: None,
        },
        files: BTreeMap::new(),
    };
    let git = if launch.cwd.join(".git").exists() {
        TreeGit::ReadOnly
    } else {
        TreeGit::None
    };
    let permit = if *mode == Mode::Allow {
        Permit::Allowed(AllowedBy::Setting)
    } else {
        Permit::Refuse
    };
    Ok(ProgramNode {
        script: launch.script.clone(),
        output: Vec::new(),
        schema: Arc::new(schema),
        failure_reasons: Vec::new(),
        permissions: launch.permissions.clone(),
        caps: ProgramCaps {
            max_minutes: u32::MAX,
            // The hook's own cap is the caller's; this one never fires.
            max_time: Duration::from_secs(60 * 60 * 24 * 365),
            max_output_bytes: 10 * 1024 * 1024,
        },
        polls: None,
        read_roots: Vec::new(),
        state,
        worktree: launch.cwd.clone(),
        // A work directory beside the records is kept from them only by the OS sandbox.
        needs_sandbox: launch.own_work_dir,
        env: launch.env.clone(),
        scratch: launch.scratch.clone(),
        declared_dirs: launch.writable.clone(),
        tree_access: TreeAccess::Writable,
        tree_git: git,
        host_git: HostGit::default(),
        try_dir: launch.record_dir.clone(),
        task_id: String::new(),
        task_dir: launch.cwd.clone(),
        node_result: launch.record_dir.join("node-result.json"),
        permit,
        mode: *mode,
        trees: Vec::new(),
        git_credential: None,
        branch_label: None,
        files_dir: None,
    })
}

/// How a finished program counts for a hook: it gives no result, so a missing one is a success.
fn failure_of(outcome: Result<Value, bongos_workflow_model::Failure>) -> Option<String> {
    match outcome {
        Ok(_) => None,
        Err(failure)
            if failure.reason == FailureReason::ProgramResultInvalid
                && failure.detail == NO_RESULT =>
        {
            None
        }
        Err(failure) => Some(failure.detail),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bongos_workflow_model::Failure;

    fn launch(own_work_dir: bool) -> HookLaunch {
        HookLaunch {
            project: "p".to_string(),
            lane: LaneId::new("build", 1),
            point: "before_job".to_string(),
            script: PathBuf::from("/definitions/hook"),
            cwd: PathBuf::from("/files/p/work/hooks-build-1/before_job"),
            own_work_dir,
            writable: Vec::new(),
            env: Vec::new(),
            permissions: Default::default(),
            owner: "tree/build-1".to_string(),
            record_dir: PathBuf::from("/logs/hooks/p/build-1-before_job.run"),
            scratch: PathBuf::from("/logs/hooks/p/build-1-before_job.scratch"),
        }
    }

    #[test]
    fn the_permit_follows_the_mode() {
        let launch = launch(false);
        let allowed = program_node(&launch, &Mode::Allow).unwrap();
        assert!(matches!(
            allowed.permit,
            Permit::Allowed(AllowedBy::Setting)
        ));
        assert_eq!(allowed.mode, Mode::Allow);
        for mode in [Mode::Ask, Mode::Refuse] {
            let node = program_node(&launch, &mode).unwrap();
            assert!(matches!(node.permit, Permit::Refuse), "{mode:?}");
            assert_eq!(node.mode, mode);
        }
    }

    #[test]
    fn only_a_hooks_own_work_directory_needs_the_sandbox() {
        assert!(
            program_node(&launch(true), &Mode::Refuse)
                .unwrap()
                .needs_sandbox
        );
        assert!(
            !program_node(&launch(false), &Mode::Refuse)
                .unwrap()
                .needs_sandbox
        );
    }

    #[test]
    fn a_program_with_no_result_is_a_success() {
        let no_result = Failure::new(FailureReason::ProgramResultInvalid, None, NO_RESULT);
        assert_eq!(failure_of(Err(no_result)), None);
        assert_eq!(failure_of(Ok(Value::Null)), None);
        let other = Failure::new(FailureReason::ProgramResultInvalid, None, "not json");
        assert_eq!(failure_of(Err(other)), Some("not json".to_string()));
        let exited = Failure::new(FailureReason::ProgramExitedNonzero, None, NO_RESULT);
        assert_eq!(failure_of(Err(exited)), Some(NO_RESULT.to_string()));
    }
}

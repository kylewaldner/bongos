//! Project watcher scripts: a `program` declaration's script, run by the watcher host through the
//! workflow program runner with no commands, no network, no MCP and nothing writable but a
//! private scratch directory. With no OS sandbox the runner refuses the script, since nobody can
//! consent for a watcher.
//!
//! The script reads `inputs` of the document at `$BONGOS_STATE` (`snapshot`, `state`, `now`,
//! `thresholds`) and writes `$BONGOS_RESULT` = `{ "lines": [ { "kind", "key", "target", "text" } ],
//! "state": { .. } }`, checked strictly against [`result_schema`].

use bongos_confine::protected::ProtectedLocations;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use bongos_confine::{HostGit, TreeAccess, TreeGit};
use bongos_supervision_model::watchers::{Severity, Target};
use bongos_workflow::runner_program::{Interpreter, ProgramCaps, ProgramNode, ProgramRunner};
use bongos_workflow_model::definition::{FieldType, OutputField, Permissions};
use bongos_workflow_model::state_doc::{Paths, RunInfo};
use bongos_workflow_model::unsandboxed::{Mode, Permit};
use bongos_workflow_model::{NodeKey, OutputSchema, StateDoc, schema};
use serde::Deserialize;
use serde_json::{Value, json};

/// One run of a watcher script.
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptJob {
    pub watcher: String,
    /// The script's path relative to the definitions folder (`watchers/scripts/x.py`).
    pub program: String,
    /// The script's text at the verified commit.
    pub script: String,
    /// `{ snapshot, state, now, thresholds }`.
    pub input: Value,
    /// A private directory for this run, empty, deleted by the host afterwards.
    pub dir: PathBuf,
    /// `watch.script_seconds`.
    pub timeout: Duration,
}

/// Runs watcher scripts; the result is the raw `$BONGOS_RESULT` value, or why there is none.
pub trait ScriptRunner {
    fn run(&mut self, job: &ScriptJob) -> Result<Value, String>;
}

/// The fixed schema of a script's result.
pub fn result_schema() -> &'static OutputSchema {
    static SCHEMA: LazyLock<OutputSchema> = LazyLock::new(|| {
        let id = |name: &str| {
            json!({
                "type": "object",
                "properties": { name: { "type": "string", "minLength": 1 } },
                "required": [name],
                "additionalProperties": false,
            })
        };
        let document = json!({
            "type": "object",
            "properties": {
                "lines": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "kind": { "enum": ["report", "alert"] },
                            "key": { "type": "string", "minLength": 1 },
                            "target": {
                                "oneOf": [
                                    { "const": "project" },
                                    id("run"),
                                    id("lane"),
                                    id("location"),
                                ],
                            },
                            "text": { "type": "string" },
                        },
                        "required": ["kind", "key", "target", "text"],
                        "additionalProperties": false,
                    },
                },
                "state": { "type": "object" },
            },
            "required": ["lines", "state"],
            "additionalProperties": false,
        });
        let field = |name: &str| OutputField {
            name: name.to_string(),
            line: 0,
            field_type: FieldType::Data,
            optional: false,
            outcome: None,
        };
        OutputSchema::compile(document, vec![field("lines"), field("state")])
            .expect("the watcher result schema compiles")
    });
    &SCHEMA
}

/// One line of a script's result.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptLine {
    pub kind: Severity,
    pub key: String,
    pub target: Target,
    pub text: String,
}

/// A script's result once checked.
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptResult {
    pub lines: Vec<ScriptLine>,
    pub state: Value,
}

/// Checks `value` strictly against [`result_schema`] and reads it.
pub fn read_result(value: &Value) -> Result<ScriptResult, String> {
    schema::check(result_schema(), value)
        .map_err(|problems| format!("its result is invalid: {problems}"))?;
    let lines = serde_json::from_value::<Vec<ScriptLine>>(value["lines"].clone())
        .map_err(|error| format!("its result is invalid: {error}"))?;
    Ok(ScriptResult {
        lines,
        state: value["state"].clone(),
    })
}

/// The scripts run by the workflow program runner (feature 20's), confined as a program node
/// with nothing declared.
pub struct ProgramScripts {
    runner: Result<ProgramRunner, String>,
    /// How often the runner is asked whether the script ended.
    poll: Duration,
    /// The locations no script may write.
    protected: ProtectedLocations,
}

impl ProgramScripts {
    /// Finds the Python interpreter in `base_env` (its `PATH`); with none, every script fails
    /// saying so. The scripts are confined away from `protected`.
    pub fn new(base_env: BTreeMap<String, String>, protected: ProtectedLocations) -> Self {
        let runner = Interpreter::find(None, &base_env)
            .map(|interpreter| ProgramRunner::new(interpreter, base_env))
            .map_err(|failure| failure.detail);
        Self {
            protected,
            ..Self::with_runner(runner)
        }
    }

    /// Scripts run by `runner` (a test gives one with its own sandbox probe).
    pub fn with_runner(runner: Result<ProgramRunner, String>) -> Self {
        Self {
            runner,
            poll: Duration::from_millis(20),
            protected: ProtectedLocations::default(),
        }
    }
}

/// The program node a watcher script runs as: its script in a read-only tree of its own, a
/// scratch directory that is the only writable place, no permissions, and a permit that refuses
/// any start without the OS sandbox.
pub fn script_node(job: &ScriptJob) -> Result<ProgramNode, String> {
    let io = |path: &PathBuf, error: std::io::Error| format!("{}: {error}", path.display());
    let tree = job.dir.join("tree");
    let scratch = job.dir.join("scratch");
    let try_dir = job.dir.join("try");
    let script = tree.join(&job.program);
    if let Some(parent) = script.parent() {
        std::fs::create_dir_all(parent).map_err(|error| io(&parent.to_path_buf(), error))?;
    }
    std::fs::create_dir_all(&scratch).map_err(|error| io(&scratch, error))?;
    std::fs::write(&script, &job.script).map_err(|error| io(&script, error))?;
    let inputs = job
        .input
        .as_object()
        .map(|object| {
            object
                .iter()
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect()
        })
        .unwrap_or_default();
    let seconds = job.timeout.as_secs().max(1);
    Ok(ProgramNode {
        script,
        output: result_schema().fields().to_vec(),
        schema: Arc::new(result_schema().clone()),
        failure_reasons: Vec::new(),
        permissions: Permissions {
            commands: Vec::new(),
            network: Vec::new(),
            mcp: Vec::new(),
            line: 0,
        },
        caps: ProgramCaps {
            max_minutes: seconds.div_ceil(60) as u32,
            max_time: job.timeout,
            max_output_bytes: 1024 * 1024,
        },
        polls: None,
        read_roots: Vec::new(),
        state: StateDoc {
            inputs,
            results: BTreeMap::new(),
            run: RunInfo {
                id: format!("watcher-{}", job.watcher),
                workflow: "watcher".to_string(),
                todo: None,
                task_id: String::new(),
                task_dir: job.dir.clone(),
                branch: String::new(),
                run_branch: String::new(),
                passes: BTreeMap::new(),
                cost_usd: 0.0,
            },
            settings: json!({}),
            paths: Paths {
                worktree: tree.clone(),
                scratch: scratch.clone(),
                trees: BTreeMap::new(),
                files_dir: None,
            },
            graph_edits: BTreeMap::new(),
            files: BTreeMap::new(),
        },
        worktree: tree,
        needs_sandbox: false,
        env: Vec::new(),
        node_result: scratch.join("node-result.json"),
        scratch,
        declared_dirs: Vec::new(),
        tree_access: TreeAccess::ReadOnly,
        tree_git: TreeGit::None,
        host_git: HostGit::default(),
        try_dir,
        task_id: String::new(),
        task_dir: job.dir.clone(),
        permit: Permit::Refuse,
        mode: Mode::Refuse,
        trees: Vec::new(),
        git_credential: None,
        branch_label: None,
        files_dir: None,
    })
}

impl ScriptRunner for ProgramScripts {
    fn run(&mut self, job: &ScriptJob) -> Result<Value, String> {
        let runner = self.runner.as_mut().map_err(|reason| reason.clone())?;
        let mut node = script_node(job)?;
        node.host_git.protected = self.protected.clone();
        let run = format!("watcher-{}", job.watcher);
        let key = NodeKey::new(job.watcher.clone(), 1);
        let failure_text = |failure: bongos_workflow_model::Failure| {
            if failure.detail.is_empty() {
                failure.reason.label().to_string()
            } else {
                failure.detail
            }
        };
        runner.start(&run, &key, 1, node).map_err(failure_text)?;
        // The runner's own timer stops the script at `job.timeout`.
        loop {
            if let Some(finish) = runner
                .poll()
                .into_iter()
                .find(|finish| finish.run == run && finish.key == key)
            {
                return finish.outcome.map_err(failure_text);
            }
            std::thread::sleep(self.poll);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_script_node_has_no_permissions_and_only_its_scratch_directory_writable() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let job = ScriptJob {
            watcher: "x".to_string(),
            program: "watchers/scripts/x.py".to_string(),
            script: "print(1)\n".to_string(),
            input: json!({ "now": 1 }),
            dir: dir.path().to_path_buf(),
            timeout: Duration::from_secs(5),
        };
        let node = script_node(&job).expect("the node");
        assert!(node.permissions.commands.is_empty());
        assert!(node.permissions.network.is_empty());
        assert!(node.permissions.mcp.is_empty());
        assert!(node.declared_dirs.is_empty());
        assert!(matches!(node.tree_access, TreeAccess::ReadOnly));
        assert!(matches!(node.permit, Permit::Refuse));
        assert!(matches!(node.mode, Mode::Refuse));
        assert_eq!(node.scratch, dir.path().join("scratch"));
        assert!(node.trees.is_empty());
        assert!(node.node_result.starts_with(&node.scratch));
        assert_eq!(node.worktree, dir.path().join("tree"));
        assert!(node.script.starts_with(&node.worktree));
    }
}

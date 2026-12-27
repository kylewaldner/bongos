//! The state document a program node reads (`$BONGOS_STATE`): the run's inputs, the results of the
//! nodes that finished, the run's identity, the node's settings and its writable paths.
//!
//! It has no field for the run record directory and [`build`] takes no argument carrying it. That
//! is not secrecy: the record sits at `<task_dir>/runs/<id>/`, which a script could derive from
//! `task_dir` and the run id. What keeps the record safe is that it is never in the node's
//! writable paths.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::branch_files::{self, DocFile};
use crate::inputs::Input;
use crate::record::{LandedGraphEdits, NodeKey, RunState, TodoRef, branch_label};

/// The state document, serialized as `state.json`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StateDoc {
    /// Every input by name; an input without a value is `null`.
    pub inputs: BTreeMap<String, serde_json::Value>,
    pub results: BTreeMap<String, NodeResults>,
    pub run: RunInfo,
    /// The node's `with` table.
    pub settings: serde_json::Value,
    pub paths: Paths,
    /// The graph edits that landed, by node: `{ project, commit, created }`, where `created` maps
    /// each ref of a create to the id it got.
    pub graph_edits: BTreeMap<String, LandedGraphEdits>,
    /// The files the nodes of fan branches landed, by node ([`branch_files::doc_files`]); absent
    /// when none landed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub files: BTreeMap<String, Vec<DocFile>>,
}

/// The results of one node: the result itself when the node ran once, else one entry per branch
/// and pass (for a fan's branches, those of the fan's latest round only).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum NodeResults {
    One(serde_json::Value),
    Several(Vec<InstanceResult>),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InstanceResult {
    /// As [`crate::record::NodeKey::branch_label`]: `root`, or `plan-0.items-2`.
    pub branch: String,
    pub pass: u32,
    pub result: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunInfo {
    pub id: String,
    pub workflow: String,
    pub todo: Option<TodoRef>,
    pub task_id: String,
    pub task_dir: PathBuf,
    /// The task's branch.
    pub branch: String,
    /// The run's own branch.
    pub run_branch: String,
    /// The highest pass each node reached.
    pub passes: BTreeMap<String, u32>,
    pub cost_usd: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Paths {
    pub worktree: PathBuf,
    pub scratch: PathBuf,
    /// The run's tree of each repository by name (the primary's is `worktree`), for a run in more
    /// than one repository; empty for a run in one, and always for a run on a snapshot, which has
    /// no repository tree.
    pub trees: BTreeMap<String, PathBuf>,
    /// The attempt's files folder, set only when the log holds a `FilesLanded`; absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_dir: Option<PathBuf>,
}

/// What [`build`] needs about the run besides its state.
#[derive(Debug, Clone, PartialEq)]
pub struct RunIdentity {
    pub id: String,
    pub workflow: String,
    pub todo: Option<TodoRef>,
    pub task_id: String,
    pub task_dir: PathBuf,
    pub branch: String,
    pub run_branch: String,
}

/// What a branch of a spread fan-out reads instead of the run's state: the run's identity, the
/// branch's place in the fan, and the results of the keys whose branch encloses the fan.
#[derive(Debug, Clone, PartialEq)]
pub struct FrozenBranch {
    /// The run's id.
    pub run: String,
    pub workflow: String,
    pub task_id: String,
    /// The task's branch.
    pub branch: String,
    /// The run's own branch.
    pub run_branch: String,
    /// The branch in words, as `branch 3 of 'shard'`.
    pub label: String,
    /// [`results_of`] the enclosing keys, by node, each as the JSON the document holds.
    pub results: BTreeMap<String, serde_json::Value>,
}

/// Every input by name, `null` for one without a value: the document's `inputs`.
pub fn input_values(inputs: &[Input]) -> BTreeMap<String, serde_json::Value> {
    inputs
        .iter()
        .map(|input| {
            let value = input
                .value
                .as_ref()
                .map_or(serde_json::Value::Null, |value| {
                    serde_json::to_value(value).expect("input values always serialize")
                });
            (input.name.clone(), value)
        })
        .collect()
}

/// Builds the state document of one program node try. Results are the last successful try of each
/// node instance in `state`; `passes` and `cost_usd` come from `state` too. With
/// `paths.files_dir`, `files` lists what the same finishes landed, each node's highest round only.
pub fn build(
    inputs: &[Input],
    state: &RunState,
    run: RunIdentity,
    settings: &toml::Table,
    paths: Paths,
) -> StateDoc {
    let files = paths
        .files_dir
        .as_deref()
        .map(|files_dir| branch_files::doc_files(state, files_dir))
        .unwrap_or_default();
    StateDoc {
        files,
        inputs: input_values(inputs),
        results: results_of(state, |_| true),
        run: RunInfo {
            id: run.id,
            workflow: run.workflow,
            todo: run.todo,
            task_id: run.task_id,
            task_dir: run.task_dir,
            branch: run.branch,
            run_branch: run.run_branch,
            passes: state.passes.clone(),
            cost_usd: state.cost_usd,
        },
        settings: serde_json::to_value(settings).expect("toml tables always serialize"),
        paths,
        graph_edits: state.graph_edits.clone(),
    }
}

/// Builds the state document of one try of a spread fan-out's branch from what was frozen for
/// it: `inputs` as [`input_values`] gives them, the results and identity of `frozen`, no todo,
/// no passes, no cost and no graph edits, and the scratch directory as `task_dir`.
pub fn build_branch(
    inputs: &BTreeMap<String, serde_json::Value>,
    frozen: &FrozenBranch,
    settings: &toml::Table,
    paths: Paths,
) -> StateDoc {
    // A frozen value is the JSON of a `NodeResults`; held as `One` it serializes to that JSON.
    let results = frozen
        .results
        .iter()
        .map(|(node, value)| (node.clone(), NodeResults::One(value.clone())))
        .collect();
    StateDoc {
        inputs: inputs.clone(),
        results,
        run: RunInfo {
            id: frozen.run.clone(),
            workflow: frozen.workflow.clone(),
            todo: None,
            task_id: frozen.task_id.clone(),
            task_dir: paths.scratch.clone(),
            branch: frozen.branch.clone(),
            run_branch: frozen.run_branch.clone(),
            passes: BTreeMap::new(),
            cost_usd: 0.0,
        },
        settings: serde_json::to_value(settings).expect("toml tables always serialize"),
        paths,
        graph_edits: BTreeMap::new(),
        files: BTreeMap::new(),
    }
}

/// The results of the node instances `keep` takes, by node: the last successful finish of each
/// instance, with the edit of a gate approved over it applied; one node's result alone when it
/// has one instance, else one entry per branch and pass. A fan node's branches are those of the
/// fan's latest round only: when a loop fans again with fewer branches, the earlier round's
/// results are gone.
pub fn results_of(
    state: &RunState,
    keep: impl Fn(&NodeKey) -> bool,
) -> BTreeMap<String, NodeResults> {
    // The last successful finish of each instance wins (a retry replaces an earlier result). Each
    // is kept with the position of its finish, which says what round of its fans it belongs to.
    let mut by_key = BTreeMap::new();
    for (position, finished) in state.finished.iter().enumerate() {
        if !keep(&finished.key) {
            continue;
        }
        if let (Some(result), None) = (&finished.result, &finished.failure) {
            by_key.insert(finished.key.clone(), (position, result.clone()));
        }
    }
    // A fan's round is the last finished pass of its source node in the branch around it (1
    // before any). A branch of an earlier, wider round is not part of the fan any more, whatever
    // the loop has done since (a branch that lost a hosted race stays out too). Root instances
    // belong to no fan, so a loop keeps every pass of them.
    let round_before = |node: &str, branch: &[(String, u32)], end: usize| {
        state.finished[..end]
            .iter()
            .filter(|done| done.key.node == node && done.key.branch == branch)
            .map(|done| done.key.pass)
            .max()
            .unwrap_or(1)
    };
    let by_key: BTreeMap<NodeKey, serde_json::Value> = by_key
        .into_iter()
        .filter(|(key, (position, _))| {
            (0..key.branch.len()).all(|level| {
                let (fan, _) = &key.branch[level];
                let around = &key.branch[..level];
                round_before(fan, around, *position)
                    >= round_before(fan, around, state.finished.len())
            })
        })
        .map(|(key, (_, result))| (key, result))
        .collect();
    let mut by_key = by_key;
    // A gate approved with an edit hands on the edited result: the last close of a gate that was
    // approved (not sent back) sets its field in the result of that node.
    let mut last_close: BTreeMap<&NodeKey, &crate::record::ClosedGate> = BTreeMap::new();
    for gate in &state.closed_gates {
        last_close.insert(&gate.key, gate);
    }
    for (key, gate) in last_close {
        if gate.revises() {
            continue;
        }
        if let (Some(serde_json::Value::Object(edit)), Some(serde_json::Value::Object(result))) =
            (&gate.edit, by_key.get_mut(key))
        {
            result.extend(edit.clone());
        }
    }
    let mut by_node: BTreeMap<String, Vec<InstanceResult>> = BTreeMap::new();
    for (key, result) in by_key {
        by_node
            .entry(key.node.clone())
            .or_default()
            .push(InstanceResult {
                branch: branch_label(&key.branch),
                pass: key.pass,
                result,
            });
    }
    by_node
        .into_iter()
        .map(|(node, mut instances)| {
            let results = if instances.len() == 1 {
                NodeResults::One(instances.remove(0).result)
            } else {
                NodeResults::Several(instances)
            };
            (node, results)
        })
        .collect()
}

impl StateDoc {
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("the state document always serializes")
    }

    /// Writes the document to `path` read-only (mode 0444 on Unix), replacing a file already
    /// there.
    pub fn write_readonly(&self, path: &Path) -> io::Result<()> {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        std::fs::write(path, self.to_json())?;
        let mut permissions = std::fs::metadata(path)?.permissions();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            permissions.set_mode(0o444);
        }
        #[cfg(not(unix))]
        permissions.set_readonly(true);
        std::fs::set_permissions(path, permissions)
    }
}

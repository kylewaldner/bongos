//! The program runner (feature 20, D9): `runner::program` runs a node's Python script with no
//! model, as `<python> -I -B shim.py <policy.json> <script>` in the node's worktree with stdin
//! closed. It has the shape of the agent runners: `start`, `poll` and `stop`.
//!
//! - Interpreter: `workflows.programs.python`, or `python3` then `python` on `PATH`, at least
//!   Python 3.8 ([`Interpreter::find`]); otherwise nothing starts ("program interpreter missing").
//! - Inputs: the read-only state document (`state.json`, mode 0444, in the try directory) at
//!   `$BONGOS_STATE`; the script writes its typed result to `$BONGOS_RESULT` in the node's scratch
//!   directory. The run record is never in a writable path.
//! - Confinement (D1): every pass spawns under the policy of the node's [`Confinement`], built
//!   from [`ProgramNode::declaration`]. The OS sandbox (Bubblewrap on Linux) lets it write only in
//!   its writable roots (the node's worktree unless it is [`TreeAccess::ReadOnly`], its scratch
//!   directory, its declared directories and the sandbox's own `/tmp`), with the read-only masks
//!   of the confinement inside them (the worktree's `.git`), and blocks the network unless
//!   declared and then restricts it to the declared hosts. Each start probes for the sandbox
//!   itself, and a probe that fails for any reason means no sandbox. Then a snapshot or a work
//!   directory never starts; otherwise the node's permit and the effective
//!   `workflows.programs.unsandboxed` mode decide ([`unsandboxed::decide`]): a run allowed to
//!   runs the script with the second layer alone and the try's `summary.json` says "unsandboxed
//!   (approved <at>)" or "unsandboxed (allowed by setting)"; otherwise the start needs an answer
//!   or is refused ("refused: no OS sandbox"), and nothing of the try is written but its
//!   `summary.json`. A write the sandbox refused outside the roots that the output reports fails
//!   the node with the rule ([`bongos_confine::RULE`]).
//! - Permissions (`permissions = { commands, network, mcp }`) are enforced a second time by the
//!   embedded shim's audit hook (`shim.py`), which denies unlisted programs, writes outside the
//!   same roots or to a mask, and undeclared connections. A denial reaches bongos through a pipe
//!   (file descriptor 3, kept in `denials.jsonl`), so it fails the node even when the script
//!   caught the `PermissionError`; the shim ends the log with a marker, and a clean exit without
//!   it fails the node too. MCP is refused in v1.
//! - The shim is not a security boundary: its audit checks are defense in depth, and code in the
//!   same Python process can always get around an audit hook. The OS sandbox is the boundary, so
//!   a program that runs without it is not confined at all. Known gaps of the shim, accepted
//!   because the sandbox holds: a walk through closures (`__closure__`, `cell_contents`) reaches its state; `os.link` checks only
//!   the destination; binding a unix socket creates a file anywhere; the arguments and
//!   environment of a listed command are not checked (`git -c core.fsmonitor=...` runs).
//! - Git (D2, D7): a run or branch worktree gets private git ([`TreeGit::Private`]): before the
//!   script starts its `.git` is pointed at a git directory of its own in the scratch directory
//!   ([`private_git::prepare`]; a failure refuses the start), so the script's commits and
//!   branches never touch the shared repository, whose git directories are outside every
//!   writable root. Once the pass's process group is gone the job's own branch and new branches
//!   are imported into the shared repository ([`PrivateGit::import`]), with or without the
//!   sandbox; anything else the script changed (another branch, a tag) is refused and fails the
//!   node naming each entry, the allowed refs are imported all the same and the private
//!   directory is kept. A failed import fails the node and keeps the commits there. The
//!   worktree's git directories come from the run's record ([`ProgramNode::host_git`]), never
//!   from the tree, and the import's host git runs through [`SafeGit`]. A worktree with no `.git`
//!   gets no git work. The passes of one polling node run one at a time, each prepared and
//!   imported on its own.
//! - Caps: `max_minutes` (the node's, else `workflows.programs.max_minutes`), the captured output
//!   (`workflows.programs.max_output_mb`; the rest is dropped and the process stopped) and the
//!   result size ([`RESULT_CAP`]). Halt and cancel stop the process group within 5 s.
//! - Polling: a result whose field equals the `polls` value is reported (the pass is recorded and
//!   the scheduler does not route it), then the node sleeps with no process and no cost and the
//!   runner reruns it after the interval, until a result other than the value or until the
//!   give-up time passes ("wait timed out").
//!
//! The environment is the agent runners' (`PATH`, `HOME`, `LANG`, the run's own edits, the node's
//! `BONGOS_*` names) plus `BONGOS_STATE` and `BONGOS_RESULT`; `TMPDIR` points at `tmp/` in the node's scratch
//! directory, the one temporary directory both layers let it write. A program costs nothing.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bongos_chat::find_program;
use bongos_confine::private_git::{self, PrivateGit};
use bongos_confine::safe_git::SafeGit;
use bongos_confine::{
    Confinement, HostGit, JobDeclaration, JobKind, JobTree, TreeAccess, TreeGit, annotate,
};
use bongos_workflow_model::definition::{Node, OutputField, Permissions, Polls};
use bongos_workflow_model::unsandboxed::{self, Mode, Permit};
use bongos_workflow_model::{
    Failure, FailureClass, FailureReason, NodeKey, StateDoc, TypedResult, schema,
};
use sandbox::{CommandAndArgs, Sandbox, SandboxNetPolicy, SandboxPolicy};
use serde_json::{Value, json};

use crate::process::{NodeProcess, ProcessRecord, group_alive, stop_all};
use crate::runner_claude::{NodeEnv, STDERR_TAIL, minutes, node_env, read_tail};
use crate::runtime::Finish;

/// The shim every program runs under, embedded and written into each try directory.
pub const SHIM: &str = include_str!("shim.py");

/// The files a try writes in its directory.
pub const SHIM_FILE: &str = "shim.py";
pub const POLICY_FILE: &str = "policy.json";
pub const STATE_FILE: &str = "state.json";
pub const STDOUT_FILE: &str = "stdout.log";
pub const STDERR_FILE: &str = "stderr.log";
pub const DENIALS_FILE: &str = "denials.jsonl";
pub const SUMMARY_FILE: &str = "summary.json";
/// The line the shim writes to the denials pipe when the script ends.
pub const DENIALS_END: &str = r#"{"end": true}"#;
/// The checked result, kept once the try succeeded.
pub const RESULT_FILE: &str = "result.json";

/// The file in the node's scratch directory the script writes its result to (`$BONGOS_RESULT`).
pub const SCRATCH_RESULT_FILE: &str = "result.json";

/// The variables the program runner sets besides the agent runners' `BONGOS_*` names.
pub const PROGRAM_ENV_NAMES: &[&str] = &["BONGOS_STATE", "BONGOS_RESULT", "BONGOS_FILES"];

/// The largest result a script may write.
pub const RESULT_CAP: u64 = 256 * 1024;

/// The oldest Python the shim runs on.
pub const MIN_PYTHON: (u32, u32) = (3, 8);

/// What to do when no usable interpreter is found.
pub const INTERPRETER_FIX: &str = "install Python 3.8+ or set workflows.programs.python";

/// Why a program of a snapshot run does not start when the OS sandbox is unavailable.
pub const SNAPSHOT_NEEDS_SANDBOX: &str =
    "a program of a snapshot run needs the OS sandbox to keep the snapshot read-only";

/// Why a program of a run in a project's work directory does not start when the OS sandbox is
/// unavailable.
pub const WORK_DIR_NEEDS_SANDBOX: &str = "a program of a project run with no repository needs the OS sandbox to keep the project's records read-only";

/// Why a node with MCP permissions does not start in v1.
pub const MCP_REFUSAL: &str = "MCP from program nodes needs the bongos MCP server (feature 21)";

/// The failure detail of a clean try whose script wrote no result. A caller that has no use for a
/// result (a lane hook) treats a failure with this detail as success.
pub const NO_RESULT: &str = "the script wrote no result to $BONGOS_RESULT";

/// The file descriptor the shim writes denials to.
const DENIALS_FD: i32 = 3;

/// The most of `denials.jsonl` that is kept.
const DENIALS_CAP: u64 = 1024 * 1024;

/// How long a finished try waits for its output to drain after the process group is gone.
const DRAIN_WAIT: Duration = Duration::from_secs(2);

const MB: u64 = 1024 * 1024;

/// The program settings (`workflows.programs.*`, `workflows.poll_interval_minutes` and
/// `workflows.wait_give_up_days`).
#[derive(Debug, Clone, PartialEq)]
pub struct ProgramSettings {
    /// The interpreter; `None` looks up `python3`, then `python`.
    pub python: Option<String>,
    pub max_minutes: u32,
    pub max_output_mb: u64,
    pub poll_interval_minutes: u32,
    pub wait_give_up_days: u32,
    /// `workflows.programs.allow_network`.
    pub allow_network: bool,
    /// `workflows.programs.unsandboxed`: what a start does with no OS sandbox, before the
    /// project's key tightens it ([`ProgramNode::mode`]).
    pub unsandboxed: bongos_workflow_model::unsandboxed::Mode,
}

impl Default for ProgramSettings {
    fn default() -> Self {
        Self {
            allow_network: true,
            python: None,
            max_minutes: 10,
            max_output_mb: 10,
            poll_interval_minutes: 5,
            wait_give_up_days: 7,
            unsandboxed: bongos_workflow_model::unsandboxed::Mode::Ask,
        }
    }
}

/// The Python a program runs with.
#[derive(Debug, Clone, PartialEq)]
pub struct Interpreter {
    pub program: PathBuf,
    pub version: (u32, u32),
}

impl Interpreter {
    /// The configured interpreter, or `python3` then `python` on the `PATH` of `env`, when it is
    /// Python 3.8 or newer; otherwise `program interpreter missing` with what to do.
    pub fn find(configured: Option<&str>, env: &BTreeMap<String, String>) -> Result<Self, Failure> {
        let candidates: Vec<&str> = match configured.map(str::trim).filter(|c| !c.is_empty()) {
            Some(configured) => vec![configured],
            None => vec!["python3", "python"],
        };
        let mut too_old = None;
        for candidate in candidates {
            let Some(program) = find_program(candidate, env) else {
                continue;
            };
            match python_version(&program, env) {
                Some(version) if version >= MIN_PYTHON => return Ok(Self { program, version }),
                Some((major, minor)) => {
                    too_old = Some(format!(
                        "{} is Python {major}.{minor}; {INTERPRETER_FIX}",
                        program.display()
                    ));
                }
                None => {}
            }
        }
        Err(Failure::new(
            FailureReason::ProgramInterpreterMissing,
            None,
            too_old.unwrap_or_else(|| INTERPRETER_FIX.to_string()),
        ))
    }
}

/// The `major.minor` version `program` reports, or `None` when it does not run as Python.
#[allow(
    clippy::disallowed_methods,
    reason = "a short probe of the interpreter when a program node starts"
)]
fn python_version(program: &Path, env: &BTreeMap<String, String>) -> Option<(u32, u32)> {
    let output = Command::new(program)
        .args([
            "-I",
            "-c",
            "import sys; sys.stdout.write('%d.%d' % sys.version_info[:2])",
        ])
        .env_clear()
        .envs(
            env.iter()
                .filter(|(name, _)| *name == "PATH" || *name == "LANG"),
        )
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let (major, minor) = text.trim().split_once('.')?;
    Some((major.parse().ok()?, minor.parse().ok()?))
}

/// What a program node may spend.
#[derive(Debug, Clone, PartialEq)]
pub struct ProgramCaps {
    pub max_minutes: u32,
    /// The runner's timer. `max_minutes` unless a test shortens it.
    pub max_time: Duration,
    /// `workflows.programs.max_output_mb` in bytes: stdout and stderr together.
    pub max_output_bytes: u64,
}

impl ProgramCaps {
    /// The node's `max_minutes`, else the setting; the output cap from the setting.
    pub fn resolve(node: &Node, settings: &ProgramSettings) -> Self {
        let max_minutes = node.settings.max_minutes.unwrap_or(settings.max_minutes);
        Self {
            max_minutes,
            max_time: Duration::from_secs(u64::from(max_minutes) * 60),
            max_output_bytes: settings.max_output_mb.saturating_mul(MB),
        }
    }
}

/// A node's `polls`, with the settings' defaults filled in.
#[derive(Debug, Clone, PartialEq)]
pub struct PollPlan {
    /// The result value that means "not yet".
    pub value: String,
    pub interval: Duration,
    pub give_up: Duration,
    pub interval_minutes: u32,
    pub give_up_days: u32,
}

impl PollPlan {
    pub fn resolve(polls: &Polls, settings: &ProgramSettings) -> Self {
        let interval_minutes = polls
            .interval_minutes
            .unwrap_or(settings.poll_interval_minutes)
            .max(1);
        let give_up_days = polls.give_up_days.unwrap_or(settings.wait_give_up_days);
        Self {
            value: polls.value.clone(),
            interval: Duration::from_secs(u64::from(interval_minutes) * 60),
            give_up: Duration::from_secs(u64::from(give_up_days) * 24 * 60 * 60),
            interval_minutes,
            give_up_days,
        }
    }

    /// Whether `result` says "not yet": a field holds the value (as the scheduler reads it).
    pub fn is_waiting(&self, result: &TypedResult) -> bool {
        result
            .fields
            .iter()
            .any(|field| field.value.as_str() == Some(self.value.as_str()))
    }
}

/// Everything one program try needs, prepared by the engine.
#[derive(Debug, Clone, PartialEq)]
pub struct ProgramNode {
    /// The script, resolved to a file.
    pub script: PathBuf,
    pub output: Vec<OutputField>,
    /// The node's compiled schema; the result is checked against it.
    pub schema: std::sync::Arc<bongos_workflow_model::OutputSchema>,
    /// The workflow's `[failure_reasons]` with their classes: the names a result's
    /// `bongos_failure` may carry.
    pub failure_reasons: Vec<(String, FailureClass)>,
    pub permissions: Permissions,
    pub caps: ProgramCaps,
    pub polls: Option<PollPlan>,
    /// The state document; its `paths` are `worktree` and `scratch`.
    pub state: StateDoc,
    /// The node's worktree: the working directory, writable unless `tree_access` is read-only.
    pub worktree: PathBuf,
    /// The script never runs without the OS sandbox: its worktree is a snapshot only the sandbox
    /// keeps read-only, or a work directory beside records only the sandbox keeps it from writing.
    pub needs_sandbox: bool,
    /// The run's edits to the environment.
    pub env: Vec<bongos_workflow_model::EnvEdit>,
    /// The node's scratch directory, writable; holds `$BONGOS_RESULT`, `TMPDIR` and the private
    /// git directory.
    pub scratch: PathBuf,
    /// Directories the node declared it writes, besides its worktree and scratch.
    pub declared_dirs: Vec<PathBuf>,
    /// Read-only directories the script is pointed at (the run's documents view); never writable.
    pub read_roots: Vec<PathBuf>,
    /// Whether the script may write its worktree.
    pub tree_access: TreeAccess,
    /// What git the script gets in its worktree.
    pub tree_git: TreeGit,
    /// What the host read about the repository from the run's record, never from the worktree:
    /// the common git directory first, then the worktree's linked git directory when it has one;
    /// and the run's record directory.
    pub host_git: HostGit,
    /// The try's record directory (`nodes/<node>/<branch>/<pass>-<try>/`); never writable.
    pub try_dir: PathBuf,
    pub task_id: String,
    pub task_dir: PathBuf,
    /// `BONGOS_NODE_RESULT`.
    pub node_result: PathBuf,
    /// The run's word on starting without the OS sandbox, built by the caller that knows the
    /// run; anything else leaves it `Refuse` (its default), so a forgotten caller fails closed.
    pub permit: Permit,
    /// The effective `workflows.programs.unsandboxed` mode.
    pub mode: Mode,
    /// The run's tree of each repository by name, the primary first, for a run in more than one
    /// repository; empty for a run in one. Each is in the environment as `BONGOS_WORKTREE_<REPO>`
    /// (the primary's is the node's own worktree), and each tree after the primary is writable
    /// with its `.git` masked read-only.
    pub trees: Vec<(String, PathBuf)>,
    /// For a node whose profile binds its task repository's token variable: the declared URL
    /// and the credential helper naming that variable, put in git's environment configuration.
    /// `None` leaves git's environment as it is.
    pub git_credential: Option<crate::repo_access::GitCredential>,
    /// The branch of a spread fan-out the try runs for, in words (`branch 3 of 'shard'`); its time
    /// cap names it. `None` for every other try.
    pub branch_label: Option<String>,
    /// `BONGOS_FILES`: the attempt's files folder, for a node of a run whose definition declares
    /// `files`; `None` (no variable) for every other node and for a detached branch job.
    pub files_dir: Option<PathBuf>,
}

impl ProgramNode {
    /// `$BONGOS_RESULT`.
    pub fn result_path(&self) -> PathBuf {
        self.scratch.join(SCRATCH_RESULT_FILE)
    }

    /// The worktree's linked git directory as the run's record names it, the second of
    /// [`ProgramNode::host_git`]'s; git is never discovered from the worktree.
    /// [`private_git::prepare`] checks that the worktree's `.git` names it under the common
    /// directory (`linked_git_dir_from_record`).
    pub fn recorded_git_dir(&self) -> Result<&Path, String> {
        self.host_git
            .git_dirs
            .get(1)
            .map(PathBuf::as_path)
            .ok_or_else(|| {
                format!(
                    "the run's record names no git directory for {}",
                    self.worktree.display()
                )
            })
    }

    /// What the node may write, as [`Confinement::build`] takes it: its worktree (with
    /// [`ProgramNode::tree_access`] and [`ProgramNode::tree_git`]), its run's tree of each further
    /// repository (with the same access, and its `.git` read-only: the shared repository's git
    /// directories stay outside every writable root), its scratch directory and its declared
    /// directories, and the network it declared.
    pub fn declaration(&self) -> JobDeclaration {
        let primary = JobTree {
            path: self.worktree.clone(),
            access: self.tree_access,
            git: self.tree_git,
        };
        let further = self.trees.iter().skip(1).map(|(_, path)| JobTree {
            path: path.clone(),
            access: self.tree_access,
            git: TreeGit::ReadOnly,
        });
        JobDeclaration {
            kind: JobKind::Program,
            trees: std::iter::once(primary).chain(further).collect(),
            scratch: self.scratch.clone(),
            declared_dirs: self.declared_dirs.clone(),
            extra_writable: Vec::new(),
            network: if self.permissions.network.is_empty() {
                SandboxNetPolicy::Blocked
            } else {
                SandboxNetPolicy::Restricted {
                    allowed_domains: self.permissions.network.clone(),
                }
            },
        }
    }
}

/// Adds `key = value` to the configuration git reads from the environment, after the entries
/// already there (`GIT_CONFIG_COUNT`, `GIT_CONFIG_KEY_<n>`, `GIT_CONFIG_VALUE_<n>`), so a later
/// entry wins without wiping the earlier ones.
pub fn add_git_config(env: &mut BTreeMap<String, String>, key: &str, value: &str) {
    let count: usize = env
        .get("GIT_CONFIG_COUNT")
        .and_then(|count| count.trim().parse().ok())
        .unwrap_or(0);
    env.insert(format!("GIT_CONFIG_KEY_{count}"), key.to_string());
    env.insert(format!("GIT_CONFIG_VALUE_{count}"), value.to_string());
    env.insert("GIT_CONFIG_COUNT".to_string(), (count + 1).to_string());
}

/// The start of a node whose writable set reaches its own try directory `dir`, `policy.json` or
/// `state.json` refuses: the script could rewrite the policy the shim enforces. The writable set
/// is the one [`Confinement::build`] works out from [`ProgramNode::declaration`] (its scratch,
/// its writable trees and its declared directories). Paths are compared canonical, so a
/// symlinked writable directory pointing at the try directory, or one that is an ancestor of it,
/// counts. A path that cannot be resolved refuses too, named in the error. `dir` must exist.
pub fn check_policy_outside_writable(node: &ProgramNode, dir: &Path) -> Result<(), String> {
    let canonical = |path: &Path| {
        fs::canonicalize(path).map_err(|error| {
            format!(
                "could not resolve a path of this node, so its policy file cannot be shown \
                 outside its writable directories: {}: {error}",
                path.display()
            )
        })
    };
    let dir_canonical = canonical(dir)?;
    let protected = [
        dir_canonical.join(POLICY_FILE),
        dir_canonical.join(STATE_FILE),
        dir_canonical.clone(),
    ];
    let declaration = node.declaration();
    let roots = std::iter::once(&declaration.scratch)
        .chain(
            declaration
                .trees
                .iter()
                .filter(|tree| tree.access == TreeAccess::Writable)
                .map(|tree| &tree.path),
        )
        .chain(&declaration.declared_dirs)
        .chain(&declaration.extra_writable);
    for root in roots {
        let root_canonical = canonical(root)?;
        if protected
            .iter()
            .any(|path| path.starts_with(&root_canonical))
        {
            return Err(format!(
                "a writable directory of this node contains its own policy file: {}",
                root.display()
            ));
        }
    }
    Ok(())
}

/// The environment of a program: the agent runners' names, `BONGOS_STATE`, `BONGOS_RESULT`,
/// `BONGOS_FILES` when the node has a files folder, and `TMPDIR` in the scratch directory.
pub fn launch_env(
    base: &BTreeMap<String, String>,
    run: &str,
    key: &NodeKey,
    node: &ProgramNode,
    state_file: &Path,
) -> BTreeMap<String, String> {
    // The primary's variable names the node's own worktree, as `BONGOS_WORKTREE` does.
    let trees: Vec<(String, PathBuf)> = node
        .trees
        .iter()
        .enumerate()
        .map(|(index, (repo, path))| {
            let path = if index == 0 { &node.worktree } else { path };
            (repo.clone(), path.clone())
        })
        .collect();
    let mut env = node_env(
        base,
        run,
        key,
        &NodeEnv {
            task_id: &node.task_id,
            task_dir: &node.task_dir,
            worktree: &node.worktree,
            node_result: &node.node_result,
            edits: &node.env,
            trees: &trees,
        },
    );
    if let Some(credential) = &node.git_credential {
        crate::repo_access::add_credential_config(&mut env, credential);
    }
    let path = |path: &Path| path.to_string_lossy().into_owned();
    env.insert("BONGOS_STATE".to_string(), path(state_file));
    env.insert("BONGOS_RESULT".to_string(), path(&node.result_path()));
    match &node.files_dir {
        Some(files_dir) => env.insert("BONGOS_FILES".to_string(), path(files_dir)),
        None => env.remove("BONGOS_FILES"),
    };
    env.insert(
        "TMPDIR".to_string(),
        path(&node.scratch.join(crate::worktrees::SCRATCH_TMP_DIR)),
    );
    env
}

/// The runner's clock; tests advance their own. `Send + Sync`, since the engine's runner is sent.
pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// Whether the OS sandbox can be created for a policy in a working directory, or why not.
pub type SandboxProbe = Arc<dyn Fn(&SandboxPolicy, &Path) -> Result<(), String> + Send + Sync>;

/// The real probe ([`Sandbox::can_create`]; on Linux a brief `bwrap` run).
pub fn os_sandbox_probe() -> SandboxProbe {
    Arc::new(|policy, cwd| {
        Sandbox::can_create(policy, Some(cwd)).map_err(|error| error.to_string())
    })
}

/// How the process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Code(i32),
    /// Killed by a signal (the output cap stops it this way), or its status could not be read.
    Abnormal,
    /// The runner's timer stopped it.
    TimedOut,
}

/// What `$BONGOS_RESULT` held after the script exited.
#[derive(Debug, Clone, PartialEq)]
pub enum ResultFile {
    Missing,
    /// Not a regular file (a FIFO, a device, a directory or a symlink).
    NotRegular,
    /// Over [`RESULT_CAP`]; the size.
    TooLarge(u64),
    Text(String),
}

impl ResultFile {
    /// Reads the result without following a symlink or blocking on a FIFO or device.
    pub fn read(path: &Path) -> Self {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_file() => {}
            Ok(_) => return Self::NotRegular,
            Err(_) => return Self::Missing,
        }
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let Ok(file) = options.open(path) else {
            return Self::NotRegular;
        };
        // The path may have been swapped between the two looks.
        let Ok(metadata) = file.metadata() else {
            return Self::Missing;
        };
        if !metadata.file_type().is_file() {
            return Self::NotRegular;
        }
        let size = metadata.len();
        if size > RESULT_CAP {
            return Self::TooLarge(size);
        }
        let mut bytes = Vec::new();
        if file.take(RESULT_CAP + 1).read_to_end(&mut bytes).is_err() {
            return Self::Missing;
        }
        if bytes.len() as u64 > RESULT_CAP {
            return Self::TooLarge(bytes.len() as u64);
        }
        Self::Text(String::from_utf8_lossy(&bytes).into_owned())
    }
}

fn size_text(bytes: u64) -> String {
    if bytes >= MB && bytes.is_multiple_of(MB) {
        format!("{} MB", bytes / MB)
    } else {
        format!("{bytes} bytes")
    }
}

/// The outcome of a finished try. Pure. In order: the time cap, the output cap, the first denial,
/// a nonzero exit, a denial log without its end marker, then the result (missing, not a regular
/// file, too large, not JSON or not matching the output).
pub fn classify(
    key: &NodeKey,
    node: &ProgramNode,
    exit: Exit,
    output_capped: bool,
    denials: &DenialLog,
    result: ResultFile,
    stderr: &str,
) -> Result<TypedResult, Failure> {
    let fail = |reason: FailureReason, detail: String| {
        Err(Failure::new(reason, Some(key.clone()), detail))
    };
    if exit == Exit::TimedOut {
        let cap = minutes(node.caps.max_time);
        return fail(
            FailureReason::TimeCapHit,
            match &node.branch_label {
                Some(label) => format!("{label} stopped at its time limit of {cap} (max_minutes)"),
                None => format!("stopped at the time cap of {cap} (max_minutes)"),
            },
        );
    }
    if output_capped {
        return fail(
            FailureReason::OutputCapHit,
            format!(
                "the output passed {} (workflows.programs.max_output_mb); the rest was dropped",
                size_text(node.caps.max_output_bytes)
            ),
        );
    }
    if let Some(what) = denials.denials.first() {
        return fail(FailureReason::PermissionDenied, what.clone());
    }
    if exit != Exit::Code(0) {
        let status = match exit {
            Exit::Code(code) => format!("exit code {code}"),
            Exit::Abnormal | Exit::TimedOut => "killed".to_string(),
        };
        // The project scripts leave with 75 and this marker line when the disk is below its floor:
        // an environment wait, not a red program.
        if exit == Exit::Code(75) {
            if let Some(line) = stderr
                .lines()
                .find(|line| line.trim_start().starts_with("bongos: disk below floor:"))
            {
                return fail(
                    FailureReason::DiskBelowFloor,
                    format!("{status}: {}", line.trim()),
                );
            }
        }
        let detail = match stderr.lines().rev().find(|line| !line.trim().is_empty()) {
            Some(line) => format!("{status}: {}", line.trim()),
            None => status,
        };
        return fail(FailureReason::ProgramExitedNonzero, detail);
    }
    if !denials.ended && cfg!(unix) {
        return fail(
            FailureReason::ProgramResultInvalid,
            "the shim's denial log ended early (its pipe was closed, or the script left with \
             os._exit), so the run cannot be trusted"
                .to_string(),
        );
    }
    let text = match result {
        ResultFile::Missing => {
            return fail(FailureReason::ProgramResultInvalid, NO_RESULT.to_string());
        }
        ResultFile::NotRegular => {
            return fail(
                FailureReason::ProgramResultInvalid,
                "$BONGOS_RESULT is not a regular file".to_string(),
            );
        }
        ResultFile::TooLarge(size) => {
            return fail(
                FailureReason::ProgramResultInvalid,
                format!(
                    "the result is {}, over the cap of {}",
                    size_text(size),
                    size_text(RESULT_CAP)
                ),
            );
        }
        ResultFile::Text(text) => text,
    };
    let mut value = match serde_json::from_str::<Value>(text.trim()) {
        Ok(value) => value,
        Err(error) => {
            return fail(
                FailureReason::ProgramResultInvalid,
                format!("the result is not JSON: {error}"),
            );
        }
    };
    // A program that reports one of the workflow's declared failures fails the node with it.
    // A null `bongos_failure` is the same as none: the program reported no failure.
    if let Some(object) = value.as_object_mut()
        && object.get("bongos_failure").is_some_and(Value::is_null)
    {
        object.remove("bongos_failure");
    }
    if let Some(declared) = value.get("bongos_failure") {
        let Some(name) = declared.as_str() else {
            return fail(
                FailureReason::ProgramResultInvalid,
                format!("bongos_failure must be a string, got {declared}"),
            );
        };
        return match node.failure_reasons.iter().find(|(known, _)| known == name) {
            Some((_, class)) => Err(Failure::declared(name, *class, Some(key.clone()))),
            None => fail(
                FailureReason::ProgramResultInvalid,
                format!("bongos_failure names '{name}', which [failure_reasons] does not declare"),
            ),
        };
    }
    // A program that reports a prerequisite owes no declared field; the report is kept.
    if schema::reports_prerequisite(&node.schema, &value) {
        if let Err(errors) = schema::validate(&node.schema, &value) {
            return fail(
                FailureReason::ProgramResultInvalid,
                schema::format_errors(&errors),
            );
        }
        let field = bongos_workflow_model::prereq::PREREQUISITE_FIELD;
        return Ok(TypedResult {
            fields: vec![bongos_workflow_model::TypedField {
                name: field.to_string(),
                value: bongos_workflow_model::TypedValue::Data(value[field].clone()),
                outcome: None,
            }],
        });
    }
    schema::check(&node.schema, &value)
        .or_else(|problems| fail(FailureReason::ProgramResultInvalid, problems))
}

/// What the shim wrote to the denials pipe.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DenialLog {
    /// One `what` per denial.
    pub denials: Vec<String>,
    /// Whether the shim wrote [`DENIALS_END`] after the script.
    pub ended: bool,
}

impl DenialLog {
    /// A complete log with these denials.
    pub fn ended(denials: Vec<String>) -> Self {
        Self {
            denials,
            ended: true,
        }
    }
}

/// The denials the shim reported, one `what` per line of `denials.jsonl`, and whether the log
/// has its end marker.
pub fn read_denials(path: &Path) -> DenialLog {
    let Ok(text) = fs::read_to_string(path) else {
        return DenialLog::default();
    };
    let ended = text.lines().any(|line| line.trim() == DENIALS_END);
    let denials = text
        .lines()
        .filter(|line| !line.trim().is_empty() && line.trim() != DENIALS_END)
        .map(|line| {
            serde_json::from_str::<Value>(line)
                .ok()
                .and_then(|value| {
                    value
                        .get("what")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| line.trim().to_string())
        })
        .collect();
    DenialLog { denials, ended }
}

/// The output of one process: bytes seen and whether the cap dropped some.
#[derive(Default)]
struct Capture {
    bytes: AtomicU64,
    capped: AtomicBool,
}

/// Copies `from` into `path`, keeping at most `cap` bytes across every stream sharing `capture`;
/// the rest is read and dropped so the process never blocks on a full pipe.
fn copy_capped(
    mut from: impl Read + Send + 'static,
    path: PathBuf,
    capture: Arc<Capture>,
    cap: u64,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let mut file = File::create(&path).ok();
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let read = match from.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => read,
            };
            let before = capture.bytes.fetch_add(read as u64, Ordering::SeqCst);
            let keep = cap.saturating_sub(before).min(read as u64) as usize;
            if keep < read {
                capture.capped.store(true, Ordering::SeqCst);
            }
            if keep > 0
                && let Some(file) = file.as_mut()
                && file.write_all(&buffer[..keep]).is_err()
            {
                log::error!("workflows: could not write {}", path.display());
            }
        }
    })
}

/// What to spawn for one pass, and the sandbox it runs in.
struct Launch {
    program: String,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    sandbox: Option<Sandbox>,
    sandbox_note: String,
}

/// Why a pass does not start, from [`ProgramRunner`]'s wrap.
struct WrapRefusal {
    reason: FailureReason,
    detail: String,
}

/// A spawned pass's process and what goes with it.
struct Spawned {
    process: NodeProcess,
    capture: Arc<Capture>,
    readers: Vec<JoinHandle<()>>,
    sandbox: Option<Sandbox>,
    sandbox_note: String,
    private_git: Option<PrivateGit>,
}

/// One pass of a program node in flight.
struct Pass {
    run: String,
    key: NodeKey,
    try_number: u32,
    node: ProgramNode,
    /// This pass's record directory: the try directory, then `polls/<n>/` inside it.
    dir: PathBuf,
    /// 1 for the first run, then one more per poll rerun.
    number: u32,
    /// When the first `waiting` result came, for the give-up time.
    first_waiting: Option<Instant>,
    started: Instant,
    started_wall: Instant,
    capture: Arc<Capture>,
    readers: Vec<JoinHandle<()>>,
    sandbox_note: String,
    /// Kept alive while the process runs: it owns the network proxy.
    sandbox: Option<Sandbox>,
    /// What the pass may write; finished once its process group is gone.
    confinement: Confinement,
    /// The worktree's private git, imported once the process group is gone.
    private_git: Option<PrivateGit>,
}

/// A polling node between passes: no process, no cost.
struct Sleeper {
    run: String,
    key: NodeKey,
    try_number: u32,
    node: ProgramNode,
    number: u32,
    first_waiting: Instant,
    due: Instant,
}

/// Runs program node tries.
pub struct ProgramRunner {
    interpreter: Interpreter,
    base_env: BTreeMap<String, String>,
    clock: Arc<dyn Clock>,
    probe: SandboxProbe,
    passes: Vec<(Pass, NodeProcess)>,
    sleepers: Vec<Sleeper>,
}

impl ProgramRunner {
    /// A runner with the system clock and the real sandbox probe.
    pub fn new(interpreter: Interpreter, base_env: BTreeMap<String, String>) -> Self {
        Self {
            interpreter,
            base_env,
            clock: Arc::new(SystemClock),
            probe: os_sandbox_probe(),
            passes: Vec::new(),
            sleepers: Vec::new(),
        }
    }

    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_sandbox_probe(mut self, probe: SandboxProbe) -> Self {
        self.probe = probe;
        self
    }

    pub fn interpreter(&self) -> &Interpreter {
        &self.interpreter
    }

    /// Starts try `try_number` of `key`. Refuses MCP permissions (v1).
    pub fn start(
        &mut self,
        run: &str,
        key: &NodeKey,
        try_number: u32,
        node: ProgramNode,
    ) -> Result<ProcessRecord, Failure> {
        if !node.permissions.mcp.is_empty() {
            return Err(Failure::new(
                FailureReason::PermissionDenied,
                Some(key.clone()),
                MCP_REFUSAL,
            ));
        }
        let dir = node.try_dir.clone();
        self.launch(run, key, try_number, node, dir, 1, None)
    }

    /// Starts one pass: builds the node's [`Confinement`] (a refusal refuses the start with its
    /// message), then [`ProgramRunner::spawn`]s the script under it. When the spawn fails the
    /// confinement is finished at once, since no process of the pass exists.
    #[allow(clippy::too_many_arguments)]
    fn launch(
        &mut self,
        run: &str,
        key: &NodeKey,
        try_number: u32,
        node: ProgramNode,
        dir: PathBuf,
        number: u32,
        first_waiting: Option<Instant>,
    ) -> Result<ProcessRecord, Failure> {
        let refuse =
            |reason: FailureReason, detail: String| Failure::new(reason, Some(key.clone()), detail);
        let io = |path: &Path, error: std::io::Error| {
            refuse(
                FailureReason::WorktreeUnavailable,
                format!("{}: {error}", path.display()),
            )
        };
        if !node.worktree.is_dir() {
            return Err(refuse(
                FailureReason::WorktreeUnavailable,
                format!("{} is missing", node.worktree.display()),
            ));
        }
        fs::create_dir_all(&dir).map_err(|error| io(&dir, error))?;
        let tmp = node.scratch.join(crate::worktrees::SCRATCH_TMP_DIR);
        fs::create_dir_all(&tmp).map_err(|error| io(&tmp, error))?;
        let result_path = node.result_path();
        match fs::remove_file(&result_path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(io(&result_path, error)),
        }
        // Every writable root bongos makes exists now, and nothing of the try is written yet: no
        // shim, state, policy or summary.
        check_policy_outside_writable(&node, &dir)
            .map_err(|detail| refuse(FailureReason::PermissionDenied, detail))?;
        let confinement = Confinement::build(&node.declaration(), &node.host_git)
            .map_err(|error| refuse(FailureReason::PermissionDenied, error.to_string()))?;
        if let Err(detail) =
            crate::documents_view::check_read_roots(&node.read_roots, confinement.writable_roots())
        {
            finish_confinement(&confinement);
            return Err(refuse(FailureReason::PermissionDenied, detail));
        }
        let spawned = match self.spawn(run, key, &node, &dir, number, &confinement) {
            Ok(spawned) => spawned,
            Err(failure) => {
                finish_confinement(&confinement);
                return Err(failure);
            }
        };
        let record = spawned.process.record();
        self.passes.push((
            Pass {
                run: run.to_string(),
                key: key.clone(),
                try_number,
                node,
                dir,
                number,
                first_waiting,
                started: self.clock.now(),
                started_wall: Instant::now(),
                capture: spawned.capture,
                readers: spawned.readers,
                sandbox_note: spawned.sandbox_note,
                sandbox: spawned.sandbox,
                confinement,
                private_git: spawned.private_git,
            },
            spawned.process,
        ));
        Ok(record)
    }

    /// Writes the try's files, wraps the script in the confinement's sandbox, prepares the
    /// worktree's private git (with [`TreeGit::Private`]; a failure refuses the start) and spawns
    /// the script. A spawn that fails switches the worktree back to shared git.
    fn spawn(
        &self,
        run: &str,
        key: &NodeKey,
        node: &ProgramNode,
        dir: &Path,
        number: u32,
        confinement: &Confinement,
    ) -> Result<Spawned, Failure> {
        let refuse =
            |reason: FailureReason, detail: String| Failure::new(reason, Some(key.clone()), detail);
        let io = |path: &Path, error: std::io::Error| {
            refuse(
                FailureReason::WorktreeUnavailable,
                format!("{}: {error}", path.display()),
            )
        };
        let linked_git_dir = match node.tree_git {
            TreeGit::Private => Some(
                node.recorded_git_dir()
                    .map_err(|detail| refuse(FailureReason::WorktreeUnavailable, detail))?,
            ),
            TreeGit::ReadOnly | TreeGit::None => None,
        };
        let shim = dir.join(SHIM_FILE);
        let state_file = dir.join(STATE_FILE);
        let policy_file = dir.join(POLICY_FILE);
        let path = |path: &Path| path.to_string_lossy().into_owned();
        let args = vec![
            "-I".to_string(),
            "-B".to_string(),
            path(&shim),
            path(&policy_file),
            path(&node.script),
        ];
        let env = launch_env(&self.base_env, run, key, node, &state_file);
        // How it starts is decided before anything of the try is written but its summary, and
        // before anything is spawned: a refused start leaves only `summary.json`, and a hard
        // refusal nothing.
        let Launch {
            program,
            args,
            env,
            sandbox,
            sandbox_note,
        } = match self.wrap(
            node,
            confinement,
            path(&self.interpreter.program),
            args,
            env,
        ) {
            Ok(launch) => launch,
            Err(WrapRefusal { reason, detail }) => {
                if matches!(
                    reason,
                    FailureReason::SandboxRequired | FailureReason::SandboxRefused
                ) {
                    write_summary(dir, &json!({ "pass": number, "sandbox": detail }));
                }
                return Err(refuse(reason, detail));
            }
        };
        fs::write(&shim, SHIM).map_err(|error| io(&shim, error))?;
        node.state
            .write_readonly(&state_file)
            .map_err(|error| io(&state_file, error))?;
        // The shim refuses writes outside the writable roots and to the read-only masks; the OS
        // sandbox enforces both.
        let mut policy = json!({
            "commands": node.permissions.commands,
            "network": node.permissions.network,
            "writable": confinement.writable_roots(),
            "masks": confinement.masks(),
            "denials_fd": DENIALS_FD,
        });
        if !node.read_roots.is_empty() {
            policy["readable"] = json!(node.read_roots);
        }
        fs::write(
            &policy_file,
            serde_json::to_string_pretty(&policy).unwrap_or_default(),
        )
        .map_err(|error| io(&policy_file, error))?;
        write_summary(dir, &json!({ "pass": number, "sandbox": sandbox_note }));

        let (stdout_read, stdout_write) = std::io::pipe().map_err(|error| io(dir, error))?;
        let (stderr_read, stderr_write) = std::io::pipe().map_err(|error| io(dir, error))?;
        let (denials_read, denials_write) = std::io::pipe().map_err(|error| io(dir, error))?;

        // Last before the spawn: no process of the pass exists in the scratch or the worktree.
        let private_git = match &linked_git_dir {
            Some(linked_git_dir) => Some(
                futures::executor::block_on(private_git::prepare(
                    &node.worktree,
                    linked_git_dir,
                    &node.scratch,
                ))
                .map_err(|error| {
                    refuse(
                        FailureReason::WorktreeUnavailable,
                        format!("could not give the node its own git: {error:#}"),
                    )
                })?,
            ),
            None => None,
        };

        let mut command = Command::new(&program);
        command
            .args(&args)
            .current_dir(&node.worktree)
            .env_clear()
            .envs(&env);
        pass_denials_fd(&mut command, &denials_write);
        let spawned = NodeProcess::spawn(
            command,
            Stdio::null(),
            Stdio::from(stdout_write),
            Stdio::from(stderr_write),
        );
        drop(denials_write);
        let process = match spawned {
            Ok(process) => process,
            Err(error) => {
                if let Some(private_git) = private_git
                    && let Err(abandon_error) = private_git.abandon()
                {
                    log::error!(
                        "workflows: could not switch {} back to shared git: {abandon_error:#}",
                        node.worktree.display()
                    );
                }
                let not_found = error
                    .chain()
                    .filter_map(|cause| cause.downcast_ref::<std::io::Error>())
                    .any(|error| error.kind() == std::io::ErrorKind::NotFound);
                return Err(if not_found {
                    refuse(
                        FailureReason::ProgramInterpreterMissing,
                        format!("{program}: {INTERPRETER_FIX}"),
                    )
                } else {
                    refuse(FailureReason::ProgramExitedNonzero, format!("{error:#}"))
                });
            }
        };

        let capture = Arc::new(Capture::default());
        let cap = node.caps.max_output_bytes;
        let readers = vec![
            copy_capped(stdout_read, dir.join(STDOUT_FILE), capture.clone(), cap),
            copy_capped(stderr_read, dir.join(STDERR_FILE), capture.clone(), cap),
            copy_capped(
                denials_read,
                dir.join(DENIALS_FILE),
                Arc::new(Capture::default()),
                DENIALS_CAP,
            ),
        ];
        Ok(Spawned {
            process,
            capture,
            readers,
            sandbox,
            sandbox_note,
            private_git,
        })
    }

    /// The command to spawn: inside the OS sandbox enforcing `confinement` when the probe (run
    /// for this start, never remembered) says it can be created. With no sandbox, a job in a main
    /// worktree, a snapshot and a work directory refuse the start whatever the permit. Otherwise
    /// [`unsandboxed::decide`] over the node's permit and mode: run as it is with the note, need
    /// an answer (`SandboxRequired`) or refuse (`SandboxRefused`). A probe that fails for any
    /// reason counts as no sandbox.
    fn wrap(
        &self,
        node: &ProgramNode,
        confinement: &Confinement,
        program: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
    ) -> Result<Launch, WrapRefusal> {
        let policy = confinement.sandbox_policy();
        let wrapped = (self.probe)(&policy, &node.worktree).and_then(|()| {
            let mut sandbox = Sandbox::new(policy).map_err(|error| error.to_string())?;
            let command = CommandAndArgs {
                program: program.clone(),
                args: args.clone(),
                env: env.clone().into_iter().collect::<HashMap<_, _>>(),
                cwd: Some(node.worktree.clone()),
            };
            let wrapped = futures::executor::block_on(sandbox.wrap(&command))
                .map_err(|error| error.to_string())?;
            Ok((wrapped, sandbox))
        });
        let reason = match wrapped {
            Ok((wrapped, sandbox)) => {
                return Ok(Launch {
                    program: wrapped.program,
                    args: wrapped.args,
                    env: wrapped.env.into_iter().collect(),
                    sandbox: Some(sandbox),
                    sandbox_note: "sandboxed".to_string(),
                });
            }
            Err(reason) => reason,
        };
        let denied = |detail: String| {
            Err(WrapRefusal {
                reason: FailureReason::PermissionDenied,
                detail,
            })
        };
        // The hard refusals come first and no permit lifts them: they protect the user's
        // repository and bongos's own records, not the user's choice. A main worktree's masks
        // hold only under an enforcing sandbox; only the OS sandbox keeps a snapshot read-only
        // (the shim alone lets listed commands write it), and only it keeps a project's records
        // read-only around a work directory.
        if confinement.requires_sandbox() {
            return denied(format!(
                "a job in a main worktree runs only in the OS sandbox (not sandboxed: {reason}): {}",
                node.worktree.display()
            ));
        }
        if node.needs_sandbox {
            let why = if node.tree_access == TreeAccess::ReadOnly {
                SNAPSHOT_NEEDS_SANDBOX
            } else {
                WORK_DIR_NEEDS_SANDBOX
            };
            return denied(format!("{why}: {reason}"));
        }
        let refusal = |reason, detail| Err(WrapRefusal { reason, detail });
        match unsandboxed::decide(&Err(reason.clone()), &node.permit, node.mode) {
            unsandboxed::Launch::Unsandboxed { note } => {
                log::warn!("workflows: a program runs without the OS sandbox: {reason}");
                Ok(Launch {
                    program,
                    args,
                    env,
                    sandbox: None,
                    sandbox_note: note,
                })
            }
            unsandboxed::Launch::Ask { message } => {
                refusal(FailureReason::SandboxRequired, message)
            }
            unsandboxed::Launch::Refuse { message } => {
                refusal(FailureReason::SandboxRefused, message)
            }
            // A failed probe never decides `Sandboxed`; were it to, nothing runs.
            unsandboxed::Launch::Sandboxed => refusal(
                FailureReason::SandboxRefused,
                format!("{} ({reason})", unsandboxed::REFUSED_TEXT),
            ),
        }
    }

    /// The passes that ended since the last call (a `waiting` result included: it is recorded,
    /// then the node sleeps), and the sleeping nodes that gave up. Reruns the sleeping nodes that
    /// are due.
    pub fn poll(&mut self) -> Vec<Finish> {
        let now = self.clock.now();
        let mut ended: Vec<(Pass, NodeProcess, Exit)> = Vec::new();
        let mut index = 0;
        while index < self.passes.len() {
            let (pass, process) = &mut self.passes[index];
            let exited = process.has_exited();
            let timed_out = now.saturating_duration_since(pass.started) >= pass.node.caps.max_time;
            let capped = pass.capture.capped.load(Ordering::SeqCst);
            if !exited && !timed_out && !capped {
                index += 1;
                continue;
            }
            let (pass, mut process) = self.passes.remove(index);
            let exit = if exited {
                match process.child().try_status() {
                    Ok(Some(status)) => status.code().map_or(Exit::Abnormal, Exit::Code),
                    _ => Exit::Abnormal,
                }
            } else if timed_out {
                Exit::TimedOut
            } else {
                Exit::Abnormal
            };
            ended.push((pass, process, exit));
        }
        // One shared stop for the passes the runner ended and for exited ones whose group still
        // has a live member; a group with no live member is left alone (its id may be reused).
        let mut stopping: Vec<NodeProcess> = Vec::new();
        let mut done: Vec<(Pass, Exit)> = Vec::new();
        for (pass, process, exit) in ended {
            if !matches!(exit, Exit::Code(_)) || group_alive(process.record().pid) {
                stopping.push(process);
            }
            done.push((pass, exit));
        }
        stop_all(&mut stopping);
        let mut finishes: Vec<Finish> = done
            .into_iter()
            .map(|(pass, exit)| self.finish(pass, exit, now))
            .collect();

        let (due, sleeping): (Vec<_>, Vec<_>) = std::mem::take(&mut self.sleepers)
            .into_iter()
            .partition(|sleeper| now >= sleeper.due);
        self.sleepers = sleeping;
        for sleeper in due {
            let polls = sleeper.node.polls.clone().expect("a sleeper polls");
            if now.saturating_duration_since(sleeper.first_waiting) >= polls.give_up {
                finishes.push(gave_up(
                    sleeper.run,
                    sleeper.key,
                    sleeper.try_number,
                    &polls,
                ));
                continue;
            }
            let number = sleeper.number + 1;
            let dir = sleeper.node.try_dir.join("polls").join(number.to_string());
            if let Err(failure) = self.launch(
                &sleeper.run,
                &sleeper.key,
                sleeper.try_number,
                sleeper.node,
                dir,
                number,
                Some(sleeper.first_waiting),
            ) {
                finishes.push(Finish {
                    outcome: Err(failure),
                    ..Finish::ok(sleeper.run, sleeper.key, sleeper.try_number, Value::Null)
                });
            }
        }
        finishes
    }

    /// Stops these tries, running or sleeping; they are never reported by [`ProgramRunner::poll`].
    pub fn stop(&mut self, tries: &[(String, NodeKey)]) {
        let matches = |run: &str, key: &NodeKey| {
            tries
                .iter()
                .any(|(stopped_run, stopped_key)| stopped_run == run && stopped_key == key)
        };
        self.sleepers
            .retain(|sleeper| !matches(&sleeper.run, &sleeper.key));
        let (stopped, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.passes)
            .into_iter()
            .partition(|(pass, _)| matches(&pass.run, &pass.key));
        self.passes = kept;
        let mut processes: Vec<NodeProcess> = Vec::new();
        let mut passes = Vec::new();
        for (pass, process) in stopped {
            processes.push(process);
            passes.push(pass);
        }
        stop_all(&mut processes);
        // The process groups are gone: the work of each stopped pass is imported all the same.
        for mut pass in passes {
            drop(pass.sandbox.take());
            let settled = settle_git(&pass.key, &pass.confinement, pass.private_git.take());
            if let Some(failure) = settled.failure {
                log::error!(
                    "workflows: the git of a stopped program: {}",
                    failure.detail
                );
            }
        }
    }

    /// The tries with a process, as `(run, key)`.
    pub fn in_flight(&self) -> Vec<(String, NodeKey)> {
        self.passes
            .iter()
            .map(|(pass, _)| (pass.run.clone(), pass.key.clone()))
            .collect()
    }

    /// The polling tries asleep between passes, as `(run, key)`.
    pub fn sleeping(&self) -> Vec<(String, NodeKey)> {
        self.sleepers
            .iter()
            .map(|sleeper| (sleeper.run.clone(), sleeper.key.clone()))
            .collect()
    }

    fn finish(&mut self, mut pass: Pass, exit: Exit, now: Instant) -> Finish {
        let deadline = Instant::now() + DRAIN_WAIT;
        for reader in pass.readers.drain(..) {
            while !reader.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if reader.is_finished() {
                reader.join().ok();
            }
        }
        drop(pass.sandbox.take());
        let capped = pass.capture.capped.load(Ordering::SeqCst);
        let denials = read_denials(&pass.dir.join(DENIALS_FILE));
        let settled = settle_git(&pass.key, &pass.confinement, pass.private_git.take());
        let classified = classify(
            &pass.key,
            &pass.node,
            exit,
            capped,
            &denials,
            ResultFile::read(&pass.node.result_path()),
            &read_tail(&pass.dir.join(STDERR_FILE), STDERR_TAIL),
        );
        // A write the sandbox refused fails the node with the rule, even when the script went on.
        let refused_write = [STDERR_FILE, STDOUT_FILE].iter().find_map(|file| {
            output_refusal(
                &pass.dir.join(file),
                pass.confinement.writable_roots(),
                pass.confinement.protected(),
            )
        });
        let classified = match (classified, refused_write) {
            (Err(failure), _) if failure.reason == FailureReason::PermissionDenied => Err(failure),
            (_, Some(refusal)) => Err(Failure::new(
                FailureReason::PermissionDenied,
                Some(pass.key.clone()),
                refusal,
            )),
            (classified, None) => classified,
        };
        let classified = match settled.failure.clone() {
            Some(failure) => Err(failure),
            None => classified,
        };
        write_summary(
            &pass.dir,
            &json!({
                "pass": pass.number,
                "sandbox": pass.sandbox_note,
                "exit": match exit {
                    Exit::Code(code) => json!(code),
                    Exit::Abnormal => json!("killed"),
                    Exit::TimedOut => json!("timed out"),
                },
                "output_bytes": pass.capture.bytes.load(Ordering::SeqCst),
                "output_capped": capped,
                "denials": denials.denials,
                "denial_log_ended": denials.ended,
                "git_imported": settled.imported,
                "git_refused": settled.refused,
                "git_notes": settled.notes,
            }),
        );
        let elapsed_ms = pass.started_wall.elapsed().as_millis() as u64;
        let finish = |outcome: Result<Value, Failure>| Finish {
            outcome,
            elapsed_ms,
            ..Finish::ok(
                pass.run.clone(),
                pass.key.clone(),
                pass.try_number,
                Value::Null,
            )
        };
        let typed = match classified {
            Ok(typed) => typed,
            Err(failure) => return finish(Err(failure)),
        };
        let result = typed.to_json();
        let path = pass.dir.join(RESULT_FILE);
        if let Err(error) = fs::write(
            &path,
            serde_json::to_string_pretty(&result).unwrap_or_default(),
        ) {
            log::error!("workflows: could not write {}: {error}", path.display());
        }
        if let Some(polls) = pass.node.polls.clone()
            && polls.is_waiting(&typed)
        {
            let first_waiting = pass.first_waiting.unwrap_or(now);
            if now.saturating_duration_since(first_waiting) >= polls.give_up {
                return gave_up(pass.run, pass.key, pass.try_number, &polls);
            }
            let reported = finish(Ok(result));
            self.sleepers.push(Sleeper {
                run: pass.run,
                key: pass.key,
                try_number: pass.try_number,
                node: pass.node,
                number: pass.number,
                first_waiting,
                due: now + polls.interval,
            });
            return reported;
        }
        finish(Ok(result))
    }
}

/// What the end of a pass did with the worktree's git.
#[derive(Default)]
struct Settled {
    imported: Vec<String>,
    refused: Vec<String>,
    notes: Vec<String>,
    /// Why the git fails the node: a refused entry, or an import that failed.
    failure: Option<Failure>,
}

/// Ends a pass's confinement once its process group is gone: imports the private git (when the
/// worktree has one) into the shared repository, then finishes `confinement`. Entries the import
/// refused fail the node with [`FailureReason::PermissionDenied`], naming each; the allowed ones
/// are imported all the same and the private directory is kept. A failed import fails the node
/// and keeps the commits in the private directory.
fn settle_git(
    key: &NodeKey,
    confinement: &Confinement,
    private_git: Option<PrivateGit>,
) -> Settled {
    let mut settled = Settled::default();
    if let Some(private_git) = private_git {
        // Host git for the worktree's linked git directory, which no job can write.
        let git = SafeGit::without_work_tree(private_git.linked_git_dir());
        match futures::executor::block_on(private_git.import(&git)) {
            Ok(report) => {
                if !report.refused.is_empty() {
                    let mut detail = report.refused.join("; ");
                    if let Some(kept) = &report.kept_private_dir {
                        detail.push_str(&format!(
                            "; the node's git directory {} is kept",
                            kept.display()
                        ));
                    }
                    settled.failure = Some(Failure::new(
                        FailureReason::PermissionDenied,
                        Some(key.clone()),
                        detail,
                    ));
                }
                settled.imported = report.imported;
                settled.refused = report.refused;
                settled.notes = report.notes;
            }
            Err(error) => {
                settled.failure = Some(Failure::new(
                    FailureReason::WorktreeUnavailable,
                    Some(key.clone()),
                    format!("could not import the node's commits: {error:#}"),
                ));
            }
        }
    }
    finish_confinement(confinement);
    settled
}

/// Finishes `confinement`; a failure is logged, since the job is already over.
fn finish_confinement(confinement: &Confinement) {
    if let Err(error) = confinement.finish() {
        log::error!("workflows: could not finish a program's confinement: {error}");
    }
}

/// The annotation naming the rule for the first line of the log at `path` that reports a write
/// the sandbox refused outside `roots` ([`annotate::refusal`]).
fn output_refusal(
    path: &Path,
    roots: &[PathBuf],
    protected: &[bongos_confine::protected::ProtectedLocation],
) -> Option<String> {
    let text = fs::read(path).ok()?;
    String::from_utf8_lossy(&text)
        .lines()
        .find_map(|line| annotate::refusal_with_protected(line, roots, protected))
}

fn gave_up(run: String, key: NodeKey, try_number: u32, polls: &PollPlan) -> Finish {
    let failure = Failure::new(
        FailureReason::WaitTimedOut,
        Some(key.clone()),
        format!(
            "still {} after {} days (give_up_days)",
            polls.value, polls.give_up_days
        ),
    );
    Finish {
        outcome: Err(failure),
        ..Finish::ok(run, key, try_number, Value::Null)
    }
}

fn write_summary(dir: &Path, summary: &Value) {
    let path = dir.join(SUMMARY_FILE);
    if let Err(error) = fs::write(
        &path,
        serde_json::to_string_pretty(summary).unwrap_or_default(),
    ) {
        log::error!("workflows: could not write {}: {error}", path.display());
    }
}

/// Hands the write end of the denials pipe to the process as [`DENIALS_FD`].
#[cfg(unix)]
fn pass_denials_fd(command: &mut Command, pipe: &std::io::PipeWriter) {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;

    let fd = pipe.as_raw_fd();
    // SAFETY: only async-signal-safe calls (dup2, fcntl) run between fork and exec.
    unsafe {
        command.pre_exec(move || {
            if fd == DENIALS_FD {
                let flags = libc::fcntl(fd, libc::F_GETFD);
                if flags == -1 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
            } else if libc::dup2(fd, DENIALS_FD) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[cfg(not(unix))]
fn pass_denials_fd(_command: &mut Command, _pipe: &std::io::PipeWriter) {}

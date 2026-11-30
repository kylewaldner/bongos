//! Maintenance hooks: scripts a lane kind's binding runs at points of a lane job's life
//! (`[kind.binding.hooks]`), and that other features run at points they register.
//!
//! - Points: `before_job`, `after_job`, `during_job` and `tree_created` are the lane job's; any
//!   point another feature registers with [`HookPoints::register`] is run by it with
//!   [`Hooks::run`]. The engine knows nothing about what a hook does: no point has behavior of
//!   its own, and a binding that declares none runs nothing.
//! - Script: the declaration's `run`, a file of the project's definitions, read from the master
//!   copy at the job's definition commit; unless the machine's profile ([`PoolsProfileSource`])
//!   answers an absolute path for a point the binding declares (a profile cannot add a point),
//!   which is run as it is. A profile path that is missing or not executable fails the hook like
//!   a non-zero exit.
//! - Running: through a [`HookRunner`], which in the app is feature 20's program step (a Python
//!   script, no model, the declaration's `permissions`). The environment is the runner's cleared
//!   one plus the lane's variables (`BONGOS_LANE`, `BONGOS_LANE_KIND`, `BONGOS_LANE_DIR_<NAME>`),
//!   the binding's `env` and `BONGOS_HOOK`, `BONGOS_JOB_RUN` and `BONGOS_TASK` when known. The
//!   working directory is the lane's tree for the job's repository, else the lane's first named
//!   directory, else a work directory of the hook's own (`files/<project>/work/hooks-<lane>/<point>`,
//!   mode 0700) that is writable beside the trees and the lane's directories. The wall-time cap is
//!   the hook's `timeout`, else `hooks.timeout_seconds`, counted from the process start, so
//!   waiting for the hook's `needs` is not charged.
//! - Pools: a hook's `needs` are one request (level `Hook`, owner the job's run id, or
//!   `tree/<lane>` outside a job), bound to the hook's process and released when it ends, on every
//!   path (exit, timeout, cancel, refusal) exactly once.
//! - Outcomes: a failing `before_job` keeps the job from starting (the lane waits with the hook's
//!   output and is evaluated again later); a failing `after_job` is logged and recorded and changes
//!   nothing about the job; `during_job` is started every `every` while the job runs, never while
//!   its previous run goes on (that tick is skipped and logged), failures are only logged, and the
//!   timer stops at `after_job`; a failing `tree_created` leaves the lane waiting with the message.
//! - Records: the project state's `hooks` namespace, `<lane>/<point>`: when it started and
//!   ended, the exit code, whether it timed out and the tail of its output; the full output is
//!   in `<logs>/hooks/<project>/<lane>-<point>.log`, overwritten per run.
//! - Work directories of lanes that no longer exist are swept when the writer starts and when a
//!   verified commit changes the lane table; a lane's with a hook running is kept.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use bongos_lanes::{BEFORE_JOB, JobEnd};
use bongos_lanes_model::{EnvEdit, JobRecord, LaneId, RunSubject, WaitReason};
use bongos_pools_model::{
    GuardFigure, Holder, HolderLabel, HolderPath, HostRef, Level, Need, OwnerKey, ProfileSchedule,
    lane_fields, parse_duration, parse_every, parse_need,
};
use bongos_project_repo::StateWriter;
use bongos_workflow::process::ProcessRecord;
use bongos_workflow_model::definition::Permissions;
use futures::channel::oneshot;
use futures::future::Either;
use gpui::{App, AsyncApp, BackgroundExecutor, Global, Task};
use serde::{Deserialize, Serialize};

use crate::broker::Request;
use crate::checks::PoolsForChecks;
use crate::lanes::JobPools;

/// A lane job's hook points, besides [`BEFORE_JOB`].
pub const AFTER_JOB: &str = "after_job";
pub const DURING_JOB: &str = "during_job";
pub const TREE_CREATED: &str = "tree_created";

/// The `kv` namespace of the hook records, `<lane>/<point>` each.
pub const HOOKS_NAMESPACE: &str = "hooks";

/// How many of the last lines of a failed hook's output its wait shows.
const MESSAGE_LINES: usize = 8;

/// The hook points features other than the lane job registered.
#[derive(Default)]
pub struct HookPoints {
    names: BTreeSet<String>,
}

impl Global for HookPoints {}

impl HookPoints {
    /// Makes `name` a point [`Hooks::run`] runs.
    pub fn register(name: &str, cx: &mut App) {
        cx.default_global::<Self>().names.insert(name.to_string());
    }

    /// Whether `name` is a lane job point or a registered one.
    pub fn is_known(name: &str, cx: &App) -> bool {
        [BEFORE_JOB, AFTER_JOB, DURING_JOB, TREE_CREATED].contains(&name)
            || cx
                .try_global::<Self>()
                .is_some_and(|points| points.names.contains(name))
    }
}

/// What this machine says about a project's pools, lane hooks, timers and trigger runs. Every
/// method answers nothing when no profile applies to the project.
pub trait PoolsProfileSource: 'static {
    /// The name of the profile that applies to `project`.
    fn name(&self, _project: &str) -> Option<String> {
        None
    }

    /// This machine's size for pool `pool` of `project`, which wins over the declared one.
    fn pool_size(&self, _project: &str, _pool: &str) -> Option<u32> {
        None
    }

    /// This machine's guard figure (and, for a disk guard, path) for pool `pool` of `project`,
    /// which wins over the declared one. A script guard keeps its script.
    fn guard(&self, _project: &str, _pool: &str) -> Option<GuardFigure> {
        None
    }

    /// This machine's script for `point` of `lane`: an absolute path, run as it is instead of the
    /// declaration's. Asked only for a point the lane's binding declares.
    fn hook_script(&self, _project: &str, _lane: &LaneId, _point: &str) -> Option<PathBuf> {
        None
    }

    /// This machine's schedule for timer trigger `trigger` of `project`, which wins over the
    /// declaration's portable one.
    fn schedule(&self, _project: &str, _trigger: &str) -> Option<ProfileSchedule> {
        None
    }

    /// This machine's edits to the environment of every run trigger `trigger` of `project`
    /// starts, applied in order.
    fn trigger_env(&self, _project: &str, _trigger: &str) -> Vec<EnvEdit> {
        Vec::new()
    }
}

/// The machine's registered [`PoolsProfileSource`], which the project profile feature
/// registers. Nothing is registered by default, and then every answer is nothing.
#[derive(Default)]
pub struct PoolsProfiles {
    source: Option<Rc<dyn PoolsProfileSource>>,
}

impl Global for PoolsProfiles {}

impl PoolsProfiles {
    /// Makes `source` the machine's profile, in place of any registered before.
    pub fn register(source: Rc<dyn PoolsProfileSource>, cx: &mut App) {
        cx.default_global::<Self>().source = Some(source);
    }

    /// The registered profile, if any.
    pub fn get(cx: &App) -> Option<Rc<dyn PoolsProfileSource>> {
        cx.try_global::<Self>()
            .and_then(|profiles| profiles.source.clone())
    }
}

/// One hook of a lane kind's binding, as `[kind.binding.hooks]` declares it.
#[derive(Debug, Clone, PartialEq)]
pub struct HookDecl {
    pub point: String,
    /// The script, a file of the project's definitions.
    pub run: String,
    pub needs: Vec<Need>,
    pub timeout: Option<Duration>,
    /// For `during_job`: how often it starts.
    pub every: Option<Duration>,
    pub permissions: Permissions,
}

/// The hooks of lane kind `kind` in the lane table `lanes_toml`, by point; empty when the kind or
/// its binding declares none. An entry that does not parse is an error naming its line.
pub fn hook_decls(lanes_toml: &str, kind: &str) -> Result<BTreeMap<String, HookDecl>, String> {
    let kinds = lane_fields(lanes_toml)
        .map_err(|error| format!("lanes/lanes.toml line {}: {}", error.line, error.message))?;
    let Some(fields) = kinds.get(kind) else {
        return Ok(BTreeMap::new());
    };
    let mut decls = BTreeMap::new();
    for (point, entry) in &fields.hooks {
        let fail = |message: String| format!("lanes/lanes.toml line {}: {message}", entry.line);
        let Some(table) = entry.value.as_table() else {
            return Err(fail(format!("hook {point} must be a table")));
        };
        let run = table
            .get("run")
            .and_then(toml::Value::as_str)
            .ok_or_else(|| fail(format!("hook {point} needs a run")))?
            .to_string();
        let needs = match table.get("needs") {
            None => Vec::new(),
            Some(toml::Value::Array(entries)) => entries
                .iter()
                .map(parse_need)
                .collect::<Result<Vec<_>, _>>()
                .map_err(&fail)?,
            Some(entry) => vec![parse_need(entry).map_err(&fail)?],
        };
        let duration = |key: &str,
                        parse: fn(&str) -> Result<Duration, String>|
         -> Result<Option<Duration>, String> {
            match table.get(key) {
                None => Ok(None),
                Some(value) => value
                    .as_str()
                    .ok_or_else(|| format!("{key} must be a duration like 10m"))
                    .and_then(parse)
                    .map(Some)
                    .map_err(|message| fail(format!("hook {point}: {message}"))),
            }
        };
        let permissions = match table.get("permissions") {
            None => Permissions::default(),
            Some(value) => value
                .clone()
                .try_into::<Permissions>()
                .map_err(|error| fail(format!("hook {point} permissions: {error}")))?,
        };
        decls.insert(
            point.clone(),
            HookDecl {
                point: point.clone(),
                run,
                needs,
                timeout: duration("timeout", parse_duration)?,
                every: duration("every", parse_every)?,
                permissions,
            },
        );
    }
    Ok(decls)
}

/// The project's definitions at one commit, as hooks read them: the lane table, the folder the
/// scripts are in, and whatever keeps that folder alive.
pub struct Definitions {
    pub lanes_toml: Option<String>,
    /// The `definitions` folder of the master copy.
    pub dir: PathBuf,
    pub keep: Option<Box<dyn Any>>,
}

/// Where a lane's hooks run: its tree, its other trees and named directories, and the
/// environment its binding gives a job.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Surroundings {
    /// The lane's tree for the job's repository.
    pub tree: Option<PathBuf>,
    /// The lane's other trees.
    pub other_trees: Vec<PathBuf>,
    /// The lane's named directories.
    pub dirs: BTreeMap<String, PathBuf>,
    /// The binding's `env` (tokens expanded), then the profile's edits.
    pub env: Vec<EnvEdit>,
}

/// How much output a record keeps and how long a hook may run without a `timeout`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HookConfig {
    pub timeout: Duration,
    pub output_tail_bytes: usize,
}

/// What hooks read from the app and the machine.
pub trait HookHost {
    /// The definitions at `commit` (`None`: the verified commit); `None` when there is none yet.
    fn definitions(
        &self,
        project: &str,
        commit: Option<&str>,
        cx: &mut App,
    ) -> Task<Result<Option<Rc<Definitions>>, String>>;

    fn surroundings(
        &self,
        project: &str,
        lane: &LaneId,
        lanes_toml: &str,
        cx: &App,
    ) -> Surroundings;

    /// The lanes of `lanes_toml` (`None`: the project has no lane table) at their effective
    /// counts; `None` when the table does not parse, so nothing is known about the lanes.
    fn effective_lanes(
        &self,
        project: &str,
        lanes_toml: Option<&str>,
        cx: &App,
    ) -> Option<Vec<LaneId>>;

    /// The project's files folder.
    fn files_dir(&self, project: &str) -> Option<PathBuf>;

    /// The folder holding logs.
    fn logs_dir(&self) -> PathBuf;

    /// The project's state writer; this process writes the records.
    fn writer(&self, project: &str, cx: &App) -> Option<Arc<StateWriter>>;

    fn config(&self, cx: &App) -> HookConfig;

    /// The time as the records write it.
    fn now(&self) -> String;
}

/// What a hook's process is started with.
#[derive(Debug, Clone, PartialEq)]
pub struct HookLaunch {
    pub project: String,
    pub lane: LaneId,
    pub point: String,
    pub script: PathBuf,
    /// The working directory, writable.
    pub cwd: PathBuf,
    /// The working directory is the hook's own work directory (no tree, no lane directory), so
    /// only the OS sandbox keeps the hook from writing beside its records.
    pub own_work_dir: bool,
    /// The directories it may write besides its working directory.
    pub writable: Vec<PathBuf>,
    pub env: Vec<EnvEdit>,
    pub permissions: Permissions,
    /// The run id of the job, or `tree/<lane>`.
    pub owner: String,
    /// Where the runner keeps its records of the process, never writable.
    pub record_dir: PathBuf,
    /// The process's own scratch directory, writable.
    pub scratch: PathBuf,
}

/// How a hook's process ended.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HookExit {
    pub exit: Option<i32>,
    /// Why it counts as failed; `None` for a success.
    pub failure: Option<String>,
    /// Its output, standard output then standard error.
    pub output: String,
}

/// A hook's process, running. Dropping it stops the process.
pub struct Started {
    /// The process, when it is a real one; the pools it holds are bound to it.
    pub process: Option<ProcessRecord>,
    pub done: oneshot::Receiver<HookExit>,
    /// What the process has written so far, standard output then standard error; read when the
    /// cap stops it.
    pub partial_output: Box<dyn Fn() -> String>,
    /// Stops the process when dropped.
    pub guard: Box<dyn Any>,
}

/// Starts hook processes.
pub trait HookRunner {
    fn start(&self, launch: HookLaunch, cx: &mut App) -> Result<Started, String>;
}

/// What the record of a hook run holds (`<lane>/<point>`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HookRecord {
    pub started: String,
    pub ended: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<i32>,
    pub timed_out: bool,
    pub output_tail: String,
}

/// The key of a hook's record.
pub fn record_key(lane: &LaneId, point: &str) -> String {
    format!("{lane}/{point}")
}

/// How [`Hooks::run`] ended.
#[derive(Debug, Clone, PartialEq)]
pub enum HookOutcome {
    /// The lane's binding declares no such hook; nothing ran.
    NotDeclared,
    Done,
    /// The hook failed; the message is what its wait shows.
    Failed(String),
}

/// What hooks are made of.
pub struct HooksParts {
    pub host: Rc<dyn HookHost>,
    pub runner: Rc<dyn HookRunner>,
    pub brokers: Rc<PoolsForChecks>,
    pub background: BackgroundExecutor,
}

/// A job whose binding declares hooks.
struct JobCtx {
    project: String,
    lane: LaneId,
    defs: Rc<Definitions>,
    lanes_toml: String,
    decls: BTreeMap<String, HookDecl>,
    /// The `during_job` timer; dropping it stops the timer and its run.
    during: Option<Task<()>>,
    skipped: Rc<Cell<u32>>,
}

struct Inner {
    host: Rc<dyn HookHost>,
    runner: Rc<dyn HookRunner>,
    brokers: Rc<PoolsForChecks>,
    background: BackgroundExecutor,
    profile: RefCell<Option<Rc<dyn PoolsProfileSource>>>,
    /// The job pools the hooks are plugged into; they show a hook's wait on a pool.
    pools: RefCell<Option<JobPools>>,
    /// By run id.
    jobs: RefCell<BTreeMap<String, JobCtx>>,
    /// The hooks running now, by project and lane.
    running: RefCell<BTreeMap<(String, String), usize>>,
}

/// The lane job hooks of this process.
#[derive(Clone)]
pub struct Hooks {
    inner: Rc<Inner>,
}

/// Counts a hook as running while it lives.
struct Running {
    inner: Rc<Inner>,
    key: (String, String),
}

impl Running {
    fn new(inner: &Rc<Inner>, project: &str, lane: &LaneId) -> Running {
        let key = (project.to_string(), lane.to_string());
        *inner.running.borrow_mut().entry(key.clone()).or_default() += 1;
        Running {
            inner: inner.clone(),
            key,
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let mut running = self.inner.running.borrow_mut();
        if let Some(count) = running.get_mut(&self.key) {
            *count -= 1;
            if *count == 0 {
                running.remove(&self.key);
            }
        }
    }
}

/// One hook to run.
#[derive(Clone)]
struct Spec {
    project: String,
    lane: LaneId,
    point: String,
    decl: HookDecl,
    defs: Rc<Definitions>,
    lanes_toml: String,
    /// The run id of the job, or `tree/<lane>`.
    owner: String,
    job: Option<JobRecord>,
    /// The tree a `tree_created` hook runs in.
    cwd: Option<PathBuf>,
    /// Shows the lane's wait for the hook's pools while a `before_job` is pending.
    hcx: Option<bongos_lanes::JobHookCx>,
}

/// What one attempt at a hook came to.
#[derive(Debug, Default)]
struct Attempt {
    exit: Option<i32>,
    timed_out: bool,
    output: String,
    failure: Option<String>,
}

impl Attempt {
    fn failed(message: impl Into<String>) -> Attempt {
        let message = message.into();
        Attempt {
            output: message.clone(),
            failure: Some(message),
            ..Attempt::default()
        }
    }

    /// What a wait shows: why it failed, then the last lines of its output.
    fn message(&self) -> String {
        let why = self.failure.clone().unwrap_or_default();
        let lines = last_lines(&self.output, MESSAGE_LINES);
        if lines.is_empty() || lines == why {
            why
        } else {
            format!("{why}\n{lines}")
        }
    }
}

/// The last `count` lines of `text`, without empty ones at the end.
fn last_lines(text: &str, count: usize) -> String {
    let lines: Vec<&str> = text.trim_end().lines().collect();
    let from = lines.len().saturating_sub(count);
    lines[from..].join("\n")
}

/// The last `max` bytes of `text`, starting on a character.
fn tail_of(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut from = text.len() - max;
    while !text.is_char_boundary(from) {
        from += 1;
    }
    text[from..].to_string()
}

/// The first 12 hex digits of the project's id, as the logs name it.
fn project_dir_name(project: &str) -> String {
    project
        .chars()
        .filter(char::is_ascii_hexdigit)
        .take(12)
        .collect()
}

/// The environment of a hook: the binding's edits, then the lane's variables, then the hook's, so
/// no edit changes a `BONGOS_*` name the hook sets.
pub fn hook_env(
    lane: &LaneId,
    point: &str,
    run: Option<&str>,
    task: Option<&str>,
    surroundings: &Surroundings,
) -> Vec<EnvEdit> {
    let set = |name: String, value: String| EnvEdit::Set { name, value };
    let mut edits = surroundings.env.clone();
    edits.push(set("BONGOS_LANE".to_string(), lane.to_string()));
    edits.push(set("BONGOS_LANE_KIND".to_string(), lane.kind.clone()));
    for (name, dir) in &surroundings.dirs {
        edits.push(set(
            bongos_workflow::runtime::lane_dir_variable(name),
            dir.to_string_lossy().into_owned(),
        ));
    }
    edits.push(set("BONGOS_HOOK".to_string(), point.to_string()));
    if let Some(run) = run {
        edits.push(set("BONGOS_JOB_RUN".to_string(), run.to_string()));
    }
    if let Some(task) = task {
        edits.push(set("BONGOS_TASK".to_string(), task.to_string()));
    }
    edits
}

impl Hooks {
    pub fn new(parts: HooksParts) -> Hooks {
        Hooks {
            inner: Rc::new(Inner {
                host: parts.host,
                runner: parts.runner,
                brokers: parts.brokers,
                background: parts.background,
                profile: RefCell::new(None),
                pools: RefCell::new(None),
                jobs: RefCell::new(BTreeMap::new()),
                running: RefCell::new(BTreeMap::new()),
            }),
        }
    }

    /// Plugs the hooks into the lane job pools: the before-job hook after the grant, the
    /// after-job hook before the release, and the tree-created hook.
    pub fn plug_into(&self, jobs: &JobPools) {
        *self.inner.pools.borrow_mut() = Some(jobs.clone());
        let hooks = self.clone();
        jobs.set_after_grant(Rc::new(move |lane, job, hcx, cx| {
            hooks.before_job(lane, job, hcx, cx)
        }));
        let hooks = self.clone();
        jobs.set_job_end(Rc::new(move |lane, job, end, cx| {
            hooks.after_job(lane, job, end, cx)
        }));
        let hooks = self.clone();
        jobs.set_tree_created(Rc::new(move |project, lane, repo, path, cx| {
            hooks.after_tree_created(project, lane, repo, path, cx)
        }));
    }

    /// Makes `source` the machine's say over hook scripts, over the one [`PoolsProfiles`] holds.
    pub fn set_profile(&self, source: Rc<dyn PoolsProfileSource>) {
        *self.inner.profile.borrow_mut() = Some(source);
    }

    /// The machine's profile, once one was set.
    pub fn profile(&self) -> Option<Rc<dyn PoolsProfileSource>> {
        self.inner.profile.borrow().clone()
    }

    /// How many hooks of `lane` of `project` run now.
    pub fn running(&self, project: &str, lane: &LaneId) -> usize {
        self.inner
            .running
            .borrow()
            .get(&(project.to_string(), lane.to_string()))
            .copied()
            .unwrap_or(0)
    }

    /// The runs whose job has hooks now.
    pub fn hooked_jobs(&self) -> Vec<String> {
        self.inner.jobs.borrow().keys().cloned().collect()
    }

    /// How many `during_job` ticks of the job of `run` were skipped, the previous run still going.
    pub fn skipped_ticks(&self, run: &str) -> u32 {
        self.inner
            .jobs
            .borrow()
            .get(run)
            .map_or(0, |job| job.skipped.get())
    }

    /// The `before_job` hook: runs the binding's `before_job` and keeps the job's hooks for its
    /// `during_job` and `after_job`. An error is the wait of the lane; the job does not start.
    pub fn before_job(
        &self,
        lane: &LaneId,
        job: &JobRecord,
        hcx: bongos_lanes::JobHookCx,
        cx: &mut App,
    ) -> Task<Result<(), WaitReason>> {
        let this = self.inner.clone();
        let hooks = self.clone();
        let lane = lane.clone();
        let job = job.clone();
        let project = hcx.project().to_string();
        let reading = this
            .host
            .definitions(&project, job.definition_commit.as_deref(), cx);
        cx.spawn(async move |cx| {
            let refuse = |message: String| {
                Err(WaitReason::Hook {
                    point: BEFORE_JOB.to_string(),
                    message,
                })
            };
            let defs = match reading.await {
                Ok(Some(defs)) => defs,
                Ok(None) => return Ok(()),
                Err(error) => return refuse(format!("reading the hooks: {error}")),
            };
            let Some(lanes_toml) = defs.lanes_toml.clone() else {
                return Ok(());
            };
            let decls = match hook_decls(&lanes_toml, &lane.kind) {
                Ok(decls) => decls,
                Err(message) => return refuse(message),
            };
            if decls.is_empty() {
                return Ok(());
            }
            let before = decls.get(BEFORE_JOB).cloned();
            let during = decls.get(DURING_JOB).cloned();
            this.jobs.borrow_mut().insert(
                job.run_id.clone(),
                JobCtx {
                    project: project.clone(),
                    lane: lane.clone(),
                    defs: defs.clone(),
                    lanes_toml: lanes_toml.clone(),
                    decls,
                    during: None,
                    skipped: Rc::new(Cell::new(0)),
                },
            );
            if let Some(decl) = before {
                let spec = Spec {
                    project: project.clone(),
                    lane: lane.clone(),
                    point: BEFORE_JOB.to_string(),
                    decl,
                    defs: defs.clone(),
                    lanes_toml: lanes_toml.clone(),
                    owner: job.run_id.clone(),
                    job: Some(job.clone()),
                    cwd: None,
                    hcx: Some(hcx),
                };
                if let HookOutcome::Failed(message) = Inner::run_spec(&this, spec, cx).await {
                    this.jobs.borrow_mut().remove(&job.run_id);
                    return refuse(message);
                }
            }
            if let Some(decl) = during {
                hooks.start_during(&job, decl, cx);
            }
            Ok(())
        })
    }

    /// Stops the job's `during_job` timer and, when the job's run ended (`JobEnd::Lifecycle`),
    /// runs its `after_job` hook. A failure is logged and recorded; the job's result is not
    /// changed.
    pub fn after_job(
        &self,
        lane: &LaneId,
        job: &JobRecord,
        end: &JobEnd,
        cx: &mut App,
    ) -> Task<()> {
        let ctx = self.inner.jobs.borrow_mut().remove(&job.run_id);
        let Some(ctx) = ctx else {
            return Task::ready(());
        };
        let JobCtx {
            project,
            defs,
            lanes_toml,
            decls,
            during,
            ..
        } = ctx;
        drop(during);
        let (true, Some(decl)) = (
            matches!(end, JobEnd::Lifecycle(_)),
            decls.get(AFTER_JOB).cloned(),
        ) else {
            return Task::ready(());
        };
        let this = self.inner.clone();
        let spec = Spec {
            project,
            lane: lane.clone(),
            point: AFTER_JOB.to_string(),
            decl,
            defs,
            lanes_toml,
            owner: job.run_id.clone(),
            job: Some(job.clone()),
            cwd: None,
            hcx: None,
        };
        cx.spawn(async move |cx| {
            if let HookOutcome::Failed(message) = Inner::run_spec(&this, spec.clone(), cx).await {
                log::warn!(
                    "hooks: after_job of {} failed for run {}: {message}",
                    spec.lane,
                    spec.owner
                );
            }
        })
    }

    /// Runs the lane's `tree_created` hook in the new tree `path` of `repo`, which the lane waits
    /// for; an error is the lane's wait.
    pub fn after_tree_created(
        &self,
        project: &str,
        lane: &LaneId,
        _repo: &str,
        path: &Path,
        cx: &mut App,
    ) -> Task<Result<(), String>> {
        let task = self.run_point(project, lane, TREE_CREATED, Some(path.to_path_buf()), cx);
        cx.spawn(async move |_| match task.await {
            HookOutcome::Failed(message) => Err(message),
            HookOutcome::NotDeclared | HookOutcome::Done => Ok(()),
        })
    }

    /// Runs `point` of `lane`'s binding outside a job, for a feature that registered the point
    /// ([`HookPoints::register`]); `NotDeclared` when the binding has no such hook.
    pub fn run(
        &self,
        project: &str,
        lane: &LaneId,
        point: &str,
        cx: &mut App,
    ) -> Task<HookOutcome> {
        if !HookPoints::is_known(point, cx) {
            return Task::ready(HookOutcome::Failed(format!("{point} is not a hook point")));
        }
        self.run_point(project, lane, point, None, cx)
    }

    fn run_point(
        &self,
        project: &str,
        lane: &LaneId,
        point: &str,
        cwd: Option<PathBuf>,
        cx: &mut App,
    ) -> Task<HookOutcome> {
        let this = self.inner.clone();
        let reading = this.host.definitions(project, None, cx);
        let project = project.to_string();
        let lane = lane.clone();
        let point = point.to_string();
        cx.spawn(async move |cx| {
            let defs = match reading.await {
                Ok(Some(defs)) => defs,
                Ok(None) => return HookOutcome::NotDeclared,
                Err(error) => return HookOutcome::Failed(format!("reading the hooks: {error}")),
            };
            let Some(lanes_toml) = defs.lanes_toml.clone() else {
                return HookOutcome::NotDeclared;
            };
            let mut decls = match hook_decls(&lanes_toml, &lane.kind) {
                Ok(decls) => decls,
                Err(message) => return HookOutcome::Failed(message),
            };
            let Some(decl) = decls.remove(&point) else {
                return HookOutcome::NotDeclared;
            };
            let spec = Spec {
                project,
                owner: format!("tree/{lane}"),
                lane,
                point,
                decl,
                defs,
                lanes_toml,
                job: None,
                cwd,
                hcx: None,
            };
            Inner::run_spec(&this, spec, cx).await
        })
    }

    /// Starts the `during_job` timer of `job`: the hook runs every `every`, never beside its
    /// previous run.
    fn start_during(&self, job: &JobRecord, decl: HookDecl, cx: &mut AsyncApp) {
        let Some(every) = decl.every else {
            log::warn!(
                "hooks: during_job of run {} has no every; it never runs",
                job.run_id
            );
            return;
        };
        let this = self.inner.clone();
        let (spec, skipped) = {
            let jobs = this.jobs.borrow();
            let Some(ctx) = jobs.get(&job.run_id) else {
                return;
            };
            (
                Spec {
                    project: ctx.project.clone(),
                    lane: ctx.lane.clone(),
                    point: DURING_JOB.to_string(),
                    decl,
                    defs: ctx.defs.clone(),
                    lanes_toml: ctx.lanes_toml.clone(),
                    owner: job.run_id.clone(),
                    job: Some(job.clone()),
                    cwd: None,
                    hcx: None,
                },
                ctx.skipped.clone(),
            )
        };
        let background = this.background.clone();
        let run = job.run_id.clone();
        let timer = cx.spawn(async move |cx| {
            let busy = Rc::new(Cell::new(false));
            // Dropped with the timer: stops the run that is going.
            let mut current: Option<Task<()>> = None;
            loop {
                background.timer(every).await;
                if busy.get() {
                    skipped.set(skipped.get() + 1);
                    log::info!(
                        "hooks: during_job of {} skipped a tick: the last run is still going",
                        spec.lane
                    );
                    continue;
                }
                busy.set(true);
                let (this, spec, flag) = (this.clone(), spec.clone(), busy.clone());
                drop(current.replace(cx.spawn(async move |cx| {
                    if let HookOutcome::Failed(message) = Inner::run_spec(&this, spec, cx).await {
                        log::warn!("hooks: during_job failed: {message}");
                    }
                    flag.set(false);
                })));
            }
        });
        if let Some(ctx) = self.inner.jobs.borrow_mut().get_mut(&run) {
            ctx.during = Some(timer);
        }
    }

    /// Removes the work directories of lanes that are not among those `lanes_toml` (`None`: no
    /// lane table) has at their effective counts and have no hook running. A table that does not
    /// parse removes nothing.
    pub fn sweep(&self, project: &str, lanes_toml: Option<&str>, cx: &App) -> Task<()> {
        let Some(files) = self.inner.host.files_dir(project) else {
            return Task::ready(());
        };
        let Some(lanes) = self.inner.host.effective_lanes(project, lanes_toml, cx) else {
            return Task::ready(());
        };
        let mut keep: BTreeSet<String> = lanes.iter().map(ToString::to_string).collect();
        keep.extend(
            self.inner
                .running
                .borrow()
                .keys()
                .filter(|(running, _)| running == project)
                .map(|(_, lane)| lane.clone()),
        );
        self.inner.background.spawn(async move {
            let Ok(entries) = std::fs::read_dir(files.join("work")) else {
                return;
            };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let Some(lane) = name.strip_prefix("hooks-") else {
                    continue;
                };
                if keep.contains(lane) {
                    continue;
                }
                if let Err(error) = std::fs::remove_dir_all(entry.path()) {
                    log::warn!("hooks: removing {}: {error}", entry.path().display());
                }
            }
        })
    }
}

/// A cap as a wait shows it: whole seconds as `30 s`, anything finer in milliseconds.
pub(crate) fn format_timeout(timeout: Duration) -> String {
    if timeout.subsec_millis() == 0 && timeout.subsec_nanos() == 0 {
        format!("{} s", timeout.as_secs())
    } else {
        format!("{} ms", timeout.as_millis())
    }
}

impl Inner {
    /// Runs one hook and records it.
    async fn run_spec(this: &Rc<Inner>, spec: Spec, cx: &mut AsyncApp) -> HookOutcome {
        let _running = Running::new(this, &spec.project, &spec.lane);
        let started = this.host.now();
        let attempt = this.attempt(&spec, cx).await;
        let ended = this.host.now();
        this.record(&spec, &started, &ended, &attempt, cx).await;
        match &attempt.failure {
            Some(_) => HookOutcome::Failed(attempt.message()),
            None => HookOutcome::Done,
        }
    }

    /// The script to run: the machine's (the profile set on the hooks, else the registered
    /// one), else the declaration's.
    fn script_of(
        &self,
        spec: &Spec,
        registered: Option<Rc<dyn PoolsProfileSource>>,
    ) -> Result<PathBuf, String> {
        let from_profile = self
            .profile
            .borrow()
            .clone()
            .or(registered)
            .and_then(|profile| profile.hook_script(&spec.project, &spec.lane, &spec.point));
        let script = match from_profile {
            Some(path) => {
                if !path.is_absolute() {
                    return Err(format!("hook script {} is not absolute", path.display()));
                }
                if !path.is_file() {
                    return Err(format!("hook script {} not found", path.display()));
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    let mode = std::fs::metadata(&path).map_or(0, |meta| meta.permissions().mode());
                    if mode & 0o111 == 0 {
                        return Err(format!("hook script {} is not executable", path.display()));
                    }
                }
                path
            }
            None => {
                let run = std::path::Path::new(&spec.decl.run);
                let relative = run.components().all(|part| {
                    matches!(
                        part,
                        std::path::Component::Normal(_) | std::path::Component::CurDir
                    )
                });
                if run.is_absolute() || !relative {
                    return Err(format!(
                        "hook run {} must be a relative path without `..`",
                        spec.decl.run
                    ));
                }
                let path = spec.defs.dir.join(run);
                if !path.is_file() {
                    return Err(format!("hook script {} not found", path.display()));
                }
                path
            }
        };
        Ok(script)
    }

    async fn attempt(&self, spec: &Spec, cx: &mut AsyncApp) -> Attempt {
        let registered = cx.update(|cx| PoolsProfiles::get(cx));
        let script = match self.script_of(spec, registered) {
            Ok(script) => script,
            Err(message) => return Attempt::failed(message),
        };
        let around = cx.update(|cx| {
            self.host
                .surroundings(&spec.project, &spec.lane, &spec.lanes_toml, cx)
        });
        let config = cx.update(|cx| self.host.config(cx));
        let task = spec.job.as_ref().and_then(|job| match &job.subject {
            RunSubject::Task(task) => Some(task.0.clone()),
            RunSubject::Other(_) => None,
        });
        let env = hook_env(
            &spec.lane,
            &spec.point,
            spec.job.as_ref().map(|job| job.run_id.as_str()),
            task.as_deref(),
            &around,
        );
        let (cwd, own_work_dir) = match self.working_dir(spec, &around).await {
            Ok(found) => found,
            Err(message) => return Attempt::failed(message),
        };
        let mut writable: Vec<PathBuf> = around
            .other_trees
            .iter()
            .chain(around.dirs.values())
            .filter(|path| **path != cwd)
            .cloned()
            .collect();
        writable.dedup();
        let logs = self
            .host
            .logs_dir()
            .join("hooks")
            .join(project_dir_name(&spec.project));
        let stem = format!("{}-{}", spec.lane, spec.point);
        let launch = HookLaunch {
            project: spec.project.clone(),
            lane: spec.lane.clone(),
            point: spec.point.clone(),
            script,
            cwd,
            own_work_dir,
            writable,
            env,
            permissions: spec.decl.permissions.clone(),
            owner: spec.owner.clone(),
            record_dir: logs.join(format!("{stem}.run")),
            scratch: logs.join(format!("{stem}.scratch")),
        };

        // The pools come first: a hook that waits for them has no process and no clock.
        let lease = if spec.decl.needs.is_empty() {
            None
        } else {
            let Some(broker) = self.brokers.broker(&spec.project) else {
                return Attempt::failed("the pools of this project are not open yet");
            };
            let holder = Holder {
                // The broker sets its own project and host.
                project: String::new(),
                path: HolderPath {
                    owner: OwnerKey(spec.owner.clone()),
                    level: Level::Hook {
                        point: spec.point.clone(),
                    },
                },
                label: HolderLabel(format!("hook {} of lane {}", spec.point, spec.lane)),
                host: HostRef { pid: 0, start: 0 },
                process: None,
            };
            let waiting = broker.acquire(Request {
                needs: spec.decl.needs.clone(),
                holder,
            });
            // While a before-job hook waits, the lane shows what holds it up.
            let pools = self.pools.borrow().clone();
            let shown = match (&spec.hcx, pools) {
                (Some(hcx), Some(pools)) => {
                    Some(pools.track(&spec.owner, hcx.clone(), waiting.status_source(), &broker))
                }
                _ => None,
            };
            let answer = waiting.ready().await;
            drop(shown);
            match answer {
                Ok(lease) => Some(lease),
                Err(refused) => return Attempt::failed(format!("pool request refused: {refused}")),
            }
        };

        let started = cx.update(|cx| self.runner.start(launch, cx));
        let Started {
            process,
            done,
            partial_output,
            guard,
        } = match started {
            Ok(started) => started,
            Err(message) => return Attempt::failed(message),
        };
        if let (Some(lease), Some(process)) = (&lease, process) {
            lease.bind_process(process);
        }
        // The cap counts from here.
        let timeout = spec.decl.timeout.unwrap_or(config.timeout);
        let timer = self.background.timer(timeout);
        let mut attempt = match futures::future::select(done, timer).await {
            Either::Left((Ok(exit), _)) => Attempt {
                exit: exit.exit,
                timed_out: false,
                output: exit.output,
                failure: exit.failure,
            },
            Either::Left((Err(_), _)) => Attempt::failed("the hook's process was lost"),
            Either::Right(((), _)) => Attempt {
                exit: None,
                timed_out: true,
                output: String::new(),
                failure: Some(format!("timed out after {}", format_timeout(timeout))),
            },
        };
        // The process first, then its pools; what it wrote is read before and after the stop.
        let before_stop = if attempt.timed_out {
            partial_output()
        } else {
            String::new()
        };
        drop(guard);
        if attempt.timed_out {
            let after_stop = partial_output();
            attempt.output = if after_stop.len() >= before_stop.len() {
                after_stop
            } else {
                before_stop
            };
        }
        drop(lease);
        attempt
    }

    /// The tree the hook runs in, else the lane's first named directory, else its own work
    /// directory, made now.
    async fn working_dir(
        &self,
        spec: &Spec,
        around: &Surroundings,
    ) -> Result<(PathBuf, bool), String> {
        if let Some(cwd) = spec.cwd.clone().or_else(|| around.tree.clone()) {
            return Ok((cwd, false));
        }
        if let Some(dir) = around.dirs.values().next() {
            return Ok((dir.clone(), false));
        }
        let files = self
            .host
            .files_dir(&spec.project)
            .ok_or_else(|| "the project's files folder is not known".to_string())?;
        let dir = files
            .join("work")
            .join(format!("hooks-{}", spec.lane))
            .join(&spec.point);
        let made = dir.clone();
        self.background
            .spawn(async move { make_private_dir(&made) })
            .await
            .map_err(|error| format!("making {}: {error}", dir.display()))?;
        Ok((dir, true))
    }

    /// Writes the record of the run and its full output.
    async fn record(
        &self,
        spec: &Spec,
        started: &str,
        ended: &str,
        attempt: &Attempt,
        cx: &mut AsyncApp,
    ) {
        let config = cx.update(|cx| self.host.config(cx));
        let record = HookRecord {
            started: started.to_string(),
            ended: ended.to_string(),
            exit: attempt.exit,
            timed_out: attempt.timed_out,
            output_tail: tail_of(&attempt.output, config.output_tail_bytes),
        };
        let key = record_key(&spec.lane, &spec.point);
        let writer = cx.update(|cx| self.host.writer(&spec.project, cx));
        if let Some(writer) = writer {
            let result = writer.transact(|tx| {
                tx.kv(HOOKS_NAMESPACE)
                    .put(&key, toml::Value::try_from(&record)?)
            });
            if let Err(error) = result {
                log::error!("hooks: recording {key}: {error:#}");
            }
        }
        let log = self
            .host
            .logs_dir()
            .join("hooks")
            .join(project_dir_name(&spec.project))
            .join(format!("{}-{}.log", spec.lane, spec.point));
        let output = attempt.output.clone();
        let written = self
            .background
            .spawn(async move {
                if let Some(parent) = log.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&log, output)
            })
            .await;
        if let Err(error) = written {
            log::warn!("hooks: writing the log of {key}: {error}");
        }
    }
}

/// Makes `dir` and its parents; `dir` alone gets mode 0700.
fn make_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

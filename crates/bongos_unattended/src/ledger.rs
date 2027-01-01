//! The ledger writer: the rows of [`bongos_unattended_model::ledger`] in the `kv` namespace
//! `ledger` of a project's state store, written only by the process that holds the project's
//! writer.
//!
//! A run's rows are rebuilt from its records on every `WorkflowEvent::Changed` ([`run_changed`])
//! and for every loaded run when the writer starts ([`LedgerParticipant`]), so a restart or a
//! missed event cannot make them drift. A lane's state rows come from the state store's own
//! `StateEvent::Changed` on the `lanes` namespace, and the dispatcher's rows from the writer's
//! start and drain. The `ledger` state exporter ([`LedgerExporter`]) writes the snapshot's
//! `ledger/*.tsv` files and reads them back.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use bongos_engine_host::{WriterParticipant, WriterParticipants};
use bongos_lanes::{LANES_NAMESPACE, LanesAuthority, RemoteAuthority, read_state};
use bongos_lanes_model::LanesState;
use bongos_project_repo::{
    LedgerAppend, ProjectHooks, ProjectRepo, SharedState, SharedWrites, StateEvent, StateExporter,
    StateHandle, StateRead, StateTx, StateWriter,
};
use bongos_project_repo_model::authority::EngineId;
use bongos_unattended_model::history::{TryStats, try_stats};
use bongos_unattended_model::hook::{self, LogLine};
use bongos_unattended_model::ledger::{
    DISPATCHER_PREFIX, DispatcherEvent, DispatcherRow, JOB_PREFIX, JobRow, LANE_PREFIX,
    LEDGER_NAMESPACE, LOCAL_SYSTEM, LaneStateRow, REFUSAL_MONTH_PREFIX, REFUSAL_PREFIX, RefusalRow,
    Row, RowsContext, SAMPLE_PREFIX, STEP_PREFIX, SampleRow, StepRow, WAIT_PREFIX, WaitRow,
    dispatcher_key, export_files, import_rows, job_key, lane_key, offered_key, rows_for,
    run_prefixes, sample_key,
};
use bongos_unattended_model::secrets::{self, SecretPatterns};
use bongos_unattended_model::throughput::{self, Report, Window};
use bongos_work_engine::project_repos::OpenProjectRepos;
use bongos_workflow::WorkflowEngine;
use bongos_workflow_model::NodeKey;
use bongos_workflow_model::record::{Event, RunState, RunToml, parse_log};
use chrono::{DateTime, SecondsFormat, Utc};
use futures::StreamExt as _;
use gpui::{App, BackgroundExecutor, Global, Task};
use settings::Settings as _;
use util::rel_path::{RelPath, RelPathBuf};

use crate::UnattendedRunsSettings;
use crate::prereq_waits::PrereqSources as _;

/// The ledger of one project, through its state writer.
#[derive(Clone)]
pub struct Ledger {
    writer: Arc<StateWriter>,
    /// Where each row is also appended, under a remote authority.
    remote: Option<RemoteRows>,
    /// What every job row this ledger writes says of where it ran.
    stamp: RowStamp,
}

/// The environment variable that holds the link to the hosted run a job runs in.
pub const HOSTED_RUN_URL_ENV: &str = "BONGOS_HOSTED_RUN_URL";

/// What the writer knows about where a job ran and sets on each job row it rebuilds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowStamp {
    /// The authority system's name; `local` under the local authority.
    pub system: String,
    /// The app version the engine runs.
    pub bongos_version: String,
    /// The link to the hosted run; empty off a hosting provider.
    pub run_url: String,
}

impl Default for RowStamp {
    fn default() -> Self {
        Self {
            system: LOCAL_SYSTEM.to_string(),
            bongos_version: env!("CARGO_PKG_VERSION").to_string(),
            run_url: String::new(),
        }
    }
}

impl RowStamp {
    /// A stamp of `system` and `bongos_version` whose run link is read through `lookup` (the
    /// process environment in the app, a fake in a test).
    pub fn new(
        system: &str,
        bongos_version: String,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Self {
        Self {
            system: system.to_string(),
            bongos_version,
            run_url: lookup(HOSTED_RUN_URL_ENV).unwrap_or_default(),
        }
    }
}

/// The process environment, as a [`RowStamp::new`] lookup.
fn process_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// The rows of one engine's ledger appended to `ledger/<engine id>` on the remote. A row the
/// remote did not take stays queued and goes out, in order, before the next row; a failed append
/// never fails or blocks the run, because the local row is already written.
#[derive(Clone)]
pub struct RemoteRows {
    engine: EngineId,
    state: Arc<dyn SharedState>,
    executor: BackgroundExecutor,
    queue: Arc<Mutex<RemoteQueue>>,
}

/// The most rows one remote append carries; the rest go out in the next append.
const MAX_ROWS_PER_APPEND: usize = 50;

#[derive(Default)]
struct RemoteQueue {
    pending: VecDeque<String>,
    /// Whether a task is delivering the pending rows now.
    flushing: bool,
}

impl RemoteRows {
    pub fn new(
        engine: EngineId,
        state: Arc<dyn SharedState>,
        executor: BackgroundExecutor,
    ) -> Self {
        Self {
            engine,
            state,
            executor,
            queue: Arc::default(),
        }
    }

    /// Queues `entries` behind the rows still pending and starts delivering them.
    fn push(&self, entries: Vec<String>) {
        let mut queue = self
            .queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        queue.pending.extend(entries);
        if queue.flushing || queue.pending.is_empty() {
            return;
        }
        queue.flushing = true;
        drop(queue);
        let (engine, state, shared) = (self.engine.clone(), self.state.clone(), self.queue.clone());
        self.executor
            .spawn(async move {
                loop {
                    let entries: Vec<String> = {
                        let mut queue = shared
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if queue.pending.is_empty() {
                            queue.flushing = false;
                            return;
                        }
                        queue
                            .pending
                            .iter()
                            .take(MAX_ROWS_PER_APPEND)
                            .cloned()
                            .collect()
                    };
                    let sent = entries.len();
                    let append = LedgerAppend {
                        engine: engine.clone(),
                        entries,
                    };
                    let result = state.append(append).await;
                    let mut queue = shared
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    match result {
                        Ok(()) => {
                            queue.pending.drain(..sent);
                        }
                        Err(error) => {
                            log::warn!("ledger: appending to the remote ledger: {error}");
                            queue.flushing = false;
                            return;
                        }
                    }
                }
            })
            .detach();
    }
}

/// A row as one line of the remote ledger.
fn remote_line(key: &str, value: &toml::Value) -> String {
    format!("{key} {value}")
}

/// The key and value of one line of a remote ledger ([`remote_line`]); `None` for a line that is
/// not one.
fn parse_remote_line(line: &str) -> Option<(&str, toml::Value)> {
    let (key, value) = line.split_once(' ')?;
    // A value alone is not a document; read it as the value of a one-key table.
    let mut table: toml::Table = format!("value = {value}").parse().ok()?;
    Some((key, table.remove("value")?))
}

/// The job rows of the remote ledger `lines` (oldest first, as [`remote_line`] wrote them),
/// newest started first. The newest line of each row key wins; a line that is not a job row, or
/// that cannot be read, is left out.
pub fn remote_jobs(lines: &[String]) -> Vec<JobRow> {
    let mut rows: BTreeMap<&str, JobRow> = BTreeMap::new();
    for line in lines {
        let Some((key, value)) = parse_remote_line(line) else {
            log::warn!("ledger: a remote ledger line that is no row: {line}");
            continue;
        };
        if !key.starts_with(JOB_PREFIX) {
            continue;
        }
        match Row::from_value(key, value) {
            Ok(Some(Row::Job(job))) => {
                rows.insert(key, job);
            }
            Ok(_) => {}
            Err(error) => log::warn!("ledger: {error:#}"),
        }
    }
    let mut jobs: Vec<JobRow> = rows.into_values().collect();
    jobs.sort_by(|a, b| (&b.started, &b.run).cmp(&(&a.started, &a.run)));
    jobs
}

fn scan_rows(read: &StateRead, prefix: &str) -> Result<Vec<Row>> {
    read.kv(LEDGER_NAMESPACE)
        .scan(prefix)?
        .into_iter()
        .filter_map(|(key, value)| Row::from_value(&key, value).transpose())
        .collect()
}

/// Every row of `run` the ledger keeps.
pub fn run_rows(read: &StateRead, run: &str) -> Result<Vec<Row>> {
    let mut rows = Vec::new();
    for prefix in run_prefixes(run) {
        rows.extend(scan_rows(read, &prefix)?);
    }
    Ok(rows)
}

/// The job rows started at or after `since`, newest first.
pub fn jobs_in(read: &StateRead, since: Option<DateTime<Utc>>) -> Result<Vec<JobRow>> {
    let mut jobs: Vec<JobRow> = scan_rows(read, JOB_PREFIX)?
        .into_iter()
        .filter_map(|row| match row {
            Row::Job(job) => Some(job),
            _ => None,
        })
        .filter(|job| {
            since.is_none_or(|since| {
                DateTime::parse_from_rfc3339(&job.started).is_ok_and(|started| started >= since)
            })
        })
        .collect();
    jobs.sort_by(|a, b| (&b.started, &b.run).cmp(&(&a.started, &a.run)));
    Ok(jobs)
}

/// The step rows of `run`, in key order.
pub fn steps_in(read: &StateRead, run: &str) -> Result<Vec<StepRow>> {
    Ok(scan_rows(read, &format!("{STEP_PREFIX}{run}/"))?
        .into_iter()
        .filter_map(|row| match row {
            Row::Step(step) => Some(step),
            _ => None,
        })
        .collect())
}

/// The first-try results and costs of every agent step the ledger holds ([`try_stats`]).
pub fn try_stats_in(read: &StateRead) -> Result<TryStats> {
    let mut jobs = Vec::new();
    let mut steps = Vec::new();
    for row in scan_rows(read, JOB_PREFIX)? {
        if let Row::Job(job) = row {
            jobs.push(job);
        }
    }
    for row in scan_rows(read, STEP_PREFIX)? {
        if let Row::Step(step) = row {
            steps.push(step);
        }
    }
    Ok(try_stats(&jobs, &steps))
}

/// The refusal rows of `run`, in key and number order.
pub fn refusals_in(read: &StateRead, run: &str) -> Result<Vec<RefusalRow>> {
    Ok(scan_rows(read, &format!("{REFUSAL_PREFIX}{run}/"))?
        .into_iter()
        .filter_map(|row| match row {
            Row::Refusal(refusal) => Some(refusal),
            _ => None,
        })
        .collect())
}

/// The refusal rows of `rows` as the lines of a `policy.jsonl`, by step key, in number order: what
/// the tool policy buffer shows of the tries that finished.
pub fn refusal_lines(rows: Vec<RefusalRow>) -> bongos_workflow::tool_policy::FinishedRefusals {
    let mut rows = rows;
    rows.sort_by(|a, b| (&a.key, a.n).cmp(&(&b.key, b.n)));
    let mut by_key = bongos_workflow::tool_policy::FinishedRefusals::new();
    for row in rows {
        by_key.entry(row.key).or_default().push(LogLine {
            at: row.at,
            tool: row.tool,
            command: row.command_redacted,
            rule: Some(row.rule).filter(|rule| !rule.is_empty()),
            decision: row.decision,
            ..LogLine::default()
        });
    }
    by_key
}

/// The refusals the ledger holds for `run`, where this process can read its project's state.
fn finished_refusals(run: &str, cx: &App) -> bongos_workflow::tool_policy::FinishedRefusals {
    let Some(engine) = cx.try_global::<WorkflowEngine>() else {
        return Default::default();
    };
    let Some(repo) = engine
        .run_project_id(run)
        .and_then(|project| crate::engine_waits::repo_of(&project, cx))
    else {
        return Default::default();
    };
    let Some(state) = repo.state() else {
        return Default::default();
    };
    match state.read(|read| refusals_in(read, run)) {
        Ok(rows) => refusal_lines(rows),
        Err(error) => {
            log::warn!("ledger: reading the refusals of run {run}: {error:#}");
            Default::default()
        }
    }
}

/// The wait rows of `run`, or of every run, oldest first.
pub fn waits_in(read: &StateRead, run: Option<&str>) -> Result<Vec<WaitRow>> {
    let prefix = match run {
        Some(run) => format!("{WAIT_PREFIX}{run}/"),
        None => WAIT_PREFIX.to_string(),
    };
    let mut waits: Vec<WaitRow> = scan_rows(read, &prefix)?
        .into_iter()
        .filter_map(|row| match row {
            Row::Wait(wait) => Some(wait),
            _ => None,
        })
        .collect();
    waits.sort_by(|a, b| (&a.since, &a.run, a.n).cmp(&(&b.since, &b.run, b.n)));
    Ok(waits)
}

/// The lane state rows, oldest first.
pub fn lane_rows_in(read: &StateRead) -> Result<Vec<LaneStateRow>> {
    let mut rows: Vec<LaneStateRow> = scan_rows(read, LANE_PREFIX)?
        .into_iter()
        .filter_map(|row| match row {
            Row::Lane(lane) => Some(lane),
            _ => None,
        })
        .collect();
    rows.sort_by(|a, b| (&a.at, &a.lane).cmp(&(&b.at, &b.lane)));
    Ok(rows)
}

/// The dispatcher rows, oldest first.
pub fn dispatcher_rows_in(read: &StateRead) -> Result<Vec<DispatcherRow>> {
    let mut rows: Vec<DispatcherRow> = scan_rows(read, DISPATCHER_PREFIX)?
        .into_iter()
        .filter_map(|row| match row {
            Row::Dispatcher(row) => Some(row),
            _ => None,
        })
        .collect();
    rows.sort_by(|a, b| a.at.cmp(&b.at));
    Ok(rows)
}

/// The job rows of a project's state read with no writer (a client window, the command line).
pub fn open_jobs(state: &StateHandle, since: Option<DateTime<Utc>>) -> Result<Vec<JobRow>> {
    state.read(|read| jobs_in(read, since))
}

/// The wait rows of a project's state read with no writer.
pub fn open_waits(state: &StateHandle, run: Option<&str>) -> Result<Vec<WaitRow>> {
    state.read(|read| waits_in(read, run))
}

fn time_text(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// What a rebuild of a run's rows reads besides the run's records.
pub struct Rebuild<'a> {
    pub now: DateTime<Utc>,
    pub patterns: &'a SecretPatterns,
    /// The routing table's tiers, lightest first, when known.
    pub tier_order: &'a [String],
    pub policy_logs: &'a BTreeMap<(String, u32), Vec<LogLine>>,
    pub refusal_retention_days: u64,
    /// The goal and work kind of the run's task, where the writer knows the task.
    pub task: Option<TaskInfo>,
    /// With the wait graph on, the keys of the run's prerequisite waits that cannot arrive as the
    /// graph says ([`graph_cannot_arrive`]); `None` with it off.
    pub graph_cannot_arrive: Option<BTreeSet<NodeKey>>,
}

/// What a job row says of its task besides its id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskInfo {
    pub goal: String,
    pub work_kind: Option<String>,
}

/// The sample rows, oldest first.
pub fn samples_in(read: &StateRead) -> Result<Vec<SampleRow>> {
    Ok(scan_rows(read, SAMPLE_PREFIX)?
        .into_iter()
        .filter_map(|row| match row {
            Row::Sample(sample) => Some(sample),
            _ => None,
        })
        .collect())
}

/// The throughput report of a project's rows over `window` (`None`: since the last dispatcher
/// start) counting the work kinds `kinds`.
pub fn throughput_in(
    read: &StateRead,
    window: Option<Window>,
    kinds: &[String],
    now: DateTime<Utc>,
) -> Result<Report> {
    let window = match window {
        Some(window) => window,
        None => Window::since_last_start(&dispatcher_rows_in(read)?, now),
    };
    let jobs = jobs_in(read, None)?;
    Ok(throughput::report(
        &jobs,
        &lane_rows_in(read)?,
        &waits_in(read, None)?,
        window,
        kinds,
    ))
}

impl Ledger {
    pub fn new(writer: Arc<StateWriter>) -> Self {
        Self {
            writer,
            remote: None,
            stamp: RowStamp::default(),
        }
    }

    /// The same ledger writing job rows stamped with `stamp`.
    pub fn with_stamp(mut self, stamp: RowStamp) -> Self {
        self.stamp = stamp;
        self
    }

    /// A ledger that also appends each row to the remote ledger when `shared` is `Remote`;
    /// under `InTransaction` nothing extra happens.
    pub fn with_shared(
        writer: Arc<StateWriter>,
        shared: SharedWrites,
        engine: EngineId,
        executor: BackgroundExecutor,
    ) -> Self {
        let remote = match shared {
            SharedWrites::InTransaction => None,
            SharedWrites::Remote(state) => Some(RemoteRows::new(engine, state, executor)),
        };
        Self {
            writer,
            remote,
            stamp: RowStamp::default(),
        }
    }

    /// The ledger of `project` over `writer`: under a remote authority (`remote`), each row also
    /// goes to that engine's ref (`ledger/<engine id>`), through one queue per project shared by
    /// every ledger made here, so rows go out in the order they were written and exactly once.
    /// Without one it is [`Ledger::new`].
    pub fn of_project(
        project: &str,
        writer: Arc<StateWriter>,
        remote: Option<RemoteAuthority>,
        executor: &BackgroundExecutor,
    ) -> Self {
        let Some(remote) = remote else {
            return Self::new(writer);
        };
        let mut rows = REMOTE_ROWS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(kept) = rows.get(project)
            && kept.engine == remote.engine
            && same_state(&kept.state, &remote.state)
        {
            return Self {
                writer,
                remote: Some(kept.clone()),
                stamp: RowStamp::default(),
            };
        }
        let ledger = Self::with_shared(
            writer,
            SharedWrites::Remote(remote.state),
            remote.engine,
            executor.clone(),
        );
        if let Some(made) = &ledger.remote {
            rows.insert(project.to_string(), made.clone());
        }
        ledger
    }

    /// Whether each row also goes to the remote ledger.
    #[cfg(test)]
    pub(crate) fn appends_remotely(&self) -> bool {
        self.remote.is_some()
    }

    /// Appends rows just written to the remote ledger, after the ones still pending.
    fn mirror(&self, rows: Vec<String>) {
        if let Some(remote) = &self.remote {
            remote.push(rows);
        }
    }

    pub fn writer(&self) -> &Arc<StateWriter> {
        &self.writer
    }

    /// The job rows started at or after `since`, newest first.
    pub fn jobs(&self, since: Option<DateTime<Utc>>) -> Result<Vec<JobRow>> {
        self.writer.read(|read| jobs_in(read, since))
    }

    /// The step rows of `run`.
    pub fn steps(&self, run: &str) -> Result<Vec<StepRow>> {
        self.writer.read(|read| steps_in(read, run))
    }

    /// The wait rows of `run`, or of every run.
    pub fn waits(&self, run: Option<&str>) -> Result<Vec<WaitRow>> {
        self.writer.read(|read| waits_in(read, run))
    }

    /// The samples of the machine, oldest first.
    pub fn samples(&self) -> Result<Vec<SampleRow>> {
        self.writer.read(samples_in)
    }

    /// The throughput report over `window` (`None`: since the last dispatcher start).
    pub fn throughput(
        &self,
        window: Option<Window>,
        kinds: &[String],
        now: DateTime<Utc>,
    ) -> Result<Report> {
        self.writer
            .read(|read| throughput_in(read, window, kinds, now))
    }

    /// Writes one sample row.
    pub fn write_sample(&self, row: SampleRow) -> Result<()> {
        let key = sample_key(&row.at);
        let value = Row::Sample(row).to_value()?;
        let line = remote_line(&key, &value);
        self.writer
            .transact(|tx| tx.kv(LEDGER_NAMESPACE).put(&key, value))?;
        self.mirror(vec![line]);
        Ok(())
    }

    /// Deletes the samples taken before `before`; how many.
    pub fn prune_samples(&self, before: DateTime<Utc>) -> Result<usize> {
        let limit = sample_key(&time_text(before));
        self.writer.transact(|tx| {
            let mut kv = tx.kv(LEDGER_NAMESPACE);
            let old: Vec<String> = kv
                .scan(SAMPLE_PREFIX)?
                .into_iter()
                .map(|(key, _)| key)
                .filter(|key| *key < limit)
                .collect();
            for key in &old {
                kv.delete(key)?;
            }
            Ok(old.len())
        })
    }

    /// Whether the throughput report was offered for `commit`.
    pub fn was_offered(&self, commit: &str) -> Result<bool> {
        let key = offered_key(commit);
        self.writer
            .read(|read| Ok(read.kv(LEDGER_NAMESPACE).get(&key)?.is_some()))
    }

    /// Marks the throughput report offered for `commit`, at `at`.
    pub fn mark_offered(&self, commit: &str, at: DateTime<Utc>) -> Result<()> {
        let key = offered_key(commit);
        let mut table = toml::Table::new();
        table.insert("at".to_string(), toml::Value::String(time_text(at)));
        let value = toml::Value::Table(table);
        self.writer
            .transact(|tx| tx.kv(LEDGER_NAMESPACE).put(&key, value))
    }

    /// Sets how many times the healer fixed the definition of `run`'s job; false when the
    /// ledger has no row of that job. A rebuild of the run's rows keeps the count.
    pub fn set_heals(&self, run: &str, heals: u32) -> Result<bool> {
        self.writer.transact(|tx| {
            let mut kv = tx.kv(LEDGER_NAMESPACE);
            let key = job_key(run);
            let Some(value) = kv.get(&key)? else {
                return Ok(false);
            };
            let Some(Row::Job(mut job)) = Row::from_value(&key, value)? else {
                return Ok(false);
            };
            job.heals = Some(heals);
            kv.put(&key, Row::Job(job).to_value()?)?;
            Ok(true)
        })
    }

    /// Makes the rows of `run` exactly `rows`: rows no longer built are deleted and a row is
    /// written only when it changed. Whether anything was written.
    pub fn replace_run(&self, run: &str, rows: &[Row]) -> Result<bool> {
        let mut want: BTreeMap<String, toml::Value> = BTreeMap::new();
        for row in rows {
            want.insert(row.key(), row.to_value()?);
        }
        let have: BTreeMap<String, toml::Value> = self.writer.read(|read| {
            let kv = read.kv(LEDGER_NAMESPACE);
            let mut have = BTreeMap::new();
            for prefix in run_prefixes(run) {
                have.extend(kv.scan(&prefix)?);
            }
            Ok(have)
        })?;
        if have == want {
            return Ok(false);
        }
        self.writer.transact(|tx| {
            let mut kv = tx.kv(LEDGER_NAMESPACE);
            for key in have.keys().filter(|key| !want.contains_key(*key)) {
                kv.delete(key)?;
            }
            for (key, value) in &want {
                if have.get(key) != Some(value) {
                    kv.put(key, value.clone())?;
                }
            }
            Ok(())
        })?;
        self.mirror(
            want.iter()
                .filter(|(key, value)| have.get(*key) != Some(*value))
                .map(|(key, value)| remote_line(key, value))
                .collect(),
        );
        Ok(true)
    }

    /// Rebuilds the rows of one run from its records and writes them ([`rows_for`]).
    pub fn rebuild_run(
        &self,
        run: &RunToml,
        state: &RunState,
        events: &[Event],
        with: &Rebuild<'_>,
    ) -> Result<bool> {
        let prior = self.writer.read(|read| run_rows(read, &run.id))?;
        let mut rows = rows_for(
            run,
            state,
            events,
            &RowsContext {
                now: with.now,
                patterns: with.patterns,
                tier_order: with.tier_order,
                policy_logs: with.policy_logs,
                prior: &prior,
                refusal_retention_days: with.refusal_retention_days,
                graph_cannot_arrive: with.graph_cannot_arrive.as_ref(),
            },
        );
        // The task's goal and work kind are not in the run's records: they come from the writer's
        // definitions, and a run whose task is gone keeps what its job row said before.
        let lanes = self.writer.read(read_state).ok();
        for row in &mut rows {
            if let Row::Job(job) = row {
                job.system = self.stamp.system.clone();
                job.bongos_version = self.stamp.bongos_version.clone();
                job.run_url = self.stamp.run_url.clone();
                job.runs_on = run
                    .lane
                    .as_ref()
                    .and_then(|lane| {
                        lanes.as_ref()?.lanes.iter().find_map(|(id, record)| {
                            (id.to_string() == lane.id)
                                .then(|| record.runs_on.clone())
                                .flatten()
                        })
                    })
                    .unwrap_or_default();
                let before = prior.iter().find_map(|row| match row {
                    Row::Job(old) => Some(old),
                    _ => None,
                });
                match &with.task {
                    Some(task) => {
                        job.goal = task.goal.clone();
                        job.work_kind = task.work_kind.clone();
                    }
                    None => {
                        if let Some(old) = before {
                            job.goal = old.goal.clone();
                            job.work_kind = old.work_kind.clone();
                        }
                    }
                }
            }
        }
        self.replace_run(&run.id, &rows)
    }

    /// Writes a lane state row for each lane whose state or reason differs from its last row.
    /// How many rows were written.
    pub fn record_lanes(
        &self,
        state: &LanesState,
        at: DateTime<Utc>,
        patterns: &SecretPatterns,
    ) -> Result<usize> {
        let at = time_text(at);
        let mut lines = Vec::new();
        let written = self.writer.transact(|tx| {
            lines.clear();
            let mut kv = tx.kv(LEDGER_NAMESPACE);
            let mut written = 0;
            for record in state.lanes.values() {
                let lane = record.id().to_string();
                let new = LaneStateRow {
                    lane: lane.clone(),
                    at: at.clone(),
                    state: format!("{:?}", record.state).to_lowercase(),
                    reason: record
                        .reason
                        .as_ref()
                        .map(|reason| secrets::redact_short(&reason.to_string(), patterns)),
                };
                let mut last: Option<LaneStateRow> = None;
                for (key, value) in kv.scan(&format!("{LANE_PREFIX}{lane}/"))? {
                    if let Some(Row::Lane(row)) = Row::from_value(&key, value)?
                        && last.as_ref().is_none_or(|last| row.at > last.at)
                    {
                        last = Some(row);
                    }
                }
                let same = last
                    .as_ref()
                    .is_some_and(|last| last.state == new.state && last.reason == new.reason);
                if !same {
                    let key = lane_key(&lane, &at);
                    let value = Row::Lane(new).to_value()?;
                    lines.push(remote_line(&key, &value));
                    kv.put(&key, value)?;
                    written += 1;
                }
            }
            Ok(written)
        })?;
        self.mirror(lines);
        Ok(written)
    }

    /// Reads the lanes' state and records what changed since the last row of each lane.
    pub fn sync_lanes(&self, at: DateTime<Utc>, patterns: &SecretPatterns) -> Result<usize> {
        let state = self.writer.read(read_state)?;
        self.record_lanes(&state, at, patterns)
    }

    /// Records the dispatcher starting or ending at `at`.
    pub fn dispatcher_event(
        &self,
        event: DispatcherEvent,
        table_commit: &str,
        at: DateTime<Utc>,
    ) -> Result<()> {
        let at = time_text(at);
        let row = Row::Dispatcher(DispatcherRow {
            at: at.clone(),
            event,
            table_commit: table_commit.to_string(),
        });
        let key = dispatcher_key(&at);
        let value = row.to_value()?;
        let line = remote_line(&key, &value);
        self.writer
            .transact(|tx| tx.kv(LEDGER_NAMESPACE).put(&key, value))?;
        self.mirror(vec![line]);
        Ok(())
    }
}

/// The remote rows of each project's ledger, by project id: every [`Ledger::of_project`] of one
/// project appends through the same queue.
static REMOTE_ROWS: Mutex<BTreeMap<String, RemoteRows>> = Mutex::new(BTreeMap::new());

/// Whether `a` and `b` are the same shared state.
fn same_state(a: &Arc<dyn SharedState>, b: &Arc<dyn SharedState>) -> bool {
    std::ptr::addr_eq(Arc::as_ptr(a), Arc::as_ptr(b))
}

/// The ledger of `project`, when this process holds its writer. Under the project's remote
/// authority ([`bongos_lanes::remote_authority`]) its rows also go to this engine's ledger ref.
/// `None` (logged) when the project names a shared authority that cannot be opened here: its
/// ledger never runs on local rows alone.
pub fn ledger_of(project: &str, cx: &App) -> Option<Ledger> {
    let repo = OpenProjectRepos::listed(cx)
        .into_iter()
        .map(|loaded| loaded.repo().clone())
        .find(|repo| repo.location().id == project)?;
    let writer = repo.state().and_then(|state| state.writer()).cloned()?;
    let remote = match bongos_lanes::remote_authority(&repo, cx) {
        Ok(remote) => remote,
        Err(error) => {
            log::error!("no ledger for project {project}: {error:#}");
            return None;
        }
    };
    let system = repo
        .authority_record()
        .map_or_else(|_| LOCAL_SYSTEM.to_string(), |record| record.system);
    let stamp = RowStamp::new(
        &system,
        bongos_workflow::engine::app_version_text(cx),
        process_env,
    );
    Some(Ledger::of_project(project, writer, remote, cx.background_executor()).with_stamp(stamp))
}

/// The ledger of `repo` over its `writer` where no app is at hand: under the remote authority
/// already opened for the project (the lanes and the pools open it when the writer starts), its
/// rows also go to this engine's ledger ref.
pub fn ledger_for_repo(
    repo: &ProjectRepo,
    writer: Arc<StateWriter>,
    executor: &BackgroundExecutor,
) -> Ledger {
    let remote = repo.opened_authority().and_then(|system| {
        LanesAuthority {
            retry: Default::default(),
            system,
        }
        .remote()
    });
    let system = repo.opened_authority().map_or_else(
        || LOCAL_SYSTEM.to_string(),
        |system| system.record().system.clone(),
    );
    let stamp = RowStamp::new(&system, env!("CARGO_PKG_VERSION").to_string(), process_env);
    Ledger::of_project(&repo.location().id, writer, remote, executor).with_stamp(stamp)
}

impl crate::UnattendedRuns {
    /// The ledger of `project`, when this process holds its writer; a process without it reads
    /// the rows through [`open_jobs`] and [`open_waits`].
    pub fn ledger(&self, project: &str, cx: &App) -> Option<Ledger> {
        ledger_of(project, cx)
    }
}

/// The lines each try of `run` logged to `policy.jsonl`, for the tries that finished with a
/// tally of the policy hook and the ones still running.
fn policy_logs(
    attempt: &std::path::Path,
    state: &RunState,
) -> BTreeMap<(String, u32), Vec<LogLine>> {
    let mut logs = BTreeMap::new();
    let finished = state
        .finished
        .iter()
        .filter(|finished| state.policy_tallies.contains_key(&finished.key))
        .map(|finished| (finished.key.clone(), finished.try_number));
    let running = state
        .running
        .iter()
        .map(|(key, running)| (key.clone(), running.try_number));
    for (key, try_number) in finished.chain(running) {
        let file =
            bongos_workflow::run_view::try_dir(attempt, &key, try_number).join(hook::LOG_FILE);
        let lines = hook::read_log(&file);
        if !lines.is_empty() {
            logs.insert((key.to_string(), try_number), lines);
        }
    }
    logs
}

/// The events of the attempt at `attempt`, as far as its log reads.
fn read_events(attempt: &std::path::Path) -> Vec<Event> {
    let file = attempt.join(bongos_workflow::runtime::EVENTS_FILE);
    std::fs::read(&file)
        .ok()
        .and_then(|bytes| parse_log(bytes).ok())
        .map(|parsed| parsed.events)
        .unwrap_or_default()
}

/// Rebuilds the rows of `run` in the ledger of its project, where this process is the writer.
pub fn run_changed(run: &str, cx: &mut App) {
    if let Some(project) = rebuild_run_rows(run, cx) {
        crate::waiting::refresh_waiting(&project, cx);
    }
}

/// The rows of `run` rebuilt, without refreshing the waiting rows; the project the rows are of, when
/// this process wrote them.
fn rebuild_run_rows(run: &str, cx: &mut App) -> Option<String> {
    let engine = cx.try_global::<WorkflowEngine>().cloned()?;
    let project = engine.run_project_id(run)?;
    let ledger = ledger_of(&project, cx)?;
    let (record, state, attempt) = {
        let lifecycle = engine.lifecycle();
        let (Some(record), Some(state)) = (lifecycle.record(run).cloned(), lifecycle.state(run))
        else {
            return None;
        };
        (record, state, lifecycle.current_attempt_dir(run))
    };
    let (events, logs) = match &attempt {
        Some(attempt) => (read_events(attempt), policy_logs(attempt, &state)),
        None => (Vec::new(), BTreeMap::new()),
    };
    let patterns = crate::judge::secret_patterns(cx);
    let retention = UnattendedRunsSettings::try_get(cx)
        .map_or(90, |settings| settings.ledger_refusal_retention_days);
    let with = Rebuild {
        now: Utc::now(),
        patterns: &patterns,
        tier_order: &[],
        policy_logs: &logs,
        refusal_retention_days: retention,
        task: task_info(&record, &ledger),
        graph_cannot_arrive: graph_cannot_arrive(run, &state, cx),
    };
    if let Err(error) = ledger.rebuild_run(&record, &state, &events, &with) {
        log::error!("ledger: rebuilding the rows of run {run}: {error:#}");
    }
    Some(project)
}

/// With the wait graph on, the keys of `state`'s prerequisite waits whose arrival is "cannot
/// arrive": from the writer's last re-evaluation, else the graph, never a latched `Other`
/// verdict. `None` with the graph off.
fn graph_cannot_arrive(run: &str, state: &RunState, cx: &App) -> Option<BTreeSet<NodeKey>> {
    if !crate::wait_graph_runs::enabled(cx) {
        return None;
    }
    let waits = crate::prereq_waits::prereq_waits(cx);
    Some(
        state
            .prereq_waits
            .keys()
            .filter(|key| {
                waits.as_ref().is_some_and(|waits| {
                    matches!(
                        waits.arrival(run, key, state, cx),
                        bongos_unattended_model::prereq::Arrival::CannotArrive(_)
                    )
                })
            })
            .cloned()
            .collect(),
    )
}

/// Rebuilds the rows of the runs of `project` that wait on a prerequisite, after the wait graph
/// published (the graph's answer may have changed with no record in the run's log).
pub(crate) fn rebuild_parked_runs(project: &str, cx: &mut App) {
    let parked: Vec<String> = crate::prereq_waits::SystemPrereqSources
        .runs(project, cx)
        .into_iter()
        .filter(|facts| !facts.state.prereq_waits.is_empty())
        .map(|facts| facts.run)
        .collect();
    let mut rebuilt = false;
    for run in parked {
        rebuilt |= rebuild_run_rows(&run, cx).is_some();
    }
    if rebuilt {
        crate::waiting::refresh_waiting(project, cx);
    }
}

/// The goal and work kind of the task `run` works on, from the definitions the writer holds.
fn task_info(run: &RunToml, ledger: &Ledger) -> Option<TaskInfo> {
    let bongos_workflow_model::record::RunSubject::Task { id } = &run.subject else {
        return None;
    };
    let definitions = ledger.writer.definitions();
    let task = definitions.task(id)?;
    Some(TaskInfo {
        goal: task.goal.clone(),
        work_kind: task.work_kind.clone(),
    })
}

/// Rebuilds the rows of every run of `project` this process has loaded.
fn rebuild_project(project: &str, cx: &mut App) {
    let (Some(engine), Some(repo)) = (
        cx.try_global::<WorkflowEngine>().cloned(),
        crate::engine_waits::repo_of(project, cx),
    ) else {
        return;
    };
    let runs = engine.lifecycle().runs_under(&repo.location().files);
    for run in runs {
        run_changed(&run, cx);
    }
}

/// The projects whose lane rows this process follows.
#[derive(Default)]
struct Following(BTreeMap<String, Task<()>>);

impl Global for Following {}

/// Follows the `lanes` namespace of `project`'s state, writing a row when a lane changes.
fn follow_lanes(project: &str, ledger: &Ledger, cx: &mut App) {
    if cx.default_global::<Following>().0.contains_key(project) {
        return;
    }
    if let Err(error) = ledger.sync_lanes(Utc::now(), &crate::judge::secret_patterns(cx)) {
        log::error!("ledger: reading the lanes of {project}: {error:#}");
    }
    let mut events = ledger.writer.subscribe();
    let weak = Arc::downgrade(&ledger.writer);
    let remote = ledger.remote.clone();
    let owner = project.to_string();
    let task = cx.spawn(async move |cx| {
        while let Some(event) = events.next().await {
            let StateEvent::Changed { namespaces, .. } = event;
            let changed = |wanted: &str| namespaces.iter().any(|name| name == wanted);
            let (lanes, waits) = (
                changed(LANES_NAMESPACE),
                changed(crate::lane_waits::UNATTENDED_NAMESPACE)
                    || changed(bongos_unattended_model::decisions::DECISIONS_NAMESPACE),
            );
            if !lanes && !waits {
                continue;
            }
            let Some(writer) = weak.upgrade() else {
                return;
            };
            if lanes {
                let patterns = cx.update(|cx| crate::judge::secret_patterns(cx));
                if let Err(error) = (Ledger {
                    writer,
                    remote: remote.clone(),
                    stamp: RowStamp::default(),
                })
                .sync_lanes(Utc::now(), &patterns)
                {
                    log::error!("ledger: recording a lane's state: {error:#}");
                }
            }
            // The waiting rows and the ledger's environment waits follow the rows the waits
            // keep. Each writes only what changed, so their own writes end the loop.
            if waits {
                let owner = owner.clone();
                cx.update(|cx| crate::waiting::refresh_waiting(&owner, cx));
            }
        }
    });
    cx.default_global::<Following>()
        .0
        .insert(project.to_string(), task);
}

/// At the start of a project's writer: follows its lanes, notes the dispatcher's start and
/// rebuilds the rows of the runs already loaded.
pub struct LedgerParticipant;

impl WriterParticipant for LedgerParticipant {
    fn started(&self, project: &str, cx: &mut App) {
        let Some(ledger) = ledger_of(project, cx) else {
            return;
        };
        follow_lanes(project, &ledger, cx);
        if let Err(error) = ledger.dispatcher_event(DispatcherEvent::Started, "", Utc::now()) {
            log::error!("ledger: noting the start of {project}: {error:#}");
        }
        rebuild_project(project, cx);
        crate::waiting::refresh_waiting(project, cx);
    }

    fn drain(&self, project: &str, cx: &mut App) -> Task<()> {
        if let Some(ledger) = ledger_of(project, cx)
            && let Err(error) = ledger.dispatcher_event(DispatcherEvent::Ended, "", Utc::now())
        {
            log::error!("ledger: noting the end of {project}: {error:#}");
        }
        Task::ready(())
    }

    fn undrain(&self, _project: &str, _cx: &mut App) -> Result<()> {
        Ok(())
    }
}

/// The `ledger` state exporter: `ledger/jobs-<YYYY-MM>.tsv`, `ledger/waits.tsv` and
/// `ledger/refusals-summary.tsv`. An import rebuilds the job, step and wait rows.
pub struct LedgerExporter;

fn snapshot_path(name: &str) -> Result<RelPathBuf> {
    Ok(RelPath::unix(&format!("{LEDGER_NAMESPACE}/{name}"))?.to_rel_path_buf())
}

impl LedgerExporter {
    /// Registers the exporter in `hooks`.
    pub fn register(hooks: &ProjectHooks) {
        hooks.state_exporters.push(Arc::new(LedgerExporter));
    }
}

fn delete_rows(tx: &mut StateTx, prefix: &str) -> Result<()> {
    let mut kv = tx.kv(LEDGER_NAMESPACE);
    for (key, _) in kv.scan(prefix)? {
        kv.delete(&key)?;
    }
    Ok(())
}

impl StateExporter for LedgerExporter {
    fn namespace(&self) -> &str {
        LEDGER_NAMESPACE
    }

    fn export(&self, read: &StateRead) -> Result<Vec<(RelPathBuf, String)>> {
        let mut rows = Vec::new();
        for prefix in [
            JOB_PREFIX,
            STEP_PREFIX,
            WAIT_PREFIX,
            REFUSAL_PREFIX,
            REFUSAL_MONTH_PREFIX,
            SAMPLE_PREFIX,
        ] {
            rows.extend(scan_rows(read, prefix)?);
        }
        export_files(&rows)?
            .into_iter()
            .map(|(name, text)| Ok((snapshot_path(&name)?, text)))
            .collect()
    }

    fn import(&self, tx: &mut StateTx, files: &[(RelPathBuf, String)]) -> Result<()> {
        let folder = format!("{LEDGER_NAMESPACE}/");
        let mut named = Vec::new();
        for (path, text) in files {
            let shown = path.as_unix_str();
            let name = shown
                .strip_prefix(&folder)
                .with_context(|| format!("{shown} is not a file of the ledger state"))?;
            named.push((name.to_string(), text.clone()));
        }
        let rows = import_rows(&named)?;
        for prefix in [JOB_PREFIX, STEP_PREFIX, WAIT_PREFIX] {
            delete_rows(tx, prefix)?;
        }
        let mut kv = tx.kv(LEDGER_NAMESPACE);
        for row in rows {
            kv.put(&row.key(), row.to_value()?)?;
        }
        Ok(())
    }
}

/// Registers the ledger's feed from the engine's changes, its exporter and its writer
/// participant, and starts it for every project this process already holds the writer of.
pub(crate) fn register(cx: &mut App) {
    bongos_workflow::tool_policy::LedgerRefusals::set(finished_refusals, cx);
    LedgerExporter::register(&bongos_project_repo::project_hooks_or_install(cx));
    WriterParticipants::register(Rc::new(LedgerParticipant), cx);
    let writers: Vec<String> = bongos_work_engine::project_repos::OpenProjectRepos::listed(cx)
        .into_iter()
        .map(|loaded| loaded.repo().clone())
        .filter(|repo| repo.state().and_then(|state| state.writer()).is_some())
        .map(|repo| repo.location().id.clone())
        .collect();
    for project in writers {
        LedgerParticipant.started(&project, cx);
    }
}

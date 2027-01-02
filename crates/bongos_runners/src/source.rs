//! Where a project's chart reads its records, and the adapters from the lanes, the local ledger
//! and the hosted view into the model crate's plain input types.

use std::collections::BTreeMap;
use std::rc::Rc;

use anyhow::{Context as _, Result};
use bongos_lanes::{HOSTED_PLACE, LanesStatus};
use bongos_lanes_model::{DryRun, LaneState, TaskId, WaitReason};
use bongos_lanes_ui::{LanesSource, StoreLanes};
use bongos_project_repo::ProjectRepo;
use bongos_runners_model::{
    Header, Inputs, JobFact, LaneFact, LaneStateFact, OutcomeFact, ProjectTable, ProjectValue,
    RunState, RunStatusFact, RunSystem,
};
use bongos_unattended_model::ledger::{JobOutcome, JobRow};
use bongos_work::WorkStore;
use bongos_workflow::RunStatus;
use chrono::{DateTime, Utc};
use gpui::{App, Global};

/// The records of one project the chart is drawn from.
pub trait RunnersSource {
    /// The project's lanes, read as the Lanes view reads them.
    fn lanes(&self) -> &dyn LanesSource;

    /// The job rows of the project's ledger started at or after `since`.
    fn local_jobs(&self, since: DateTime<Utc>, cx: &App) -> Result<Vec<JobRow>>;

    /// The status of the local run `run` in the workflow engine of this process.
    fn run_status(&self, run: &str, cx: &App) -> Option<RunStatus> {
        let engine = cx.try_global::<bongos_workflow::WorkflowEngine>()?;
        engine.read(|view| view.status(run))
    }

    /// The project's repository, which the hosted commands act on; `None` when it has none here.
    fn repo(&self) -> Option<ProjectRepo> {
        None
    }

    /// The id of the project's repository, the one its refreshes name; `None` when it has none.
    fn project_id(&self) -> Option<String> {
        None
    }

    /// When the project's shared state was last read from the remote and whether the remote
    /// answers; `None` under local authority.
    fn remote_facts(&self) -> Option<crate::model::RemoteFacts> {
        None
    }

    /// One read of every engine's remote ledger from `since`; `None` when the project keeps no
    /// remote ledgers (local authority, or no system opened here).
    fn read_ledgers(
        &self,
        _since: bongos_project_repo_model::authority::UnixSeconds,
        _cx: &App,
    ) -> Option<gpui::Task<Result<bongos_project_repo::LedgerRead, bongos_project_repo::StateError>>>
    {
        None
    }
}

/// The records of a project open in this process: its store's lanes and ledger.
pub struct StoreRunners {
    lanes: StoreLanes,
}

impl RunnersSource for StoreRunners {
    fn lanes(&self) -> &dyn LanesSource {
        &self.lanes
    }

    fn local_jobs(&self, since: DateTime<Utc>, _: &App) -> Result<Vec<JobRow>> {
        self.lanes
            .repo
            .state()
            .context("the project's state is not open")?
            .read(|read| bongos_unattended::ledger::jobs_in(read, Some(since)))
    }

    fn repo(&self) -> Option<ProjectRepo> {
        Some(self.lanes.repo.clone())
    }

    fn project_id(&self) -> Option<String> {
        Some(self.lanes.repo.location().id.clone())
    }

    fn remote_facts(&self) -> Option<crate::model::RemoteFacts> {
        crate::model::remote_facts_of(&self.lanes.repo)
    }

    fn read_ledgers(
        &self,
        since: bongos_project_repo_model::authority::UnixSeconds,
        _: &App,
    ) -> Option<gpui::Task<Result<bongos_project_repo::LedgerRead, bongos_project_repo::StateError>>>
    {
        crate::model::read_ledgers_of(&self.lanes.repo, since)
    }
}

type Resolve = Rc<dyn Fn(&str, &App) -> Option<Rc<dyn RunnersSource>>>;

/// How a project slug finds its records; tests install their own.
struct SourceResolver(Resolve);

impl Global for SourceResolver {}

/// Makes `resolve` the way a project slug finds its records, in place of the open project
/// repositories.
#[doc(hidden)]
pub fn set_source_resolver(
    resolve: impl Fn(&str, &App) -> Option<Rc<dyn RunnersSource>> + 'static,
    cx: &mut App,
) {
    cx.set_global(SourceResolver(Rc::new(resolve)));
}

/// The records of the project `slug`, `None` when it is not open in this process.
pub(crate) fn source_of(slug: &str, cx: &App) -> Option<Rc<dyn RunnersSource>> {
    if let Some(resolver) = cx.try_global::<SourceResolver>() {
        return (resolver.0.clone())(slug, cx);
    }
    let tree = WorkStore::global(cx)?.read(cx).snapshot()?;
    let project = tree.projects.iter().find(|project| project.slug == slug)?;
    // The slug is not the repository's id: the repository is the open one whose files folder
    // holds the project's directory.
    let repo = bongos_work::project_repo_of(&project.task, cx)?;
    Some(Rc::new(StoreRunners {
        lanes: StoreLanes { repo },
    }))
}

/// The `[runners]` table of the project `slug`'s `project.toml`, as last read.
pub(crate) fn project_table(slug: &str, cx: &App) -> Option<ProjectTable> {
    let tree = WorkStore::global(cx)?.read(cx).snapshot()?;
    let project = tree.projects.iter().find(|project| project.slug == slug)?;
    let table = project.file.as_ref()?.extra.get("runners")?;
    Some(table_of(table))
}

fn value_of(value: &toml::Value) -> ProjectValue {
    match value {
        toml::Value::Integer(number) => ProjectValue::Integer(*number),
        toml::Value::Boolean(flag) => ProjectValue::Bool(*flag),
        other => ProjectValue::Other(other.type_str().to_string()),
    }
}

fn table_of(value: &toml::Value) -> ProjectTable {
    let Some(table) = value.as_table() else {
        // A `runners` key that is no table: every key is refused, so the header names them.
        let bad = Some(ProjectValue::Other(value.type_str().to_string()));
        return ProjectTable {
            window_minutes: bad.clone(),
            keep_finished_minutes: bad.clone(),
            skew_tolerance_seconds: bad.clone(),
            fold_finished_groups: bad,
        };
    };
    let get = |key: &str| table.get(key).map(value_of);
    ProjectTable {
        window_minutes: get("window_minutes"),
        keep_finished_minutes: get("keep_finished_minutes"),
        skew_tolerance_seconds: get("skew_tolerance_seconds"),
        fold_finished_groups: get("fold_finished_groups"),
    }
}

/// Unix milliseconds of an RFC 3339 time, `None` when it does not parse.
pub(crate) fn unix_ms(time: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(time)
        .ok()
        .map(|time| time.timestamp_millis())
}

fn lane_state(state: LaneState, reason: Option<&WaitReason>) -> Option<RunState> {
    let fact = match state {
        LaneState::Running => LaneStateFact::Running,
        LaneState::Paused => LaneStateFact::Paused,
        LaneState::Waiting => match reason {
            Some(WaitReason::Pool { .. }) => LaneStateFact::WaitingPool,
            _ => LaneStateFact::WaitingHeld,
        },
        LaneState::Halted => return Some(RunState::Halted),
        LaneState::Idle | LaneState::Stopped => return None,
    };
    Some(RunState::from_lane_state(fact))
}

fn run_status_fact(status: RunStatus) -> RunStatusFact {
    match status {
        RunStatus::Queued => RunStatusFact::Queued,
        RunStatus::Running => RunStatusFact::Running,
        RunStatus::Pausing => RunStatusFact::Pausing,
        RunStatus::Paused => RunStatusFact::Paused,
        RunStatus::Halted => RunStatusFact::Halted,
        RunStatus::WaitingOnYou => RunStatusFact::WaitingOnYou,
        RunStatus::Failed => RunStatusFact::Failed,
        RunStatus::Succeeded => RunStatusFact::Succeeded,
        RunStatus::Cancelled => RunStatusFact::Cancelled,
    }
}

fn outcome_fact(outcome: JobOutcome) -> OutcomeFact {
    match outcome {
        JobOutcome::Running => OutcomeFact::Running,
        JobOutcome::Succeeded => OutcomeFact::Succeeded,
        JobOutcome::Failed => OutcomeFact::Failed,
        JobOutcome::Cancelled => OutcomeFact::Cancelled,
        JobOutcome::Halted => OutcomeFact::Halted,
        JobOutcome::Waiting => OutcomeFact::Waiting,
    }
}

/// The lanes of `status` as facts: a local lane by its job's run, a hosted lane by its claim's run
/// link and progress (the rows the Lanes view draws for it).
pub(crate) fn lane_facts(
    status: &LanesStatus,
    source: &dyn LanesSource,
    now: DateTime<Utc>,
    cx: &App,
) -> Vec<LaneFact> {
    let mut facts = Vec::new();
    for lane in &status.lanes {
        if lane.runs_on.as_deref() == Some(HOSTED_PLACE) {
            continue;
        }
        let Some(state) = lane_state(lane.state, lane.reason.as_ref()) else {
            continue;
        };
        facts.push(LaneFact {
            id: lane.id.to_string(),
            state,
            task: lane.task.as_ref().map(|task| task.0.clone()),
            started: lane.job.as_ref().and_then(|job| unix_ms(&job.started)),
            runs_on: lane.runs_on.clone(),
            run_url: None,
            run_id: lane.job.as_ref().map(|job| job.run_id.clone()),
            phase: None,
        });
    }
    let (held, provenance) = source.hosted_held(cx);
    let hosted = bongos_lanes::hosted_rows_of_status(
        status,
        &held,
        &source.hosted_progress(cx),
        &provenance,
        now,
        u64::try_from(now.timestamp()).unwrap_or(0),
    );
    for row in hosted {
        let Some(state) = lane_state(row.state, None) else {
            continue;
        };
        let lane = status.lanes.iter().find(|lane| lane.id == row.id);
        facts.push(LaneFact {
            id: row.id.to_string(),
            state,
            task: Some(row.task.0.clone()),
            started: lane
                .and_then(|lane| lane.job.as_ref())
                .and_then(|job| unix_ms(&job.started)),
            runs_on: Some(HOSTED_PLACE.to_string()),
            // A hosted lane with no run link yet is drawn by its lane id, as a local one.
            run_url: row.run_url.clone(),
            run_id: lane
                .and_then(|lane| lane.job.as_ref())
                .map(|job| job.run_id.clone()),
            phase: row.phase.clone(),
        });
    }
    facts
}

/// A ledger row as a fact: a row with a hosted run link is a hosted run, merged with its lane by
/// the link; any other is a local run, merged by its run id.
pub(crate) fn job_fact(row: &JobRow) -> Option<JobFact> {
    let started = unix_ms(&row.started)?;
    let hosted = !row.run_url.is_empty();
    Some(JobFact {
        run: row.run.clone(),
        lane: row.lane.clone().unwrap_or_default(),
        task: (!row.task.is_empty()).then(|| row.task.clone()),
        started,
        ended: row.ended.as_deref().and_then(unix_ms),
        state: RunState::from_outcome(outcome_fact(row.outcome)),
        system: if hosted {
            RunSystem::Github
        } else {
            RunSystem::Local
        },
        engine: None,
        run_url: hosted.then(|| row.run_url.clone()),
    })
}

/// What one read of a project gave: the chart's inputs and the header's figures.
pub(crate) struct Read {
    pub inputs: Inputs,
    pub header: Header,
}

/// The parts of a read that can fail, kept from the last good read.
#[derive(Clone, Default)]
pub(crate) struct LastGood {
    pub status: Option<LanesStatus>,
    pub jobs: Vec<JobRow>,
    pub dry: Option<DryRun>,
}

/// Reads the project's records as of `now_ms`. A failed store read keeps the last good facts and
/// names the failure on the header's error line.
pub(crate) fn read(
    project: &str,
    source: &dyn RunnersSource,
    last: &mut LastGood,
    since_ms: i64,
    now_ms: i64,
    cx: &App,
) -> Read {
    let lanes = source.lanes();
    let mut errors = Vec::new();
    match lanes.status(cx) {
        Ok(status) => last.status = Some(status),
        Err(error) => errors.push(format!("{error:#}")),
    }
    let since = DateTime::<Utc>::from_timestamp_millis(since_ms).unwrap_or_default();
    match source.local_jobs(since, cx) {
        Ok(jobs) => last.jobs = jobs,
        Err(error) => errors.push(format!("{error:#}")),
    }
    let now = DateTime::<Utc>::from_timestamp_millis(now_ms).unwrap_or_default();
    let now_secs = u64::try_from(now.timestamp()).unwrap_or(0);
    let mut inputs = Inputs::default();
    let mut header = Header {
        project: project.to_string(),
        authority_local: lanes.source_note(now_secs, cx).is_none(),
        caps_line: bongos_lanes::caps_line(&lanes.hosted_caps(cx)),
        ..Header::default()
    };
    if let Some(status) = &last.status {
        inputs.lanes = lane_facts(status, lanes, now, cx);
        header.local_busy = status
            .lanes
            .iter()
            .filter(|lane| lane.state == LaneState::Running)
            .count();
        header.local_total = status.lanes.len();
    }
    if let Some(dry) = &last.dry {
        header.ready = dry.ready;
        header.waiting = dry.waiting.len();
    }
    for row in &last.jobs {
        let Some(fact) = job_fact(row) else { continue };
        match fact.system {
            RunSystem::Github => inputs.remote_jobs.push(fact),
            RunSystem::Local => inputs.local_jobs.push(fact),
        }
    }
    let runs: Vec<String> = inputs
        .local_jobs
        .iter()
        .map(|job| job.run.clone())
        .chain(inputs.lanes.iter().filter_map(|lane| lane.run_id.clone()))
        .collect();
    let mut run_states = BTreeMap::new();
    for run in runs {
        if let Some(status) = source.run_status(&run, cx) {
            run_states.insert(run, RunState::from_run_status(run_status_fact(status)));
        }
    }
    inputs.run_states = run_states;
    let tasks: Vec<String> = inputs
        .lanes
        .iter()
        .filter_map(|lane| lane.task.clone())
        .chain(inputs.local_jobs.iter().filter_map(|job| job.task.clone()))
        .chain(inputs.remote_jobs.iter().filter_map(|job| job.task.clone()))
        .collect();
    for task in tasks {
        if inputs.goals.contains_key(&task) {
            continue;
        }
        if let Some(goal) = lanes.goal(&TaskId::new(task.clone()), cx) {
            inputs.goals.insert(task, goal);
        }
    }
    if !errors.is_empty() {
        header.error = Some(errors.join("; "));
    }
    Read { inputs, header }
}

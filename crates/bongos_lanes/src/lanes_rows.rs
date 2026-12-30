//! The rows the Lanes view shows, as data the view renders: the header ("3 of 5 lanes busy, 4
//! tasks ready, 6 waiting"), one row per lane with the reason when it is not working, and the
//! "needs you" listing. Reads only the lanes' status (run state and records) and, for the idle
//! reasons and the ready and waiting counts, a dry run, so a client window shows the same rows.

use std::collections::BTreeMap;

use bongos_hosted_model::note::HostedRun;
use bongos_lanes_model::{
    AreaExemption, BranchState, DryRun, GROUP_JOB_KIND, GroupJob, LaneId, LaneState, PickOutcome,
    Progress, TaskId, WorkAheadMark, WorkAheadState,
};
use bongos_project_repo_model::authority::{Provenance, UnixSeconds};
use bongos_work_model::groups::{GroupRecord, Phase};

use crate::remote_claims::LaneClaim;

use crate::dry_run::{Arrivals, idle_reasons_with, no_arrivals};
use crate::lane_control::{DispatcherPhase, LanesStatus};
use crate::wait_text::WaitTextFormatters;

/// The lifecycle of run `run` as the Lanes view row and `bongos lanes status` show it
/// ([`run_lifecycle_line`]). `None` when `lifecycle` does not have the run.
pub fn run_lifecycle_text<R: bongos_workflow::runtime::Runner>(
    lifecycle: &bongos_workflow::lifecycle::Lifecycle<R>,
    run: &str,
) -> Option<String> {
    let status = lifecycle.status(run)?;
    Some(run_lifecycle_line(status, lifecycle.state(run).as_ref()))
}

/// A run's status (`running`, `halted`, ...), and while it waits on the environment what it
/// waits for ("running: Waiting on environment: disk below floor, build: ...").
pub fn run_lifecycle_line(
    status: bongos_workflow::lifecycle::RunStatus,
    state: Option<&bongos_workflow_model::RunState>,
) -> String {
    let status = format!("{status:?}").to_lowercase();
    match state.and_then(bongos_workflow::runs_panel::env_wait_text) {
        Some(wait) => format!("{status}: {wait}"),
        None => status,
    }
}

/// What the rows need besides the status.
pub struct RowFacts<'a> {
    /// The goal of a task.
    pub goal: &'a dyn Fn(&TaskId) -> Option<String>,
    /// The lifecycle of a run (`running`, `halted`, ...).
    pub run_lifecycle: &'a dyn Fn(&str) -> Option<String>,
    /// The line of an area-order exemption ("allowed in area `editor`: ...").
    pub exemption: &'a dyn Fn(&AreaExemption) -> String,
    /// The run record of a branch group, to tell which of its jobs a lane runs.
    pub group_record: &'a dyn Fn(&TaskId) -> Option<GroupRecord>,
}

/// Which job of a group the run `run` is: the design or the finish whose phase records the run,
/// otherwise the update, whose request has no run in the record.
pub fn group_job_of(record: &GroupRecord, run: &str) -> GroupJob {
    let runs = |phase: &Phase| matches!(phase, Phase::Running { run: found } if found.0 == run);
    if runs(&record.design) {
        GroupJob::Design
    } else if runs(&record.finish) {
        GroupJob::Finish
    } else {
        GroupJob::Update
    }
}

/// One lane's row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaneRow {
    pub id: LaneId,
    pub kind: String,
    pub state: LaneState,
    pub task: Option<TaskId>,
    pub goal: Option<String>,
    pub workflow: Option<String>,
    /// The job of a branch group the lane runs ("design", "update" or "finish"); `None` for any
    /// other job.
    pub group_job: Option<&'static str>,
    pub run: Option<String>,
    pub run_lifecycle: Option<String>,
    /// When the lane's job started.
    pub job_started: Option<String>,
    /// How long the lane's job has run ("12m"); filled by the view from its clock.
    pub in_job: Option<String>,
    /// Why the lane is idle, waiting, paused or stopped; `None` while it works.
    pub reason: Option<String>,
    /// The area-order exemptions the dry run applies to the lane's next pick, one line each.
    pub allowed: Vec<String>,
    /// Where the lane's jobs run, when not on this engine.
    pub runs_on: Option<String>,
    /// Set when the lane's task is a leaf worked ahead of its parent ([`apply_work_ahead`]).
    pub work_ahead: Option<WorkAheadNote>,
}

/// A lane waiting on a person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NeedsYouRow {
    pub lane: LaneId,
    pub task: Option<TaskId>,
    pub goal: Option<String>,
    pub text: String,
}

/// Everything the Lanes view lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanesViewRows {
    /// "3 of 5 lanes busy, 4 tasks ready, 6 waiting".
    pub header: String,
    /// The dispatcher run's state: `not started`, `running`, `pausing` or `ended`.
    pub dispatcher: &'static str,
    /// The commit of the lane table in force.
    pub table_commit: Option<String>,
    pub rows: Vec<LaneRow>,
    pub needs_you: Vec<NeedsYouRow>,
    /// Where the rows come from and how old they are, under a remote authority; `None` under
    /// local authority. Filled by the view.
    pub source_note: Option<String>,
    /// The lanes whose jobs run on GitHub, one row each; filled by the view.
    pub hosted: Vec<HostedRow>,
    /// The halted tasks, which hold no lane; filled by the view.
    pub halted: Vec<HaltedRow>,
    /// The live-per-cap line of hosted jobs ([`caps_line`]); filled by the view.
    pub caps_line: Option<String>,
}

fn dispatcher_name(phase: Option<DispatcherPhase>) -> &'static str {
    match phase {
        None => "not started",
        Some(DispatcherPhase::Running) => "running",
        Some(DispatcherPhase::Pausing) => "pausing",
        Some(DispatcherPhase::Ended(_)) => "ended",
    }
}

/// The rows of the Lanes view from the lanes' `status`. `dry` (a dry run of the same moment)
/// gives the ready and waiting counts and the reason of an idle lane; without it the header
/// counts only busy lanes.
pub fn lanes_view_rows(
    status: &LanesStatus,
    facts: &RowFacts,
    dry: Option<&DryRun>,
    wait_text: &WaitTextFormatters,
) -> LanesViewRows {
    lanes_view_rows_with(status, facts, dry, wait_text, &no_arrivals)
}

/// [`lanes_view_rows`] with `arrivals`: a lane's reason carries what the wait graph says of its
/// task, and an idle lane's what it says of the first task it cannot take.
pub fn lanes_view_rows_with(
    status: &LanesStatus,
    facts: &RowFacts,
    dry: Option<&DryRun>,
    wait_text: &WaitTextFormatters,
    arrivals: Arrivals,
) -> LanesViewRows {
    let busy = status
        .lanes
        .iter()
        .filter(|lane| lane.state == LaneState::Running)
        .count();
    let mut header = format!("{busy} of {} lanes busy", status.lanes.len());
    if let Some(dry) = dry {
        header.push_str(&format!(
            ", {} tasks ready, {} waiting",
            dry.ready,
            dry.waiting.len()
        ));
    }
    let idle: BTreeMap<LaneId, String> = dry
        .map(|dry| idle_reasons_with(dry, wait_text, arrivals))
        .unwrap_or_default();
    let rows = status
        .lanes
        .iter()
        .map(|lane| {
            let reason = match lane.state {
                LaneState::Running => None,
                LaneState::Idle => idle.get(&lane.id).cloned(),
                _ => lane.reason.as_ref().map(|reason| {
                    let text = wait_text.text(reason);
                    match lane.task.as_ref().and_then(arrivals) {
                        Some(arrival) => arrival.appended_to(&text),
                        None => text,
                    }
                }),
            };
            LaneRow {
                id: lane.id.clone(),
                kind: lane.id.kind.clone(),
                state: lane.state,
                task: lane.task.clone(),
                goal: lane.task.as_ref().and_then(|task| (facts.goal)(task)),
                workflow: lane.job.as_ref().map(|job| job.workflow.clone()),
                group_job: lane.job.as_ref().and_then(|job| {
                    if job.extension.as_deref() != Some(GROUP_JOB_KIND) {
                        return None;
                    }
                    let record = lane
                        .task
                        .as_ref()
                        .and_then(|task| (facts.group_record)(task));
                    Some(group_job_of(&record.unwrap_or_default(), &job.run_id).word())
                }),
                run: lane.job.as_ref().map(|job| job.run_id.clone()),
                run_lifecycle: lane
                    .job
                    .as_ref()
                    .and_then(|job| (facts.run_lifecycle)(&job.run_id)),
                job_started: lane.job.as_ref().map(|job| job.started.clone()),
                in_job: None,
                reason,
                allowed: dry
                    .and_then(|dry| {
                        dry.per_lane.iter().find(|(id, _)| *id == lane.id).and_then(
                            |(_, outcome)| match outcome {
                                PickOutcome::Assign(assignment) => Some(&assignment.exemptions),
                                _ => None,
                            },
                        )
                    })
                    .map(|exemptions| exemptions.iter().map(|e| (facts.exemption)(e)).collect())
                    .unwrap_or_default(),
                runs_on: lane.runs_on.clone(),
                work_ahead: None,
            }
        })
        .collect();
    let needs_you = status
        .lanes
        .iter()
        .filter_map(|lane| {
            lane.asked.as_ref().map(|text| NeedsYouRow {
                lane: lane.id.clone(),
                task: lane.task.clone(),
                goal: lane.task.as_ref().and_then(|task| (facts.goal)(task)),
                text: text.clone(),
            })
        })
        .collect();
    LanesViewRows {
        header,
        dispatcher: dispatcher_name(status.phase),
        table_commit: status.table_commit.clone(),
        rows,
        needs_you,
        source_note: None,
        hosted: Vec::new(),
        halted: Vec::new(),
        caps_line: None,
    }
}

/// The text of a lane row's "runs on" part, `None` for a lane that runs on this engine.
pub fn runs_on_text(runs_on: Option<&str>) -> Option<String> {
    runs_on.map(|runs_on| format!("runs on {runs_on}"))
}

/// How long a job that started at `started` (RFC 3339) has run at `now`: "45s", "12m" or "1h 05m".
/// `None` when `started` does not parse. A start in the future reads as "0s".
pub fn time_in_job(started: &str, now: chrono::DateTime<chrono::Utc>) -> Option<String> {
    let started = chrono::DateTime::parse_from_rfc3339(started).ok()?;
    let seconds = (now - started.with_timezone(&chrono::Utc))
        .num_seconds()
        .max(0);
    Some(match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{}m", seconds / 60),
        _ => format!("{}h {:02}m", seconds / 3600, seconds % 3600 / 60),
    })
}

/// The place a hosted lane's row names as where its jobs run.
pub const HOSTED_PLACE: &str = "github";

/// What the view knows of one hosted lane: its lane ref's claim and state, the hosted run that
/// holds it, and where the ref was read from.
pub struct HostedLaneFacts<'a> {
    pub lane: &'a LaneId,
    pub state: LaneState,
    pub claim: &'a LaneClaim,
    /// The hosted run that took the claim, when the task ref records one.
    pub run: Option<&'a HostedRun>,
    /// When the lane's job started (RFC 3339).
    pub started: Option<&'a str>,
    pub provenance: &'a Provenance,
}

/// One hosted lane's row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedRow {
    pub id: LaneId,
    pub kind: String,
    pub slot: u32,
    /// Always [`HOSTED_PLACE`].
    pub place: &'static str,
    pub state: LaneState,
    pub task: TaskId,
    pub run_url: Option<String>,
    /// The phase the lane's run reports; `None` for a claim with no progress yet.
    pub phase: Option<String>,
    pub in_job: Option<String>,
    /// Where the row was read from and how old it is; empty when live.
    pub provenance: String,
    /// One row per branch of the run's fan-outs placed in hosted jobs.
    pub branches: Vec<BranchRow>,
    /// Set while the lane works a leaf ahead of its parent, from the claim's published progress;
    /// `None` when no leaf is worked ahead.
    pub work_ahead: Option<WorkAheadNote>,
    /// Who released the task's record, when, and why (`by <who> at <time> (<reason>)`), when the
    /// record still says so.
    pub released: Option<String>,
}

/// One halted task's row: a task that holds no lane, so it has no lane row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HaltedRow {
    pub task: String,
    /// The fix item that holds the task, when one does.
    pub held_by: Option<String>,
    /// Whether a person may release the task (no fix item holds it).
    pub may_release: bool,
    /// Who released the task (`by <who> at <time> (<reason>)`), when the record says so.
    pub released: Option<String>,
}

impl HaltedRow {
    /// The row as the Lanes view shows it: "task-7  halted", "task-7  held by fix fix-3" or
    /// "task-7  may be released", then the released line when the record has one.
    pub fn text(&self) -> String {
        let state = match (&self.held_by, self.may_release) {
            (Some(item), _) => format!("held by fix {item}"),
            (None, true) => "may be released".to_string(),
            (None, false) => "halted".to_string(),
        };
        let mut text = format!("{}  {state}", self.task);
        if let Some(released) = &self.released {
            text.push_str(&format!("  released {released}"));
        }
        text
    }
}

/// The rows of the halted tasks `held` lists, one each, in its order.
pub fn halted_rows(held: &bongos_hosted::alert_needs::HeldRead) -> Vec<HaltedRow> {
    held.tasks
        .iter()
        .map(|task| HaltedRow {
            task: task.task.clone(),
            held_by: task.held_by.clone(),
            may_release: task.may_release(),
            released: task.released.as_ref().map(|acted| acted.line()),
        })
        .collect()
}

/// The halted tasks as last read, set with the hosted view
/// ([`crate::github_host::publish_hosted_view`]); empty when nothing set it.
#[derive(Default, Clone)]
pub struct HostedHalted(pub bongos_hosted::alert_needs::HeldRead);

impl gpui::Global for HostedHalted {}

impl HostedHalted {
    pub fn set(halted: bongos_hosted::alert_needs::HeldRead, cx: &mut gpui::App) {
        cx.set_global(Self(halted));
    }

    pub fn get(cx: &gpui::App) -> bongos_hosted::alert_needs::HeldRead {
        cx.try_global::<Self>()
            .map(|halted| halted.0.clone())
            .unwrap_or_default()
    }
}

/// How many characters of a branch's item its row shows.
const BRANCH_ITEM_CHARS: usize = 40;

/// The state text of a branch row.
pub fn branch_state_text(state: BranchState) -> &'static str {
    match state {
        BranchState::Requested => "requested",
        BranchState::Dispatched => "dispatched",
        BranchState::Running => "running",
        BranchState::Retry => "lost, running again",
        BranchState::Local => "inside the run",
        BranchState::Done => "done",
        BranchState::Failed => "failed",
        BranchState::Canceled => "canceled",
    }
}

/// One branch of a fan-out under a hosted lane's row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchRow {
    pub node: String,
    pub index: u32,
    /// The first 40 characters of the branch's item.
    pub item: String,
    pub state: BranchState,
    /// The matrix job's log link, or the round's run link until the job is listed.
    pub link: Option<String>,
    pub in_job: Option<String>,
    pub provenance: String,
}

impl BranchRow {
    /// The row as the Lanes view shows it: "branch  review  3  fix the parser  running  https://...
    /// 4m  (remote, 4 s ago)". Parts that are not known are left out.
    pub fn text(&self) -> String {
        let mut parts = vec![
            "branch".to_string(),
            self.node.clone(),
            self.index.to_string(),
            self.item.clone(),
            branch_state_text(self.state).to_string(),
        ];
        parts.extend(self.link.clone());
        parts.extend(self.in_job.clone());
        let mut text = parts.join("  ");
        if !self.provenance.is_empty() {
            text.push_str(&format!("  ({})", self.provenance));
        }
        text
    }
}

/// The link of the branch `key` placed under `request`, from the fans a lane's progress lists:
/// its job's log link, or its round's run link until the job is listed. For the Runs view's
/// branch jobs ([`bongos_workflow::runs_panel::branch_jobs`]).
pub fn branch_link(
    fans: &[bongos_lanes_model::FanProgress],
    request: &str,
    key: &bongos_workflow_model::NodeKey,
) -> Option<String> {
    let index = key.branch.last()?.1;
    fans.iter()
        .filter(|fan| fan.request == request)
        .flat_map(|fan| &fan.indexes)
        .find(|progress| progress.index == index)
        .and_then(|progress| {
            progress
                .job_url
                .clone()
                .or_else(|| progress.run_url.clone())
        })
        .filter(|url| !url.is_empty())
}

fn branch_rows(
    progress: Option<&Progress>,
    now: chrono::DateTime<chrono::Utc>,
    provenance: &str,
) -> Vec<BranchRow> {
    let Some(progress) = progress else {
        return Vec::new();
    };
    progress
        .fans
        .iter()
        .flat_map(|fan| {
            fan.indexes.iter().map(move |index| BranchRow {
                node: fan.node.clone(),
                index: index.index,
                item: index
                    .item
                    .chars()
                    .take(BRANCH_ITEM_CHARS)
                    .map(|c| if c.is_control() { ' ' } else { c })
                    .collect(),
                state: index.state,
                link: index
                    .job_url
                    .clone()
                    .or_else(|| index.run_url.clone())
                    .filter(|url| !url.is_empty()),
                in_job: index
                    .started_at
                    .and_then(chrono::DateTime::from_timestamp_millis)
                    .and_then(|started| time_in_job(&started.to_rfc3339(), now)),
                provenance: provenance.to_string(),
            })
        })
        .collect()
}

/// A leaf worked ahead of its parent, as the Lanes view is told of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkAheadFact {
    pub child: TaskId,
    pub mark: WorkAheadMark,
    /// How many parent commits the child's branch has not merged yet, when the source knows (the
    /// watcher's last parent tip). `None`: one while a merge is pending, else none. Every source
    /// passes `None` for now; step 14 wires the unmerged count from the watcher tip (it takes a
    /// git count of the commits between the child's merged tip and the parent's tip).
    pub unmerged: Option<u32>,
}

/// What a row shows of a leaf worked ahead of its parent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkAheadNote {
    pub child: TaskId,
    /// "working ahead: <child> on <parent>, up to date" or "..., 2 parent commits not merged yet";
    /// for a record the parent changed under, "parent changed: <why>", and for a parked one,
    /// "parked by <who>".
    pub marker: String,
    /// "waits for <parent> before it can ship".
    pub waits: String,
    /// Whether a person has to resolve it (`lanes: resolve parent change`): the row shows a
    /// button for it.
    pub needs_resolution: bool,
}

impl WorkAheadNote {
    /// The note of `fact`; `name` gives a task's goal, its id when it has none.
    pub fn of(fact: &WorkAheadFact, name: &dyn Fn(&TaskId) -> Option<String>) -> Self {
        let label = |task: &TaskId| name(task).unwrap_or_else(|| task.0.clone());
        let mark = &fact.mark;
        let (marker, needs_resolution) = match &mark.state {
            WorkAheadState::Active => {
                let unmerged = fact.unmerged.unwrap_or(u32::from(mark.merge_pending));
                let state = match unmerged {
                    0 => "up to date".to_string(),
                    1 => "1 parent commit not merged yet".to_string(),
                    n => format!("{n} parent commits not merged yet"),
                };
                (
                    format!(
                        "working ahead: {} on {}, {state}",
                        label(&fact.child),
                        label(&mark.parent)
                    ),
                    false,
                )
            }
            WorkAheadState::ParentChanged { why, .. } => (format!("parent changed: {why}"), true),
            WorkAheadState::Parked { by, .. } => (format!("parked by {by}"), true),
        };
        Self {
            child: fact.child.clone(),
            marker,
            waits: format!("waits for {} before it can ship", label(&mark.parent)),
            needs_resolution,
        }
    }
}

/// Puts the work-ahead marker on the lane row of each leaf in `facts` and the counts in the
/// header ("2 working ahead, 1 parent changed"). Nothing changes when `facts` is empty.
pub fn apply_work_ahead(
    rows: &mut LanesViewRows,
    facts: &[WorkAheadFact],
    name: &dyn Fn(&TaskId) -> Option<String>,
) {
    if facts.is_empty() {
        return;
    }
    for row in &mut rows.rows {
        if let Some(fact) = facts
            .iter()
            .find(|fact| row.task.as_ref() == Some(&fact.child))
        {
            row.work_ahead = Some(WorkAheadNote::of(fact, name));
        }
    }
    let changed = facts
        .iter()
        .filter(|fact| !fact.mark.state.is_active())
        .count();
    rows.header.push_str(&format!(
        ", {} working ahead, {changed} parent changed",
        facts.len() - changed
    ));
}

/// Adds the pipelining counters to the header: "pipelining: 3 possible, 2 not possible (opt_out
/// 1, parent_not_in_review 1)". Nothing changes without counters or when nothing was judged.
pub fn apply_pipeline_counters(
    rows: &mut LanesViewRows,
    counters: Option<&bongos_lanes_model::Counters>,
) {
    let Some(counters) = counters else {
        return;
    };
    let not_possible: u64 = counters.not_possible.values().sum();
    if counters.possible == 0 && not_possible == 0 {
        return;
    }
    rows.header.push_str(&format!(
        ", pipelining: {} possible, {not_possible} not possible",
        counters.possible
    ));
    if not_possible > 0 {
        let reasons: Vec<String> = counters
            .not_possible
            .iter()
            .map(|(reason, count)| format!("{reason} {count}"))
            .collect();
        rows.header.push_str(&format!(" ({})", reasons.join(", ")));
    }
}

impl LaneRow {
    /// The job of the row as the Lanes view shows it: the workflow, led by the group job's name
    /// ("design · group-design") when the lane runs one.
    pub fn job_text(&self) -> Option<String> {
        let workflow = self.workflow.as_ref()?;
        Some(match self.group_job {
            Some(job) => format!("{job} \u{b7} {workflow}"),
            None => workflow.clone(),
        })
    }
}

impl HostedRow {
    /// The row as the Lanes view shows it: "build-2  github  running  task-7  phase verify  12m
    /// https://...  (remote, 4 s ago)", then one indented line per branch ([`BranchRow::text`]).
    /// Parts that are not known are left out.
    pub fn text(&self) -> String {
        let mut text = self.lane_text();
        for branch in &self.branches {
            text.push_str("\n    ");
            text.push_str(&branch.text());
        }
        text
    }

    /// The branch lines of [`Self::text`], without their indent, for views that draw each line
    /// beneath the row.
    pub fn branch_lines(&self) -> Vec<String> {
        self.branches.iter().map(BranchRow::text).collect()
    }

    /// The lane's own line of [`Self::text`], without the branch lines.
    pub fn lane_text(&self) -> String {
        let mut parts = vec![
            self.id.to_string(),
            self.place.to_string(),
            format!("{:?}", self.state).to_lowercase(),
            self.task.0.clone(),
        ];
        if let Some(phase) = &self.phase {
            parts.push(format!("phase {phase}"));
        }
        if let Some(in_job) = &self.in_job {
            parts.push(in_job.clone());
        }
        if let Some(url) = &self.run_url {
            parts.push(url.clone());
        }
        if let Some(note) = &self.work_ahead {
            parts.push(note.marker.clone());
        }
        if let Some(released) = &self.released {
            parts.push(format!("released {released}"));
        }
        let mut text = parts.join("  ");
        if !self.provenance.is_empty() {
            text.push_str(&format!("  ({})", self.provenance));
        }
        text
    }
}

/// The hosted rows for `lanes` at `now`; `now_secs` is the same instant for the provenance label.
pub fn hosted_rows(
    lanes: &[HostedLaneFacts],
    now: chrono::DateTime<chrono::Utc>,
    now_secs: UnixSeconds,
) -> Vec<HostedRow> {
    lanes
        .iter()
        .map(|lane| HostedRow {
            id: lane.lane.clone(),
            kind: lane.lane.kind.clone(),
            slot: lane.lane.index,
            place: HOSTED_PLACE,
            state: lane.state,
            task: lane.claim.task.clone(),
            run_url: lane
                .run
                .map(|run| run.url.clone())
                .filter(|url| !url.is_empty()),
            phase: lane
                .claim
                .progress
                .as_ref()
                .map(|progress| progress.phase.clone())
                .filter(|phase| !phase.is_empty()),
            in_job: lane.started.and_then(|started| time_in_job(started, now)),
            provenance: lane.provenance.label(now_secs),
            branches: branch_rows(
                lane.claim.progress.as_ref(),
                now,
                &lane.provenance.label(now_secs),
            ),
            work_ahead: lane
                .claim
                .progress
                .as_ref()
                .and_then(|progress| progress.work_ahead.clone())
                .map(|mark| {
                    WorkAheadNote::of(
                        &WorkAheadFact {
                            child: lane.claim.task.clone(),
                            mark,
                            unmerged: None,
                        },
                        &|_| None,
                    )
                }),
            released: None,
        })
        .collect()
}

/// The hosted rows of the lanes `status` lists as running on [`HOSTED_PLACE`]; a lane holding no
/// task has no row. `held` is the tasks' remote records as last read (the
/// [`crate::remote_claims::HeldTasks`] a pass or a desktop read sets): the record of a lane's task
/// gives the hosted run that holds it, and `provenance` says where those records were read. The
/// status carries no progress; `progress` is each lane's last published progress (its lane ref's,
/// [`crate::remote_claims::HostedLaneProgress`]), which gives the phase and the branch rows. A
/// lane with none shows neither.
pub fn hosted_rows_of_status(
    status: &LanesStatus,
    held: &[(String, crate::remote_claims::TaskClaim)],
    progress: &[(LaneId, Progress)],
    provenance: &Provenance,
    now: chrono::DateTime<chrono::Utc>,
    now_secs: UnixSeconds,
) -> Vec<HostedRow> {
    let claims: Vec<(&crate::lane_control::LaneStatus, LaneClaim)> = status
        .lanes
        .iter()
        .filter(|lane| lane.runs_on.as_deref() == Some(HOSTED_PLACE))
        .filter_map(|lane| {
            let task = lane.task.clone()?;
            Some((
                lane,
                LaneClaim {
                    task,
                    work_ahead: false,
                    runs_on: lane.runs_on.clone(),
                    progress: progress
                        .iter()
                        .find(|(id, _)| *id == lane.id)
                        .map(|(_, progress)| progress.clone()),
                },
            ))
        })
        .collect();
    // The run of the record whose owner is this lane; a record owned by another lane names
    // another run, so it is never shown on this row.
    let run_of = |lane: &LaneId, task: &TaskId| {
        held.iter()
            .find(|(id, claim)| *id == task.0 && claim.lane.as_ref() == Some(lane))
            .and_then(|(_, claim)| claim.run.as_ref())
    };
    let facts: Vec<HostedLaneFacts> = claims
        .iter()
        .map(|(lane, claim)| HostedLaneFacts {
            lane: &lane.id,
            state: lane.state,
            claim,
            run: run_of(&lane.id, &claim.task),
            started: lane.job.as_ref().map(|job| job.started.as_str()),
            provenance,
        })
        .collect();
    let mut rows = hosted_rows(&facts, now, now_secs);
    for (row, (lane, claim)) in rows.iter_mut().zip(&claims) {
        row.released = held
            .iter()
            .find(|(id, record)| *id == claim.task.0 && record.lane.as_ref() == Some(&lane.id))
            .and_then(|(_, record)| record.released.as_ref())
            .map(|acted| acted.line());
    }
    rows
}

/// Where the hosted records of a project were last read, published with them
/// ([`crate::github_host::publish_hosted_view`]); live when nothing was published.
pub struct HostedReadProvenance;

impl HostedReadProvenance {
    pub fn get(project: &str, cx: &gpui::App) -> Provenance {
        crate::github_host::HostedViews::of(project, cx)
            .and_then(|view| view.provenance)
            .unwrap_or(Provenance::Live)
    }
}

/// The live hosted jobs per cap of a project; the Lanes view shows [`caps_line`] of it.
pub struct HostedCapUsage;

impl HostedCapUsage {
    /// The published usage of `project`; empty when none was published.
    pub fn get(project: &str, cx: &gpui::App) -> Vec<CapUsage> {
        crate::github_host::HostedViews::of(project, cx)
            .map(|view| view.caps.clone())
            .unwrap_or_default()
    }
}

/// Live hosted jobs against one cap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapUsage {
    pub name: String,
    pub live: u32,
    pub cap: u32,
}

/// The header's live-per-cap line: "hosted jobs: total 3 of 16, fan-out 2 of 8, build 1 of 2". `None` when there
/// is no cap to report, so a view with the setting off adds nothing to its header.
pub fn caps_line(caps: &[CapUsage]) -> Option<String> {
    if caps.is_empty() {
        return None;
    }
    let parts: Vec<String> = caps
        .iter()
        .map(|cap| format!("{} {} of {}", cap.name, cap.live, cap.cap))
        .collect();
    Some(format!("hosted jobs: {}", parts.join(", ")))
}

#[cfg(test)]
mod halted_tests;
#[cfg(test)]
mod hosted_tests;
#[cfg(test)]
mod work_ahead_tests;

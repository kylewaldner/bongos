//! The rows of the Runs panel and their filters: what the rows hold and how they are filtered and
//! sorted is [`RunRow`] and [`Filters`], which need no window. The panel itself is a view,
//! outside this crate.

use std::path::Path;

use bongos_workflow_model::RunState;
use bongos_workflow_model::record::CapReached;

use crate::lifecycle::{Lifecycle, RunId, RunStatus};
use crate::outcomes::{self, RunOutcome};
use crate::present::run_view::{format_cost, format_ms, unattended_text};
use crate::runs_view::RunsView;
use crate::runtime::Runner;
use crate::wait_arrival::{RunArrival, with_arrival};

/// One run in the panel.
#[derive(Debug, Clone, PartialEq)]
pub struct RunRow {
    pub run: RunId,
    pub task_id: String,
    /// The slug of the task.
    pub task: String,
    /// The worktree directory of the task, or an empty string when it has none.
    pub project: String,
    pub workflow: String,
    pub todo: String,
    pub status: RunStatus,
    /// The nodes running or at a gate, in order, without repeats.
    pub nodes: Vec<String>,
    pub elapsed_ms: u64,
    pub cost_usd: f64,
    /// Why the cost cap halted the run, naming the node that crossed it.
    pub cap_reason: Option<String>,
    /// One chip per outcome the run reported, such as `pr`.
    pub outcomes: Vec<String>,
    /// The class of the run's failure.
    pub failure_class: Option<bongos_workflow_model::FailureClass>,
    /// The problems, one per line, that the start preflight refused the run with.
    pub refusal: Option<String>,
    /// What the run waits on the environment for, while it does ([`RunState::attention`]).
    pub env_wait: Option<String>,
    /// Whether the run is unattended and why.
    pub unattended: Option<bongos_workflow_model::UnattendedChoice>,
    /// Where a hosted run runs ("github"); `None` for a run of this machine.
    pub system: Option<String>,
    /// The link to a hosted run's page.
    pub run_url: Option<String>,
    /// The branches of the run's fans placed in hosted jobs, drawn beneath the row.
    pub branches: Vec<BranchJob>,
}

/// Where a hosted run runs and its page, by run id; set by whatever knows the hosted runs, read
/// by the Runs panel.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostedRunInfos(pub std::collections::BTreeMap<String, (String, Option<String>)>);

impl gpui::Global for HostedRunInfos {}

impl HostedRunInfos {
    /// Records the hosted runs: run id to its system and URL.
    pub fn set(
        infos: std::collections::BTreeMap<String, (String, Option<String>)>,
        cx: &mut gpui::App,
    ) {
        cx.set_global(Self(infos));
    }

    /// `rows` with the system and URL of those that are hosted filled in.
    pub fn apply(&self, mut rows: Vec<RunRow>) -> Vec<RunRow> {
        for row in &mut rows {
            if let Some((system, url)) = self.0.get(&row.run) {
                row.system = Some(system.clone());
                row.run_url = url.clone().filter(|url| !url.is_empty());
            }
        }
        rows
    }
}

/// The links of placed branches, by the request they were placed under and their index: the job's
/// log link, or the round's run link until the job is listed. Set by whatever reads the lanes'
/// progress, read by the Runs panel.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostedBranchLinks(pub std::collections::BTreeMap<(String, u32), String>);

impl gpui::Global for HostedBranchLinks {}

impl HostedBranchLinks {
    pub fn set(links: std::collections::BTreeMap<(String, u32), String>, cx: &mut gpui::App) {
        cx.set_global(Self(links));
    }

    /// `rows` with each branch's link filled in.
    pub fn apply(&self, rows: Vec<RunRow>) -> Vec<RunRow> {
        rows.into_iter()
            .map(|row| {
                row.with_branch_links(&|request, key| {
                    let index = key.branch.last()?.1;
                    self.0.get(&(request.to_string(), index)).cloned()
                })
            })
            .collect()
    }
}

/// The placed branches whose hosted job was lost and run again, by the request they were placed
/// under and their index: the round of the second attempt, `None` while it waits for one. Set by
/// whatever reads the lanes' progress, read by the Runs panel; the driver's retry rounds are not
/// in the run's log.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostedBranchRetries(pub std::collections::BTreeMap<(String, u32), Option<u32>>);

impl gpui::Global for HostedBranchRetries {}

impl HostedBranchRetries {
    pub fn set(
        retries: std::collections::BTreeMap<(String, u32), Option<u32>>,
        cx: &mut gpui::App,
    ) {
        cx.set_global(Self(retries));
    }

    /// `rows` with each retried branch that the run's log still shows as placed marked.
    pub fn apply(&self, mut rows: Vec<RunRow>) -> Vec<RunRow> {
        for job in rows.iter_mut().flat_map(|row| row.branches.iter_mut()) {
            let Some((_, index)) = job.key.branch.last() else {
                continue;
            };
            if job.stage == BranchStage::Placed
                && let Some(round) = self.0.get(&(job.request.clone(), *index))
            {
                job.stage = BranchStage::Retrying { round: *round };
            }
        }
        rows
    }
}

impl RunRow {
    /// The rows of every run the engine shows (those it drives, then those it reads for another
    /// process), in start order.
    pub fn all(view: &RunsView<'_>) -> Vec<Self> {
        Self::all_in(view.lifecycle())
    }

    /// [`Self::all`] with the wait graph's verdict on each run, from `arrival_of`.
    pub fn all_with(
        view: &RunsView<'_>,
        arrival_of: &dyn Fn(&str) -> Option<RunArrival>,
    ) -> Vec<Self> {
        Self::all_with_in(view.lifecycle(), arrival_of)
    }

    pub fn of(view: &RunsView<'_>, run: &str) -> Option<Self> {
        Self::of_in(view.lifecycle(), run)
    }

    /// [`Self::of`] with the wait graph's verdict on the run appended to its wait text.
    pub fn of_with(view: &RunsView<'_>, run: &str, arrival: Option<&RunArrival>) -> Option<Self> {
        Self::of_with_in(view.lifecycle(), run, arrival)
    }

    /// [`Self::all`] over any lifecycle.
    pub(crate) fn all_in<R: Runner>(lifecycle: &Lifecycle<R>) -> Vec<Self> {
        Self::all_with_in(lifecycle, &|_| None)
    }

    /// [`Self::all_with`] over any lifecycle.
    pub(crate) fn all_with_in<R: Runner>(
        lifecycle: &Lifecycle<R>,
        arrival_of: &dyn Fn(&str) -> Option<RunArrival>,
    ) -> Vec<Self> {
        lifecycle
            .shown_runs()
            .iter()
            .filter_map(|run| Self::of_with_in(lifecycle, run, arrival_of(run).as_ref()))
            .collect()
    }

    /// [`Self::of`] over any lifecycle.
    pub(crate) fn of_in<R: Runner>(lifecycle: &Lifecycle<R>, run: &str) -> Option<Self> {
        Self::of_with_in(lifecycle, run, None)
    }

    /// [`Self::of_with`] over any lifecycle.
    pub(crate) fn of_with_in<R: Runner>(
        lifecycle: &Lifecycle<R>,
        run: &str,
        arrival: Option<&RunArrival>,
    ) -> Option<Self> {
        let shown = lifecycle.shown(run)?;
        let state = shown.state().clone();
        let record = shown.record();
        let checkout = Some(shown.task_checkout());
        let mut nodes: Vec<String> = Vec::new();
        for key in state.running.keys().chain(state.open_gates.keys()) {
            if !nodes.contains(&key.node) {
                nodes.push(key.node.clone());
            }
        }
        let outcomes = shown
            .definition()
            .map(|definition| {
                outcomes::collect(definition, &state)
                    .iter()
                    .map(|reported| chip(&reported.outcome).to_string())
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            run: run.to_string(),
            task_id: record.task_id.clone(),
            task: checkout.map(|c| c.slug.clone()).unwrap_or_default(),
            project: checkout
                .and_then(|c| c.worktree.as_deref())
                .map(project_of)
                .unwrap_or_default(),
            workflow: record.workflow.clone(),
            todo: record
                .todo
                .as_ref()
                .map(|todo| todo.name.clone())
                .unwrap_or_default(),
            status: RunStatus::of(&state),
            nodes,
            elapsed_ms: state.finished.iter().map(|f| f.elapsed_ms).sum(),
            cost_usd: state.cost_usd,
            cap_reason: state.cap_reached.as_ref().map(CapReached::reason),
            outcomes,
            failure_class: match &state.ended {
                Some((_, Some(failure))) => Some(failure.class),
                _ => None,
            },
            refusal: crate::start_preflight::refused_problems(&state),
            env_wait: with_arrival(env_wait_text(&state), arrival),
            unattended: record.unattended,
            system: None,
            run_url: None,
            branches: shown.branches(),
        })
    }

    /// The lines of the row's branches ([`BranchJob::text`]), one per branch, drawn beneath it.
    pub fn branch_lines(&self) -> Vec<String> {
        self.branches.iter().map(BranchJob::text).collect()
    }

    /// The row with each branch's link from `link_of` (its request and key; see [`branch_jobs`]).
    pub fn with_branch_links(
        mut self,
        link_of: &dyn Fn(&str, &bongos_workflow_model::NodeKey) -> Option<String>,
    ) -> Self {
        for job in &mut self.branches {
            job.link = link_of(&job.request, &job.key);
        }
        self
    }

    /// What the row says of its status: the status, or for a run the start preflight refused,
    /// the refusal.
    pub fn status_text(&self) -> String {
        match &self.refusal {
            Some(problems) => crate::start_preflight::cancelled_text(problems),
            None if self.env_wait.is_some() => self.env_wait.clone().unwrap_or_default(),
            None => match (self.status, self.failure_class) {
                (RunStatus::Failed, Some(class)) => format!("failed ({})", class.label()),
                _ => self.status.label().to_string(),
            },
        }
    }

    /// The row as one line, for the dump and the tests.
    pub fn text(&self) -> String {
        let mut line = format!(
            "{} | {} | {} | {} | {} | {}",
            self.status_text(),
            self.task,
            self.todo,
            if self.nodes.is_empty() {
                "-".to_string()
            } else {
                self.nodes.join(", ")
            },
            format_ms(self.elapsed_ms),
            format_cost(self.cost_usd),
        );
        for chip in &self.outcomes {
            line.push_str(&format!(" [{chip}]"));
        }
        line.push_str(&format!(" | {}", unattended_text(self.unattended)));
        if let Some(reason) = &self.cap_reason {
            line.push_str(&format!(" | {reason}"));
        }
        line
    }
}

/// The attention text of a run that waits ([`RunState::attention`]): on the environment, a
/// prerequisite, a held question, a blocked step or a judge halt. `None` for any other run, whose
/// status says what it waits for.
pub fn env_wait_text(state: &RunState) -> Option<String> {
    if state.cancelled || state.ended.is_some() {
        return None;
    }
    state
        .attention()
        .map(|attention| attention.text().to_string())
}

/// Where one branch of a placed fan-out stands in a run's log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchStage {
    /// Placed in a hosted job.
    Placed,
    /// Its hosted job was lost and the driver gave it another round, which is not in the run's
    /// log; `round` is the round it runs in, `None` while it waits for the next one.
    Retrying { round: Option<u32> },
    /// Its job was lost (`lost`) or given back; it starts again here, as a first try.
    Returned { lost: bool, reason: String },
    /// The run runs it itself.
    InsideTheRun,
    /// Its result came back.
    Done,
    /// It finished with a failure; `label` is the failure's reason (`runner lost`,
    /// `job time limit reached`, ...).
    Failed { label: String },
}

/// One branch of a placed fan-out, as the Runs view lists it under its run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchJob {
    pub key: bongos_workflow_model::NodeKey,
    /// The placement request the branch was last placed under.
    pub request: String,
    pub index: u32,
    pub stage: BranchStage,
    /// The branch's job link, or its round's run link until the job is listed.
    pub link: Option<String>,
}

impl BranchJob {
    /// The state as the row says it.
    pub fn state_text(&self) -> String {
        match &self.stage {
            BranchStage::Placed => "running in a hosted job".to_string(),
            BranchStage::Retrying { round: None } => "lost, running again".to_string(),
            BranchStage::Retrying { round: Some(round) } => {
                format!("lost, running again (round {round})")
            }
            BranchStage::Returned { lost: true, reason } if !reason.is_empty() => {
                format!("lost, running again ({reason})")
            }
            BranchStage::Returned { lost: true, .. } => "lost, running again".to_string(),
            BranchStage::Returned {
                lost: false,
                reason,
            } if !reason.is_empty() => {
                format!("given back, running again ({reason})")
            }
            BranchStage::Returned { lost: false, .. } => "given back, running again".to_string(),
            BranchStage::InsideTheRun => "inside the run".to_string(),
            BranchStage::Done => "done".to_string(),
            BranchStage::Failed { label } => format!("failed ({label})"),
        }
    }

    /// The row: "branch  each  1  lost, running again (runner lost)  https://...".
    pub fn text(&self) -> String {
        let mut parts = vec![
            "branch".to_string(),
            self.key.node.clone(),
            self.index.to_string(),
            self.state_text(),
        ];
        parts.extend(self.link.clone());
        parts.join("  ")
    }
}

/// The branch jobs listed under a run, from its log: each key of a `FanPlaced`, in key order, with
/// what became of it (`FanReturned`, a later start in the run itself, its finish). `link_of`
/// gives a branch's job link from its request and key, from the progress the lane published.
pub fn branch_jobs(
    events: &[bongos_workflow_model::Event],
    link_of: &dyn Fn(&str, &bongos_workflow_model::NodeKey) -> Option<String>,
) -> Vec<BranchJob> {
    use bongos_workflow_model::Event;
    let mut jobs: std::collections::BTreeMap<
        bongos_workflow_model::NodeKey,
        (String, BranchStage),
    > = std::collections::BTreeMap::new();
    for event in events {
        match event {
            Event::FanPlaced { request, keys, .. } => {
                for key in keys {
                    jobs.insert(key.clone(), (request.clone(), BranchStage::Placed));
                }
            }
            Event::FanReturned { key, reason, lost } => {
                if let Some((_, stage)) = jobs.get_mut(key) {
                    *stage = BranchStage::Returned {
                        lost: *lost,
                        reason: reason.clone(),
                    };
                }
            }
            Event::NodeStarted { key, .. } => {
                if let Some((_, stage)) = jobs.get_mut(key)
                    && matches!(stage, BranchStage::Returned { .. })
                {
                    *stage = BranchStage::InsideTheRun;
                }
            }
            Event::NodeFinished { key, failure, .. } => {
                if let Some((_, stage)) = jobs.get_mut(key) {
                    *stage = match failure {
                        Some(failure) => BranchStage::Failed {
                            label: failure.reason.label().to_string(),
                        },
                        None => BranchStage::Done,
                    };
                }
            }
            _ => {}
        }
    }
    jobs.into_iter()
        .map(|(key, (request, stage))| BranchJob {
            index: key.branch.last().map_or(0, |(_, index)| *index),
            link: link_of(&request, &key),
            key,
            request,
            stage,
        })
        .collect()
}

/// The cap reason `render_row` draws in the warning color, if the run halted on the cost cap.
pub fn cap_label(row: &RunRow) -> Option<String> {
    row.cap_reason.clone()
}

fn chip(outcome: &RunOutcome) -> &'static str {
    match outcome {
        RunOutcome::Pr { .. } => "pr",
        RunOutcome::Document { .. } => "document",
        RunOutcome::Tasks { .. } => "tasks",
        RunOutcome::MergedPr { .. } => "merged pr",
    }
}

fn project_of(worktree: &Path) -> String {
    worktree
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// How urgent a status is: the runs that need Kyle come first.
fn rank(status: RunStatus) -> u8 {
    match status {
        RunStatus::WaitingOnYou => 0,
        RunStatus::Failed => 1,
        RunStatus::Running | RunStatus::Pausing => 2,
        RunStatus::Paused | RunStatus::Halted => 3,
        RunStatus::Queued => 4,
        RunStatus::Succeeded => 5,
        RunStatus::Cancelled => 6,
    }
}

/// The three filters of the panel. A `None` shows everything.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Filters {
    /// A task slug.
    pub task: Option<String>,
    /// A project, as [`RunRow::project`] names it.
    pub project: Option<String>,
    pub state: Option<RunStatus>,
}

/// Every status, in the order the state filter cycles through them.
const STATES: [RunStatus; 9] = [
    RunStatus::WaitingOnYou,
    RunStatus::Failed,
    RunStatus::Running,
    RunStatus::Pausing,
    RunStatus::Paused,
    RunStatus::Halted,
    RunStatus::Queued,
    RunStatus::Succeeded,
    RunStatus::Cancelled,
];

/// The value after `current` in `options`; `None` after the last and from `None` the first.
fn next_value<T: PartialEq + Clone>(options: &[T], current: &Option<T>) -> Option<T> {
    match current {
        None => options.first().cloned(),
        Some(value) => {
            let at = options.iter().position(|option| option == value);
            at.and_then(|at| options.get(at + 1)).cloned()
        }
    }
}

fn distinct(rows: &[RunRow], field: impl Fn(&RunRow) -> &String) -> Vec<String> {
    let mut values: Vec<String> = rows
        .iter()
        .map(|row| field(row).clone())
        .filter(|value| !value.is_empty())
        .collect();
    values.sort();
    values.dedup();
    values
}

impl Filters {
    pub fn matches(&self, row: &RunRow) -> bool {
        self.task.as_ref().is_none_or(|task| *task == row.task)
            && self
                .project
                .as_ref()
                .is_none_or(|project| *project == row.project)
            && self.state.is_none_or(|state| state == row.status)
    }

    /// The rows that pass, most urgent first and the newest first within a status.
    pub fn apply(&self, rows: &[RunRow]) -> Vec<RunRow> {
        let mut shown: Vec<RunRow> = rows
            .iter()
            .rev()
            .filter(|row| self.matches(row))
            .cloned()
            .collect();
        shown.sort_by_key(|row| rank(row.status));
        shown
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub fn cycle_task(&mut self, rows: &[RunRow]) {
        self.task = next_value(&distinct(rows, |row| &row.task), &self.task);
    }

    pub fn cycle_project(&mut self, rows: &[RunRow]) {
        self.project = next_value(&distinct(rows, |row| &row.project), &self.project);
    }

    pub fn cycle_state(&mut self) {
        self.state = next_value(&STATES, &self.state);
    }

    /// The filters as a line, or `None` while there are none.
    pub fn text(&self) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(task) = &self.task {
            parts.push(format!("task {task}"));
        }
        if let Some(project) = &self.project {
            parts.push(format!("project {project}"));
        }
        if let Some(state) = self.state {
            parts.push(format!("state {}", state.label()));
        }
        (!parts.is_empty()).then(|| parts.join(", "))
    }
}

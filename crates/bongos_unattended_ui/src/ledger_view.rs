//! The Ledger view: the unattended runs of a project as a workspace item (key context
//! `LedgerView`), in four tabs.
//!
//! - Jobs: one row per job of the ledger, newest first; `enter` expands a job to its steps, the
//!   judge's and the probes' included.
//! - Waits: the waiting list in its three groups, "Waiting on you", "Waiting on environment" and
//!   "Waiting on work" (an item that is in two groups is listed in each). Environment, lane,
//!   trigger and dispatcher rows show their age, next check and the key to press.
//! - Decisions: the decisions of unattended runs, pending first, then the reviewed ones.
//! - Samples: the latest value of each source of the machine samples and a sparkline of the last
//!   hour.
//!
//! The rows read only the project's state through its [`StateHandle`](bongos_project_repo::StateHandle)
//! ([`LedgerSource`]), so a window that is a client of an engine host shows them before any
//! event arrives and after a host restart. The keys write nothing here: they send the commands of
//! `wait_command` and `decision_command` to the writer of the project through
//! `EngineAccess::extension` (which runs the handler in this process when this window is the
//! writer). The time every age and the last hour are measured to is injected ([`LedgerView::with_clock`]).

use std::collections::BTreeSet;
use std::rc::Rc;

use anyhow::{Result, anyhow};
use bongos_engine_host::{EngineAccess, EngineAccesses};
use bongos_lanes_model::short_run;
use bongos_project_repo::ProjectRepo;
use bongos_unattended::decisions::read_all;
use bongos_unattended::inbox_bridge::answer_commands;
use bongos_unattended::ledger::{jobs_in, samples_in, steps_in};
use bongos_unattended::participant::ProbeTarget;
use bongos_unattended::prereq_waits::UnattendedRuns;
use bongos_unattended::waiting::{pending_first, waiting_in};
use bongos_unattended_model::decisions::{Decision, DecisionStatus};
use bongos_unattended_model::ledger::{JobRow, SampleRow, StepRow};
use bongos_unattended_model::waiting::{
    GROUP_ENVIRONMENT, GROUP_WORK, GROUP_YOU, WaitingKind, WaitingRow,
};
use bongos_work::OpenProjectRepos;
use bongos_work_model::commands::Context as WorkContext;
use chrono::{DateTime, Duration, Utc};
use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Task,
    WeakEntity, Window, div,
};
use ui::{Color, Icon, IconName, Label, LabelCommon as _, LabelSize, h_flex, prelude::*, v_flex};
use workspace::item::{Item, ItemEvent};
use workspace::{Toast, Workspace, notifications::NotificationId};

use crate::decision_command::{self, keyboard_context};
use crate::wait_command::{self, OFF_MESSAGE, WaitCommand};

/// The actions of the Ledger view. The keys are bound to them separately (in the key context
/// `LedgerView`): `tab` and `backtab` to [`NextTab`] and [`PreviousTab`], `enter` to [`Open`], `e`,
/// `a`, `y`, `Y` and `g` to [`ProbeNow`], [`Answer`], [`Accept`], [`Overturn`] and [`Refresh`].
pub mod ledger_view {
    use gpui::actions;

    // `ledger: show` is the palette name of the action that opens the view, beside
    // `ledger: throughput report`.
    actions!(
        ledger,
        [
            /// Opens the Ledger view.
            Show,
        ]
    );

    actions!(
        ledger_view,
        [
            /// Shows the next tab.
            NextTab,
            /// Shows the previous tab.
            PreviousTab,
            /// Expands or collapses the row at point, or opens its run.
            Open,
            /// Rechecks the environment wait at point now.
            ProbeNow,
            /// Answers the question, stop or prerequisite wait at point, or takes a run on past
            /// its judge's halt.
            Answer,
            /// Agrees with the default of the decision at point.
            Accept,
            /// Says another option should have been taken for the decision at point.
            Overturn,
            /// Reads the ledger again.
            Refresh,
        ]
    );
}

/// What the view reads and what its keys send.
pub trait LedgerSource {
    /// The project the view shows.
    fn project(&self) -> String;
    /// Where the rows come from and how old they are, as of `now` (unix seconds): `Some` only
    /// under a remote authority, `None` under local authority, which adds nothing to the view.
    fn source_note(&self, _now: u64, _cx: &App) -> Option<String> {
        None
    }
    /// The job rows, newest first.
    fn jobs(&self, cx: &App) -> Result<Vec<JobRow>>;
    /// The step rows of `run`.
    fn steps(&self, run: &str, cx: &App) -> Result<Vec<StepRow>>;
    /// The waiting list.
    fn waiting(&self, cx: &App) -> Result<Vec<WaitingRow>>;
    /// The decisions, pending first.
    fn decisions(&self, cx: &App) -> Result<Vec<Decision>>;
    /// The sample rows, oldest first.
    fn samples(&self, cx: &App) -> Result<Vec<SampleRow>>;
    /// Sends a `wait` command to the writer; what it answered.
    fn send_wait(&self, command: &WaitCommand, cx: &mut App) -> Task<Result<String>>;
    /// Accepts decision `id` as the person of `ctx`.
    fn accept(&self, id: &str, ctx: &WorkContext, cx: &mut App) -> Task<Result<String>>;
    /// Overturns decision `id` with `option` as the person of `ctx`.
    fn overturn(
        &self,
        id: &str,
        option: String,
        ctx: WorkContext,
        cx: &mut App,
    ) -> Task<Result<String>>;
}

/// The ledger of an open project repository, read from its state (a writer's or a reader's).
pub struct StoreLedger {
    repo: ProjectRepo,
}

impl StoreLedger {
    pub fn new(repo: ProjectRepo) -> Self {
        Self { repo }
    }

    fn state(&self) -> Result<&bongos_project_repo::StateHandle> {
        self.repo
            .state()
            .ok_or_else(|| anyhow!("this project has no state to read"))
    }

    fn access(&self, cx: &App) -> Result<EngineAccess> {
        EngineAccesses::get(&self.repo.location().id, cx)
            .ok_or_else(|| anyhow!("no engine host serves this project"))
    }
}

impl LedgerSource for StoreLedger {
    fn project(&self) -> String {
        self.repo.location().id.clone()
    }

    fn source_note(&self, now: u64, _cx: &App) -> Option<String> {
        self.repo.source_note(now)
    }

    fn jobs(&self, _cx: &App) -> Result<Vec<JobRow>> {
        self.state()?.read(|read| jobs_in(read, None))
    }

    fn steps(&self, run: &str, _cx: &App) -> Result<Vec<StepRow>> {
        self.state()?.read(|read| steps_in(read, run))
    }

    fn waiting(&self, cx: &App) -> Result<Vec<WaitingRow>> {
        // The writer builds the list from the runs it holds; every other process reads the rows
        // the writer kept.
        let project = self.project();
        let writer = self.state()?.writer().is_some();
        if writer && let Some(runs) = UnattendedRuns::global(cx) {
            return Ok(runs.waiting_list(&project, cx));
        }
        self.state()?.read(waiting_in)
    }

    fn decisions(&self, _cx: &App) -> Result<Vec<Decision>> {
        Ok(pending_first(self.state()?.read(read_all)?))
    }

    fn samples(&self, _cx: &App) -> Result<Vec<SampleRow>> {
        self.state()?.read(samples_in)
    }

    fn send_wait(&self, command: &WaitCommand, cx: &mut App) -> Task<Result<String>> {
        match self.access(cx) {
            Ok(access) => wait_command::send(&access, command, cx),
            Err(error) => Task::ready(Err(error)),
        }
    }

    fn accept(&self, id: &str, ctx: &WorkContext, cx: &mut App) -> Task<Result<String>> {
        match self.access(cx) {
            Ok(access) => decision_command::accept_decision(&self.repo, &access, id, ctx, cx),
            Err(error) => Task::ready(Err(error)),
        }
    }

    fn overturn(
        &self,
        id: &str,
        option: String,
        ctx: WorkContext,
        cx: &mut App,
    ) -> Task<Result<String>> {
        match self.access(cx) {
            Ok(access) => {
                decision_command::overturn_decision(&self.repo, &access, id, option, ctx, cx)
            }
            Err(error) => Task::ready(Err(error)),
        }
    }
}

/// The tabs of the view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Jobs,
    Waits,
    Decisions,
    Samples,
}

impl Tab {
    pub const ALL: [Tab; 4] = [Tab::Jobs, Tab::Waits, Tab::Decisions, Tab::Samples];

    pub fn label(self) -> &'static str {
        match self {
            Self::Jobs => "Jobs",
            Self::Waits => "Waits",
            Self::Decisions => "Decisions",
            Self::Samples => "Samples",
        }
    }

    fn shifted(self, by: isize) -> Self {
        let index = Self::ALL.iter().position(|tab| *tab == self).unwrap_or(0) as isize;
        let count = Self::ALL.len() as isize;
        Self::ALL[(index + by).rem_euclid(count) as usize]
    }
}

/// What a row of the view stands for.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Job { run: String },
    Step { run: String },
    Wait(Box<WaitingRow>),
    Decision(Box<Decision>),
    Sample,
}

/// One line of the view: a heading, or a row a key can act on.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub text: String,
    pub target: Option<Target>,
}

/// What the view asks of the workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LedgerViewCommand {
    /// Open the run view of `run`.
    OpenRun { run: String },
}

/// Asks the person for a line of text, then calls the callback with it.
pub type Asker =
    Rc<dyn Fn(&str, Box<dyn FnOnce(String, &mut Window, &mut App)>, &mut Window, &mut App)>;

/// The blocks of a sparkline, lowest first.
const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
/// How many cells the sparkline of the last hour has: one per five minutes.
const SPARK_CELLS: i64 = 12;

/// The latest value of each source of `samples` and a sparkline of its last hour at `now`: load,
/// memory in use, swap, the free bytes of each location and each sampler script's value.
pub fn sample_lines(samples: &[SampleRow], now: DateTime<Utc>) -> Vec<String> {
    let mut timed: Vec<(DateTime<Utc>, &SampleRow)> = samples
        .iter()
        .filter_map(|sample| {
            DateTime::parse_from_rfc3339(&sample.at)
                .ok()
                .map(|at| (at.with_timezone(&Utc), sample))
        })
        .collect();
    timed.sort_by_key(|(at, _)| *at);
    let mut names: Vec<String> = vec![
        "load".to_string(),
        "memory used %".to_string(),
        "swap used".to_string(),
    ];
    let mut seen: BTreeSet<String> = names.iter().cloned().collect();
    for (_, sample) in &timed {
        for free in &sample.free {
            let name = format!("free {}", free.location);
            if seen.insert(name.clone()) {
                names.push(name);
            }
        }
        for extra in &sample.extra {
            if seen.insert(extra.name.clone()) {
                names.push(extra.name.clone());
            }
        }
    }
    let value = |sample: &SampleRow, name: &str| -> Option<String> {
        match name {
            "load" => Some(format!("{:.2}", sample.load1)),
            "memory used %" => Some(format!("{:.0}", sample.mem_pressure)),
            "swap used" => Some(sample.swap_used.to_string()),
            _ => {
                if let Some(location) = name.strip_prefix("free ")
                    && let Some(free) = sample.free.iter().find(|free| free.location == location)
                {
                    return Some(free.bytes.to_string());
                }
                sample
                    .extra
                    .iter()
                    .find(|extra| extra.name == name)
                    .map(|extra| extra.value.clone())
            }
        }
    };
    let mut lines = Vec::new();
    for name in names {
        let mut latest: Option<(DateTime<Utc>, String)> = None;
        let mut hour: Vec<(DateTime<Utc>, f64)> = Vec::new();
        for (at, sample) in &timed {
            let Some(text) = value(sample, &name) else {
                continue;
            };
            if *at > now - Duration::hours(1)
                && *at <= now
                && let Ok(number) = text.parse::<f64>()
            {
                hour.push((*at, number));
            }
            latest = Some((*at, text));
        }
        let Some((at, text)) = latest else {
            continue;
        };
        lines.push(format!(
            "{name}  {text}  {}  (at {})",
            sparkline(&hour, now),
            at.format("%H:%M:%S")
        ));
    }
    lines
}

/// `points` over the hour before `now` as block characters, one cell per five minutes (the last
/// value of the cell; a blank where nothing was sampled), scaled between the lowest and the
/// highest value of the hour.
pub fn sparkline(points: &[(DateTime<Utc>, f64)], now: DateTime<Utc>) -> String {
    let start = now - Duration::hours(1);
    let mut cells: Vec<Option<f64>> = vec![None; SPARK_CELLS as usize];
    for (at, value) in points {
        let minutes = (*at - start).num_minutes();
        let cell = (minutes * SPARK_CELLS / 60).clamp(0, SPARK_CELLS - 1);
        cells[cell as usize] = Some(*value);
    }
    let known = || cells.iter().flatten().copied();
    let low = known().fold(f64::INFINITY, f64::min);
    let high = known().fold(f64::NEG_INFINITY, f64::max);
    cells
        .iter()
        .map(|cell| match cell {
            None => ' ',
            Some(_) if high <= low => BLOCKS[0],
            Some(value) => {
                let step = ((value - low) / (high - low) * (BLOCKS.len() - 1) as f64).round();
                BLOCKS[(step as usize).min(BLOCKS.len() - 1)]
            }
        })
        .collect()
}

/// The target a probe of `row` rechecks, when it is an environment wait.
fn probe_target(row: &WaitingRow) -> Option<ProbeTarget> {
    match row.kind {
        WaitingKind::Environment => Some(ProbeTarget::Run(row.run.clone())),
        WaitingKind::Lane => Some(ProbeTarget::Lane(
            row.run
                .strip_prefix("lane:")
                .unwrap_or(&row.run)
                .to_string(),
        )),
        WaitingKind::Trigger => Some(ProbeTarget::Trigger(
            row.run
                .strip_prefix("trigger:")
                .unwrap_or(&row.run)
                .to_string(),
        )),
        WaitingKind::Dispatcher => Some(ProbeTarget::Dispatcher),
        _ => None,
    }
}

pub(crate) fn wait_text(row: &WaitingRow, now: DateTime<Utc>) -> String {
    let mut text = row.text.clone();
    if let Some(age) = row.age_minutes(now) {
        text.push_str(&format!("  (waiting {age} min)"));
    }
    if let Some(next) = &row.next_check
        && let Ok(next) = DateTime::parse_from_rfc3339(next)
    {
        let minutes = (next.with_timezone(&Utc) - now).num_minutes();
        if minutes <= 0 {
            text.push_str("  (next check due)");
        } else {
            text.push_str(&format!("  (next check in {minutes} min)"));
        }
    }
    // Only with the wait graph on: how it says the target arrives, and the chain of waits.
    if let Some(chain) = &row.chain {
        text.push_str(&format!(
            "  ({}; {chain})",
            row.arrival.as_deref().unwrap_or("arrival unknown")
        ));
    }
    let hint = match row.kind {
        WaitingKind::Environment
        | WaitingKind::Lane
        | WaitingKind::Trigger
        | WaitingKind::Dispatcher => {
            if row.needs_you() {
                "e: probe now, a: answer"
            } else {
                "e: probe now"
            }
        }
        WaitingKind::Prerequisite => "a: say how to go on",
        WaitingKind::Attention => "a: answer",
        WaitingKind::JudgeHalt => "a: pass the judge",
        WaitingKind::Change => "approve it with project: approve",
        WaitingKind::Decisions => "see the Decisions tab",
    };
    text.push_str(&format!("  [{hint}]"));
    text
}

pub(crate) fn job_text(job: &JobRow, open: bool) -> String {
    let what = if job.goal.is_empty() {
        job.task.as_str()
    } else {
        job.goal.as_str()
    };
    let mut text = format!(
        "{} {}  {}  {}  {}",
        if open { "v" } else { ">" },
        short_run(&job.run),
        job.workflow,
        job.outcome.label(),
        what
    );
    if job.test_mode {
        text.push_str("  [test]");
    }
    // A job of another engine names its system and where a person sees its hosted run.
    if !job.system.is_empty() && job.system != bongos_unattended_model::ledger::LOCAL_SYSTEM {
        text.push_str(&format!("  system {}", job.system));
    }
    if !job.run_url.is_empty() {
        text.push_str(&format!("  {}", job.run_url));
    }
    text
}

fn step_text(step: &StepRow) -> String {
    let mut text = format!(
        "    {} try {}  {:?}  {:?}",
        step.key, step.try_number, step.kind, step.outcome
    );
    if !step.detail.is_empty() {
        text.push_str(&format!("  {}", step.detail));
    }
    text
}

fn decision_text(decision: &Decision, open: bool) -> Vec<String> {
    let mut lines = vec![format!(
        "{} {}  {}  took {}  [{}]",
        if open { "v" } else { ">" },
        decision.id,
        decision.question,
        decision.default,
        decision.status.label()
    )];
    if open {
        lines.push(format!("    options: {}", decision.options.join(", ")));
        if !decision.why.is_empty() {
            lines.push(format!("    why: {}", decision.why));
        }
        lines.push(format!(
            "    run {} at {}",
            short_run(&decision.run),
            decision.node
        ));
    }
    lines
}

/// The Ledger view.
pub struct LedgerView {
    source: Rc<dyn LedgerSource>,
    tab: Tab,
    lines: Vec<Line>,
    /// The index in `lines` of the row at point.
    point: usize,
    /// The jobs and decisions expanded, by run and by id.
    expanded: BTreeSet<String>,
    error: Option<String>,
    /// Where the rows come from, under a remote authority.
    source_note: Option<String>,
    /// What the last key said.
    message: Option<String>,
    focus_handle: FocusHandle,
    clock: Rc<dyn Fn() -> DateTime<Utc>>,
    asker: Option<Asker>,
    workspace: Option<WeakEntity<Workspace>>,
}

impl EventEmitter<()> for LedgerView {}
impl EventEmitter<LedgerViewCommand> for LedgerView {}

impl LedgerView {
    pub fn new(source: Rc<dyn LedgerSource>, cx: &mut Context<Self>) -> Self {
        Self::with_clock(source, Rc::new(Utc::now), cx)
    }

    /// A view whose ages and last hour are measured to the time `clock` gives.
    pub fn with_clock(
        source: Rc<dyn LedgerSource>,
        clock: Rc<dyn Fn() -> DateTime<Utc>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self {
            source,
            tab: Tab::Jobs,
            lines: Vec::new(),
            point: 0,
            expanded: BTreeSet::new(),
            error: None,
            source_note: None,
            message: None,
            focus_handle: cx.focus_handle(),
            clock,
            asker: None,
            workspace: None,
        };
        view.refresh(cx);
        view
    }

    /// Sets how the view asks for the text of an answer (the workspace's prompt, or a test's).
    pub fn set_asker(&mut self, asker: Asker) {
        self.asker = Some(asker);
    }

    pub fn tab(&self) -> Tab {
        self.tab
    }

    /// The lines of the shown tab.
    pub fn lines(&self) -> &[Line] {
        &self.lines
    }

    /// The text of every line of the shown tab.
    pub fn line_texts(&self) -> Vec<String> {
        self.lines.iter().map(|line| line.text.clone()).collect()
    }

    /// What the last key said.
    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    /// Where the rows come from and how old they are, under a remote authority; `None` under
    /// local authority.
    pub fn source_note(&self) -> Option<&str> {
        self.source_note.as_deref()
    }

    /// The error that kept the ledger from being read, if any.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// The line at point.
    pub fn point_line(&self) -> Option<&Line> {
        self.lines.get(self.point)
    }

    /// Moves the point to the first line whose text contains `text`.
    pub fn point_at_text(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        match self
            .lines
            .iter()
            .position(|line| line.target.is_some() && line.text.contains(text))
        {
            Some(index) => {
                self.point = index;
                cx.notify();
                true
            }
            None => false,
        }
    }

    fn selectable(&self, index: usize) -> bool {
        self.lines
            .get(index)
            .is_some_and(|line| line.target.is_some())
    }

    fn first_selectable(&self) -> usize {
        (0..self.lines.len())
            .find(|index| self.selectable(*index))
            .unwrap_or(0)
    }

    pub fn show_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.tab = tab;
        self.refresh(cx);
        self.point = self.first_selectable();
        cx.notify();
    }

    pub fn next_tab(&mut self, cx: &mut Context<Self>) {
        self.show_tab(self.tab.shifted(1), cx);
    }

    pub fn previous_tab(&mut self, cx: &mut Context<Self>) {
        self.show_tab(self.tab.shifted(-1), cx);
    }

    fn move_point(&mut self, by: isize, cx: &mut Context<Self>) {
        let mut index = self.point as isize;
        loop {
            index += by;
            if index < 0 || index as usize >= self.lines.len() {
                return;
            }
            if self.selectable(index as usize) {
                self.point = index as usize;
                cx.notify();
                return;
            }
        }
    }

    /// Reads the ledger again (`g`) and rebuilds the lines of the shown tab, keeping the point on
    /// the same row where it still is.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let now = (self.clock)();
        let kept = self.point_line().and_then(|line| line.target.clone());
        self.source_note = self.source.source_note(now.timestamp().max(0) as u64, cx);
        match self.build(now, cx) {
            Ok(lines) => {
                self.lines = lines;
                self.error = None;
            }
            Err(error) => {
                self.error = Some(format!("{error:#}"));
            }
        }
        self.point = kept
            .and_then(|kept| {
                self.lines
                    .iter()
                    .position(|line| line.target.as_ref() == Some(&kept))
            })
            .unwrap_or_else(|| self.point.min(self.lines.len().saturating_sub(1)));
        if !self.selectable(self.point) {
            self.point = self.first_selectable();
        }
        cx.notify();
    }

    fn build(&self, now: DateTime<Utc>, cx: &App) -> Result<Vec<Line>> {
        let mut lines = Vec::new();
        let plain = |text: String| Line { text, target: None };
        match self.tab {
            Tab::Jobs => {
                for job in self.source.jobs(cx)? {
                    let open = self.expanded.contains(&job.run);
                    lines.push(Line {
                        text: job_text(&job, open),
                        target: Some(Target::Job {
                            run: job.run.clone(),
                        }),
                    });
                    if open {
                        for step in self.source.steps(&job.run, cx)? {
                            lines.push(Line {
                                text: step_text(&step),
                                target: Some(Target::Step {
                                    run: job.run.clone(),
                                }),
                            });
                        }
                    }
                }
                if lines.is_empty() {
                    lines.push(plain("no jobs yet".to_string()));
                }
            }
            Tab::Waits => {
                let rows = self.source.waiting(cx)?;
                for group in [GROUP_YOU, GROUP_ENVIRONMENT, GROUP_WORK] {
                    let members: Vec<&WaitingRow> =
                        rows.iter().filter(|row| row.in_group(group)).collect();
                    if members.is_empty() {
                        continue;
                    }
                    lines.push(plain(group.to_string()));
                    for row in members {
                        lines.push(Line {
                            text: format!("  {}", wait_text(row, now)),
                            target: Some(Target::Wait(Box::new(row.clone()))),
                        });
                    }
                }
                if lines.is_empty() {
                    lines.push(plain("nothing waits".to_string()));
                }
            }
            Tab::Decisions => {
                for decision in self.source.decisions(cx)? {
                    let open = self.expanded.contains(&decision.id);
                    for text in decision_text(&decision, open) {
                        lines.push(Line {
                            text,
                            target: Some(Target::Decision(Box::new(decision.clone()))),
                        });
                    }
                }
                if lines.is_empty() {
                    lines.push(plain("no decisions yet".to_string()));
                }
            }
            Tab::Samples => {
                for text in sample_lines(&self.source.samples(cx)?, now) {
                    lines.push(Line {
                        text,
                        target: Some(Target::Sample),
                    });
                }
                if lines.is_empty() {
                    lines.push(plain("no samples yet".to_string()));
                }
            }
        }
        Ok(lines)
    }

    fn say(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.message = Some(message.into());
        cx.notify();
    }

    /// `enter`: expands or collapses the job or decision at point, or opens the run of the wait
    /// at point.
    pub fn open(&mut self, cx: &mut Context<Self>) {
        let key = match self.point_line().and_then(|line| line.target.clone()) {
            Some(Target::Job { run }) | Some(Target::Step { run }) => run,
            Some(Target::Decision(decision)) => decision.id,
            Some(Target::Wait(row)) => {
                if row.run.contains(':') || row.run == "dispatcher" {
                    self.say("this wait has no run to open", cx);
                } else {
                    cx.emit(LedgerViewCommand::OpenRun { run: row.run });
                }
                return;
            }
            Some(Target::Sample) | None => return,
        };
        if !self.expanded.remove(&key) {
            self.expanded.insert(key);
        }
        self.refresh(cx);
    }

    /// Shows the answer of `task` once it comes, then reads the ledger again.
    fn finish(&mut self, task: Task<Result<String>>, cx: &mut Context<Self>) {
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let message = match task.await {
                Ok(message) => message,
                Err(error) => format!("{error:#}"),
            };
            this.update(cx, |this, cx| {
                this.say(message, cx);
                this.refresh(cx);
            })
            .ok();
        })
        .detach();
    }

    fn enabled(&mut self, cx: &mut Context<Self>) -> bool {
        if bongos_unattended::is_enabled(cx) {
            return true;
        }
        self.say(OFF_MESSAGE, cx);
        false
    }

    /// `e`: rechecks the environment wait at point now.
    pub fn probe_now(&mut self, cx: &mut Context<Self>) {
        if !self.enabled(cx) {
            return;
        }
        let Some(Target::Wait(row)) = self.point_line().and_then(|line| line.target.clone()) else {
            self.say("put the point on an environment wait to probe it", cx);
            return;
        };
        let Some(target) = probe_target(&row) else {
            self.say("this wait is not on the environment", cx);
            return;
        };
        let task = self.source.send_wait(&WaitCommand::ProbeNow { target }, cx);
        self.finish(task, cx);
    }

    /// `a`: answers the question, stop or prerequisite wait at point (asking for the text), or
    /// takes the run on past its judge's halt.
    pub fn answer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.enabled(cx) {
            return;
        }
        let Some(Target::Wait(row)) = self.point_line().and_then(|line| line.target.clone()) else {
            self.say("put the point on a question or a wait to answer it", cx);
            return;
        };
        match row.kind {
            WaitingKind::JudgeHalt => {
                let ctx = keyboard_context(window, cx);
                let task = self.source.send_wait(
                    &WaitCommand::PassJudge {
                        run: row.run.clone(),
                        person: Some(ctx.author.name),
                    },
                    cx,
                );
                self.finish(task, cx);
            }
            WaitingKind::Attention | WaitingKind::Prerequisite => {
                let Some(asker) = self.asker.clone() else {
                    self.say("this view cannot ask for an answer here", cx);
                    return;
                };
                let this = cx.entity().downgrade();
                let title = if row.kind == WaitingKind::Prerequisite {
                    "Go on with"
                } else {
                    "Answer"
                };
                asker(
                    title,
                    Box::new(move |text, window, cx| {
                        let ctx = keyboard_context(window, cx);
                        this.update(cx, |this, cx| this.answered(&row, &text, ctx, cx))
                            .ok();
                    }),
                    window,
                    cx,
                );
            }
            _ => self.say("nothing to answer here", cx),
        }
    }

    /// Sends the person's `text` for the wait `row`: a question is answered (a blocked step is let
    /// go with the same text), a prerequisite wait is unblocked with it. An empty text is refused.
    pub fn answered(
        &mut self,
        row: &WaitingRow,
        text: &str,
        ctx: WorkContext,
        cx: &mut Context<Self>,
    ) {
        let text = text.trim();
        if text.is_empty() {
            self.say("say what the answer is", cx);
            return;
        }
        let person = ctx.author.name;
        let commands: Vec<WaitCommand> = if row.kind == WaitingKind::Prerequisite {
            vec![WaitCommand::Unblock {
                run: row.run.clone(),
                key: Some(row.key.clone()),
                text: Some(text.to_string()),
                person: Some(person),
            }]
        } else {
            answer_commands(&row.run, Some(&row.key), text, &person).to_vec()
        };
        let source = self.source.clone();
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let mut outcome = Err(anyhow!("nothing to send"));
            for command in commands {
                outcome = cx.update(|cx| source.send_wait(&command, cx)).await;
                if outcome.is_ok() {
                    break;
                }
            }
            let message = match outcome {
                Ok(message) => message,
                Err(error) => format!("{error:#}"),
            };
            this.update(cx, |this, cx| {
                this.say(message, cx);
                this.refresh(cx);
            })
            .ok();
        })
        .detach();
    }

    fn decision_at_point(&self) -> Option<Decision> {
        match self.point_line().and_then(|line| line.target.as_ref()) {
            Some(Target::Decision(decision)) => Some((**decision).clone()),
            _ => None,
        }
    }

    /// `y`: agrees with the default of the decision at point.
    pub fn accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.enabled(cx) {
            return;
        }
        let Some(decision) = self.decision_at_point() else {
            self.say("put the point on a decision to accept it", cx);
            return;
        };
        if decision.status != DecisionStatus::Pending {
            self.say(format!("Decision {} was already reviewed", decision.id), cx);
            return;
        }
        let ctx = keyboard_context(window, cx);
        let task = self.source.accept(&decision.id, &ctx, cx);
        self.finish(task, cx);
    }

    /// `Y`: overturns the decision at point: the first option other than the default should have
    /// been taken.
    pub fn overturn(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.enabled(cx) {
            return;
        }
        let Some(decision) = self.decision_at_point() else {
            self.say("put the point on a decision to overturn it", cx);
            return;
        };
        if !decision.status.is_open() {
            self.say(format!("Decision {} was already settled", decision.id), cx);
            return;
        }
        let Some(option) = decision
            .options
            .iter()
            .find(|option| **option != decision.default)
            .cloned()
        else {
            self.say(format!("Decision {} had no other option", decision.id), cx);
            return;
        };
        let ctx = keyboard_context(window, cx);
        let task = self.source.overturn(&decision.id, option, ctx, cx);
        self.finish(task, cx);
    }
}

impl Focusable for LedgerView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for LedgerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let tabs = h_flex()
            .gap_3()
            .p_2()
            .border_b_1()
            .border_color(colors.border)
            .children(Tab::ALL.iter().map(|tab| {
                let active = *tab == self.tab;
                Label::new(if active {
                    format!("[{}]", tab.label())
                } else {
                    tab.label().to_string()
                })
                .size(LabelSize::Large)
                .color(if active { Color::Default } else { Color::Muted })
            }));
        let lines = self.lines.iter().enumerate().map(|(index, line)| {
            let selected = index == self.point && line.target.is_some();
            let color = match (&line.target, &line.text) {
                (None, _) => Color::Muted,
                (Some(Target::Wait(row)), _) if row.needs_you() => Color::Warning,
                (Some(Target::Decision(decision)), _)
                    if decision.status == DecisionStatus::Pending =>
                {
                    Color::Warning
                }
                _ => Color::Default,
            };
            div()
                .id(("ledger-view-line", index))
                .px_2()
                .when(selected, |element| element.bg(colors.element_selected))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.selectable(index) {
                        this.point = index;
                        cx.notify();
                    }
                }))
                .child(Label::new(line.text.clone()).color(color))
        });
        v_flex()
            .id("ledger-view")
            .key_context("LedgerView")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| this.move_point(1, cx)))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.move_point(-1, cx)))
            .on_action(cx.listener(|this, _: &ledger_view::NextTab, _, cx| this.next_tab(cx)))
            .on_action(
                cx.listener(|this, _: &ledger_view::PreviousTab, _, cx| this.previous_tab(cx)),
            )
            .on_action(cx.listener(|this, _: &ledger_view::Open, _, cx| this.open(cx)))
            .on_action(cx.listener(|this, _: &ledger_view::ProbeNow, _, cx| this.probe_now(cx)))
            .on_action(
                cx.listener(|this, _: &ledger_view::Answer, window, cx| this.answer(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ledger_view::Accept, window, cx| this.accept(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ledger_view::Overturn, window, cx| {
                    this.overturn(window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &ledger_view::Refresh, _, cx| this.refresh(cx)))
            .size_full()
            .overflow_y_scroll()
            .child(tabs)
            .children(
                self.source_note
                    .clone()
                    .map(|note| div().px_2().child(Label::new(note).color(Color::Muted))),
            )
            .children(
                self.error
                    .clone()
                    .map(|error| div().p_2().child(Label::new(error).color(Color::Error))),
            )
            .children(lines)
            .children(self.message.clone().map(|message| {
                div()
                    .p_2()
                    .border_t_1()
                    .border_color(colors.border)
                    .child(Label::new(message).color(Color::Muted))
            }))
    }
}

impl Item for LedgerView {
    type Event = ();

    fn major_mode(&self, _: &gpui::App) -> Option<bongos_buffers_model::ModeName> {
        Some(bongos_buffers_model::ModeName::new("ledger-mode"))
    }

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        "Ledger".into()
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::ListTree))
    }

    fn to_item_events(_event: &(), _f: &mut dyn FnMut(ItemEvent)) {}
}

/// The workspace's prompt for a line of text, as the view's [`Asker`].
fn workspace_asker(workspace: WeakEntity<Workspace>) -> Asker {
    Rc::new(move |title, then, window, cx| {
        let title = title.to_string();
        let Some(workspace) = workspace.upgrade() else {
            return;
        };
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |workspace, cx| {
                bongos_work::ask(
                    workspace,
                    title,
                    "",
                    false,
                    Box::new(move |text, _workspace, window, cx| then(text, window, cx)),
                    window,
                    cx,
                );
            });
        });
    })
}

/// Shows the Ledger view of `source` in the workspace: its open view, read again, or a new item in
/// the active pane. The view emits [`LedgerViewCommand`]s (subscribe to carry them out).
pub fn show_ledger_view(
    source: Rc<dyn LedgerSource>,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> gpui::Entity<LedgerView> {
    let existing = workspace.items_of_type::<LedgerView>(cx).next();
    if let Some(view) = existing {
        view.update(cx, |view, cx| view.refresh(cx));
        workspace.activate_item(&view, true, true, window, cx);
        return view;
    }
    let weak = cx.entity().downgrade();
    let view = cx.new(|cx| {
        let mut view = LedgerView::new(source, cx);
        view.set_asker(workspace_asker(weak.clone()));
        view.workspace = Some(weak);
        view
    });
    cx.subscribe_in(&view, window, carry_out_command).detach();
    workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
    view
}

fn carry_out_command(
    workspace: &mut Workspace,
    _view: &gpui::Entity<LedgerView>,
    command: &LedgerViewCommand,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let LedgerViewCommand::OpenRun { run } = command;
    // The run's view when the engine has the run (driven here, or read from the records of the
    // process that drives it).
    let engine = cx
        .try_global::<bongos_workflow::WorkflowEngine>()
        .filter(|engine| engine.lifecycle().shown_record(run).is_some())
        .cloned();
    match engine {
        Some(engine) => {
            bongos_workflow_ui::run_view::show(engine, run.clone(), workspace, window, cx)
        }
        None => show_toast(
            workspace,
            &format!("Run {run} has no view to open here"),
            cx,
        ),
    }
}

fn show_toast(workspace: &mut Workspace, message: &str, cx: &mut Context<Workspace>) {
    struct LedgerToast;
    workspace.show_toast(
        Toast::new(NotificationId::unique::<LedgerToast>(), message.to_string()),
        cx,
    );
}

/// `ledger::Show`: opens the Ledger view of the only project repository open.
fn show_action(
    workspace: &mut Workspace,
    _: &ledger_view::Show,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !bongos_unattended::is_enabled(cx) {
        show_toast(workspace, OFF_MESSAGE, cx);
        return;
    }
    let repos = OpenProjectRepos::listed(cx);
    let [loaded] = repos.as_slice() else {
        show_toast(workspace, decision_command::ONE_PROJECT_MESSAGE, cx);
        return;
    };
    let source = Rc::new(StoreLedger::new(loaded.repo().clone()));
    show_ledger_view(source, workspace, window, cx);
}

/// Registers `ledger::Show` on a workspace.
pub fn register(workspace: &mut Workspace) {
    workspace.register_action(show_action);
}

/// The actions of this module that open the view, for hiding them from the command palette.
pub fn action_types() -> Vec<std::any::TypeId> {
    vec![std::any::TypeId::of::<ledger_view::Show>()]
}

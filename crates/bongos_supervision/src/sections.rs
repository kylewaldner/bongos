//! The supervision view's data: a [`SupervisionSections`] snapshot built from the project's rows
//! and a few plain inputs, with no clock read and no file touched, so a client window builds it
//! from its own read-only state reader ([`crate::supervision_rows::SupervisionRows::read`]).
//!
//! Every row carries an [`OpenTarget`], the thing `RET` opens on it.

use std::collections::BTreeMap;

use bongos_supervision_model::compat::{Kind, Mark};
use bongos_supervision_model::estimate::{EstimateSource, duration_text};
use bongos_supervision_model::heal::{ActiveHeal, HealLine};
use bongos_supervision_model::roll::{NOT_NOW, STOP_AND_RESTART, StopRow, StopState};
use bongos_supervision_model::router::{AlertRow, AlertState, WakeMode};
use bongos_supervision_model::router_delivery::format_time;
use bongos_supervision_model::snapshot::Timestamp;
use bongos_supervision_model::watchers::{BUILTINS, Severity};

use crate::supervision_rows::SupervisionRows;

/// How many alerts the Alerts section lists.
pub const RECENT_ALERTS: usize = 50;
/// How many lines of a notes file the Healers section shows.
pub const NOTES_PREVIEW_LINES: usize = 3;

/// What `RET` opens on a row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenTarget {
    /// The alert row with this key.
    Alert { key: String },
    /// The run view of a run.
    Run { run: String },
    /// The watcher's declaration (or script).
    Watcher { name: String },
    /// A workflow's healing notes.
    Notes { workflow: String },
    /// The heal log row `n`.
    HealLog { n: u64 },
    /// The change `seq` in the change list.
    Change { seq: u64 },
    /// A kept working copy.
    KeptCopy { heal_id: String },
    /// The ask to stop every lane for change `seq`.
    Ask { seq: u64 },
    /// The ledger.
    Ledger,
}

/// Whether healing is on for the project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealingState {
    On,
    Off,
    /// `heal: pause`: no new heal starts.
    Paused,
}

impl HealingState {
    pub fn label(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Off => "off",
            Self::Paused => "paused",
        }
    }
}

/// How many lanes are in each state; the caller counts them from the lanes' own rows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LaneCounts {
    pub running: usize,
    pub waiting_on_environment: usize,
    pub waiting_on_you: usize,
    pub stopped: usize,
}

/// A watcher declared in the project's `watchers/` folder (after layering over the shipped ones).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredWatcher {
    pub name: String,
    /// It runs a script of the project rather than a built-in.
    pub script: bool,
    pub enabled: bool,
    /// Why the declaration or script fails, when it does.
    pub failed: Option<String>,
}

/// What the sections are built from besides the rows.
#[derive(Debug, Clone, Default)]
pub struct SectionsInput {
    pub rows: SupervisionRows,
    pub lanes: LaneCounts,
    /// The watchers the project declares; the shipped built-ins not named here are listed as
    /// running built-ins.
    pub declared: Vec<DeclaredWatcher>,
    /// Healing is on for the project's workflows (the effective setting).
    pub healing_on: bool,
    /// The watcher host has been silent too long.
    pub host_silent: bool,
    /// The text of each workflow's healing notes, by workflow.
    pub notes: BTreeMap<String, String>,
    pub now: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub lanes: LaneCounts,
    /// Every lane is stopped at a job boundary.
    pub paused: bool,
    pub wake: WakeMode,
    pub healing: HealingState,
    /// The row that opens the ledger.
    pub ledger: OpenTarget,
}

impl Header {
    /// The header as one line: "3 running, 1 waiting on environment, ..., wake: alerts, healing: on".
    pub fn text(&self) -> String {
        let lanes = &self.lanes;
        let mut text = if self.paused {
            "paused".to_string()
        } else {
            format!(
                "{} running, {} waiting on environment, {} waiting on you, {} stopped",
                lanes.running, lanes.waiting_on_environment, lanes.waiting_on_you, lanes.stopped
            )
        };
        text.push_str(&format!(
            ", wake: {}, healing: {}",
            wake_label(self.wake),
            self.healing.label()
        ));
        text
    }
}

/// The word for a wake mode.
pub fn wake_label(mode: WakeMode) -> &'static str {
    match mode {
        WakeMode::Alerts => "alerts",
        WakeMode::Jobs => "jobs",
        WakeMode::Never => "never",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatcherSource {
    BuiltIn,
    Script,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatcherState {
    Running,
    /// Its last alert was muted by a heal in progress.
    MutedByHeal,
    /// The watcher host is silent.
    Silent,
    Failed(String),
}

impl WatcherState {
    pub fn label(&self) -> String {
        match self {
            Self::Running => "running".into(),
            Self::MutedByHeal => "muted by a heal".into(),
            Self::Silent => "silent".into(),
            Self::Failed(reason) => format!("failed: {reason}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatcherRow {
    pub name: String,
    pub source: WatcherSource,
    pub enabled: bool,
    /// When the watcher last reported (any line of it, alert or report); `None` before any.
    pub last_report_at: Option<Timestamp>,
    pub last_report: String,
    pub state: WatcherState,
    pub open: OpenTarget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertOutcome {
    Woke,
    Again,
    Muted,
    Shown,
}

impl AlertOutcome {
    pub fn label(self) -> &'static str {
        match self {
            Self::Woke => "woke",
            Self::Again => "again",
            Self::Muted => "muted",
            Self::Shown => "shown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlertEntry {
    pub key: String,
    pub at: Timestamp,
    pub watcher: String,
    pub text: String,
    pub outcome: AlertOutcome,
    pub open: OpenTarget,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealLogEntry {
    pub n: u64,
    pub at: Timestamp,
    pub text: String,
    pub action: String,
    pub open: OpenTarget,
}

/// What a healer line is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealerContext {
    Idle,
    /// The heal in progress and the largest prompt, in tokens, a try of the line has used.
    Tokens(u32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealerRow {
    pub workflow: String,
    pub generation: u64,
    pub context: HealerContext,
    /// The first lines of the workflow's healing notes.
    pub notes: Vec<String>,
    pub open: OpenTarget,
}

/// A heal in progress.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealingRow {
    pub heal_id: String,
    pub workflow: String,
    pub run: String,
    pub key: String,
    /// `triage`, `fix`, `landing` or `verifying the rerun`.
    pub step: String,
    pub age_ms: i64,
    pub open: OpenTarget,
}

/// A trigger waiting for its workflow's heal to end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedRow {
    pub workflow: String,
    pub run: String,
    pub key: String,
    pub open: OpenTarget,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollingRow {
    pub seq: u64,
    pub subject: String,
    pub kind: Kind,
    pub mark: Mark,
    /// Lanes that have not taken the change yet.
    pub lanes_waiting: Vec<String>,
    /// Why the change has its kind.
    pub reason: String,
    /// Who set the mark: the author kind and name, empty when nobody did.
    pub set_by: String,
    /// Every lane with the commit of its job (short), in lane order.
    pub lane_commits: Vec<(String, String)>,
    /// Lanes whose job commit is at or after the change: they run it.
    pub lanes_running: Vec<String>,
    /// How long the waiting lanes have waited for a job boundary, since the change landed.
    pub waiting_ms: Option<i64>,
    /// The canary state when the canary probes this change, e.g. "probing (1 passes)".
    pub canary: Option<String>,
    pub open: OpenTarget,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptRow {
    pub heal_id: String,
    pub working_copy: String,
    pub workflow: String,
    pub why: String,
    pub at: Timestamp,
    pub open: OpenTarget,
}

/// What a person can do on a waiting ask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskAction {
    /// `y`: agree; the roll coordinator's `apply` agrees to every pending ask.
    StopAndRestart,
    NotNow,
}

impl AskAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::StopAndRestart => STOP_AND_RESTART,
            Self::NotNow => NOT_NOW,
        }
    }
}

/// An ask to stop every lane first that waits for a person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskRow {
    pub seq: u64,
    pub commit: String,
    pub reason: String,
    pub actions: Vec<AskAction>,
    pub open: OpenTarget,
}

/// The estimate row of a run, with the row's age.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EstimateRow {
    pub run: String,
    pub estimate: i64,
    pub margin: i64,
    pub source: EstimateSource,
    /// How old the row is: the time since the job or run started.
    pub age_ms: i64,
    pub open: OpenTarget,
}

impl EstimateRow {
    /// `estimate run r1: 1 h 40 m plus 50 m from 12 earlier jobs, written 5 m ago`.
    pub fn text(&self) -> String {
        let what = match self.source {
            EstimateSource::History { n } => format!(
                "{} plus {} from {n} earlier jobs",
                duration_text(self.estimate),
                duration_text(self.margin)
            ),
            EstimateSource::Fallback => "no estimate yet (too few earlier jobs)".to_string(),
        };
        format!(
            "estimate run {}: {what}, written {} ago",
            self.run,
            duration_text(self.age_ms)
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisionSections {
    pub header: Header,
    pub watchers: Vec<WatcherRow>,
    /// Newest first, at most [`RECENT_ALERTS`].
    pub alerts: Vec<AlertEntry>,
    /// Newest first.
    pub heal_log: Vec<HealLogEntry>,
    pub healers: Vec<HealerRow>,
    pub heals_in_progress: Vec<HealingRow>,
    pub queued: Vec<QueuedRow>,
    pub rolling: Vec<RollingRow>,
    pub kept: Vec<KeptRow>,
    pub asks: Vec<AskRow>,
    /// The estimate of each run that has one, by run id.
    pub estimates: Vec<EstimateRow>,
}

fn outcome(state: &AlertState) -> AlertOutcome {
    match state {
        AlertState::Woke => AlertOutcome::Woke,
        AlertState::Again => AlertOutcome::Again,
        AlertState::Muted { .. } => AlertOutcome::Muted,
        AlertState::Shown => AlertOutcome::Shown,
    }
}

fn newest_first(a: &AlertRow, b: &AlertRow) -> std::cmp::Ordering {
    (b.line.at, b.line.seq).cmp(&(a.line.at, a.line.seq))
}

fn watcher_rows(input: &SectionsInput) -> Vec<WatcherRow> {
    let mut names: Vec<(String, bool, bool, Option<String>)> = BUILTINS
        .iter()
        .filter(|info| !input.declared.iter().any(|d| d.name == info.name))
        .map(|info| (info.name.to_string(), false, true, None))
        .collect();
    names.extend(
        input
            .declared
            .iter()
            .map(|d| (d.name.clone(), d.script, d.enabled, d.failed.clone())),
    );
    names.sort_by(|a, b| a.0.cmp(&b.0));
    names
        .into_iter()
        .map(|(name, script, enabled, failed)| {
            let last = input
                .rows
                .alerts
                .iter()
                .map(|(_, row)| row)
                .filter(|row| row.line.watcher == name)
                .min_by(|a, b| newest_first(a, b));
            let state = match (&failed, last) {
                (Some(reason), _) => WatcherState::Failed(reason.clone()),
                (None, _) if input.host_silent => WatcherState::Silent,
                (None, Some(row)) if matches!(row.state, AlertState::Muted { .. }) => {
                    WatcherState::MutedByHeal
                }
                _ => WatcherState::Running,
            };
            WatcherRow {
                open: OpenTarget::Watcher { name: name.clone() },
                source: if script {
                    WatcherSource::Script
                } else {
                    WatcherSource::BuiltIn
                },
                enabled,
                last_report_at: last.map(|row| row.line.at),
                last_report: last.map(|row| row.line.text.clone()).unwrap_or_default(),
                state,
                name,
            }
        })
        .collect()
}

fn alert_entries(rows: &SupervisionRows) -> Vec<AlertEntry> {
    let mut alerts: Vec<&(String, AlertRow)> = rows.alerts.iter().collect();
    alerts.sort_by(|a, b| newest_first(&a.1, &b.1));
    alerts
        .into_iter()
        .take(RECENT_ALERTS)
        .map(|(key, row)| AlertEntry {
            key: key.clone(),
            at: row.line.at,
            watcher: row.line.watcher.clone(),
            text: row.line.text.clone(),
            outcome: outcome(&row.state),
            open: OpenTarget::Alert { key: key.clone() },
        })
        .collect()
}

/// What step an active heal is at, from its row.
pub fn step_of(active: &ActiveHeal) -> &'static str {
    if active.rerun.is_some() {
        "verifying the rerun"
    } else if active.landing.is_some() {
        "landing"
    } else if active.cause.is_some() {
        "fix"
    } else {
        "triage"
    }
}

fn healer_rows(input: &SectionsInput) -> Vec<HealerRow> {
    let rows = &input.rows;
    let mut workflows: Vec<&String> = rows.lines.keys().chain(rows.active.keys()).collect();
    workflows.sort();
    workflows.dedup();
    workflows
        .into_iter()
        .map(|workflow| {
            let line = rows
                .lines
                .get(workflow)
                .cloned()
                .unwrap_or_else(HealLine::default);
            HealerRow {
                workflow: workflow.clone(),
                generation: line.generation,
                context: if rows.active.contains_key(workflow) {
                    HealerContext::Tokens(line.context_peak)
                } else {
                    HealerContext::Idle
                },
                notes: input
                    .notes
                    .get(workflow)
                    .map(|text| {
                        text.lines()
                            .filter(|line| !line.trim().is_empty())
                            .take(NOTES_PREVIEW_LINES)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default(),
                open: OpenTarget::Notes {
                    workflow: workflow.clone(),
                },
            }
        })
        .collect()
}

/// Changes some lane has not taken yet: a lane takes a change once its commit is at or after it
/// in landing order. A lane that records no commit is not counted as waiting.
fn rolling_rows(rows: &SupervisionRows, now: Timestamp) -> Vec<RollingRow> {
    let seq_of: BTreeMap<&str, u64> = rows
        .changes
        .iter()
        .map(|change| (change.commit.as_str(), change.seq))
        .collect();
    let lanes: Vec<(&String, u64)> = rows
        .lane_commits
        .iter()
        .filter_map(|(lane, commit)| Some((lane, *seq_of.get(commit.commit.as_str())?)))
        .collect();
    let lane_commits: Vec<(String, String)> = rows
        .lane_commits
        .iter()
        .map(|(lane, commit)| (lane.clone(), commit.commit.chars().take(8).collect()))
        .collect();
    rows.changes
        .iter()
        .filter(|change| change.kind != Kind::Outside)
        .filter_map(|change| {
            let lanes_waiting: Vec<String> = lanes
                .iter()
                .filter(|(_, seq)| *seq < change.seq)
                .map(|(lane, _)| (*lane).clone())
                .collect();
            let lanes_running: Vec<String> = lanes
                .iter()
                .filter(|(_, seq)| *seq >= change.seq)
                .map(|(lane, _)| (*lane).clone())
                .collect();
            let fleet_behind = rows
                .fleet
                .as_ref()
                .is_none_or(|fleet| fleet.seq < change.seq);
            let canary = rows
                .canary
                .as_ref()
                .filter(|canary| canary.seq == change.seq)
                .map(|canary| {
                    format!(
                        "{} on {} ({} passes)",
                        format!("{:?}", canary.state).to_lowercase(),
                        canary.lane,
                        canary.passes
                    )
                });
            let waiting_ms =
                (!lanes_waiting.is_empty()).then(|| now.saturating_sub(change.landed_at));
            (!lanes_waiting.is_empty() || fleet_behind).then(|| RollingRow {
                seq: change.seq,
                subject: change.subject.clone(),
                kind: change.kind,
                mark: change.mark,
                lanes_waiting,
                reason: change.reason.clone(),
                set_by: if change.set_by.name.is_empty() {
                    String::new()
                } else {
                    format!("{} {}", change.set_by.kind, change.set_by.name)
                },
                lane_commits: lane_commits.clone(),
                lanes_running,
                waiting_ms,
                canary,
                open: OpenTarget::Change { seq: change.seq },
            })
        })
        .collect()
}

fn ask_rows(stops: &[StopRow]) -> Vec<AskRow> {
    stops
        .iter()
        .filter(|stop| stop.state == StopState::Asked)
        .map(|stop| AskRow {
            seq: stop.seq,
            commit: stop.commit.clone(),
            reason: stop.reason.clone(),
            actions: vec![AskAction::StopAndRestart, AskAction::NotNow],
            open: OpenTarget::Ask { seq: stop.seq },
        })
        .collect()
}

impl SupervisionSections {
    /// Builds the sections from `input`.
    pub fn build(input: &SectionsInput) -> Self {
        let rows = &input.rows;
        let lanes = input.lanes;
        let healing = if rows.paused {
            HealingState::Paused
        } else if input.healing_on {
            HealingState::On
        } else {
            HealingState::Off
        };
        let mut log: Vec<_> = rows.log.iter().collect();
        log.sort_by_key(|entry| std::cmp::Reverse(entry.0));
        let mut in_progress: Vec<HealingRow> = rows
            .active
            .values()
            .map(|active| HealingRow {
                heal_id: active.heal_id.clone(),
                workflow: active.workflow.clone(),
                run: active.run.clone(),
                key: active.key.clone(),
                step: step_of(active).to_string(),
                age_ms: (input.now - active.started_at).max(0),
                open: OpenTarget::Run {
                    run: active.run.clone(),
                },
            })
            .collect();
        in_progress.sort_by(|a, b| a.heal_id.cmp(&b.heal_id));
        Self {
            header: Header {
                lanes,
                paused: lanes.running + lanes.waiting_on_environment + lanes.waiting_on_you == 0
                    && lanes.stopped > 0,
                wake: rows.wake.unwrap_or(WakeMode::Alerts),
                healing,
                ledger: OpenTarget::Ledger,
            },
            watchers: watcher_rows(input),
            alerts: alert_entries(rows),
            heal_log: log
                .into_iter()
                .map(|(n, row)| HealLogEntry {
                    n: *n,
                    at: row.at,
                    text: row.text(),
                    action: row.action.clone(),
                    open: OpenTarget::HealLog { n: *n },
                })
                .collect(),
            healers: healer_rows(input),
            heals_in_progress: in_progress,
            queued: rows
                .queue
                .iter()
                .map(|queued| QueuedRow {
                    workflow: queued.workflow.clone(),
                    run: queued.item.run.clone(),
                    key: queued.item.key.clone(),
                    open: OpenTarget::Run {
                        run: queued.item.run.clone(),
                    },
                })
                .collect(),
            rolling: rolling_rows(rows, input.now),
            kept: rows
                .kept
                .iter()
                .map(|kept| KeptRow {
                    heal_id: kept.heal_id.clone(),
                    working_copy: kept.working_copy.clone(),
                    workflow: kept.workflow.clone(),
                    why: kept.why.clone(),
                    at: kept.at,
                    open: OpenTarget::KeptCopy {
                        heal_id: kept.heal_id.clone(),
                    },
                })
                .collect(),
            asks: ask_rows(&rows.stops),
            estimates: rows
                .estimates
                .iter()
                .map(|(run, row)| EstimateRow {
                    run: run.clone(),
                    estimate: row.estimate,
                    margin: row.margin,
                    source: row.source,
                    age_ms: (input.now - row.at).max(0),
                    open: OpenTarget::Run { run: run.clone() },
                })
                .collect(),
        }
    }

    /// The watcher section as text lines: `name (built-in|script): <state>, last report <time>`.
    pub fn watcher_lines(&self) -> Vec<String> {
        self.watchers
            .iter()
            .map(|watcher| {
                let source = match watcher.source {
                    WatcherSource::BuiltIn => "built-in",
                    WatcherSource::Script => "script",
                };
                let last = match watcher.last_report_at {
                    Some(at) => format!("last report {}: {}", format_time(at), watcher.last_report),
                    None => "no report yet".to_string(),
                };
                format!(
                    "{} ({source}): {}, {last}",
                    watcher.name,
                    watcher.state.label()
                )
            })
            .collect()
    }
}

/// Whether an alert row is one the person has been shown but nothing acted on: an alert (not a
/// report) that was only recorded, or that woke the person.
pub fn is_unacted_alert(row: &AlertRow) -> bool {
    row.line.kind == Severity::Alert
        && matches!(
            (&row.state, row.routed_to),
            (AlertState::Shown, _)
                | (
                    AlertState::Woke,
                    bongos_supervision_model::router::RoutedTo::Person
                )
        )
}

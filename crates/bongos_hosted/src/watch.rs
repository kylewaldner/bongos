//! The watchers step of the dispatcher pass: the stall and overrun watchers over the progress the
//! hosted lanes publish in their lane refs.
//!
//! [`watch`] reads the hosted lane refs of the pass's one fresh read, builds the watch snapshot
//! from their progress ([`snapshot_from_hosted`], pure), runs the `stall` and `overrun` built-ins
//! the project declares (the declarations in force at the fetched commit, see
//! [`WatchSeams::declarations`]) and says what they found:
//!
//! - every line is a note of the pass's report, and, with `health_actions` on, one inbox item
//!   (`inbox/<id>`, an id made from the line's key, so it is one item however many passes
//!   deliver it);
//! - with `cancel` on, at most one run per pass is canceled: the first run (by id) whose line is
//!   one of the hard tests of the overrun watcher, the wait or the silence. The cancel record
//!   `hosted/cancel-<run id>` is written first, then the provider is asked to cancel the run. An
//!   overrun of the deadline alone never cancels.
//!
//! - every line is in the report's `watch_alerts`, and the project's halt and alert triggers are
//!   fired for its `Watcher` stop ([`WatchSeams::fire_stop_triggers`]) once while it lasts,
//!   `health_actions` on or off: a line whose key is in the previous pass record's `stops_fired`
//!   is not fired again. The report's `stops_fired` holds the keys fired now and the earlier ones
//!   whose line is still raised, so a line that clears and comes back fires again; a firing that
//!   fails is noted and left out, to be fired by the next pass. When the declarations cannot be
//!   read nothing is judged: the report is marked incomplete (`watch_incomplete`), nothing fires
//!   and the previous keys are kept as they were.
//!
//! A run is not judged at all when it waits on a gate (a person), is a heal run or is a test-mode
//! run.
//!
//! The age of a progress record is never read off the runner's clock. A pass remembers when it
//! first saw each lane ref commit (`lanes_seen` of the pass record); the record's times are laid
//! on this reader's clock so that the newest of them is that first sighting, and a `progress_at`
//! that has not moved keeps the time its first sighting gave. A record first seen less than
//! `overrun_stale_minutes` ago is never judged silent.
//!
//! With `--report` nothing is written, fired or canceled; the step only says what it would do.

use std::collections::{BTreeMap, BTreeSet};

use bongos_hosted_model::healing::{StopFacts, StopFired, StopSource};
use bongos_hosted_model::note::HostedRun;
use bongos_inbox_model::format::{Item, SUPPORTED_VERSION, render};
use bongos_lanes_model::{
    NodeProgress, Progress, ProgressAttention, ProgressLifecycle, ProgressWait,
};
use bongos_project_repo_model::authority::RecordKey;
use bongos_supervision_model::overrun::{self, OverrunTest};
use bongos_supervision_model::pass::{Inputs, Line, Thresholds, WatcherState, filtered, pass};
use bongos_supervision_model::snapshot::{
    Attention, EstimateEntry, Lifecycle, Node, NodeWaiting, Run, Snapshot, Timestamp, UncountedWait,
};
use bongos_supervision_model::watchers::{Builtin, Declaration};

use crate::dispatch::{
    LaneSeen, PASS_RECORD, PassRecord, Records, SeamInput, SeamReport, WatchAlert,
};
use crate::health::{INBOX_SOURCE, NEEDS_YOU_KIND, fire_noted};
use crate::progress::cancel_name;

/// What the watchers step asks of the shared state and the project's code at the fetched commit.
/// Every method blocks.
pub trait WatchSeams {
    /// Reads `keys` from the remote itself.
    fn read_fresh(&mut self, keys: &[RecordKey]) -> Result<Records, String>;
    /// Writes `key`, expecting it absent; `Ok(false)` when it is there already.
    fn create(&mut self, key: &RecordKey, body: &str) -> Result<bool, String>;
    /// The project's id, for the inbox items.
    fn project(&self) -> String;
    /// The watcher declarations in force at the fetched commit (the shipped ones with the
    /// project's laid over them, the disabled ones left out).
    fn declarations(&mut self) -> Result<Vec<Declaration>, String>;
    /// The estimate rows of the runs `runs`, which the deadline test reads; none by default (a
    /// run with no row has no deadline).
    fn estimates(&mut self, _runs: &[String]) -> Vec<EstimateEntry> {
        Vec::new()
    }
    /// The thresholds the declarations' overrides are applied to.
    fn thresholds(&self) -> Thresholds {
        Thresholds::default()
    }
    /// Fires the project's halt and alert triggers for the stop `facts`, whether or not
    /// self-healing is on; what they pushed. Never called for an automatic end. By default no
    /// trigger is known.
    fn fire_stop_triggers(&mut self, _facts: &StopFacts) -> Result<Vec<StopFired>, String> {
        Ok(Vec::new())
    }
}

/// The stop of a watcher line, as the triggers are fired for it: about its run and task, its
/// reason the line's key and its class the watcher, so the same line always has the same
/// signature (the stop the local alert router files for an alert, too).
pub fn watch_stop(alert: &WatchAlert) -> StopFacts {
    StopFacts {
        run: Some(alert.run.clone()),
        workflow: None,
        task: alert.task.clone(),
        reason: alert.key.clone(),
        class: alert.watcher.clone(),
        source: StopSource::Watcher(alert.watcher.clone()),
        evidence: None,
        extra: bongos_hosted_model::healing::StopExtra::default(),
    }
}

/// Fires the triggers of each of `alerts` whose key is not in `previous` (the keys an earlier
/// pass fired), only while `firing`; the keys now fired: those of `previous` still raised and
/// those fired now. A firing that fails is noted and its key left out, so the next pass fires it
/// again. A line whose stop heals by itself fires nothing.
pub fn fire_alerts(
    seams: &mut dyn WatchSeams,
    alerts: &[WatchAlert],
    previous: &[String],
    firing: bool,
    notes: &mut Vec<String>,
) -> Vec<String> {
    let mut fired = Vec::new();
    for alert in alerts {
        if fired.contains(&alert.key) {
            continue;
        }
        if previous.contains(&alert.key) {
            fired.push(alert.key.clone());
            continue;
        }
        if !firing {
            continue;
        }
        let facts = watch_stop(alert);
        if StopFacts::is_automatic(&facts.reason) {
            continue;
        }
        if fire_noted(
            &mut |facts| seams.fire_stop_triggers(facts),
            &facts,
            "watch",
            &format!("{} of run {}", alert.watcher, alert.run),
            notes,
        ) {
            fired.push(alert.key.clone());
        }
    }
    fired
}

/// One hosted lane that publishes progress.
#[derive(Clone, Debug, PartialEq)]
pub struct HostedLane {
    /// The id of the hosted run the lane's task claim names; the engine id when it names none.
    pub run: String,
    /// The task the lane ref names, if any.
    pub task: Option<String>,
    /// The lane's kind, as its engine id names it (`hosted-<kind>-<slot>`).
    pub kind: String,
    /// `<engine>/<lane>`.
    pub lane: String,
    /// The lane ref's commit.
    pub version: String,
    pub progress: Progress,
}

/// The hosted lanes of `records` whose lane ref carries a progress record, by lane. A claim with
/// no progress (a record written before it existed, or not yet written) is skipped.
pub fn lanes_of(records: &Records) -> Vec<HostedLane> {
    let mut lanes: Vec<HostedLane> = records
        .iter()
        .filter_map(|(key, stored)| {
            let RecordKey::Lane { engine, lane } = key else {
                return None;
            };
            if !engine.is_hosted() {
                return None;
            }
            let table: toml::Table = stored.body.parse().ok()?;
            let progress: Progress = table.get("progress")?.clone().try_into().ok()?;
            let task = table.get("task").and_then(|task| task.as_str());
            let run = task
                .and_then(|task| records.get(&RecordKey::Task(task.to_string())))
                .and_then(|stored| stored.body.parse::<toml::Table>().ok())
                .filter(|claim| {
                    claim.get("engine").and_then(|engine| engine.as_str()) == Some(engine.as_str())
                })
                .and_then(|claim| claim.get("run").cloned())
                .and_then(|run| run.try_into::<HostedRun>().ok())
                .map_or_else(|| engine.to_string(), |run| run.run_id);
            let kind = engine
                .as_str()
                .strip_prefix("hosted-")
                .and_then(|rest| rest.rsplit_once('-'))
                .map_or_else(String::new, |(kind, _)| kind.to_string());
            Some(HostedLane {
                run,
                task: task.map(str::to_string),
                kind,
                lane: format!("{engine}/{lane}"),
                version: stored.version.clone(),
                progress,
            })
        })
        .collect();
    lanes.sort_by(|a, b| a.lane.cmp(&b.lane));
    lanes
}

/// The snapshot of the hosted lanes, with what this reader now remembers.
#[derive(Clone, Debug, PartialEq)]
pub struct HostedSnapshot {
    pub snapshot: Snapshot,
    /// The first sightings of the current lane refs: `previous` pruned to them, with the new ones.
    pub seen: Vec<LaneSeen>,
    /// The runs whose record was first seen less than `stale_minutes` ago: never judged silent.
    pub fresh: BTreeSet<String>,
}

fn lifecycle(value: ProgressLifecycle) -> Lifecycle {
    match value {
        ProgressLifecycle::Queued => Lifecycle::Queued,
        ProgressLifecycle::Running => Lifecycle::Running,
        ProgressLifecycle::Failed => Lifecycle::Failed,
        ProgressLifecycle::Halted => Lifecycle::Halted,
        ProgressLifecycle::Done => Lifecycle::Done,
    }
}

fn attention(value: ProgressAttention) -> Attention {
    match value {
        ProgressAttention::None => Attention::None,
        ProgressAttention::Failure => Attention::Failure,
        ProgressAttention::Prerequisite => Attention::Prerequisite,
        ProgressAttention::Waiting => Attention::Waiting,
    }
}

fn waiting(value: ProgressWait) -> NodeWaiting {
    match value {
        ProgressWait::None => NodeWaiting::None,
        ProgressWait::Pool => NodeWaiting::Pool,
        ProgressWait::Wait => NodeWaiting::Wait,
        ProgressWait::Gate => NodeWaiting::Gate,
        ProgressWait::Environment => NodeWaiting::Environment,
        ProgressWait::Check => NodeWaiting::Check,
        ProgressWait::Parked => NodeWaiting::Parked,
        ProgressWait::Prerequisite => NodeWaiting::Prerequisite,
    }
}

/// Whether the watchers look at the run of `progress` at all: it is running, a person is not
/// being waited for (a gate and the like; a wait that is counted is not that), it is not parked
/// on a prerequisite and it is neither a heal run nor a test-mode run.
fn judged(progress: &Progress) -> bool {
    progress.lifecycle == ProgressLifecycle::Running
        && !progress.test_mode
        && !progress.started_by.starts_with("heal")
        && progress.attention != ProgressAttention::Prerequisite
        && !(progress.attention == ProgressAttention::Waiting
            && progress
                .nodes
                .iter()
                .all(|node| node.waiting != ProgressWait::Wait))
}

/// The newest time the record carries, on the runner's clock.
fn newest(progress: &Progress) -> Option<i64> {
    [
        progress.started_at,
        progress.progress_at,
        progress.last_event_at,
        progress.attention_since,
    ]
    .into_iter()
    .chain(
        progress
            .nodes
            .iter()
            .flat_map(|node| [node.try_started_at, node.last_output_at]),
    )
    .flatten()
    .max()
}

fn node_of(node: &NodeProgress, shift: i64) -> Node {
    Node {
        key: node.key.clone(),
        attempt: node.attempt,
        last_output_at: node.last_output_at.map(|at| at + shift),
        try_started_at: node.try_started_at.map(|at| at + shift),
        waiting: waiting(node.waiting),
        uncounted_wait: node.uncounted_wait.as_ref().map(|wait| UncountedWait {
            reason: wait.reason.clone(),
            count: wait.count,
            bound: wait.bound,
        }),
        ..Node::default()
    }
}

/// The watch snapshot of the hosted `lanes` at `now` (unix seconds), pure.
///
/// `previous` holds the first sightings the last pass kept; a lane ref commit in it keeps its
/// time, a new one is first seen `now`. Every time of a record (the runner's clock) is moved by
/// one offset so the newest of them is the time this reader first saw that commit; a
/// `progress_at` equal to the one the lane's previous sighting carried keeps the time that
/// sighting gave it. `time_limit_at` and `branch_tip` may be absent; a run whose lifecycle or
/// attention the watchers do not judge is left out. `estimates` are the rows of the runs, on
/// the same clock as their record; they are moved with it.
pub fn snapshot_from_hosted(
    lanes: &[HostedLane],
    estimates: &[EstimateEntry],
    previous: &[LaneSeen],
    now: u64,
    stale_minutes: u64,
) -> HostedSnapshot {
    let now_ms = i64::try_from(now)
        .unwrap_or(i64::MAX / 1000)
        .saturating_mul(1000);
    let mut snapshot = Snapshot {
        at: now_ms,
        live: !lanes.is_empty(),
        ..Snapshot::default()
    };
    let mut seen = Vec::new();
    let mut fresh = BTreeSet::new();
    for lane in lanes {
        let progress = &lane.progress;
        let prior = previous
            .iter()
            .filter(|entry| entry.lane == lane.lane)
            .max_by_key(|entry| entry.version == lane.version);
        let first = prior
            .filter(|entry| entry.version == lane.version)
            .map_or(now, |entry| entry.at);
        let first_ms = i64::try_from(first).unwrap_or(0).saturating_mul(1000);
        let shift = newest(progress).map_or(0, |newest| first_ms - newest);
        let at = |time: Option<i64>| time.map(|time| time + shift);
        let progress_at = match (progress.progress_at, prior) {
            (Some(raw), Some(prior))
                if prior.progress_at == Some(raw) && prior.progress_seen.is_some() =>
            {
                prior.progress_seen
            }
            (raw, _) => at(raw),
        };
        seen.push(LaneSeen {
            lane: lane.lane.clone(),
            version: lane.version.clone(),
            at: first,
            progress_at: progress.progress_at,
            progress_seen: progress_at,
        });
        if !judged(progress) {
            continue;
        }
        if now.saturating_sub(first) < stale_minutes.saturating_mul(60) {
            fresh.insert(lane.run.clone());
        }
        snapshot.estimates.extend(
            estimates
                .iter()
                .filter(|row| row.run == lane.run)
                .map(|row| EstimateEntry {
                    at: row.at + shift,
                    ..row.clone()
                }),
        );
        snapshot.runs.push(Run {
            id: lane.run.clone(),
            workflow: lane.kind.clone(),
            lane: lane.lane.clone(),
            lifecycle: lifecycle(progress.lifecycle),
            attention: attention(progress.attention),
            test_mode: progress.test_mode,
            attention_since: at(progress.attention_since),
            started_at: at(progress.started_at),
            started_by: progress.started_by.clone(),
            overrun_dismissed: false,
            progress_at,
            last_event_at: at(progress.last_event_at),
            checked: progress.checked,
            time_limit_at: at(progress.time_limit_at),
            nodes: progress
                .nodes
                .iter()
                .map(|node| node_of(node, shift))
                .collect(),
            ..Run::default()
        });
    }
    HostedSnapshot {
        snapshot,
        seen,
        fresh,
    }
}

/// The lines `builtin` raises over `snapshot` at `now`: no debounce (the pass has nothing to
/// remember between runs but the first sightings), so the condition fires on the pass that sees
/// it.
fn lines_of(
    builtin: Builtin,
    declaration: &Declaration,
    snapshot: &Snapshot,
    base: &Thresholds,
    stall_enabled: bool,
    now_ms: Timestamp,
) -> Vec<Line> {
    let mut thresholds = base.for_declaration(declaration);
    thresholds.debounce_seconds = 0;
    thresholds.stall_enabled = stall_enabled;
    let snapshot = filtered(snapshot, &declaration.filter());
    let mut state = WatcherState::default();
    let inputs = Inputs::default();
    // The first sighting only holds a condition; the second, at the same time, fires it.
    pass(builtin, &snapshot, &mut state, &thresholds, &inputs, now_ms);
    pass(builtin, &snapshot, &mut state, &thresholds, &inputs, now_ms)
}

fn declared(declarations: &[Declaration], builtin: Builtin) -> Option<&Declaration> {
    declarations
        .iter()
        .find(|declaration| declaration.enabled && declaration.builtin() == Some(builtin))
}

/// The id of the inbox item of a line: the same for every pass that delivers it.
pub fn alert_id(key: &str) -> String {
    let id: String = key
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    format!("hosted-watch-{id}")
}

/// The inbox item of `line`, as the record `inbox/<id>` holds it.
pub fn alert_record(project: &str, run: &str, line: &Line, now: u64) -> String {
    let item = Item {
        version: SUPPORTED_VERSION,
        kind: NEEDS_YOU_KIND.to_string(),
        created: chrono::DateTime::from_timestamp(i64::try_from(now).unwrap_or(0), 0)
            .unwrap_or_default(),
        source: INBOX_SOURCE.to_string(),
        group: Some(format!("run:{run}")),
        target: Some(format!("run:{run}")),
        summary: format!("Hosted run {run}: {}", line.text),
        actions: Vec::new(),
        extra: vec![(
            bongos_inbox_model::remote::PROJECT.to_string(),
            project.to_string(),
        )],
        body: format!("The {} watcher says: {}\n", line.watcher, line.text),
        body_loaded: true,
    };
    bongos_inbox_model::remote::RemoteItem::new(INBOX_SOURCE, &render(&item)).render()
}

fn run_of(line: &Line) -> &str {
    line.target.id()
}

/// The watchers step (see the module documentation).
pub fn watch(seams: &mut dyn WatchSeams, input: &SeamInput) -> SeamReport {
    let mut report = SeamReport::default();
    let switches = input.settings.switches;
    let delivering = switches.health_actions && !input.report_only;
    let canceling = switches.cancel && !input.report_only;
    let why_not = if input.report_only {
        "--report"
    } else {
        "health_actions is off"
    };
    let previous_record = input
        .records
        .get(&RecordKey::Hosted(PASS_RECORD.into()))
        .and_then(|stored| PassRecord::parse(&stored.body))
        .unwrap_or_default();
    let previous: Vec<LaneSeen> = previous_record.lanes_seen;
    let previous_fired: Vec<String> = previous_record.stops_fired;
    let lanes = lanes_of(input.records);
    let base = seams.thresholds();
    let runs: Vec<String> = lanes.iter().map(|lane| lane.run.clone()).collect();
    let estimates = if lanes.is_empty() {
        Vec::new()
    } else {
        seams.estimates(&runs)
    };
    let hosted = snapshot_from_hosted(
        &lanes,
        &estimates,
        &previous,
        input.now,
        base.overrun_stale_minutes,
    );
    report.lanes_seen = Some(hosted.seen.clone());
    if hosted.snapshot.runs.is_empty() {
        return report;
    }
    let declarations = match seams.declarations() {
        Ok(declarations) => declarations,
        Err(error) => {
            report.notes.push(format!(
                "watch: the watcher declarations could not be read ({error}); nothing was judged"
            ));
            // Nothing was judged, so nothing is known to have cleared: the fired keys stay.
            report.watch_incomplete = true;
            report.stops_fired = previous_fired;
            return report;
        }
    };
    let now_ms = hosted.snapshot.at;
    let stall = declared(&declarations, Builtin::Stall);
    let mut lines: Vec<Line> = Vec::new();
    for builtin in [Builtin::Stall, Builtin::Overrun] {
        let Some(declaration) = declared(&declarations, builtin) else {
            continue;
        };
        lines.extend(lines_of(
            builtin,
            declaration,
            &hosted.snapshot,
            &base,
            stall.is_some(),
            now_ms,
        ));
    }
    // A record first seen less than the stale bound ago is never judged silent.
    lines.retain(|line| {
        if !hosted.fresh.contains(run_of(line)) {
            return true;
        }
        let silence = match line.watcher.as_str() {
            "stall" => true,
            "overrun" => overrun::read_line(run_of(line), &line.key, &line.text)
                .is_some_and(|read| read.test == OverrunTest::Silence),
            _ => false,
        };
        !silence
    });
    lines.sort_by(|a, b| (run_of(a), &a.key).cmp(&(run_of(b), &b.key)));

    // The notes, and the inbox items.
    let mut items: BTreeMap<String, (&str, &Line)> = BTreeMap::new();
    for line in &lines {
        report.notes.push(format!(
            "watch: {}: {}{}",
            line.watcher,
            line.text,
            if delivering {
                String::new()
            } else {
                format!(" (no item written: {why_not})")
            }
        ));
        items.insert(alert_id(&line.key), (run_of(line), line));
    }

    // Every line, and the project's triggers fired once for each while it lasts.
    let tasks: BTreeMap<&str, Option<&str>> = lanes
        .iter()
        .map(|lane| (lane.run.as_str(), lane.task.as_deref()))
        .collect();
    report.watch_alerts = lines
        .iter()
        .map(|line| WatchAlert {
            watcher: line.watcher.clone(),
            run: run_of(line).to_string(),
            task: tasks
                .get(run_of(line))
                .copied()
                .flatten()
                .map(str::to_string),
            key: line.key.clone(),
            text: line.text.clone(),
            hard: line.watcher == overrun::WATCHER
                && overrun::read_line(run_of(line), &line.key, &line.text)
                    .is_some_and(|read| read.test.is_hard()),
        })
        .collect();
    report.stops_fired = fire_alerts(
        seams,
        &report.watch_alerts,
        &previous_fired,
        !input.report_only,
        &mut report.notes,
    );
    if delivering && !items.is_empty() {
        let keys: Vec<RecordKey> = items.keys().cloned().map(RecordKey::Inbox).collect();
        match seams.read_fresh(&keys) {
            Ok(found) => {
                let project = seams.project();
                for (id, (run, line)) in &items {
                    let key = RecordKey::Inbox(id.clone());
                    if found.contains_key(&key) {
                        continue;
                    }
                    let body = alert_record(&project, run, line, input.now);
                    if let Err(error) = seams.create(&key, &body) {
                        report.notes.push(format!(
                            "watch: the item of run {run} was not written ({error}); the next pass writes it"
                        ));
                        break;
                    }
                }
            }
            Err(error) => report.notes.push(format!(
                "watch: the inbox could not be read ({error}); the next pass delivers its items"
            )),
        }
    }

    // At most one cancel, on a hard test of the overrun watcher.
    let candidate = lines
        .iter()
        .filter(|line| line.watcher == overrun::WATCHER)
        .filter(|line| {
            overrun::read_line(run_of(line), &line.key, &line.text)
                .is_some_and(|read| read.test.is_hard())
        })
        .map(run_of)
        .find(|run| {
            !input
                .records
                .contains_key(&RecordKey::Hosted(cancel_name(run)))
        });
    let Some(run) = candidate else {
        return report;
    };
    if !canceling {
        if switches.cancel {
            report
                .notes
                .push(format!("watch: would cancel run {run} (--report)"));
        }
        return report;
    }
    let Ok(id) = run.parse::<u64>() else {
        report.notes.push(format!(
            "watch: run {run} is not a provider run id: not canceled"
        ));
        return report;
    };
    let record = format!("reason = \"watch\"\nat = {}\n", input.now);
    match seams.create(&RecordKey::Hosted(cancel_name(run)), &record) {
        Ok(true) => {}
        Ok(false) => return report,
        Err(error) => {
            report.notes.push(format!(
                "watch: the cancel record of run {run} was not written ({error}): not canceled"
            ));
            return report;
        }
    }
    match input.forge.run_cancel(input.call, input.repo, id) {
        Ok(()) => report.canceled.push(format!("run {run}: overran")),
        Err(error) => report.notes.push(format!(
            "watch: run {run} could not be canceled ({error}); its cancel record is written"
        )),
    }
    report
}

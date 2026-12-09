//! The pure watcher pass: a snapshot, the saved state, thresholds and injected inputs in;
//! lines out. Nothing here reads a clock, a file or a process.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::alert::{ALERT_SCHEMA, AlertLine};
use crate::debounce::{self, DebounceState, Observation};
use crate::estimate::duration_text;
use crate::key::normalize_key;
use crate::overrun;
use crate::snapshot::{
    Attention, LaneState, Lifecycle, Node, NodeWaiting, Run, Snapshot, Timestamp,
};
use crate::stuck;
use crate::watchers::{Builtin, Declaration, Filter, Severity, Target, To};

#[derive(Debug, Clone, PartialEq)]
pub struct Thresholds {
    pub stall_minutes: u64,
    pub heartbeat_minutes: u64,
    pub repeat_minutes: u64,
    pub debounce_seconds: u64,
    pub linger_minutes: u64,
    pub long_hours: u64,
    /// `watch.stuck_hold_hours`.
    pub stuck_hold_hours: u64,
    /// `watch.starved_minutes`.
    pub starved_minutes: u64,
    /// `watch.overrun_cold_minutes`.
    pub overrun_cold_minutes: u64,
    /// `watch.overrun_extend_factor`.
    pub overrun_extend_factor: u64,
    /// `watch.overrun_wait_extra`.
    pub overrun_wait_extra: u64,
    /// `watch.overrun_silence_minutes`.
    pub overrun_silence_minutes: u64,
    /// `watch.overrun_stale_minutes`.
    pub overrun_stale_minutes: u64,
    /// `watch.overrun_limit_guard_minutes`.
    pub overrun_limit_guard_minutes: u64,
    /// Whether the `stall` watcher is enabled; the host sets it for the `overrun` pass, which
    /// leaves a stalled run to the stall key.
    pub stall_enabled: bool,
    pub disk_min_bytes: u64,
    pub disk_min_percent: u64,
    pub disk_rearm_percent: u64,
    pub interval_seconds: u64,
    pub handover_timeout_seconds: u64,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            stall_minutes: 30,
            heartbeat_minutes: 60,
            repeat_minutes: 30,
            debounce_seconds: 30,
            linger_minutes: 5,
            long_hours: 6,
            stuck_hold_hours: 4,
            starved_minutes: 60,
            overrun_cold_minutes: 10,
            overrun_extend_factor: 2,
            overrun_wait_extra: 2,
            overrun_silence_minutes: 45,
            overrun_stale_minutes: 15,
            overrun_limit_guard_minutes: 30,
            stall_enabled: true,
            disk_min_bytes: 5_368_709_120,
            disk_min_percent: 5,
            disk_rearm_percent: 10,
            interval_seconds: 60,
            handover_timeout_seconds: 1800,
        }
    }
}

impl Thresholds {
    /// The thresholds with a declaration's `[thresholds]` table applied for `builtin`.
    pub fn with_overrides(
        &self,
        builtin: Builtin,
        overrides: &BTreeMap<String, f64>,
    ) -> Thresholds {
        let mut out = self.clone();
        for (key, value) in overrides {
            let n = value.max(0.0) as u64;
            match (builtin, key.as_str()) {
                (Builtin::Stall, "minutes") => out.stall_minutes = n,
                (Builtin::Heartbeat, "minutes") => out.heartbeat_minutes = n,
                (Builtin::WaitingTooLong, "hours") => out.long_hours = n,
                (Builtin::StuckHolder, "hours") => out.stuck_hold_hours = n,
                (Builtin::LowDisk, "min_bytes") => out.disk_min_bytes = n,
                (Builtin::LowDisk, "min_percent") => out.disk_min_percent = n,
                (Builtin::LowDisk, "rearm_percent") => out.disk_rearm_percent = n,
                _ => {}
            }
        }
        out
    }

    pub fn for_declaration(&self, decl: &Declaration) -> Thresholds {
        match decl.builtin() {
            Some(builtin) => self.with_overrides(builtin, &decl.thresholds),
            None => self.clone(),
        }
    }
}

/// Live-read data the pure pass cannot read itself.
#[derive(Debug, Clone, Default)]
pub struct Inputs {
    /// Free and total bytes by location name.
    pub free_bytes: BTreeMap<String, (u64, u64)>,
    /// Whether the drive is mounted, by drive name; a drive missing here was not probed.
    pub mounts_present: BTreeMap<String, bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub watcher: String,
    pub kind: Severity,
    pub key: String,
    pub target: Target,
    pub severity: Severity,
    pub to: To,
    pub text: String,
    pub at: Timestamp,
    pub late: bool,
}

/// Everything the watchers remember between passes; the host saves it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatcherState {
    pub seq: u64,
    pub debounce: DebounceState,
    pub last_woke: BTreeMap<String, Timestamp>,
    pub last_pass: BTreeMap<String, Timestamp>,
    pub halts_seen: BTreeSet<String>,
    pub last_heartbeat: Option<Timestamp>,
    pub disk_unarmed: BTreeSet<String>,
    pub queues_seen: BTreeSet<String>,
    /// The cycles the starved watcher has seen, by key: when each was last seen and whether it
    /// already raised. A cycle absent from a snapshot is forgotten.
    #[serde(default)]
    pub cycles_seen: BTreeMap<String, CycleSighting>,
}

/// One cycle of the wait graph the starved watcher is holding or has raised.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CycleSighting {
    /// The `at` of the last snapshot that had the cycle.
    pub at: Timestamp,
    pub raised: bool,
}

/// The snapshot with the runs `filter` does not allow removed.
pub fn filtered(snapshot: &Snapshot, filter: &Filter) -> Snapshot {
    let mut out = snapshot.clone();
    out.runs
        .retain(|run| filter.applies_to_run(&run.workflow, &run.lane));
    out
}

struct Ctx<'a> {
    snap: &'a Snapshot,
    th: &'a Thresholds,
    now: Timestamp,
    watcher: &'static str,
}

impl Ctx<'_> {
    fn line(&self, kind: Severity, key: String, target: Target, to: To, text: String) -> Line {
        Line {
            watcher: self.watcher.into(),
            kind,
            key,
            target,
            severity: kind,
            to,
            text,
            at: self.now,
            late: false,
        }
    }
}

fn minutes(n: u64) -> i64 {
    n as i64 * 60_000
}

pub fn pass(
    builtin: Builtin,
    snap: &Snapshot,
    state: &mut WatcherState,
    th: &Thresholds,
    inputs: &Inputs,
    now: Timestamp,
) -> Vec<Line> {
    let ctx = Ctx {
        snap,
        th,
        now,
        watcher: builtin.name(),
    };
    let lines = match builtin {
        Builtin::Stall => stall(&ctx, state),
        Builtin::DeadProcess => dead_process(&ctx, state),
        Builtin::Halt => halt(&ctx, state),
        Builtin::LowDisk => low_disk(&ctx, state, inputs),
        Builtin::MissingDrive => missing_drive(&ctx, state, inputs),
        Builtin::Heartbeat => heartbeat(&ctx, state),
        Builtin::QueueExhausted => queue_exhausted(&ctx, state),
        Builtin::WaitingTooLong => waiting_too_long(&ctx),
        Builtin::StuckHolder => stuck_holder(&ctx, state),
        Builtin::Overrun => overrun_pass(&ctx, state),
        Builtin::Starved => starved(&ctx, state),
    };
    state.last_pass.insert(builtin.name().into(), now);
    lines
}

/// Debounces `(key, target)` conditions of one watcher: returns the fired ones and forgets
/// every key not seen this pass.
fn debounced(
    ctx: &Ctx,
    state: &mut WatcherState,
    prefix: &str,
    seen: Vec<(String, Target, To, String)>,
) -> Vec<Line> {
    let mut keys = Vec::new();
    let mut lines = Vec::new();
    for (key, target, to, text) in seen {
        let state_key = format!("{key}@{}", target.id());
        if debounce::observe(
            &mut state.debounce,
            &state_key,
            ctx.now,
            ctx.th.debounce_seconds as i64 * 1000,
            minutes(ctx.th.repeat_minutes),
        ) == Observation::Fire
        {
            lines.push(ctx.line(Severity::Alert, key, target, to, text));
        }
        keys.push(state_key);
    }
    debounce::sweep(&mut state.debounce, prefix, &keys);
    lines
}

/// Whether the stall watcher looks at `run` at all: it is running and neither parked on a
/// prerequisite nor waiting for a person.
pub(crate) fn stall_considers(run: &Run) -> bool {
    run.lifecycle == Lifecycle::Running
        && !matches!(run.attention, Attention::Prerequisite | Attention::Waiting)
}

/// The stall watcher's condition for one node: it has a try, waits on nothing and its output was
/// silent for `stall_minutes`. Returns how long it was silent.
pub(crate) fn stall_silence(node: &Node, now: Timestamp, stall_minutes: u64) -> Option<i64> {
    let last = node.last_output_at?;
    (node.attempt.is_some()
        && node.waiting == NodeWaiting::None
        && now - last >= minutes(stall_minutes))
    .then_some(now - last)
}

fn stall(ctx: &Ctx, state: &mut WatcherState) -> Vec<Line> {
    let mut seen = Vec::new();
    for run in ctx.snap.runs.iter().filter(|r| stall_considers(r)) {
        for node in &run.nodes {
            if let Some(silent) = stall_silence(node, ctx.now, ctx.th.stall_minutes) {
                let last = ctx.now - silent;
                let text = format!(
                    "{} node {} has been silent for {} minutes",
                    run.workflow,
                    node.key,
                    (ctx.now - last) / 60_000
                );
                seen.push((
                    format!("stall:{}:{}", run.workflow, node.key),
                    Target::Run(run.id.clone()),
                    To::Healer,
                    text,
                ));
            }
        }
    }
    debounced(ctx, state, "stall:", seen)
}

fn stopped(snap: &Snapshot, lane: &str) -> bool {
    snap.stop_requested
        || snap
            .lanes
            .iter()
            .any(|l| l.id == lane && (l.state == LaneState::Stopped || l.stopped_by_request))
}

fn dead_process(ctx: &Ctx, state: &mut WatcherState) -> Vec<Line> {
    let snap = ctx.snap;
    let mut seen = Vec::new();
    for run in snap
        .runs
        .iter()
        .filter(|r| r.lifecycle == Lifecycle::Running && !stopped(snap, &r.lane))
    {
        for node in run
            .nodes
            .iter()
            .filter(|n| n.attempt.is_some() && n.process_gone)
        {
            let text = format!("{} node {} lost its process", run.workflow, node.key);
            seen.push((
                format!("dead:run:{}:{}", run.workflow, node.key),
                Target::Run(run.id.clone()),
                To::Person,
                text,
            ));
        }
    }
    for lane in snap
        .lanes
        .iter()
        .filter(|l| l.host_gone && l.recorded_live && !stopped(snap, &l.id))
    {
        seen.push((
            format!("dead:lane:{}", lane.id),
            Target::Lane(lane.id.clone()),
            To::Person,
            format!("lane {} lost its host", lane.id),
        ));
    }
    let handover_holds = snap.handover.as_ref().is_some_and(|h| {
        h.to_alive
            && ctx.now - h.since.unwrap_or(snap.at) < ctx.th.handover_timeout_seconds as i64 * 1000
    });
    if snap.writer.gone && snap.live && !snap.stop_requested && !handover_holds {
        seen.push((
            "dead:writer".into(),
            Target::Project,
            To::Person,
            "the writer is gone while work is live".into(),
        ));
    }
    debounced(ctx, state, "dead:", seen)
}

fn prerequisite_run(run: &Run) -> bool {
    run.attention == Attention::Prerequisite
        || run
            .nodes
            .iter()
            .any(|n| n.waiting == NodeWaiting::Prerequisite)
}

fn halt(ctx: &Ctx, state: &mut WatcherState) -> Vec<Line> {
    let snap = ctx.snap;
    let catch_up = state
        .last_pass
        .get(ctx.watcher)
        .is_some_and(|last| ctx.now - last > 2 * ctx.th.interval_seconds as i64 * 1000);
    let mut lines = Vec::new();
    let mut current = BTreeSet::new();
    let mut failed_lanes = BTreeSet::new();
    for run in &snap.runs {
        let failing = matches!(run.lifecycle, Lifecycle::Failed | Lifecycle::Halted)
            || run.attention == Attention::Failure;
        if !failing || prerequisite_run(run) {
            continue;
        }
        failed_lanes.insert(run.lane.as_str());
        let key = run
            .failure
            .as_ref()
            .map(|f| normalize_key(&f.key))
            .filter(|k| !k.is_empty())
            .unwrap_or_else(|| format!("halt:run:{}", run.workflow));
        let seen_key = format!("run:{}:{key}", run.id);
        current.insert(seen_key.clone());
        if state.halts_seen.insert(seen_key) {
            let reason = run
                .failure
                .as_ref()
                .map(|f| f.reason.as_str())
                .unwrap_or("it failed");
            let mut line = ctx.line(
                Severity::Alert,
                key,
                Target::Run(run.id.clone()),
                To::Healer,
                format!("{} halted: {reason}", run.workflow),
            );
            if catch_up {
                line.late = true;
                line.at = run.failed_at.unwrap_or(ctx.now);
            }
            lines.push(line);
        }
    }
    for lane in snap
        .lanes
        .iter()
        .filter(|l| l.state == LaneState::Halted && !failed_lanes.contains(l.id.as_str()))
    {
        let reason = lane.halt_reason.clone().unwrap_or_default();
        let key = format!("halt:lane:{}:{}", lane.id, normalize_key(&reason));
        let seen_key = format!("lane:{}:{key}", lane.id);
        current.insert(seen_key.clone());
        if state.halts_seen.insert(seen_key) {
            let mut line = ctx.line(
                Severity::Alert,
                key,
                Target::Lane(lane.id.clone()),
                To::Person,
                format!("lane {} halted: {reason}", lane.id),
            );
            if catch_up {
                line.late = true;
                line.at = lane.halted_at.unwrap_or(ctx.now);
            }
            lines.push(line);
        }
    }
    state.halts_seen.retain(|key| current.contains(key));
    lines
}

fn low_disk(ctx: &Ctx, state: &mut WatcherState, inputs: &Inputs) -> Vec<Line> {
    let mut seen = Vec::new();
    for location in &ctx.snap.locations {
        let Some(&(free, total)) = inputs.free_bytes.get(&location.name) else {
            continue;
        };
        let floor = location.floor.unwrap_or_else(|| {
            ctx.th
                .disk_min_bytes
                .max(total / 100 * ctx.th.disk_min_percent)
        });
        // A disk regains `disk_rearm_percent` of its capacity above the floor to re-arm.
        let rearm_at = floor + total / 100 * ctx.th.disk_rearm_percent;
        let target = Target::Location(location.name.clone());
        let held = state
            .debounce
            .contains_key(&format!("disk:{}@{}", location.name, target.id()));
        let unarmed = state.disk_unarmed.contains(&location.name);
        if unarmed && free >= rearm_at {
            state.disk_unarmed.remove(&location.name);
        }
        // A dip after an alert stays quiet until re-armed; a shortage that never ended repeats.
        if free < floor && (held || !state.disk_unarmed.contains(&location.name)) {
            let text = format!(
                "{} has {} bytes free, under its floor of {floor}",
                location.name, free
            );
            seen.push((
                format!("disk:{}", location.name),
                target,
                To::Environment,
                text,
            ));
        }
    }
    let lines = debounced(ctx, state, "disk:", seen);
    for line in &lines {
        state.disk_unarmed.insert(line.target.id().to_string());
    }
    lines
}

fn missing_drive(ctx: &Ctx, state: &mut WatcherState, inputs: &Inputs) -> Vec<Line> {
    let seen = ctx
        .snap
        .drives
        .iter()
        .filter(|drive| inputs.mounts_present.get(&drive.name) == Some(&false))
        .map(|drive| {
            (
                format!("drive:{}", drive.name),
                Target::Location(drive.name.clone()),
                To::Environment,
                format!("drive {} is not mounted", drive.name),
            )
        })
        .collect();
    debounced(ctx, state, "drive:", seen)
}

fn heartbeat(ctx: &Ctx, state: &mut WatcherState) -> Vec<Line> {
    if state
        .last_heartbeat
        .is_some_and(|last| ctx.now - last < minutes(ctx.th.heartbeat_minutes))
    {
        return Vec::new();
    }
    state.last_heartbeat = Some(ctx.now);
    let live = ctx
        .snap
        .lanes
        .iter()
        .filter(|l| l.state == LaneState::Running)
        .count();
    let job = ctx.snap.last_job.as_deref().unwrap_or("none");
    vec![ctx.line(
        Severity::Report,
        "heartbeat".into(),
        Target::Project,
        To::Person,
        format!("{live} lanes live; last job: {job}"),
    )]
}

fn queue_exhausted(ctx: &Ctx, state: &mut WatcherState) -> Vec<Line> {
    let mut lines = Vec::new();
    for entry in &ctx.snap.queues_exhausted {
        let key = format!("queue:{}:{}", entry.queue, entry.item);
        if state.queues_seen.insert(key.clone()) {
            lines.push(ctx.line(
                Severity::Alert,
                key,
                Target::Project,
                To::Person,
                format!("queue {} ran out at {}", entry.queue, entry.item),
            ));
        }
    }
    lines
}

/// Cycle lines of the starved watcher: a cycle seen in one snapshot is held and raises when the
/// next snapshot (a later `at`) has it too; it raises once while it stays, and again only after
/// a snapshot without it.
fn starved(ctx: &Ctx, state: &mut WatcherState) -> Vec<Line> {
    let at = ctx.snap.at;
    let mut lines = Vec::new();
    let mut present = BTreeSet::new();
    for cycle in &ctx.snap.cycles {
        let key = format!("cycle:{}", cycle.key);
        if !present.insert(key.clone()) {
            continue;
        }
        let sighting = state
            .cycles_seen
            .entry(key.clone())
            .or_insert(CycleSighting { at, raised: false });
        if sighting.raised || at <= sighting.at {
            // Raised already, or the very snapshot that first held it again.
            sighting.at = sighting.at.max(at);
            continue;
        }
        sighting.at = at;
        sighting.raised = true;
        let mut text = format!("a cycle of waits: {}", cycle.chain.join(" -> "));
        if !cycle.breakers.is_empty() {
            text.push_str(&format!("; to break it: {}", cycle.breakers.join("; ")));
        }
        lines.push(ctx.line(Severity::Alert, key, Target::Project, To::Person, text));
    }
    state.cycles_seen.retain(|key, _| present.contains(key));
    lines.extend(starved_items(ctx, state));
    lines
}

/// Starved lines of the starved watcher: an item that cannot arrive for longer than
/// `starved_minutes`, or needs you for longer than the limit of its run, raises one line and then
/// one each `repeat_minutes` while it holds. A will-arrive item never raises. The line names the
/// live `stuck:` entry of a task on its chain, if there is one.
fn starved_items(ctx: &Ctx, state: &mut WatcherState) -> Vec<Line> {
    let stuck_lines: Vec<stuck::StuckEntry> =
        stuck::entries(ctx.snap, ctx.th.stuck_hold_hours, ctx.now)
            .into_iter()
            .filter(|entry| entry.over)
            .collect();
    let mut lines = Vec::new();
    let mut keys = BTreeSet::new();
    for arrival in &ctx.snap.arrivals {
        let held_for = ctx.now - arrival.since;
        let (limit, verdict) = match arrival.value.as_str() {
            "cannot-arrive" => (minutes(ctx.th.starved_minutes), "cannot arrive"),
            "needs-you" => {
                let run = stuck::item_run(ctx.snap, &arrival.item);
                (
                    stuck::limit_ms(ctx.snap, run.as_deref(), ctx.th.stuck_hold_hours),
                    "needs you",
                )
            }
            _ => continue,
        };
        if held_for <= limit {
            continue;
        }
        let key = format!("starved:{}", arrival.item);
        if !keys.insert(key.clone()) {
            continue;
        }
        // The silence itself is the debounce: the first sighting past the limit raises.
        let state_key = format!("{key}@");
        let due = state.debounce.get(&state_key).is_none_or(|seen| {
            ctx.now - seen.fired_at.unwrap_or(seen.first) >= minutes(ctx.th.repeat_minutes)
        });
        if !due {
            continue;
        }
        state.debounce.insert(
            state_key,
            debounce::Seen {
                first: ctx.now,
                fired_at: Some(ctx.now),
            },
        );
        let mut text = format!(
            "{} {verdict} since {} ago: {}",
            arrival.label,
            duration_text(held_for),
            arrival.reason
        );
        if !arrival.chain.is_empty() {
            text.push_str(&format!("; the chain: {}", arrival.chain.join(" -> ")));
        }
        let holders: Vec<String> = stuck_lines
            .iter()
            .filter(|entry| arrival.tasks.contains(&entry.task))
            .map(|entry| entry.key())
            .collect();
        if !holders.is_empty() {
            text.push_str(&format!("; held by {}", holders.join(", ")));
        }
        lines.push(ctx.line(Severity::Alert, key, Target::Project, To::Person, text));
    }
    let seen: Vec<String> = keys.into_iter().map(|key| format!("{key}@")).collect();
    debounce::sweep(&mut state.debounce, "starved:", &seen);
    // An item no longer starved forgets its last wake once the repeat window is over, so a new
    // episode long after it recovered is not marked "(again)"; inside the window it stays `again`.
    let window = minutes(ctx.th.repeat_minutes);
    state.last_woke.retain(|woke, last| {
        !woke.starts_with("starved:")
            || seen.iter().any(|key| woke.starts_with(key.as_str()))
            || ctx.now - *last < window
    });
    lines
}

fn waiting_too_long(ctx: &Ctx) -> Vec<Line> {
    let long = |since: Timestamp| ctx.now - since >= ctx.th.long_hours as i64 * 3_600_000;
    // A run that owns a live stuck-holder line is spoken for by that watcher.
    let owners: BTreeSet<String> = stuck::entries(ctx.snap, ctx.th.stuck_hold_hours, ctx.now)
        .into_iter()
        .filter(|entry| entry.over)
        .filter_map(|entry| entry.run)
        .collect();
    let mut lines = Vec::new();
    for wait in ctx.snap.waits.iter().filter(|w| {
        w.reason == "environment" && (w.long || long(w.since)) && !owners.contains(&w.run)
    }) {
        let text = format!(
            "run {} has waited on the environment since {}",
            wait.run, wait.since
        );
        lines.push(ctx.line(
            Severity::Alert,
            format!("waiting:{}:{}", wait.reason, wait.run),
            Target::Run(wait.run.clone()),
            To::Person,
            text,
        ));
    }
    for check in ctx.snap.checks_waiting.iter().filter(|c| long(c.since)) {
        let text = format!(
            "check {} for {} has waited in pool {}",
            check.check, check.task, check.pool
        );
        lines.push(ctx.line(
            Severity::Alert,
            format!("waiting:check:{}", check.task),
            Target::Project,
            To::Person,
            text,
        ));
    }
    lines
}

fn stuck_holder(ctx: &Ctx, state: &mut WatcherState) -> Vec<Line> {
    let seen = stuck::entries(ctx.snap, ctx.th.stuck_hold_hours, ctx.now)
        .into_iter()
        .filter(|entry| entry.over)
        .map(|entry| {
            let target = entry.run.clone().map_or(Target::Project, Target::Run);
            (entry.key(), target, To::Person, stuck_text(ctx, &entry))
        })
        .collect();
    debounced(ctx, state, "stuck:", seen)
}

fn overrun_pass(ctx: &Ctx, state: &mut WatcherState) -> Vec<Line> {
    let seen = overrun::entries(ctx.snap, ctx.th, ctx.now)
        .into_iter()
        .map(|entry| (entry.key, Target::Run(entry.run), To::Healer, entry.text))
        .collect();
    // The keys are used as they are written: `normalize_key` would fold the run ids together.
    debounced(ctx, state, "overrun:", seen)
}

/// The text of a stuck-holder line: who holds what, since when, the limit and its source, and who
/// waits; a hold past its `max_hold` adds "over max_hold <n>".
fn stuck_text(ctx: &Ctx, entry: &stuck::StuckEntry) -> String {
    let held = match &entry.held {
        stuck::Held::Area { tag, .. } => format!("area {tag}"),
        stuck::Held::Pool { pool, .. } => format!("pool {pool}"),
    };
    let mut text = format!(
        "{} on {} is {} since {} ago and holds {held}; {} wait; limit {}",
        entry.task,
        entry.lane,
        entry.kind.text(),
        duration_text(ctx.now - entry.stuck_since),
        entry.held.waiters().join(", "),
        entry.limit.text(),
    );
    if let stuck::Held::Pool { pool, holder, .. } = &entry.held
        && let Some(too_long) = ctx
            .snap
            .holds_too_long
            .iter()
            .find(|hold| &hold.pool == pool && &hold.holder == holder)
    {
        text.push_str(&format!("; over max_hold {}", duration_text(too_long.held)));
    }
    text
}

/// Turns lines into alert lines: assigns `seq` and marks a repeat of a key that already woke
/// within `repeat_minutes` as `again`; only a wake that is not `again` restarts the window.
pub fn finalize(
    lines: Vec<Line>,
    state: &mut WatcherState,
    th: &Thresholds,
    now: Timestamp,
) -> Vec<AlertLine> {
    lines
        .into_iter()
        .map(|line| {
            let woke_key = format!("{}@{}", line.key, line.target.id());
            let previous = state.last_woke.get(&woke_key).copied();
            let again = previous.is_some_and(|last| now - last < minutes(th.repeat_minutes));
            let mut text = line.text;
            // A starved alert delivered again after its window is marked as a repeat.
            if previous.is_some() && !again && line.key.starts_with("starved:") {
                text.push_str(" (again)");
            }
            if !again {
                state.last_woke.insert(woke_key, now);
            }
            state.seq += 1;
            AlertLine {
                schema: ALERT_SCHEMA.into(),
                seq: state.seq,
                at: line.at,
                watcher: line.watcher,
                kind: line.kind,
                key: line.key,
                target: line.target,
                severity: line.severity,
                to: line.to,
                text,
                late: line.late,
                again,
                notified: false,
            }
        })
        .collect()
}

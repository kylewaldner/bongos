//! The dispatch plan: which lane runs to start on one pass. Pure: every input, including the
//! age of every record in minutes, is passed in.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::Switches;

/// The class of a unit of work in the fair order: lower classes go first.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum WorkClass {
    Fix = 0,
    Finish = 1,
    #[default]
    Step = 2,
}

impl WorkClass {
    fn from_rank(rank: u8) -> Self {
        match rank {
            0 => WorkClass::Fix,
            1 => WorkClass::Finish,
            _ => WorkClass::Step,
        }
    }

    /// The class after rising one class for every `aging_minutes` waited since `since`, never
    /// above `Fix`. A missing `since`, or an `aging_minutes` of 0, means no rise.
    pub fn effective(self, since: Option<u64>, now: u64, aging_minutes: u32) -> Self {
        let (Some(since), true) = (since, aging_minutes > 0) else {
            return self;
        };
        let waited = now.saturating_sub(since) / 60;
        let rise = waited / aging_minutes as u64;
        WorkClass::from_rank((self as u8).saturating_sub(rise.min(u8::MAX as u64) as u8))
    }
}

/// The order the fair plan follows, as a person reads it.
pub fn fair_rule(aging_minutes: u32) -> String {
    format!(
        "fixes, then finishes and release checks, then steps; oldest first; one class up per {aging_minutes} minutes waited"
    )
}

/// One unit of work the picker assigned to a kind.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkItem {
    /// Halted, or claimed elsewhere: never counted as ready.
    pub halted: bool,
    /// Released with all its work finished, waiting to merge: never counted as ready.
    pub done: bool,
    /// The fix item id, firing id or task id.
    pub id: String,
    pub class: WorkClass,
    /// Unix seconds the work was first seen waiting.
    pub since: Option<u64>,
    /// A free fix that names no area and no path, under `queues.fix_scope`: while it is younger
    /// than the aging time the fair walk puts it behind the other units of its class.
    pub unplaced: bool,
}

impl WorkItem {
    /// Whether a lane run could take it.
    pub fn ready(&self) -> bool {
        !self.halted && !self.done
    }
}

/// A lane ref of a kind's slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaneRef {
    pub slot: u32,
    pub holds_task: bool,
}

/// One hosted kind, in table order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KindInput {
    pub name: String,
    pub cap: u32,
    /// The tasks and queue items the picker's explain assigns to this kind.
    pub explain: Vec<WorkItem>,
    pub lanes: Vec<LaneRef>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    Queued,
    Waiting,
    InProgress,
    Completed,
}

/// How a completed run ended, as far as the plan cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RunEnd {
    /// Not completed, or ended another way (cancelled, skipped): neither a failure nor a success.
    #[default]
    Other,
    Success,
    /// `failure`, `startup_failure` or `timed_out`.
    Failed,
}

/// A workflow run as the provider lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedRun {
    /// `bongos <kind>-<slot>`.
    pub name: String,
    pub state: RunState,
    pub age_minutes: u32,
    pub has_job: bool,
    pub end: RunEnd,
    /// The run's job claimed a task (a pass saw a task claim naming it).
    pub claimed: bool,
}

/// A start recorded in a recent pass record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentStart {
    pub kind: String,
    pub slot: u32,
    pub age_minutes: u32,
}

/// An unclaimed firing record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Firing {
    pub id: String,
    /// The hosted kind the firing runs in; none for the trigger kind.
    pub kind: Option<String>,
}

impl Firing {
    /// A firing of the trigger kind.
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            kind: None,
        }
    }

    /// The kind the firing runs in: its own, else `trigger_kind`.
    pub fn kind_or<'a>(&'a self, trigger_kind: &'a str) -> &'a str {
        self.kind.as_deref().unwrap_or(trigger_kind)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VerifyState {
    Passed,
    #[default]
    NotPassed,
}

/// A recorded pause.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PauseInput {
    /// Minutes until the pause is over (0 or less: over).
    pub ends_in_minutes: i64,
    /// Minutes since the pass first saw this pause.
    pub first_seen_age_minutes: u32,
    /// Whether the pause names the reset time of a usage limit. The maximum pause age applies
    /// only to a pause without one (a guessed default pause); a stated reset holds until then.
    pub stated_reset: bool,
    /// Whether the pause came from a refused agent token (a logged-out agent), not a usage limit.
    pub agent_logged_out: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanInput {
    pub kinds: Vec<KindInput>,
    pub runs: Vec<ListedRun>,
    pub recent_starts: Vec<RecentStart>,
    pub firings: Vec<Firing>,
    pub total_cap: u32,
    pub trigger_kind: Option<String>,
    pub switches: Switches,
    pub start_grace_minutes: u32,
    pub queued_grace_minutes: u32,
    pub max_pause_minutes: u32,
    pub verify: VerifyState,
    pub pause: Option<PauseInput>,
    pub report_only: bool,
    /// Fan-out demands, ordered oldest first by the caller.
    pub fans: Vec<FanDemand>,
    /// Fan jobs running now.
    pub fan_live: u32,
    /// The cap on fan jobs.
    pub fan_cap: u32,
    /// The fair plan's inputs; `None` plans as before.
    pub fair: Option<FairInput>,
    /// A kind whose last this many completed runs in a row failed before any claim is held
    /// (0: never).
    pub max_failed_starts: u32,
    /// Minutes after a held kind's newest failed run when it gets one probe start.
    pub hold_cool_down_minutes: u32,
    /// Held kinds whose release or definitions changed since their newest failed run.
    pub changed_kinds: Vec<String>,
}

/// Minutes a held kind waits after its newest failed run before its one probe start.
pub const HOLD_COOL_DOWN_MINUTES: u32 = 360;

/// The inputs of the fair plan: one ordered walk of every ready unit within a split budget.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FairInput {
    /// Unix seconds of this pass.
    pub now: u64,
    /// A unit rises one class for every this many minutes waited (0: never rises).
    pub aging_minutes: u32,
    /// The part of the budget lane jobs may use. With `fan_room` it replaces `total_cap`.
    pub lanes_room: u32,
    /// The part of the budget only fan jobs use.
    pub fan_room: u32,
    /// (kind, slots) kept of `lanes_room` for a kind with ready work and nothing live. A kind
    /// not named keeps one slot, as the plan without `fair` does.
    pub minimums: Vec<(String, u32)>,
}

/// A request for `wanted` fan jobs: started whole or not at all, or in part under the fair plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FanDemand {
    pub id: String,
    pub wanted: u32,
    pub label: String,
    pub class: WorkClass,
    /// Unix seconds the request was made.
    pub since: Option<u64>,
}

/// The unit that won a lane start of the fair plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pick {
    pub kind: String,
    pub slot: u32,
    /// The work item id, or the firing id of a trigger kind start.
    pub id: String,
}

/// Why a unit of the fair plan was left unstarted (or a fan only started in part).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitReason {
    /// Every slot of its kind is taken.
    KindCapFull,
    /// The fan-out cap is reached.
    FanOutFull,
    /// No room is left of the lanes' part of the budget.
    LanesRoomFull,
    /// The room left is kept for the minimums of other kinds.
    KeptForMinimums,
    /// The fan room and the lanes' room left over are used.
    FanRoomFull,
    /// Its kind is held ([`Plan::kind_holds`]).
    KindHeld,
}

/// A unit of the fair plan left unstarted, in walk order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wait {
    pub id: String,
    /// The lane kind, or `None` for a fan demand.
    pub kind: Option<String>,
    pub reason: WaitReason,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Start {
    pub kind: String,
    pub slot: u32,
}

/// A queued run with no job for too long.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ghost {
    pub kind: String,
    pub slot: u32,
    pub run_name: String,
}

/// Why one kind is held while the others are still dispatched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KindHoldReason {
    /// Its last runs in a row failed before their job claimed any work.
    FailedBeforeClaim,
    /// The provider refused the dispatcher's start of its run for authentication.
    AuthRefused,
}

/// A kind held by its own runs' failures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KindHold {
    pub kind: String,
    /// The failed runs in a row that held it (0 for an authentication refusal).
    #[serde(default)]
    pub failed: u32,
    pub reason: KindHoldReason,
    /// Minutes since the newest failed run that held it.
    #[serde(default)]
    pub newest_failed_age_minutes: u32,
    /// One probe start of this kind is allowed this pass.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub probe: bool,
}

impl KindHold {
    /// The hold as a person reads it.
    pub fn text(&self) -> String {
        match self.reason {
            KindHoldReason::FailedBeforeClaim => format!(
                "kind {} is held: its last {} runs failed before claiming any work; a run that succeeds or claims work clears it; one probe run starts after the cool-down or when the release or definitions change",
                self.kind, self.failed
            ),
            KindHoldReason::AuthRefused => format!(
                "kind {}: the provider refused to start its run (authentication); check the dispatcher's token",
                self.kind
            ),
        }
    }
}

/// The kinds held by failures before a claim: each kind whose completed runs, newest first, start
/// with at least `max_failed_starts` failed runs that claimed nothing. A success or a claimed run
/// ends the count; a run that ended another way (cancelled) is passed over.
pub fn failing_kinds(input: &PlanInput) -> Vec<KindHold> {
    if input.max_failed_starts == 0 {
        return Vec::new();
    }
    let mut holds = Vec::new();
    for kind in &input.kinds {
        let mut runs: Vec<&ListedRun> = input
            .runs
            .iter()
            .filter(|run| run.state == RunState::Completed)
            .filter(|run| {
                parse_run_name(&run.name, &input.kinds).is_some_and(|(k, _)| k == kind.name)
            })
            .collect();
        runs.sort_by_key(|run| run.age_minutes);
        let mut failed = 0u32;
        let mut newest_failed = 0u32;
        for run in runs {
            if run.claimed || run.end == RunEnd::Success {
                break;
            }
            if run.end == RunEnd::Failed {
                if failed == 0 {
                    newest_failed = run.age_minutes;
                }
                failed += 1;
            }
        }
        if failed >= input.max_failed_starts {
            holds.push(KindHold {
                kind: kind.name.clone(),
                failed,
                reason: KindHoldReason::FailedBeforeClaim,
                newest_failed_age_minutes: newest_failed,
                probe: false,
            });
        }
    }
    holds
}

/// Why a pass starts nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    DispatchOff,
    VerifyNotPassed,
    Paused { until_minutes: i64 },
    ReportOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Plan {
    pub starts: Vec<Start>,
    pub ghosts: Vec<Ghost>,
    pub held: Option<Hold>,
    /// The firings consumed by a start.
    pub fired: Vec<Firing>,
    /// Ids of the fan demands started this pass. Under the fair plan a demand may start in
    /// part; `fan_counts` has how many indexes each takes.
    pub fan_starts: Vec<String>,
    /// (demand id, name of the cap that blocked it: "fan-out" or "total"). Under the fair plan,
    /// only the demands that start nothing.
    pub fan_waits: Vec<(String, String)>,
    /// Fair plan only: (demand id, indexes it takes this pass), in the order of `fan_starts`.
    pub fan_counts: Vec<(String, u32)>,
    /// Fair plan only: the unit that won each lane start, in the order of `starts`. Fans are
    /// not picks: their part is in `fan_counts`.
    pub picks: Vec<Pick>,
    /// Fair plan only: every unit left unstarted, and every fan started only in part; lane
    /// units in walk order, then fans in walk order. Work an idle job of its kind will take is
    /// not a wait.
    pub waits: Vec<Wait>,
    /// The kinds held by their own runs' failures: none of their work is started.
    pub kind_holds: Vec<KindHold>,
}

impl Plan {
    /// Whether `kind` is held by its own runs' failures.
    pub fn kind_held(&self, kind: &str) -> bool {
        self.kind_holds.iter().any(|hold| hold.kind == kind)
    }
}

/// The workflow file a kind's lane is started from.
pub fn workflow_file(kind: &str) -> String {
    format!("bongos-lane-{kind}.yml")
}

fn parse_run_name<'a>(name: &str, kinds: &'a [KindInput]) -> Option<(&'a str, u32)> {
    let rest = name.strip_prefix("bongos ")?;
    let (kind, slot) = rest.rsplit_once('-')?;
    let slot: u32 = slot.parse().ok()?;
    let kind = kinds.iter().find(|k| k.name == kind)?;
    Some((kind.name.as_str(), slot))
}

fn hold(input: &PlanInput) -> Option<Hold> {
    if !input.switches.dispatch {
        return Some(Hold::DispatchOff);
    }
    if input.verify != VerifyState::Passed {
        return Some(Hold::VerifyNotPassed);
    }
    if let Some(pause) = input.pause
        && pause.ends_in_minutes > 0
        && (pause.stated_reset || pause.first_seen_age_minutes <= input.max_pause_minutes)
    {
        return Some(Hold::Paused {
            until_minutes: pause.ends_in_minutes,
        });
    }
    if input.report_only {
        return Some(Hold::ReportOnly);
    }
    None
}

/// Plans the starts of one pass.
pub fn plan(input: &PlanInput) -> Plan {
    let mut out = Plan::default();
    // Occupied (kind, slot) pairs: live and pending jobs.
    let mut occupied: BTreeSet<(String, u32)> = BTreeSet::new();
    let mut listed: BTreeSet<(String, u32)> = BTreeSet::new();
    for run in &input.runs {
        let Some((kind, slot)) = parse_run_name(&run.name, &input.kinds) else {
            continue;
        };
        if run.state == RunState::Completed {
            continue;
        }
        listed.insert((kind.to_string(), slot));
        let ghost = run.state == RunState::Queued
            && !run.has_job
            && run.age_minutes > input.queued_grace_minutes;
        if ghost {
            out.ghosts.push(Ghost {
                kind: kind.to_string(),
                slot,
                run_name: run.name.clone(),
            });
        } else {
            occupied.insert((kind.to_string(), slot));
        }
    }
    for start in &input.recent_starts {
        if start.age_minutes > input.start_grace_minutes
            || listed.contains(&(start.kind.clone(), start.slot))
            || !input.kinds.iter().any(|k| k.name == start.kind)
        {
            continue;
        }
        occupied.insert((start.kind.clone(), start.slot));
    }

    out.kind_holds = failing_kinds(input);
    // A held kind with nothing live gets one probe start once its cool-down is over, or when its
    // release or definitions changed since its newest failure.
    for hold in &mut out.kind_holds {
        hold.probe = hold.reason == KindHoldReason::FailedBeforeClaim
            && (hold.newest_failed_age_minutes >= input.hold_cool_down_minutes
                || input.changed_kinds.contains(&hold.kind))
            && !occupied.iter().any(|(k, _)| *k == hold.kind);
    }
    let mut probe_left: BTreeSet<String> = out
        .kind_holds
        .iter()
        .filter(|hold| hold.probe)
        .map(|hold| hold.kind.clone())
        .collect();
    out.held = hold(input);
    if out.held.is_some() {
        return out;
    }
    if let Some(fair) = &input.fair {
        plan_fair(input, fair, occupied, probe_left, &mut out);
        return out;
    }

    let jobs_of = |occupied: &BTreeSet<(String, u32)>, kind: &str| {
        occupied.iter().filter(|(k, _)| k == kind).count() as u32
    };
    let lowest_free = |occupied: &BTreeSet<(String, u32)>, kind: &KindInput| {
        (1..=kind.cap).find(|slot| !occupied.contains(&(kind.name.clone(), *slot)))
    };

    // Fan demands are served first, oldest first, all or nothing each.
    let mut fan_jobs = input.fan_live;
    for demand in &input.fans {
        if demand.wanted == 0 {
            continue;
        }
        if fan_jobs + demand.wanted > input.fan_cap {
            out.fan_waits
                .push((demand.id.clone(), "fan-out".to_string()));
        } else if occupied.len() as u32 + fan_jobs + demand.wanted > input.total_cap {
            out.fan_waits.push((demand.id.clone(), "total".to_string()));
        } else {
            fan_jobs += demand.wanted;
            out.fan_starts.push(demand.id.clone());
        }
    }

    // A pending firing takes one slot of the trigger kind first.
    if let (Some(trigger), Some(firing)) = (&input.trigger_kind, input.firings.first())
        && let Some(kind) = input
            .kinds
            .iter()
            .find(|k| k.name == firing.kind_or(trigger))
        && (!out.kind_held(&kind.name) || probe_left.contains(&kind.name))
        && occupied.len() + (fan_jobs as usize) < input.total_cap as usize
        && let Some(slot) = lowest_free(&occupied, kind)
    {
        probe_left.remove(&kind.name);
        occupied.insert((kind.name.clone(), slot));
        out.starts.push(Start {
            kind: kind.name.clone(),
            slot,
        });
        out.fired.push(firing.clone());
    }

    let ready_of = |kind: &KindInput| kind.explain.iter().filter(|w| w.ready()).count() as u32;
    // Kinds with ready work and nothing live keep one slot of the total.
    let needs_reserve: Vec<bool> = input
        .kinds
        .iter()
        .map(|k| {
            ready_of(k) > 0
                && jobs_of(&occupied, &k.name) == 0
                && k.cap > 0
                && !out.kind_held(&k.name)
        })
        .collect();

    for (index, kind) in input.kinds.iter().enumerate() {
        let probing = probe_left.contains(&kind.name);
        if out.kind_held(&kind.name) && !probing {
            continue;
        }
        let ready = ready_of(kind);
        let idle = occupied
            .iter()
            .filter(|(k, _)| k == &kind.name)
            .filter(|(_, slot)| {
                !kind
                    .lanes
                    .iter()
                    .any(|lane| lane.slot == *slot && lane.holds_task)
            })
            .count() as u32;
        let want = ready.saturating_sub(idle);
        let reserved_for_later = needs_reserve[index + 1..].iter().filter(|r| **r).count() as u32;
        let total_room = input
            .total_cap
            .saturating_sub(occupied.len() as u32)
            .saturating_sub(fan_jobs)
            .saturating_sub(reserved_for_later);
        let mut start = want.min(total_room);
        if probing {
            start = start.min(1);
        }
        while start > 0 {
            let Some(slot) = lowest_free(&occupied, kind) else {
                break;
            };
            occupied.insert((kind.name.clone(), slot));
            out.starts.push(Start {
                kind: kind.name.clone(),
                slot,
            });
            start -= 1;
        }
    }
    out
}

/// One unit of the fair walk.
enum Unit<'a> {
    /// A ready work item of `kinds[kind]`, or the pending firing of the trigger kind.
    Lane {
        kind: usize,
        id: &'a str,
        firing: Option<&'a Firing>,
    },
    /// `fans[demand]`.
    Fan { demand: usize },
}

/// The walk key of a unit: (effective class, tier, since, id). A missing `since` counts as now.
/// The tier is 1 for an `unplaced` fix that has waited less than `aging_minutes`, else 0.
fn fair_key<'a>(
    fair: &FairInput,
    class: WorkClass,
    unplaced: bool,
    since: Option<u64>,
    id: &'a str,
) -> (WorkClass, u8, u64, &'a str) {
    let waited = fair.now.saturating_sub(since.unwrap_or(fair.now)) / 60;
    let tier =
        u8::from(unplaced && class == WorkClass::Fix && waited < u64::from(fair.aging_minutes));
    (
        class.effective(since, fair.now, fair.aging_minutes),
        tier,
        since.unwrap_or(fair.now),
        id,
    )
}

/// The fair plan: one walk of every ready unit in `(effective class, tier, since, id)` order within
/// the budget `lanes_room + fan_room` (which replaces `total_cap`). Room is the budget less
/// what is live, never below 0, and the plan never cancels anything.
fn plan_fair(
    input: &PlanInput,
    fair: &FairInput,
    mut occupied: BTreeSet<(String, u32)>,
    mut probe_left: BTreeSet<String>,
    out: &mut Plan,
) {
    let mut units: Vec<((WorkClass, u8, u64, &str), Unit)> = Vec::new();
    // The first pending firing is a finish of the trigger kind, as the plan without `fair`
    // starts one firing a pass.
    if let (Some(trigger), Some(firing)) = (&input.trigger_kind, input.firings.first())
        && let Some(index) = input
            .kinds
            .iter()
            .position(|k| k.name == firing.kind_or(trigger))
    {
        units.push((
            fair_key(fair, WorkClass::Finish, false, None, &firing.id),
            Unit::Lane {
                kind: index,
                id: &firing.id,
                firing: Some(firing),
            },
        ));
    }
    for (index, kind) in input.kinds.iter().enumerate() {
        for item in kind.explain.iter().filter(|w| w.ready()) {
            units.push((
                fair_key(fair, item.class, item.unplaced, item.since, &item.id),
                Unit::Lane {
                    kind: index,
                    id: &item.id,
                    firing: None,
                },
            ));
        }
    }
    for (index, demand) in input.fans.iter().enumerate() {
        if demand.wanted > 0 {
            units.push((
                fair_key(fair, demand.class, false, demand.since, &demand.id),
                Unit::Fan { demand: index },
            ));
        }
    }
    // Stable: equal keys keep table order, lanes before fans.
    units.sort_by(|a, b| a.0.cmp(&b.0));

    let jobs_of = |occupied: &BTreeSet<(String, u32)>, kind: &str| {
        occupied.iter().filter(|(k, _)| k == kind).count() as u32
    };
    let lanes_live = occupied.len() as u32;
    let budget = fair.lanes_room.saturating_add(fair.fan_room);
    let mut total_free = budget
        .saturating_sub(lanes_live)
        .saturating_sub(input.fan_live);
    // Fan jobs beyond the fan room run in the lanes' room.
    let mut lane_free = fair
        .lanes_room
        .saturating_sub(lanes_live)
        .saturating_sub(input.fan_live.saturating_sub(fair.fan_room));
    let mut fan_free = fair.fan_room.saturating_sub(input.fan_live);

    // Live jobs not holding a task take a ready item of their kind themselves.
    let mut idle: Vec<u32> = input
        .kinds
        .iter()
        .map(|kind| {
            occupied
                .iter()
                .filter(|(k, slot)| {
                    k == &kind.name
                        && !kind
                            .lanes
                            .iter()
                            .any(|lane| lane.slot == *slot && lane.holds_task)
                })
                .count() as u32
        })
        .collect();
    // Slots kept for each kind with ready work and nothing live, used up by its own starts.
    let mut reserve: Vec<u32> = input
        .kinds
        .iter()
        .map(|kind| {
            let ready = kind.explain.iter().filter(|w| w.ready()).count() as u32;
            if ready == 0
                || kind.cap == 0
                || jobs_of(&occupied, &kind.name) > 0
                || out.kind_held(&kind.name)
            {
                return 0;
            }
            let minimum = fair
                .minimums
                .iter()
                .find(|(name, _)| name == &kind.name)
                .map_or(1, |(_, slots)| *slots);
            minimum.min(kind.cap).min(ready)
        })
        .collect();

    let mut lanes_closed = false;
    let mut fan_jobs = input.fan_live;
    let mut fan_taken = vec![0u32; input.fans.len()];
    let mut fan_order: Vec<usize> = Vec::new();
    for (_, unit) in &units {
        match unit {
            Unit::Lane {
                kind: index,
                id,
                firing,
            } => {
                let kind = &input.kinds[*index];
                let held = out.kind_held(&kind.name) && !probe_left.contains(&kind.name);
                let mut wait = |reason| {
                    out.waits.push(Wait {
                        id: id.to_string(),
                        kind: Some(kind.name.clone()),
                        reason,
                    })
                };
                if firing.is_none() && idle[*index] > 0 {
                    idle[*index] -= 1;
                    continue;
                }
                if held {
                    wait(WaitReason::KindHeld);
                    continue;
                }
                let free_slot =
                    (1..=kind.cap).find(|slot| !occupied.contains(&(kind.name.clone(), *slot)));
                let Some(slot) = free_slot.filter(|_| jobs_of(&occupied, &kind.name) < kind.cap)
                else {
                    wait(WaitReason::KindCapFull);
                    continue;
                };
                let room = lane_free.min(total_free);
                if lanes_closed || room == 0 {
                    lanes_closed = true;
                    wait(WaitReason::LanesRoomFull);
                    continue;
                }
                // A unit drawing on its own kind's minimum starts in any room; others leave
                // the slots kept for the minimums of the other kinds.
                let kept: u32 = reserve
                    .iter()
                    .enumerate()
                    .filter(|(other, _)| other != index)
                    .map(|(_, slots)| *slots)
                    .sum();
                if reserve[*index] == 0 && room <= kept {
                    wait(WaitReason::KeptForMinimums);
                    continue;
                }
                probe_left.remove(&kind.name);
                occupied.insert((kind.name.clone(), slot));
                lane_free -= 1;
                total_free -= 1;
                reserve[*index] = reserve[*index].saturating_sub(1);
                out.starts.push(Start {
                    kind: kind.name.clone(),
                    slot,
                });
                out.picks.push(Pick {
                    kind: kind.name.clone(),
                    slot,
                    id: id.to_string(),
                });
                if let Some(firing) = firing {
                    out.fired.push((*firing).clone());
                }
            }
            Unit::Fan { demand: index } => {
                fan_order.push(*index);
                let take = input.fans[*index]
                    .wanted
                    .min(input.fan_cap.saturating_sub(fan_jobs))
                    .min(fan_free.min(total_free));
                fan_taken[*index] += take;
                fan_jobs += take;
                fan_free -= take;
                total_free -= take;
            }
        }
    }

    // Then the lanes' room left after every lane unit was served, in the same order.
    let kept: u32 = reserve.iter().sum();
    let mut left = lane_free.min(total_free).saturating_sub(kept);
    for index in &fan_order {
        let take = (input.fans[*index].wanted - fan_taken[*index])
            .min(input.fan_cap.saturating_sub(fan_jobs))
            .min(left);
        fan_taken[*index] += take;
        fan_jobs += take;
        left -= take;
    }

    for index in &fan_order {
        let demand = &input.fans[*index];
        let taken = fan_taken[*index];
        if taken > 0 {
            out.fan_starts.push(demand.id.clone());
            out.fan_counts.push((demand.id.clone(), taken));
        }
        if taken < demand.wanted {
            let full = fan_jobs >= input.fan_cap;
            out.waits.push(Wait {
                id: demand.id.clone(),
                kind: None,
                reason: if full {
                    WaitReason::FanOutFull
                } else {
                    WaitReason::FanRoomFull
                },
            });
            if taken == 0 {
                let cap = if full { "fan-out" } else { "total" };
                out.fan_waits.push((demand.id.clone(), cap.to_string()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(name: &str, cap: u32, ready: usize) -> KindInput {
        KindInput {
            name: name.into(),
            cap,
            explain: vec![WorkItem::default(); ready],
            lanes: Vec::new(),
        }
    }

    fn input(kinds: Vec<KindInput>) -> PlanInput {
        PlanInput {
            kinds,
            runs: Vec::new(),
            recent_starts: Vec::new(),
            firings: Vec::new(),
            total_cap: 16,
            trigger_kind: None,
            switches: Switches {
                dispatch: true,
                ..Switches::default()
            },
            start_grace_minutes: 10,
            queued_grace_minutes: 30,
            max_pause_minutes: 360,
            verify: VerifyState::Passed,
            pause: None,
            report_only: false,
            fans: Vec::new(),
            fan_live: 0,
            fan_cap: 0,
            fair: None,
            max_failed_starts: 3,
            hold_cool_down_minutes: HOLD_COOL_DOWN_MINUTES,
            changed_kinds: Vec::new(),
        }
    }

    fn demand(id: &str, wanted: u32) -> FanDemand {
        FanDemand {
            id: id.into(),
            wanted,
            label: id.into(),
            class: WorkClass::Step,
            since: None,
        }
    }

    fn wait(id: &str, cap: &str) -> (String, String) {
        (id.to_string(), cap.to_string())
    }

    fn run(name: &str, state: RunState, age: u32, has_job: bool) -> ListedRun {
        ListedRun {
            name: name.into(),
            state,
            age_minutes: age,
            has_job,
            end: RunEnd::Other,
            claimed: false,
        }
    }

    fn ended(name: &str, age: u32, end: RunEnd, claimed: bool) -> ListedRun {
        ListedRun {
            end,
            claimed,
            ..run(name, RunState::Completed, age, true)
        }
    }

    fn failed_runs(kind: &str, count: u32) -> Vec<ListedRun> {
        (1..=count)
            .map(|n| ended(&format!("bongos {kind}-1"), n * 10, RunEnd::Failed, false))
            .collect()
    }

    #[test]
    fn dispatch_a_kind_whose_runs_fail_before_a_claim_is_held_and_others_still_start() {
        let mut i = input(vec![kind("feature", 2, 2), kind("fix", 1, 1)]);
        i.runs = failed_runs("feature", 3);
        let p = plan(&i);
        assert_eq!(
            p.kind_holds,
            vec![KindHold {
                kind: "feature".into(),
                failed: 3,
                reason: KindHoldReason::FailedBeforeClaim,
                newest_failed_age_minutes: 10,
                probe: false,
            }]
        );
        assert_eq!(starts(&p), vec![pair("fix", 1)]);
        assert!(p.kind_holds[0].text().contains("feature is held"));
        // Under the fair plan too, with the held kind's units waiting on the hold.
        i.kinds = vec![
            fair_kind("feature", 2, vec![item("f-1", WorkClass::Fix, 50)]),
            fair_kind("fix", 1, vec![item("x-1", WorkClass::Step, 1)]),
        ];
        i.fair = Some(fair(4, 0));
        let p = plan(&i);
        assert_eq!(pick_ids(&p), vec!["x-1"]);
        assert_eq!(
            p.waits,
            vec![fair_wait("f-1", Some("feature"), WaitReason::KindHeld)]
        );
    }

    /// Three failed runs of `kind`, the newest `newest` minutes old.
    fn failed_since(kind: &str, newest: u32) -> Vec<ListedRun> {
        (0..3)
            .map(|n| {
                ended(
                    &format!("bongos {kind}-1"),
                    newest + n * 10,
                    RunEnd::Failed,
                    false,
                )
            })
            .collect()
    }

    fn probe_input() -> PlanInput {
        let mut i = input(vec![kind("feature", 2, 2), kind("fix", 1, 1)]);
        i.runs = failed_since("feature", 420);
        i
    }

    #[test]
    fn dispatch_a_held_kind_gets_one_probe_start_after_the_cool_down() {
        let p = plan(&probe_input());
        assert_eq!(starts(&p), vec![pair("feature", 1), pair("fix", 1)]);
        assert!(p.kind_holds[0].probe);
        assert!(p.kind_held("feature"));
    }

    #[test]
    fn dispatch_a_held_kind_inside_the_cool_down_starts_nothing() {
        let mut i = probe_input();
        i.runs = failed_since("feature", 120);
        let p = plan(&i);
        assert_eq!(starts(&p), vec![pair("fix", 1)]);
        assert!(!p.kind_holds[0].probe);
    }

    #[test]
    fn dispatch_a_held_kind_with_a_live_run_is_not_probed() {
        let mut i = probe_input();
        i.runs
            .push(run("bongos feature-2", RunState::InProgress, 5, true));
        assert!(!starts(&plan(&i)).iter().any(|(k, _)| k == "feature"));
    }

    #[test]
    fn dispatch_a_held_kind_whose_release_changed_is_probed_once() {
        let mut i = probe_input();
        i.runs = failed_since("feature", 20);
        assert_eq!(starts(&plan(&i)), vec![pair("fix", 1)]);
        i.changed_kinds = vec!["feature".into()];
        assert_eq!(starts(&plan(&i)), vec![pair("feature", 1), pair("fix", 1)]);
    }

    #[test]
    fn dispatch_the_fair_plan_picks_one_probe_of_a_held_kind() {
        let mut i = probe_input();
        i.kinds = vec![
            fair_kind(
                "feature",
                2,
                vec![
                    item("f-1", WorkClass::Fix, 50),
                    item("f-2", WorkClass::Fix, 40),
                ],
            ),
            fair_kind("fix", 1, vec![item("x-1", WorkClass::Step, 1)]),
        ];
        i.fair = Some(fair(4, 0));
        let p = plan(&i);
        assert_eq!(pick_ids(&p), vec!["f-1", "x-1"]);
        assert_eq!(
            p.waits,
            vec![fair_wait("f-2", Some("feature"), WaitReason::KindHeld)]
        );
    }

    #[test]
    fn dispatch_fewer_failures_than_the_setting_hold_nothing() {
        let mut i = input(vec![kind("feature", 2, 1)]);
        i.runs = failed_runs("feature", 2);
        let p = plan(&i);
        assert!(p.kind_holds.is_empty());
        assert_eq!(starts(&p), vec![pair("feature", 1)]);
    }

    #[test]
    fn dispatch_a_success_newer_than_the_failures_clears_the_hold() {
        let mut i = input(vec![kind("feature", 1, 1)]);
        i.runs = failed_runs("feature", 3);
        i.runs
            .push(ended("bongos feature-1", 5, RunEnd::Success, false));
        let p = plan(&i);
        assert!(p.kind_holds.is_empty());
        assert_eq!(starts(&p), vec![pair("feature", 1)]);
        // A success older than the failures does not.
        i.runs.last_mut().unwrap().age_minutes = 99;
        assert_eq!(plan(&i).kind_holds.len(), 1);
    }

    #[test]
    fn dispatch_failed_runs_that_claimed_work_hold_nothing() {
        let mut i = input(vec![kind("feature", 1, 1)]);
        i.runs = failed_runs("feature", 3);
        for run in &mut i.runs {
            run.claimed = true;
        }
        let p = plan(&i);
        assert!(p.kind_holds.is_empty());
        assert_eq!(starts(&p), vec![pair("feature", 1)]);
        // A claimed failure newest of all ends the count.
        i.runs = failed_runs("feature", 3);
        i.runs
            .push(ended("bongos feature-1", 5, RunEnd::Failed, true));
        assert!(plan(&i).kind_holds.is_empty());
    }

    #[test]
    fn dispatch_cancelled_runs_are_not_failures() {
        let mut i = input(vec![kind("feature", 1, 1)]);
        i.runs = vec![
            ended("bongos feature-1", 5, RunEnd::Other, false),
            ended("bongos feature-1", 6, RunEnd::Other, false),
            ended("bongos feature-1", 7, RunEnd::Other, false),
        ];
        assert!(plan(&i).kind_holds.is_empty());
        // Passed over, not counted, between failures.
        i.runs.extend(failed_runs("feature", 3));
        assert_eq!(plan(&i).kind_holds.len(), 1);
    }

    fn starts(plan: &Plan) -> Vec<(String, u32)> {
        plan.starts
            .iter()
            .map(|s| (s.kind.clone(), s.slot))
            .collect()
    }

    fn pair(kind: &str, slot: u32) -> (String, u32) {
        (kind.to_string(), slot)
    }

    #[test]
    fn dispatch_fan_demand_that_fits_starts_whole() {
        let mut i = input(Vec::new());
        i.fan_cap = 8;
        i.fans = vec![demand("a", 4)];
        let p = plan(&i);
        assert_eq!(p.fan_starts, vec!["a".to_string()]);
        assert!(p.fan_waits.is_empty());
    }

    #[test]
    fn dispatch_fan_demand_over_fan_cap_starts_none_and_names_fan_out() {
        let mut i = input(Vec::new());
        i.fan_cap = 4;
        i.fan_live = 1;
        i.fans = vec![demand("a", 4)];
        let p = plan(&i);
        assert!(p.fan_starts.is_empty());
        assert_eq!(p.fan_waits, vec![wait("a", "fan-out")]);
    }

    #[test]
    fn dispatch_fan_demand_over_total_names_total_and_counts_lane_slots() {
        let mut i = input(Vec::new());
        i.kinds = vec![kind("feature", 3, 0)];
        i.runs = vec![
            run("bongos feature-1", RunState::InProgress, 5, true),
            run("bongos feature-2", RunState::InProgress, 5, true),
        ];
        i.total_cap = 5;
        i.fan_cap = 8;
        i.fans = vec![demand("a", 4)];
        let p = plan(&i);
        assert!(p.fan_starts.is_empty());
        assert_eq!(p.fan_waits, vec![wait("a", "total")]);
    }

    #[test]
    fn dispatch_fan_retry_of_one_fits_where_the_whole_did_not() {
        let mut i = input(Vec::new());
        i.fan_cap = 4;
        i.fan_live = 3;
        i.fans = vec![demand("whole", 4)];
        assert_eq!(plan(&i).fan_waits, vec![wait("whole", "fan-out")]);
        i.fans = vec![demand("retry", 1)];
        let p = plan(&i);
        assert_eq!(p.fan_starts, vec!["retry".to_string()]);
        assert!(p.fan_waits.is_empty());
    }

    #[test]
    fn dispatch_live_fan_jobs_reduce_lane_starts_under_the_total() {
        let mut i = input(vec![kind("feature", 5, 5)]);
        i.total_cap = 4;
        i.fan_live = 3;
        i.fan_cap = 8;
        let p = plan(&i);
        assert_eq!(starts(&p), vec![pair("feature", 1)]);
    }

    #[test]
    fn dispatch_fans_started_this_pass_reduce_lane_starts() {
        let mut i = input(vec![kind("feature", 5, 5)]);
        i.total_cap = 4;
        i.fan_cap = 8;
        i.fans = vec![demand("a", 3)];
        let p = plan(&i);
        assert_eq!(p.fan_starts, vec!["a".to_string()]);
        assert_eq!(starts(&p), vec![pair("feature", 1)]);
    }

    #[test]
    fn dispatch_fan_demands_are_served_oldest_first() {
        let mut i = input(Vec::new());
        i.total_cap = 5;
        i.fan_cap = 8;
        i.fans = vec![demand("old", 4), demand("new", 4), demand("small", 1)];
        let p = plan(&i);
        assert_eq!(p.fan_starts, vec!["old".to_string(), "small".to_string()]);
        assert_eq!(p.fan_waits, vec![wait("new", "total")]);
    }

    #[test]
    fn dispatch_zero_wanted_fan_demand_is_skipped() {
        let mut i = input(Vec::new());
        i.fan_cap = 8;
        i.fans = vec![demand("a", 0)];
        let p = plan(&i);
        assert!(p.fan_starts.is_empty());
        assert!(p.fan_waits.is_empty());
    }

    #[test]
    fn dispatch_held_pass_starts_no_fans() {
        let mut i = input(Vec::new());
        i.switches.dispatch = false;
        i.fan_cap = 8;
        i.fans = vec![demand("a", 2)];
        let p = plan(&i);
        assert_eq!(p.held, Some(Hold::DispatchOff));
        assert!(p.fan_starts.is_empty());
        assert!(p.fan_waits.is_empty());
    }

    #[test]
    fn dispatch_starts_up_to_the_cap_when_more_work_than_slots() {
        let p = plan(&input(vec![kind("feature", 3, 10)]));
        assert_eq!(
            starts(&p),
            vec![pair("feature", 1), pair("feature", 2), pair("feature", 3)]
        );
    }

    #[test]
    fn dispatch_idle_and_pending_jobs_reduce_the_starts() {
        let mut i = input(vec![kind("feature", 5, 3)]);
        i.runs
            .push(run("bongos feature-1", RunState::InProgress, 5, true));
        i.recent_starts.push(RecentStart {
            kind: "feature".into(),
            slot: 2,
            age_minutes: 1,
        });
        // Two idle jobs (live and pending), three ready: one start, the lowest free slot.
        assert_eq!(starts(&plan(&i)), vec![pair("feature", 3)]);
    }

    #[test]
    fn dispatch_a_recent_start_counts_until_listed_or_past_the_grace() {
        let recent = |age| RecentStart {
            kind: "feature".into(),
            slot: 1,
            age_minutes: age,
        };
        let mut i = input(vec![kind("feature", 1, 1)]);
        i.recent_starts.push(recent(5));
        assert!(plan(&i).starts.is_empty());
        i.recent_starts = vec![recent(11)];
        assert_eq!(starts(&plan(&i)), vec![pair("feature", 1)]);
        // Listed: the run itself occupies the slot, and is not counted twice.
        i.recent_starts = vec![recent(5)];
        i.runs
            .push(run("bongos feature-1", RunState::Queued, 1, true));
        assert!(plan(&i).starts.is_empty());
    }

    #[test]
    fn dispatch_a_ghost_frees_its_slot_and_counts_in_nothing() {
        let mut i = input(vec![kind("feature", 1, 1)]);
        i.runs
            .push(run("bongos feature-1", RunState::Queued, 31, false));
        let p = plan(&i);
        assert_eq!(starts(&p), vec![pair("feature", 1)]);
        assert_eq!(
            p.ghosts,
            vec![Ghost {
                kind: "feature".into(),
                slot: 1,
                run_name: "bongos feature-1".into()
            }]
        );
        // Not yet a ghost within the grace.
        i.runs[0].age_minutes = 30;
        let p = plan(&i);
        assert!(p.starts.is_empty() && p.ghosts.is_empty());
    }

    #[test]
    fn dispatch_total_cap_wins_over_a_kind_cap() {
        let mut i = input(vec![kind("feature", 5, 5)]);
        i.total_cap = 2;
        i.runs
            .push(run("bongos other-1", RunState::InProgress, 1, true));
        i.kinds.push(kind("other", 1, 0));
        assert_eq!(starts(&plan(&i)), vec![pair("feature", 1)]);
    }

    #[test]
    fn dispatch_keeps_one_slot_for_a_kind_with_ready_work_and_nothing_live() {
        let mut i = input(vec![kind("a", 5, 5), kind("b", 5, 1)]);
        i.total_cap = 3;
        assert_eq!(
            starts(&plan(&i)),
            vec![pair("a", 1), pair("a", 2), pair("b", 1)]
        );
    }

    #[test]
    fn dispatch_a_busy_slot_is_never_reused() {
        let mut i = input(vec![kind("feature", 3, 3)]);
        i.runs
            .push(run("bongos feature-2", RunState::InProgress, 1, true));
        i.runs
            .push(run("bongos feature-1", RunState::Waiting, 1, true));
        i.runs
            .push(run("bongos feature-3", RunState::Completed, 1, true));
        i.runs.push(run("unrelated", RunState::InProgress, 1, true));
        i.runs
            .push(run("bongos nope-1", RunState::InProgress, 1, true));
        let p = plan(&i);
        assert_eq!(starts(&p), vec![pair("feature", 3)]);
    }

    #[test]
    fn dispatch_halted_work_is_not_ready() {
        let mut k = kind("feature", 3, 1);
        let halted = WorkItem {
            halted: true,
            ..WorkItem::default()
        };
        k.explain.push(halted.clone());
        k.explain.push(halted.clone());
        assert_eq!(starts(&plan(&input(vec![k]))), vec![pair("feature", 1)]);
        let mut k = kind("feature", 3, 0);
        k.explain.push(halted);
        assert!(plan(&input(vec![k])).starts.is_empty());
    }

    #[test]
    fn dispatch_work_finished_and_waiting_to_merge_is_not_ready() {
        let done = WorkItem {
            done: true,
            ..WorkItem::default()
        };
        let mut k = kind("feature", 3, 1);
        k.explain.push(done.clone());
        k.explain.push(done.clone());
        assert_eq!(starts(&plan(&input(vec![k]))), vec![pair("feature", 1)]);
        let mut k = kind("feature", 3, 0);
        k.explain.push(done);
        let p = plan(&input(vec![k]));
        assert!(p.starts.is_empty(), "{p:?}");
    }

    #[test]
    fn dispatch_a_firing_takes_a_trigger_kind_slot_before_ordinary_work() {
        let mut i = input(vec![kind("feature", 1, 1), kind("trigger", 1, 0)]);
        i.total_cap = 1;
        i.trigger_kind = Some("trigger".into());
        i.firings.push(Firing::new("f1"));
        let p = plan(&i);
        assert_eq!(starts(&p), vec![pair("trigger", 1)]);
        assert_eq!(p.fired, vec![Firing::new("f1")]);
    }

    fn firing_of(id: &str, kind: Option<&str>) -> Firing {
        Firing {
            id: id.into(),
            kind: kind.map(String::from),
        }
    }

    fn firing_input(firing: Firing) -> PlanInput {
        let mut i = input(vec![kind("feature", 1, 0), kind("trigger", 1, 0)]);
        i.trigger_kind = Some("trigger".into());
        i.firings.push(firing);
        i
    }

    #[test]
    fn dispatch_a_firing_of_the_trigger_kind_plans_as_one_with_no_kind() {
        let bare = plan(&firing_input(Firing::new("f1")));
        let named = plan(&firing_input(firing_of("f1", Some("trigger"))));
        assert_eq!(starts(&bare), vec![pair("trigger", 1)]);
        assert_eq!(starts(&named), starts(&bare));
        assert_eq!(named.fired.len(), 1);
        assert_eq!(named.fired[0].id, "f1");
    }

    #[test]
    fn dispatch_a_firing_naming_another_kind_takes_that_kinds_slot() {
        let p = plan(&firing_input(firing_of("f1", Some("feature"))));
        assert_eq!(starts(&p), vec![pair("feature", 1)]);
    }

    #[test]
    fn dispatch_a_start_of_the_firings_kind_carries_the_firing() {
        let firing = firing_of("f1", Some("feature"));
        let p = plan(&firing_input(firing.clone()));
        assert_eq!(p.fired, vec![firing.clone()]);
        assert_eq!(firing.kind_or("trigger"), "feature");
        assert_eq!(Firing::new("f2").kind_or("trigger"), "trigger");
        assert_eq!(p.starts[0].kind, "feature");
    }

    #[test]
    fn dispatch_a_pause_is_ignored_once_older_than_the_maximum() {
        let mut i = input(vec![kind("feature", 1, 1)]);
        i.pause = Some(PauseInput {
            ends_in_minutes: 100,
            first_seen_age_minutes: 361,
            stated_reset: false,
            agent_logged_out: false,
        });
        assert_eq!(starts(&plan(&i)), vec![pair("feature", 1)]);
        assert_eq!(plan(&i).held, None);
    }

    #[test]
    fn dispatch_a_stated_reset_pause_holds_past_the_maximum_age() {
        let mut i = input(vec![kind("feature", 1, 1)]);
        i.pause = Some(PauseInput {
            ends_in_minutes: 3 * 24 * 60,
            first_seen_age_minutes: 420,
            stated_reset: true,
            agent_logged_out: false,
        });
        let p = plan(&i);
        assert!(p.starts.is_empty());
        assert_eq!(
            p.held,
            Some(Hold::Paused {
                until_minutes: 4320
            })
        );
    }

    #[test]
    fn dispatch_a_default_pause_is_still_ignored_past_the_maximum_age() {
        let mut i = input(vec![kind("feature", 1, 1)]);
        i.pause = Some(PauseInput {
            ends_in_minutes: 3 * 24 * 60,
            first_seen_age_minutes: 420,
            stated_reset: false,
            agent_logged_out: false,
        });
        assert_eq!(starts(&plan(&i)), vec![pair("feature", 1)]);
        assert_eq!(plan(&i).held, None);
    }

    #[test]
    fn dispatch_off_starts_nothing_and_says_so() {
        let mut i = input(vec![kind("feature", 1, 1)]);
        i.switches.dispatch = false;
        let p = plan(&i);
        assert!(p.starts.is_empty());
        assert_eq!(p.held, Some(Hold::DispatchOff));
    }

    #[test]
    fn dispatch_without_a_passed_verify_starts_nothing_and_says_so() {
        let mut i = input(vec![kind("feature", 1, 1)]);
        i.verify = VerifyState::NotPassed;
        let p = plan(&i);
        assert!(p.starts.is_empty());
        assert_eq!(p.held, Some(Hold::VerifyNotPassed));
    }

    #[test]
    fn dispatch_a_pause_not_yet_over_starts_nothing_and_says_so() {
        let mut i = input(vec![kind("feature", 1, 1)]);
        i.pause = Some(PauseInput {
            ends_in_minutes: 20,
            first_seen_age_minutes: 5,
            stated_reset: false,
            agent_logged_out: false,
        });
        i.runs
            .push(run("bongos feature-1", RunState::Queued, 99, false));
        let p = plan(&i);
        assert!(p.starts.is_empty());
        assert_eq!(p.held, Some(Hold::Paused { until_minutes: 20 }));
        // Ghosts are still reported while held.
        assert_eq!(p.ghosts.len(), 1);
    }

    #[test]
    fn dispatch_report_only_starts_nothing() {
        let mut i = input(vec![kind("feature", 1, 1)]);
        i.report_only = true;
        let p = plan(&i);
        assert!(p.starts.is_empty());
        assert_eq!(p.held, Some(Hold::ReportOnly));
    }

    #[test]
    fn dispatch_workflow_file_names_the_kind() {
        assert_eq!(workflow_file("feature"), "bongos-lane-feature.yml");
    }

    const NOW: u64 = 1_000_000;

    fn fair(lanes_room: u32, fan_room: u32) -> FairInput {
        FairInput {
            now: NOW,
            aging_minutes: 60,
            lanes_room,
            fan_room,
            minimums: Vec::new(),
        }
    }

    /// A ready item that has waited `minutes`.
    fn item(id: &str, class: WorkClass, minutes: u64) -> WorkItem {
        WorkItem {
            id: id.into(),
            class,
            since: Some(NOW - minutes * 60),
            ..WorkItem::default()
        }
    }

    fn fair_kind(name: &str, cap: u32, items: Vec<WorkItem>) -> KindInput {
        KindInput {
            name: name.into(),
            cap,
            explain: items,
            lanes: Vec::new(),
        }
    }

    fn fan_since(id: &str, wanted: u32, minutes: u64) -> FanDemand {
        FanDemand {
            since: Some(NOW - minutes * 60),
            ..demand(id, wanted)
        }
    }

    fn fair_wait(id: &str, kind: Option<&str>, reason: WaitReason) -> Wait {
        Wait {
            id: id.into(),
            kind: kind.map(str::to_string),
            reason,
        }
    }

    fn pick_ids(plan: &Plan) -> Vec<&str> {
        plan.picks.iter().map(|p| p.id.as_str()).collect()
    }

    #[test]
    fn fair_class_rises_one_class_per_aging_period() {
        let at = |minutes: u64| Some(NOW - minutes * 60);
        assert_eq!(WorkClass::Step.effective(at(59), NOW, 60), WorkClass::Step);
        assert_eq!(
            WorkClass::Step.effective(at(60), NOW, 60),
            WorkClass::Finish
        );
        assert_eq!(WorkClass::Step.effective(at(500), NOW, 60), WorkClass::Fix);
        assert_eq!(WorkClass::Step.effective(None, NOW, 60), WorkClass::Step);
        assert_eq!(WorkClass::Step.effective(at(500), NOW, 0), WorkClass::Step);
        assert!(fair_rule(60).ends_with("one class up per 60 minutes waited"));
    }

    fn unplaced_fix(id: &str, minutes: u64) -> WorkItem {
        WorkItem {
            unplaced: true,
            ..item(id, WorkClass::Fix, minutes)
        }
    }

    #[test]
    fn fair_a_placed_fix_goes_before_an_older_unplaced_one_inside_the_aging_time() {
        let mut i = input(vec![fair_kind(
            "feature",
            5,
            vec![
                unplaced_fix("unplaced", 30),
                item("placed", WorkClass::Fix, 5),
            ],
        )]);
        i.fair = Some(fair(1, 0));
        assert_eq!(pick_ids(&plan(&i)), vec!["placed"]);
        // Without the mark (the setting off) the older one goes first.
        i.kinds[0].explain[0].unplaced = false;
        assert_eq!(pick_ids(&plan(&i)), vec!["unplaced"]);
    }

    #[test]
    fn fair_an_unplaced_fix_past_the_aging_time_goes_by_age() {
        let mut i = input(vec![fair_kind(
            "feature",
            5,
            vec![
                unplaced_fix("unplaced", 60),
                item("placed", WorkClass::Fix, 5),
            ],
        )]);
        i.fair = Some(fair(1, 0));
        assert_eq!(pick_ids(&plan(&i)), vec!["unplaced"]);
    }

    #[test]
    fn fair_unplaced_fixes_alone_and_other_classes_keep_their_order() {
        let mut i = input(vec![fair_kind(
            "feature",
            5,
            vec![unplaced_fix("young", 5), unplaced_fix("old", 30)],
        )]);
        i.fair = Some(fair(1, 0));
        assert_eq!(pick_ids(&plan(&i)), vec!["old"]);
        // The mark means nothing on a step.
        let step = WorkItem {
            unplaced: true,
            ..item("step", WorkClass::Step, 30)
        };
        let mut i = input(vec![fair_kind(
            "feature",
            5,
            vec![item("step-young", WorkClass::Step, 5), step],
        )]);
        i.fair = Some(fair(1, 0));
        assert_eq!(pick_ids(&plan(&i)), vec!["step"]);
    }

    #[test]
    fn fair_an_older_large_fan_starts_in_part_before_a_later_small_one() {
        let mut i = input(Vec::new());
        i.fan_cap = 8;
        i.fair = Some(fair(0, 4));
        i.fans = vec![fan_since("small", 1, 5), fan_since("large", 6, 30)];
        let p = plan(&i);
        assert_eq!(p.fan_starts, vec!["large".to_string()]);
        assert_eq!(p.fan_counts, vec![("large".to_string(), 4)]);
        assert_eq!(
            p.waits,
            vec![
                fair_wait("large", None, WaitReason::FanRoomFull),
                fair_wait("small", None, WaitReason::FanRoomFull),
            ]
        );
        assert_eq!(p.fan_waits, vec![wait("small", "total")]);
    }

    #[test]
    fn fair_each_start_names_its_winning_unit_in_picks() {
        let mut i = input(vec![
            fair_kind(
                "feature",
                3,
                vec![
                    item("step-new", WorkClass::Step, 1),
                    item("fix-1", WorkClass::Fix, 2),
                    item("step-old", WorkClass::Step, 30),
                ],
            ),
            fair_kind("trigger", 1, Vec::new()),
        ]);
        i.trigger_kind = Some("trigger".into());
        i.firings.push(Firing::new("f1"));
        i.fair = Some(fair(3, 0));
        let p = plan(&i);
        assert_eq!(
            starts(&p),
            vec![pair("feature", 1), pair("trigger", 1), pair("feature", 2)]
        );
        assert_eq!(pick_ids(&p), vec!["fix-1", "f1", "step-old"]);
        for (start, pick) in p.starts.iter().zip(&p.picks) {
            assert_eq!((&start.kind, start.slot), (&pick.kind, pick.slot));
        }
        assert_eq!(p.fired, vec![Firing::new("f1")]);
        assert_eq!(
            p.waits,
            vec![fair_wait(
                "step-new",
                Some("feature"),
                WaitReason::LanesRoomFull
            )]
        );
    }

    #[test]
    fn fair_a_stream_of_fixes_cannot_keep_a_step_waiting_past_two_aging_periods() {
        let mut items: Vec<WorkItem> = (0..5)
            .map(|n| item(&format!("fix-{n}"), WorkClass::Fix, n))
            .collect();
        items.push(item("step-young", WorkClass::Step, 119));
        items.push(item("step-old", WorkClass::Step, 120));
        let mut i = input(vec![fair_kind("feature", 5, items)]);
        i.fair = Some(fair(1, 0));
        let p = plan(&i);
        assert_eq!(pick_ids(&p), vec!["step-old"]);
        // One period short, the step still waits behind every fix.
        i.kinds[0].explain.retain(|w| w.id != "step-old");
        assert_eq!(pick_ids(&plan(&i)), vec!["fix-4"]);
    }

    #[test]
    fn fair_a_fan_gets_its_fan_room_while_lanes_fill_the_lanes_room() {
        let items = (0..10)
            .map(|n| item(&format!("fix-{n}"), WorkClass::Fix, 100 + n))
            .collect();
        let mut i = input(vec![fair_kind("feature", 10, items)]);
        i.fan_cap = 8;
        i.fair = Some(fair(4, 2));
        i.fans = vec![fan_since("fan", 5, 1)];
        let p = plan(&i);
        assert_eq!(p.starts.len(), 4);
        assert_eq!(p.fan_counts, vec![("fan".to_string(), 2)]);
        assert_eq!(p.fan_starts, vec!["fan".to_string()]);
        // With no lane work, the fan also takes the lanes' room, within the fan-out cap.
        i.kinds[0].explain.clear();
        let p = plan(&i);
        assert_eq!(p.fan_counts, vec![("fan".to_string(), 5)]);
        assert!(p.waits.is_empty());
        i.fan_cap = 3;
        let p = plan(&i);
        assert_eq!(p.fan_counts, vec![("fan".to_string(), 3)]);
        assert_eq!(
            p.waits,
            vec![fair_wait("fan", None, WaitReason::FanOutFull)]
        );
    }

    #[test]
    fn fair_keeps_a_minimum_share_for_an_idle_kind() {
        let a = (0..5)
            .map(|n| item(&format!("a-{n}"), WorkClass::Fix, 100 + n))
            .collect();
        let b = (0..3)
            .map(|n| item(&format!("b-{n}"), WorkClass::Step, n))
            .collect();
        let mut i = input(vec![fair_kind("a", 5, a), fair_kind("b", 5, b)]);
        let mut f = fair(4, 0);
        f.minimums = vec![("b".into(), 2)];
        i.fair = Some(f);
        let p = plan(&i);
        assert_eq!(
            starts(&p),
            vec![pair("a", 1), pair("a", 2), pair("b", 1), pair("b", 2)]
        );
        assert_eq!(
            p.waits
                .iter()
                .map(|w| (w.id.as_str(), w.reason))
                .collect::<Vec<_>>(),
            vec![
                ("a-2", WaitReason::KeptForMinimums),
                ("a-1", WaitReason::KeptForMinimums),
                ("a-0", WaitReason::KeptForMinimums),
                ("b-0", WaitReason::LanesRoomFull),
            ]
        );
        // A kind not named keeps one slot, as without the fair plan.
        i.fair.as_mut().unwrap().minimums.clear();
        assert_eq!(
            starts(&plan(&i)),
            vec![pair("a", 1), pair("a", 2), pair("a", 3), pair("b", 1)]
        );
    }

    #[test]
    fn fair_two_idle_kinds_room_one_first_in_walk_order_starts() {
        let mut i = input(vec![
            fair_kind("a", 2, vec![item("a-0", WorkClass::Step, 5)]),
            fair_kind("b", 2, vec![item("b-0", WorkClass::Step, 30)]),
        ]);
        i.fair = Some(fair(1, 0));
        let p = plan(&i);
        assert_eq!(starts(&p), vec![pair("b", 1)]);
        assert_eq!(pick_ids(&p), vec!["b-0"]);
        assert_eq!(
            p.waits,
            vec![fair_wait("a-0", Some("a"), WaitReason::LanesRoomFull)]
        );
    }

    #[test]
    fn fair_a_unit_whose_kind_cap_is_full_competes_for_nothing() {
        let mut i = input(vec![
            fair_kind("a", 1, vec![item("a-old", WorkClass::Fix, 50)]),
            fair_kind("b", 2, vec![item("b-new", WorkClass::Step, 1)]),
        ]);
        i.runs
            .push(run("bongos a-1", RunState::InProgress, 1, true));
        i.kinds[0].lanes.push(LaneRef {
            slot: 1,
            holds_task: true,
        });
        i.fair = Some(fair(2, 0));
        let p = plan(&i);
        assert_eq!(pick_ids(&p), vec!["b-new"]);
        assert_eq!(
            p.waits,
            vec![fair_wait("a-old", Some("a"), WaitReason::KindCapFull)]
        );
    }

    #[test]
    fn fair_45_live_against_a_budget_of_30_starts_nothing() {
        let items = (0..5)
            .map(|n| item(&format!("fix-{n}"), WorkClass::Fix, n))
            .collect();
        let mut i = input(vec![fair_kind("feature", 60, items)]);
        for slot in 1..=45 {
            i.runs.push(run(
                &format!("bongos feature-{slot}"),
                RunState::InProgress,
                1,
                true,
            ));
            i.kinds[0].lanes.push(LaneRef {
                slot,
                holds_task: true,
            });
        }
        i.fan_cap = 8;
        i.fair = Some(fair(25, 5));
        i.fans = vec![fan_since("fan", 2, 1)];
        let p = plan(&i);
        assert!(p.starts.is_empty() && p.fan_starts.is_empty() && p.ghosts.is_empty());
        assert!(p.picks.is_empty() && p.fan_counts.is_empty());
        assert_eq!(p.waits.len(), 6);
        assert!(
            p.waits[..5]
                .iter()
                .all(|w| w.reason == WaitReason::LanesRoomFull)
        );
        assert_eq!(p.waits[5], fair_wait("fan", None, WaitReason::FanRoomFull));
    }

    #[test]
    fn fair_none_plans_as_before_and_leaves_the_new_fields_empty() {
        let mut i = input(vec![kind("a", 5, 5), kind("b", 5, 1)]);
        i.total_cap = 5;
        i.fan_cap = 8;
        i.fans = vec![demand("x", 2), demand("y", 4)];
        let p = plan(&i);
        assert_eq!(
            p,
            Plan {
                starts: vec![
                    Start {
                        kind: "a".into(),
                        slot: 1
                    },
                    Start {
                        kind: "a".into(),
                        slot: 2
                    },
                    Start {
                        kind: "b".into(),
                        slot: 1
                    },
                ],
                fan_starts: vec!["x".into()],
                fan_waits: vec![wait("y", "total")],
                ..Plan::default()
            }
        );
    }

    #[test]
    fn fair_empty_state_starts_nothing_and_waits_for_nothing() {
        let mut i = input(Vec::new());
        i.fair = Some(fair(10, 5));
        assert_eq!(plan(&i), Plan::default());
    }
}

//! The dispatch plan: which lane runs to start on one pass. Pure: every input, including the
//! age of every record in minutes, is passed in.

use std::collections::BTreeSet;

use crate::Switches;

/// One unit of work the picker assigned to a kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WorkItem {
    /// Halted, or claimed elsewhere: never counted as ready.
    pub halted: bool,
    /// Released with all its work finished, waiting to merge: never counted as ready.
    pub done: bool,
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

/// A workflow run as the provider lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedRun {
    /// `bongos <kind>-<slot>`.
    pub name: String,
    pub state: RunState,
    pub age_minutes: u32,
    pub has_job: bool,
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
}

/// A request for `wanted` fan jobs, started whole or not at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FanDemand {
    pub id: String,
    pub wanted: u32,
    pub label: String,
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
    /// Ids of the fan demands started whole.
    pub fan_starts: Vec<String>,
    /// (demand id, name of the cap that blocked it: "fan-out" or "total").
    pub fan_waits: Vec<(String, String)>,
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
        && pause.first_seen_age_minutes <= input.max_pause_minutes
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

    out.held = hold(input);
    if out.held.is_some() {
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
        && let Some(kind) = input.kinds.iter().find(|k| &k.name == trigger)
        && occupied.len() + (fan_jobs as usize) < input.total_cap as usize
        && let Some(slot) = lowest_free(&occupied, kind)
    {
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
        .map(|k| ready_of(k) > 0 && jobs_of(&occupied, &k.name) == 0 && k.cap > 0)
        .collect();

    for (index, kind) in input.kinds.iter().enumerate() {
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
        }
    }

    fn demand(id: &str, wanted: u32) -> FanDemand {
        FanDemand {
            id: id.into(),
            wanted,
            label: id.into(),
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
        }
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
        k.explain.push(halted);
        k.explain.push(halted);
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
        k.explain.push(done);
        k.explain.push(done);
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
        i.firings.push(Firing { id: "f1".into() });
        let p = plan(&i);
        assert_eq!(starts(&p), vec![pair("trigger", 1)]);
        assert_eq!(p.fired, vec![Firing { id: "f1".into() }]);
    }

    #[test]
    fn dispatch_a_pause_is_ignored_once_older_than_the_maximum() {
        let mut i = input(vec![kind("feature", 1, 1)]);
        i.pause = Some(PauseInput {
            ends_in_minutes: 100,
            first_seen_age_minutes: 361,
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
}

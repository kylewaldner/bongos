//! Stuck holders: a task that cannot move keeps something other tasks wait for. Pure functions
//! over the watch snapshot: which owners are stuck, what they hold that someone waits for, whether
//! they are past their limit, and which actions a line offers. Nothing here changes anything.

use std::collections::{BTreeMap, BTreeSet};

use crate::estimate::duration_text;
use crate::snapshot::{
    Attention, HoldLevel, Lifecycle, NodeWaiting, Owner, OwnerState, Run, Snapshot, Timestamp,
};

const HOUR_MS: i64 = 3_600_000;

/// Why an owner cannot move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StuckKind {
    /// The owner record is `Halted`.
    Halted,
    /// The lane job's run waits on a person (a gate, a question, a stop, an `Ask` wait).
    WaitingOnYou,
    /// The lane job's run is parked on a prerequisite.
    Prerequisite,
}

impl StuckKind {
    pub fn text(self) -> &'static str {
        match self {
            StuckKind::Halted => "halted",
            StuckKind::WaitingOnYou => "waiting on you",
            StuckKind::Prerequisite => "parked on a prerequisite",
        }
    }
}

/// What a stuck owner holds that someone waits for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Held {
    /// An exclusive area tag, with the tasks that wait for it.
    Area { tag: String, waiters: Vec<String> },
    /// A pool kept at job or run level by the owner's run, with its waiters.
    Pool {
        pool: String,
        holder: String,
        waiters: Vec<String>,
    },
}

impl Held {
    /// The area tag or the pool: the last part of the line's key.
    pub fn name(&self) -> &str {
        match self {
            Held::Area { tag, .. } => tag,
            Held::Pool { pool, .. } => pool,
        }
    }

    pub fn waiters(&self) -> &[String] {
        match self {
            Held::Area { waiters, .. } | Held::Pool { waiters, .. } => waiters,
        }
    }
}

/// How an owner's limit was judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit {
    /// The job's estimate plus margin, from `n` earlier jobs (all in milliseconds).
    Estimate { estimate: i64, margin: i64, n: u32 },
    /// No estimate: stuck for `watch.stuck_hold_hours`.
    Hours(u64),
}

impl Limit {
    /// "estimate 1 h 40 m plus 50 m from 12 earlier jobs" or "no estimate: watch.stuck_hold_hours 4 h".
    pub fn text(self) -> String {
        match self {
            Limit::Estimate {
                estimate,
                margin,
                n,
            } => format!(
                "estimate {} plus {} from {n} earlier jobs",
                duration_text(estimate),
                duration_text(margin)
            ),
            Limit::Hours(hours) => format!("no estimate: watch.stuck_hold_hours {hours} h"),
        }
    }
}

/// One line of the stuck-holder watcher: an owner and one thing it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StuckEntry {
    pub task: String,
    pub lane: String,
    pub kind: StuckKind,
    pub owner_state: OwnerState,
    /// The run of the owner's lane job, when the snapshot has one.
    pub run: Option<String>,
    pub stuck_since: Timestamp,
    pub held: Held,
    pub limit: Limit,
    /// Whether the owner is past its limit.
    pub over: bool,
}

impl StuckEntry {
    /// The key of the line: `stuck:<task id>:<tag or pool>`.
    pub fn key(&self) -> String {
        format!("stuck:{}:{}", self.task, self.held.name())
    }
}

/// The run of the job `lane` runs: a run that is not done, preferring one that needs attention.
fn run_of<'a>(snap: &'a Snapshot, lane: &str) -> Option<&'a Run> {
    let on_lane = || {
        snap.runs
            .iter()
            .filter(move |run| run.lane == lane && run.lifecycle != Lifecycle::Done)
    };
    on_lane()
        .find(|run| run.attention != Attention::None)
        .or_else(|| on_lane().next())
}

fn parked_on_prerequisite(run: &Run) -> bool {
    run.attention == Attention::Prerequisite
        || run
            .nodes
            .iter()
            .any(|node| node.waiting == NodeWaiting::Prerequisite)
}

/// The owners that cannot move: `Halted` ones, and active ones whose run waits on you or is parked
/// on a prerequisite. A `Stopped` owner, and a running or stalled holder, are left out. Each comes
/// with its run and the time it has been stuck since.
fn stuck_owners(snap: &Snapshot) -> Vec<(&Owner, StuckKind, Option<&Run>, Timestamp)> {
    let mut out = Vec::new();
    for owner in &snap.owners {
        let run = run_of(snap, &owner.lane);
        match owner.state {
            OwnerState::Stopped => {}
            OwnerState::Halted => out.push((owner, StuckKind::Halted, run, owner.since)),
            OwnerState::Active => {
                let Some(run) = run else { continue };
                let kind = if run.attention == Attention::Waiting {
                    StuckKind::WaitingOnYou
                } else if parked_on_prerequisite(run) {
                    StuckKind::Prerequisite
                } else {
                    continue;
                };
                out.push((
                    owner,
                    kind,
                    Some(run),
                    run.attention_since.unwrap_or(owner.since),
                ));
            }
        }
    }
    out
}

/// The estimate row of `run` when it comes from earlier jobs, with the number of those jobs.
fn history_estimate<'a>(
    snap: &'a Snapshot,
    run: &str,
) -> Option<(&'a crate::snapshot::EstimateEntry, u32)> {
    let row = snap.estimates.iter().find(|row| row.run == run)?;
    let crate::estimate::EstimateSource::History { n } = row.source else {
        return None;
    };
    Some((row, n))
}

/// The limit of `run` (the estimate plus margin, else `stuck_hold_hours`) in milliseconds.
pub fn limit_ms(snap: &Snapshot, run: Option<&str>, stuck_hold_hours: u64) -> i64 {
    match run.and_then(|run| history_estimate(snap, run)) {
        Some((row, _)) => row.estimate + row.margin,
        None => stuck_hold_hours as i64 * HOUR_MS,
    }
}

/// The run of a wait graph item key (`run:<id>`, `lane:<id>` or `task:<id>`): the run itself, or
/// the run of the job its lane (or the task's owner lane) runs.
pub fn item_run(snap: &Snapshot, item: &str) -> Option<String> {
    let (kind, id) = item.split_once(':')?;
    match kind {
        "run" => Some(id.to_string()),
        "lane" => run_of(snap, id).map(|run| run.id.clone()),
        "task" => {
            let owner = snap.owners.iter().find(|owner| owner.task == id)?;
            run_of(snap, &owner.lane).map(|run| run.id.clone())
        }
        _ => None,
    }
}

/// Every (stuck owner, thing held that someone waits for) at `now`, with whether the owner is past
/// its limit; `stuck_hold_hours` is `watch.stuck_hold_hours`.
pub fn entries(snap: &Snapshot, stuck_hold_hours: u64, now: Timestamp) -> Vec<StuckEntry> {
    let mut out = Vec::new();
    for (owner, kind, run, since) in stuck_owners(snap) {
        let (limit, over) = match run.and_then(|run| history_estimate(snap, &run.id)) {
            Some((row, n)) => (
                Limit::Estimate {
                    estimate: row.estimate,
                    margin: row.margin,
                    n,
                },
                now - row.at > row.estimate + row.margin,
            ),
            None => (
                Limit::Hours(stuck_hold_hours),
                now - since >= stuck_hold_hours as i64 * HOUR_MS,
            ),
        };
        let mut areas: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for wait in snap
            .area_waits
            .iter()
            .filter(|wait| wait.with == owner.task)
        {
            areas.entry(&wait.tag).or_default().insert(&wait.task);
        }
        let mut held: Vec<Held> = areas
            .into_iter()
            .map(|(tag, waiters)| Held::Area {
                tag: tag.to_string(),
                waiters: waiters.into_iter().map(str::to_string).collect(),
            })
            .collect();
        if let Some(run) = run {
            let mut pools: Vec<_> = snap
                .holds
                .iter()
                .filter(|hold| {
                    matches!(hold.level, HoldLevel::Job | HoldLevel::Run)
                        && hold.holder == run.id
                        && !hold.waiters.is_empty()
                })
                .collect();
            pools.sort_by(|a, b| a.pool.cmp(&b.pool));
            held.extend(pools.into_iter().map(|hold| Held::Pool {
                pool: hold.pool.clone(),
                holder: hold.holder.clone(),
                waiters: hold.waiters.clone(),
            }));
        }
        out.extend(held.into_iter().map(|held| StuckEntry {
            task: owner.task.clone(),
            lane: owner.lane.clone(),
            kind,
            owner_state: owner.state,
            run: run.map(|run| run.id.clone()),
            stuck_since: since,
            held,
            limit,
            over,
        }));
    }
    out
}

/// The entry of the line with `task` and `name` (the tag or pool), whether or not it is past its
/// limit now; the alert row of an older line is looked up this way.
pub fn locate(snap: &Snapshot, task: &str, name: &str) -> Option<StuckEntry> {
    entries(snap, 0, 0)
        .into_iter()
        .find(|entry| entry.task == task && entry.held.name() == name)
}

/// The task and the tag or pool of a `stuck:<task id>:<tag or pool>` key.
pub fn parse_key(key: &str) -> Option<(&str, &str)> {
    key.strip_prefix("stuck:")?.rsplit_once(':')
}

/// What a stuck-holder line offers. Each runs an existing command, with that command's own
/// confirmation, author rule and writer path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StuckAction {
    /// `task: drop` on the holder.
    TaskDrop { task: String },
    /// An `[[exempt]]` entry in the lane table for the pair of `tasks`, which share the area `tag`.
    Exempt { tag: String, tasks: Vec<String> },
    /// `lanes: adopt` of a `Halted` holder.
    LanesAdopt { task: String },
    /// `pool: release` of the hold.
    PoolRelease { pool: String },
    /// `workflow: cancel` of the holder's run.
    WorkflowCancel { run: String },
}

impl StuckAction {
    /// The command's name, or the lane-table change.
    pub fn command(&self) -> &'static str {
        match self {
            StuckAction::TaskDrop { .. } => "task: drop",
            StuckAction::Exempt { .. } => "[[exempt]] in the lane table",
            StuckAction::LanesAdopt { .. } => "lanes: adopt",
            StuckAction::PoolRelease { .. } => "pool: release",
            StuckAction::WorkflowCancel { .. } => "workflow: cancel",
        }
    }

    /// The key of the command, when it has one.
    pub fn keys(&self) -> Option<&'static str> {
        match self {
            StuckAction::LanesAdopt { .. } => Some("C-c f L o"),
            StuckAction::PoolRelease { .. } => Some("C-c f L z"),
            StuckAction::WorkflowCancel { .. } => Some("C-c f k"),
            StuckAction::TaskDrop { .. } | StuckAction::Exempt { .. } => None,
        }
    }

    /// The line the minibuffer choice shows.
    pub fn label(&self) -> String {
        let keys = self
            .keys()
            .map(|keys| format!(" ({keys})"))
            .unwrap_or_default();
        match self {
            StuckAction::TaskDrop { task } => {
                format!(
                    "{}{keys}: cancels {task}, so it leaves the area",
                    self.command()
                )
            }
            StuckAction::Exempt { tag, tasks } => format!(
                "{}{keys}: exempt {} for area {tag}; lands as a definition change",
                self.command(),
                tasks.join(" and ")
            ),
            StuckAction::LanesAdopt { task } => format!(
                "{}{keys}: reruns {task} on another lane; its task stays in flight, so the \
                 waiter still waits until it finishes",
                self.command()
            ),
            StuckAction::PoolRelease { pool } => {
                format!("{}{keys}: releases the hold of pool {pool}", self.command())
            }
            StuckAction::WorkflowCancel { run } => format!(
                "{}{keys}: ends run {run} and with it the job hold",
                self.command()
            ),
        }
    }
}

/// What a stuck-holder line offers: for an area, `task: drop` and the `[[exempt]]` change (plus
/// `lanes: adopt` only for a `Halted` owner, because adopt refuses anything not stopped or
/// halted); for a pool, `pool: release` and `workflow: cancel`.
pub fn offer(entry: &StuckEntry) -> Vec<StuckAction> {
    match &entry.held {
        Held::Area { tag, waiters } => {
            let mut tasks = vec![entry.task.clone()];
            tasks.extend(waiters.first().cloned());
            let mut actions = vec![
                StuckAction::TaskDrop {
                    task: entry.task.clone(),
                },
                StuckAction::Exempt {
                    tag: tag.clone(),
                    tasks,
                },
            ];
            if entry.owner_state == OwnerState::Halted {
                actions.push(StuckAction::LanesAdopt {
                    task: entry.task.clone(),
                });
            }
            actions
        }
        Held::Pool { pool, holder, .. } => vec![
            StuckAction::PoolRelease { pool: pool.clone() },
            StuckAction::WorkflowCancel {
                run: holder.clone(),
            },
        ],
    }
}

/// `text` (the lane table) with an `[[exempt]]` entry for the pair of `tasks`, after the ones it
/// has: it waives the area rule for those two tasks only.
pub fn exempt_entry(text: &str, tasks: &[String]) -> String {
    let quoted = tasks
        .iter()
        .map(|task| format!("{task:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{}\n\n[[exempt]]\ntasks = [{quoted}]\n", text.trim_end())
}

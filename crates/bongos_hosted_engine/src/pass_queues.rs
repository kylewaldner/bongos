use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bongos_hosted::dispatch::{Records, Stored};
use bongos_hosted_model::dispatch::{WorkClass, WorkItem};
use bongos_project_repo_model::authority::RecordKey;
use bongos_work_engine::pr_watch;

/// The task graph of `tree` with the pull request `verdicts` laid on: `None` when they change no
/// result (the graph loaded from the tree is the one to pick over).
pub fn graph_with_verdicts(
    tree: &bongos_work_model::store::WorkTree,
    verdicts: &[pr_watch::Verdict],
) -> Option<bongos_lanes_model::PickGraph> {
    if verdicts.is_empty() {
        return None;
    }
    let mut tree = tree.clone();
    if pr_watch::with_verdicts(&mut tree, verdicts) == 0 {
        return None;
    }
    let slug = tree.projects.first()?.slug.clone();
    let live = bongos_lanes::hosted_support::live_facts_on_disk(&tree);
    bongos_lanes_model::from_work_tree(&tree, &slug, &live)
}

/// The queues a hosted pass reads for the links of their fixes, and what its plan last said.
#[derive(Clone, Default)]
pub struct HostedQueues {
    /// The queue names whose records the pass reads; empty while `queues.links` is off.
    pub names: Vec<String>,
    /// The queues of `names` each hosted kind's `pulls` names, by kind.
    pub pulls: BTreeMap<String, BTreeSet<String>>,
    /// The fix lines of the last plan, for the pass's report.
    pub lines: Arc<std::sync::Mutex<Vec<String>>>,
    /// What each waiting fix of the last plan waits on, for the pass record.
    pub waits: Arc<std::sync::Mutex<Vec<String>>>,
    /// The changed-file records the last plan found stale (task, record version), for the
    /// pass to delete after its report-only return.
    pub stale_changed: Arc<std::sync::Mutex<Vec<(String, String)>>>,
    /// Whether `queues.fix_scope` is on: a free fix then says whether it is placed, and the
    /// changed-file records are read.
    pub fix_scope: bool,
}

impl HostedQueues {
    /// The queues of `names` that each of `kinds` pulls, as `table` declares its `pulls`.
    pub fn new(
        names: Vec<String>,
        table: &bongos_lanes_model::LaneTable,
        kinds: &[String],
    ) -> Self {
        let pulls = kinds
            .iter()
            .map(|kind| {
                let pulled: BTreeSet<String> = table
                    .kinds
                    .iter()
                    .filter(|declared| &declared.name == kind)
                    .filter_map(|declared| declared.raw.get("pulls"))
                    .flat_map(|pulls| bongos_pools_model::parse_pulls(&pulls.value, pulls.line))
                    .filter_map(|entry| entry.ok().map(|entry| entry.queue))
                    .filter(|queue| names.contains(queue))
                    .collect();
                (kind.clone(), pulled)
            })
            .collect();
        Self {
            names,
            pulls,
            lines: Arc::default(),
            waits: Arc::default(),
            stale_changed: Arc::default(),
            fix_scope: false,
        }
    }
}

/// A queue's record as the pass reads it: its items, each with the engine that took it.
#[derive(serde::Deserialize)]
pub struct QueueView {
    #[serde(default)]
    pub items: Vec<QueueViewItem>,
}

#[derive(serde::Deserialize)]
pub struct QueueViewItem {
    #[serde(default)]
    pub holder: Option<String>,
    pub item: bongos_pools_model::Item,
}

/// A fix item that is free for a kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FreeFix {
    /// The item id.
    pub id: String,
    /// When it was pushed, in unix seconds; `None` when its stamp is not a date.
    pub pushed_at: Option<u64>,
    /// Whether the item names an area or a path (see `bongos_pools_model::scope::placed`).
    pub placed: bool,
}

/// What the links of the read queues say for one plan.
#[derive(Default)]
pub struct QueueFixes {
    /// The wait reason of each task a live fix holds.
    pub holds: BTreeMap<bongos_lanes_model::TaskId, bongos_lanes_model::WaitReason>,
    /// The free fixes each hosted kind would take, in the order of the queues read.
    pub ready: BTreeMap<String, Vec<FreeFix>>,
    /// The report's line for each waiting or free fix and each record that could not be read.
    pub lines: Vec<String>,
    /// The text of each waiting fix's line ("<fix> waits: ..."), the lines of `lines` that say
    /// what a fix waits on.
    pub waits: Vec<String>,
    /// The changed-file records of tasks finished or gone from the graph: (task, record
    /// version). Only with `queues.fix_scope` on.
    pub stale_changed: Vec<(String, String)>,
}

/// What the plan knew of the files groups changed, for the paths note of its lines.
enum PathsCheck<'a> {
    /// `queues.fix_scope` is off: no record is read.
    Off,
    /// The records could not be read: no group's files are known.
    Failed(&'a str),
    /// The records were read; these are the groups in flight.
    Read {
        groups: &'a [bongos_pools_model::links::GroupInFlight],
        facts: &'a bongos_lanes::hosted_support::GraphFacts<'a>,
    },
}

/// What a hosted line adds for an item with paths: off, that paths were not checked; with the
/// records read, each group that may hold the item and has no record yet.
fn paths_note(item: &bongos_pools_model::Item, check: &PathsCheck) -> String {
    if item.paths.is_empty() {
        return String::new();
    }
    match check {
        PathsCheck::Off => "; paths not checked here".to_string(),
        PathsCheck::Failed(error) => format!("; paths not checked against task groups: {error}"),
        PathsCheck::Read { groups, facts } => {
            bongos_pools_model::links::holding_groups(item, groups, *facts)
                .into_iter()
                .filter(|group| group.changed.is_none())
                .map(|group| {
                    format!(
                        "; paths not checked against task group {}: no changed files recorded yet",
                        group.name
                    )
                })
                .collect()
        }
    }
}

/// The changed-file records of `records`, by task; an error naming the first that cannot be
/// read, and then no record counts.
fn read_changed(
    records: &Records,
) -> Result<BTreeMap<bongos_lanes_model::TaskId, bongos_lanes::hosted_support::Changed>, String> {
    let mut out = BTreeMap::new();
    let mut found: Vec<(&str, &Stored)> = records
        .iter()
        .filter_map(|(key, stored)| match key {
            RecordKey::Hosted(name) => {
                Some((bongos_hosted_model::changed::changed_task(name)?, stored))
            }
            _ => None,
        })
        .collect();
    found.sort_by_key(|(task, _)| *task);
    for (task, stored) in found {
        let record =
            bongos_hosted_model::changed::ChangedRecord::parse(&stored.body).map_err(|error| {
                format!("the changed-file record of {task} could not be read: {error}")
            })?;
        out.insert(
            bongos_lanes_model::TaskId::new(task),
            bongos_lanes::hosted_support::Changed {
                files: record.files,
                truncated: record.truncated,
            },
        );
    }
    Ok(out)
}

/// The changed-file records of `records` whose task is finished or gone from `graph`, as
/// (task, record version), by task.
fn stale_changed(
    records: &Records,
    graph: &bongos_lanes_model::PickGraph,
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = records
        .iter()
        .filter_map(|(key, stored)| {
            let RecordKey::Hosted(name) = key else {
                return None;
            };
            let task = bongos_hosted_model::changed::changed_task(name)?;
            let live = graph
                .task(&bongos_lanes_model::TaskId::new(task))
                .is_some_and(|found| !found.is_finished());
            (!live).then(|| (task.to_string(), stored.version.clone()))
        })
        .collect();
    out.sort();
    out
}

/// Plans the links of the queue records of `queues` in `records` over `graph`. A record that
/// cannot be parsed is skipped and named; a fix is free when the links let it go, nothing holds
/// it and no `after` item of it is outside what was read (as a remote take judges it). `parked`
/// leaves count as parked and `moving` tasks (claimed by a lane, a hosted job's say) as started,
/// since this engine's graph sees neither.
///
/// With `queues.fix_scope` on, the `hosted/changed-*` records of `records` give each group in
/// flight the files its leaves changed, and those of finished or vanished tasks are named in
/// `stale_changed` for the pass to delete; a record that cannot be read leaves every group's
/// files unknown, and the lines of items with paths say so. Off, none is read.
pub fn queue_fixes(
    queues: &HostedQueues,
    records: &Records,
    graph: &bongos_lanes_model::PickGraph,
    parked: BTreeSet<bongos_lanes_model::TaskId>,
    moving: BTreeSet<bongos_lanes_model::TaskId>,
) -> QueueFixes {
    use bongos_pools_model::links::item_name;
    use bongos_pools_model::{ItemStanding, LinkKind};
    let mut fixes = QueueFixes::default();
    if queues.fix_scope {
        fixes.stale_changed = stale_changed(records, graph);
    }
    if queues.names.is_empty() {
        return fixes;
    }
    let mut read: Vec<(String, QueueViewItem)> = Vec::new();
    for name in &queues.names {
        let Some(stored) = records.get(&RecordKey::Queue(name.clone())) else {
            continue;
        };
        match toml::from_str::<QueueView>(&stored.body) {
            Ok(view) => read.extend(view.items.into_iter().map(|item| (name.clone(), item))),
            Err(error) => fixes.lines.push(format!(
                "queue {name}: its record could not be read and is skipped: {}",
                error.message()
            )),
        }
    }
    let items: Vec<bongos_pools_model::Item> =
        read.iter().map(|(_, entry)| entry.item.clone()).collect();
    let changed = queues.fix_scope.then(|| read_changed(records));
    let facts = bongos_lanes::hosted_support::GraphFacts::new(graph)
        .with_parked(parked)
        .with_moving(moving)
        .with_changed(changed.clone().and_then(Result::ok));
    let plan = bongos_pools_model::links::plan(&items, &facts);
    let groups = if changed.as_ref().is_some_and(Result::is_ok)
        && items.iter().any(|item| !item.paths.is_empty())
    {
        bongos_pools_model::links::TaskFacts::groups_in_flight(&facts)
    } else {
        Vec::new()
    };
    let check = match &changed {
        None => PathsCheck::Off,
        Some(Err(error)) => PathsCheck::Failed(error),
        Some(Ok(_)) => PathsCheck::Read {
            groups: &groups,
            facts: &facts,
        },
    };
    fixes.holds = bongos_lanes::hosted_support::fix_holds(&plan);
    let known: BTreeSet<&str> = items.iter().map(|item| item.id.as_str()).collect();
    for (queue, entry) in &read {
        let item = &entry.item;
        let name = item_name(item);
        match plan.items.get(&item.id) {
            Some(ItemStanding::Waits(waits)) => {
                let reasons: Vec<String> = waits.iter().map(ToString::to_string).collect();
                let line = format!(
                    "{name} waits: {}{}",
                    reasons.join(", "),
                    paths_note(item, &check)
                );
                fixes.waits.push(line.clone());
                fixes.lines.push(line);
            }
            Some(ItemStanding::Pickable) if entry.holder.is_none() && item.is_takeable() => {
                if item
                    .after
                    .iter()
                    .any(|link| link.kind == LinkKind::Item && !known.contains(link.id.as_str()))
                {
                    let line = format!("{name} waits: after an item this pass did not read");
                    fixes.waits.push(line.clone());
                    fixes.lines.push(line);
                    continue;
                }
                let kinds: Vec<&str> = queues
                    .pulls
                    .iter()
                    .filter(|(_, pulled)| pulled.contains(queue))
                    .map(|(kind, _)| kind.as_str())
                    .collect();
                let pushed_at = chrono::DateTime::parse_from_rfc3339(&item.pushed.at)
                    .ok()
                    .and_then(|at| u64::try_from(at.timestamp()).ok());
                for kind in &kinds {
                    fixes
                        .ready
                        .entry(kind.to_string())
                        .or_default()
                        .push(FreeFix {
                            id: item.id.clone(),
                            pushed_at,
                            placed: bongos_pools_model::scope::placed(item),
                        });
                }
                if !kinds.is_empty() {
                    fixes.lines.push(format!(
                        "{name} is free for {}{}",
                        kinds.join(", "),
                        paths_note(item, &check)
                    ));
                }
            }
            _ => {}
        }
    }
    fixes
}

/// The work item of a free fix: a `Fix`, aged from when it was pushed. With `fix_scope` on it
/// is `unplaced` when the item names no area and no path.
pub fn free_fix_item(fix: &FreeFix, fix_scope: bool) -> WorkItem {
    WorkItem {
        id: fix.id.clone(),
        class: WorkClass::Fix,
        since: fix.pushed_at,
        unplaced: fix_scope && !fix.placed,
        ..WorkItem::default()
    }
}

/// The work item of an assignment: a `Finish` when every leaf under its task (the owner it
/// changes, else the assigned task) is finished, otherwise a `Step`. Its `since` is left to the
/// pass, which fills it from the first sighting of the id.
pub fn assignment_item(
    graph: &bongos_lanes_model::PickGraph,
    assignment: &bongos_lanes_model::Assignment,
) -> WorkItem {
    use bongos_lanes_model::AssignedWork;
    let task = match &assignment.work {
        AssignedWork::Leaf { task, .. } => Some(task),
        AssignedWork::Extension { task, .. } => task.as_ref(),
    };
    let owner = assignment
        .owner_change
        .first()
        .map(|change| &change.task)
        .or(task);
    let finished = owner.is_some_and(|owner| {
        let leaves = graph.leaves_under(owner);
        !leaves.is_empty() && leaves.iter().all(|leaf| leaf.is_finished())
    });
    WorkItem {
        id: task.map_or_else(|| assignment.workflow.clone(), |task| task.0.clone()),
        class: if finished {
            WorkClass::Finish
        } else {
            WorkClass::Step
        },
        ..WorkItem::default()
    }
}

/// What `explain` assigns to each hosted kind over the records of one pass: every remote claim
/// and every released record kept halted or done is claimed elsewhere, and the pick prefers as
/// a job of the kind would.
///
/// The graph is the one of `tree` (the work tree at the commit the pass reads); the pull requests
/// the pass's merged step found merged or closed (`merged`, filled before the plan asks) are laid
/// on it, so a task that waits for a merge is picked in the pass that sees the merge, before the
/// result is written.
///
/// With `queues` naming queues (`queues.links` on), the links of their fixes hold tasks as the
/// picker's holds, and each free fix of a queue a kind pulls is one more work item of that kind,
/// so a lane is started for it; the lane job's own take decides which engine gets it. The fix
/// lines of each plan are kept in `queues.lines`.
pub fn hosted_explain(
    lanes: bongos_lanes::hosted_support::LoadedLanes,
    tree: bongos_work_model::store::WorkTree,
    merged: Arc<std::sync::Mutex<Vec<pr_watch::Verdict>>>,
    state: bongos_lanes_model::LanesState,
    kinds: Vec<String>,
    switches: bongos_hosted_model::Switches,
    queues: HostedQueues,
    pipelining: bool,
) -> impl Fn(&Records) -> BTreeMap<String, Vec<WorkItem>> + Send + 'static {
    use bongos_lanes_model::{HostedPick, OwnerState, PickOutcome, TaskId, WaitReason, explain};
    move |records| {
        let verdicts = merged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let rebuilt = graph_with_verdicts(&tree, &verdicts);
        let graph = rebuilt.as_ref().unwrap_or(&lanes.graph);
        let mut claimed = BTreeMap::new();
        let mut holders = BTreeMap::new();
        let mut parked = BTreeSet::new();
        // The leaves a lane of some engine works ahead of their parent, by their records.
        let mut ahead_held = BTreeMap::new();
        for (key, stored) in records {
            if let RecordKey::WorkAhead(child) = key
                && let Ok(ahead) =
                    toml::from_str::<bongos_lanes::hosted_support::WorkAheadClaim>(&stored.body)
                && ahead.lane.is_some()
                && let Some(engine) = ahead.engine.clone()
            {
                let child = TaskId::new(child.clone());
                ahead_held.insert(child.clone(), ahead.held_elsewhere(&child, &engine));
                continue;
            }
            let RecordKey::Task(id) = key else {
                continue;
            };
            let Ok(claim) = toml::from_str::<bongos_lanes::hosted_support::TaskClaim>(&stored.body)
            else {
                continue;
            };
            let task = TaskId::new(id.clone());
            if let Some(lane) = &claim.lane {
                let engine = claim
                    .engine
                    .as_ref()
                    .map_or("an engine", |engine| engine.as_str())
                    .to_string();
                holders.insert(task.clone(), engine.clone());
                claimed.insert(
                    task,
                    WaitReason::Held {
                        reason: format!("{id} is claimed by {lane} on {engine}"),
                    },
                );
            } else if claim.state == Some(OwnerState::Halted) {
                parked.extend(
                    graph
                        .leaves_under(&task)
                        .into_iter()
                        .map(|leaf| leaf.id.clone()),
                );
                claimed.insert(task, WaitReason::Other(format!("{id} is halted")));
            } else if claim
                .released_done(bongos_lanes::hosted_support::leaves_now(graph, &task).as_ref())
            {
                claimed.insert(
                    task,
                    WaitReason::Other(format!(
                        "{id} is {}",
                        bongos_lanes::hosted_support::DONE_TEXT
                    )),
                );
            }
        }
        let moving: BTreeSet<TaskId> = holders.keys().cloned().collect();
        let fixes = queue_fixes(&queues, records, graph, parked, moving);
        *queues
            .lines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = fixes.lines.clone();
        *queues
            .waits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = fixes.waits.clone();
        *queues
            .stale_changed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = fixes.stale_changed.clone();
        // Enough lanes of the kind that every task it would take is counted.
        let lanes_of_kind = u32::try_from(graph.walk().count())
            .unwrap_or(u32::MAX)
            .max(1);
        kinds
            .iter()
            .map(|kind| {
                let counts = lanes
                    .table
                    .kinds
                    .iter()
                    .map(|declared| {
                        let count = if &declared.name == kind {
                            lanes_of_kind
                        } else {
                            0
                        };
                        (declared.name.clone(), count)
                    })
                    .collect();
                let mut options = bongos_lanes::hosted_support::pick_options_with(
                    None,
                    &state,
                    graph,
                    &lanes.table,
                    counts,
                    None,
                    lanes.options.stamp.clone(),
                );
                options.claimed_elsewhere = claimed.clone();
                options.holds.extend(fixes.holds.clone());
                options.pipelining = pipelining;
                options.work_ahead_held = ahead_held.clone();
                options.hosted = Some(HostedPick {
                    two_lanes: switches.two_lanes,
                    stacking: switches.stacking,
                    holders: holders.clone(),
                });
                let dry = explain(graph, &state, &lanes.table, &options);
                let mut items: Vec<WorkItem> = dry
                    .per_lane
                    .iter()
                    .filter(|(lane, _)| &lane.kind == kind)
                    .filter_map(|(_, outcome)| match outcome {
                        PickOutcome::Assign(assignment) => Some(assignment),
                        _ => None,
                    })
                    .map(|assignment| assignment_item(graph, assignment))
                    .collect();
                items.extend(
                    fixes
                        .ready
                        .get(kind)
                        .into_iter()
                        .flatten()
                        .map(|fix| free_fix_item(fix, queues.fix_scope)),
                );
                (kind.clone(), items)
            })
            .collect()
    }
}

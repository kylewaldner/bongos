//! The lanes' edge source for the wait graph: what each waiting task waits for, from the picker's
//! dry run (with no cut of the waiting list), the lanes' owner and lane records and the lane
//! table. Everything stays behind `wait_graph.enabled`: with it off nothing is registered, watched
//! or collected.
//!
//! The mapping is pure ([`reason_edges`], [`facts_from`]); [`LanesEdgeSource`] only reads the
//! inputs and hands them to it.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use anyhow::Result;
use bongos_lanes_model::table::OwnerMode;
use bongos_lanes_model::{
    LaneId, LaneTable, LanesState, OwnerState, PickGraph, PickOptions, RunSubject, TaskId,
    WaitReason, Waiting, WorkAheadReason, area_conflict, explain, short_run, table_lanes,
};
use bongos_wait_graph::{EdgeSource, WaitGraph, WaitGraphSettings};
use bongos_wait_graph_model::{Edge, EdgeKind, Facts, ItemRef, Mode, Target};
use futures::StreamExt as _;
use gpui::{App, AppContext as _, Global, Task};
use settings::{Settings as _, SettingsStore};

use crate::LanesSettings;
use crate::read_modes::{load, read_pick_state};

/// The reason text of a pin to a lane the table does not have.
const NOT_IN_TABLE: &str = "which is not in the lane table";
/// The reason text of a task no rule gives a workflow.
pub(crate) const NO_WORKFLOW: &str = "no dispatch rule or todo workflow";

/// What the mapping reads besides the reason.
pub(crate) struct WaitContext<'a> {
    pub graph: &'a PickGraph,
    pub state: &'a LanesState,
    pub table: &'a LaneTable,
    /// The names of the lanes the table gives (`build-1`, ...).
    pub lanes: BTreeSet<String>,
}

fn task_ref(id: &TaskId) -> ItemRef {
    ItemRef::Task(id.0.clone())
}

fn edge(from: &TaskId, to: Target, kind: EdgeKind, why: &str) -> Edge {
    Edge {
        from: task_ref(from),
        to,
        kind,
        mode: Mode::All,
        why: why.to_string(),
    }
}

fn running(what: &str) -> Target {
    Target::Running {
        what: what.to_string(),
    }
}

fn person(what: String) -> Target {
    Target::Person { what }
}

fn never(reason: String) -> Target {
    Target::Never { reason }
}

fn owner_key(ctx: &WaitContext, leaf: &TaskId) -> TaskId {
    match ctx.table.owner {
        OwnerMode::Top => ctx.graph.top_level_of(leaf),
        OwnerMode::SelfOwned => leaf.clone(),
    }
}

/// The edges of `task`, which waits for `reason`.
pub(crate) fn reason_edges(task: &TaskId, reason: &WaitReason, ctx: &WaitContext) -> Vec<Edge> {
    let why = reason.to_string();
    let one = |to: Target, kind: EdgeKind| vec![edge(task, to, kind, &why)];
    match reason {
        WaitReason::Dependency { on, .. } => one(Target::Item(task_ref(on)), EdgeKind::Dependency),
        WaitReason::Area { tag, with, .. } => {
            let unit = owner_key(ctx, task);
            let exempt = area_conflict(
                ctx.table,
                &unit,
                &ctx.graph.subtree_areas(&unit),
                with,
                &ctx.graph.subtree_areas(with),
            )
            .is_none();
            if exempt {
                Vec::new()
            } else {
                // The edge's `why` is the area tag alone, so a chain reads "waits for area
                // `editor`, held by ...".
                vec![edge(
                    task,
                    Target::Item(task_ref(with)),
                    EdgeKind::Area,
                    tag,
                )]
            }
        }
        WaitReason::Pool { name, .. } => {
            one(running(&format!("pool `{name}`")), EdgeKind::Capacity)
        }
        WaitReason::Finished => one(
            running("finished; freed on the next pass"),
            EdgeKind::Capacity,
        ),
        WaitReason::Owner { lane, state } => match state {
            OwnerState::Halted | OwnerState::Stopped => one(
                person(format!("resume or adopt the {state} task of {lane}")),
                EdgeKind::Owner,
            ),
            _ => one(
                running(&format!("{lane} owns it ({state})")),
                EdgeKind::Owner,
            ),
        },
        WaitReason::PinNotRunning { to } => {
            if ctx.lanes.contains(to) {
                one(person(format!("start {to}")), EdgeKind::Pin)
            } else {
                one(
                    never(format!("pinned to {to}, {NOT_IN_TABLE}")),
                    EdgeKind::Pin,
                )
            }
        }
        WaitReason::NoWorkflow => one(never(NO_WORKFLOW.to_string()), EdgeKind::Prerequisite),
        WaitReason::LaneKind { kind } => one(
            never(format!(
                "only a {kind} lane takes it; add one to the lane table or change the dispatch rules"
            )),
            EdgeKind::Pin,
        ),
        WaitReason::StaleGraph { .. } => one(
            never("the task graph differs from the accepted stamp; run lanes: accept graph".into()),
            EdgeKind::Prerequisite,
        ),
        WaitReason::AheadCap { .. }
        | WaitReason::InstanceLimit { .. }
        | WaitReason::ActiveRun { .. }
        | WaitReason::Bound
        | WaitReason::Pin { .. } => one(running(&why), EdgeKind::Capacity),
        WaitReason::Held { .. } | WaitReason::Hook { .. } => {
            one(person(why.clone()), EdgeKind::Gate)
        }
        WaitReason::Fix {
            exhausted: false, ..
        } => one(running("the fix runs first"), EdgeKind::Prerequisite),
        WaitReason::Fix {
            fix,
            exhausted: true,
            ..
        } => one(
            person(format!("close or requeue fix {fix}")),
            EdgeKind::Prerequisite,
        ),
        // A leaf not worked ahead waits on what the reason names: a lane or an area is a
        // capacity wait; the others (its parent not yet in review, a switch or the shape of the
        // graph) are a prerequisite, not capacity.
        WaitReason::WorkAhead(reason) => match reason {
            WorkAheadReason::NoFreeLane
            | WorkAheadReason::WorkAheadUsed
            | WorkAheadReason::Area => one(running(&why), EdgeKind::Capacity),
            WorkAheadReason::ParentNotInReview
            | WorkAheadReason::GrandparentNotComplete
            | WorkAheadReason::SwitchOff
            | WorkAheadReason::OptedOut
            | WorkAheadReason::EdgeOnGroup
            | WorkAheadReason::TwoParents => one(running(&why), EdgeKind::Prerequisite),
        },
        // A parent with a leaf worked ahead of it is not held up by it.
        WaitReason::WorkedAheadBy { .. } => Vec::new(),
        // The worked-ahead leaf ships once its parent is done: the dependency edge.
        WaitReason::WaitsForParent { parent } => {
            one(Target::Item(task_ref(parent)), EdgeKind::Dependency)
        }
        WaitReason::ParentChanged { parent, .. } => one(
            person(format!(
                "resolve the change of {parent}: continue, rebase or park (lanes: resolve parent change)"
            )),
            EdgeKind::Gate,
        ),
        WaitReason::Parked { parent, by } => one(
            person(format!(
                "{by} parked it after {parent} changed; continue or rebase it (lanes: resolve parent change)"
            )),
            EdgeKind::Gate,
        ),
        WaitReason::Failed(_) => one(person(why.clone()), EdgeKind::Owner),
        WaitReason::Environment(_) => one(running("environment"), EdgeKind::Environment),
        WaitReason::Other(_) => one(person(why.clone()), EdgeKind::Gate),
    }
}

/// The latest job run of the unit `id`: the run of its owner lane's job (active, parked or
/// halted), else an active run of a leaf under it.
fn unit_run(ctx: &WaitContext, id: &TaskId) -> Option<String> {
    let from_lane = ctx
        .state
        .owners
        .get(id)
        .and_then(|owner| owner.lane.as_ref())
        .and_then(|lane| ctx.state.lanes.get(lane))
        .and_then(|lane| lane.job.as_ref())
        .map(|job| job.run_id.clone());
    from_lane.or_else(|| {
        ctx.graph
            .leaves_under(id)
            .into_iter()
            .find_map(|leaf| leaf.active_run.clone())
    })
}

fn run_edge(task: &TaskId, run: &str) -> Edge {
    edge(
        task,
        Target::Item(ItemRef::Run(run.to_string())),
        EdgeKind::Owner,
        &format!("job run {}", short_run(run)),
    )
}

/// The facts of the lanes: the edges of every waiting task, the owner edges of every unit and
/// ancestor, the job runs of tasks in flight, and a label for every item.
pub(crate) fn facts_from(waiting: &[Waiting], ctx: &WaitContext) -> Facts {
    let mut edges: Vec<Edge> = Vec::new();
    for wait in waiting {
        edges.extend(reason_edges(&wait.task, &wait.reason, ctx));
    }
    // A prerequisite target may be a subtree, so a unit or an ancestor waits for each of its
    // unfinished leaves and for its latest job run.
    for task in ctx.graph.walk() {
        if task.children.is_empty() {
            if let Some(run) = unit_run(ctx, &task.id) {
                edges.push(run_edge(&task.id, &run));
            }
            continue;
        }
        for leaf in ctx.graph.leaves_under(&task.id) {
            if !leaf.is_finished() && leaf.id != task.id {
                edges.push(edge(
                    &task.id,
                    Target::Item(task_ref(&leaf.id)),
                    EdgeKind::Owner,
                    &format!("waits for {}", leaf.name),
                ));
            }
        }
        if let Some(run) = unit_run(ctx, &task.id) {
            edges.push(run_edge(&task.id, &run));
        }
    }
    for owner in ctx.state.owners.keys() {
        if ctx.graph.task(owner).is_none()
            && let Some(run) = unit_run(ctx, owner)
        {
            edges.push(run_edge(owner, &run));
        }
    }
    for lane in ctx.state.lanes.values() {
        if let Some(job) = &lane.job
            && let RunSubject::Task(task) = &job.subject
        {
            edges.push(run_edge(task, &job.run_id));
        }
    }
    let mut seen = BTreeSet::new();
    edges.retain(|edge| seen.insert((edge.from.clone(), edge.to.clone(), edge.kind)));

    let mut labels: BTreeMap<ItemRef, String> = BTreeMap::new();
    for task in ctx.graph.walk() {
        labels.insert(task_ref(&task.id), task.name.clone());
    }
    for edge in &edges {
        let items = [Some(&edge.from), item_of(&edge.to)];
        for item in items.into_iter().flatten() {
            labels.entry(item.clone()).or_insert_with(|| match item {
                ItemRef::Task(id) => id.clone(),
                ItemRef::Run(id) => format!("run {}", short_run(id)),
                other => other.key(),
            });
        }
    }
    Facts {
        items: labels.into_iter().collect(),
        edges,
    }
}

fn item_of(target: &Target) -> Option<&ItemRef> {
    match target {
        Target::Item(item) => Some(item),
        _ => None,
    }
}

/// What the source shares with its registration and its watchers.
#[derive(Default)]
struct Shared {
    /// The projects whose state events poke the graph.
    watched: RefCell<BTreeSet<String>>,
    registered: Cell<bool>,
    observing_tasks: Cell<bool>,
}

fn enabled(cx: &App) -> bool {
    cx.has_global::<SettingsStore>() && WaitGraphSettings::get_global(cx).enabled
}

/// The lanes' source of wait graph facts.
pub struct LanesEdgeSource {
    shared: Rc<Shared>,
}

impl EdgeSource for LanesEdgeSource {
    fn name(&self) -> String {
        "lanes".to_string()
    }

    fn collect(&self, project: &str, cx: &mut App) -> Task<Result<Facts>> {
        if !enabled(cx) || !LanesSettings::get_global(cx).enabled {
            return Task::ready(Ok(Facts::default()));
        }
        let Some(repo) = bongos_work_engine::project_repos::OpenProjectRepos::listed(cx)
            .into_iter()
            .map(|loaded| loaded.repo().clone())
            .find(|repo| repo.location().id == project)
        else {
            return Task::ready(Ok(Facts::default()));
        };
        watch(&self.shared, project, &repo, cx);
        let Some(handle) = repo.state() else {
            return Task::ready(Ok(Facts::default()));
        };
        let read = match handle.read(read_pick_state) {
            Ok(read) => read,
            Err(error) => return Task::ready(Err(error)),
        };
        let location = repo.location().clone();
        let project = project.to_string();
        let loading = cx.background_spawn(async move { load(&location, 0).await });
        cx.spawn(async move |cx| {
            let mut loaded = loading.await?;
            cx.update(|cx| loaded.use_options_now(&read, &project, cx));
            // No waiting leaf is cut.
            loaded.options.waiting_limit = None;
            let dry = explain(&loaded.graph, &read.state, &loaded.table, &loaded.options);
            Ok(facts_of(
                &dry.waiting,
                &loaded.graph,
                &read.state,
                &loaded.table,
                &loaded.options,
            ))
        })
    }
}

fn facts_of(
    waiting: &[Waiting],
    graph: &PickGraph,
    state: &LanesState,
    table: &LaneTable,
    options: &PickOptions,
) -> Facts {
    let ctx = WaitContext {
        graph,
        state,
        table,
        lanes: table_lanes(table, options)
            .iter()
            .map(LaneId::to_string)
            .collect(),
    };
    facts_from(waiting, &ctx)
}

/// Pokes the graph for each watched project, when the wait graph is on.
fn poke_watched(shared: &Shared, cx: &mut App) {
    if !enabled(cx) {
        return;
    }
    let projects: Vec<String> = shared.watched.borrow().iter().cloned().collect();
    for project in projects {
        WaitGraph::poke(&project, cx);
    }
}

/// Pokes the graph of `project` on every state event of its store, once per project.
fn watch(
    shared: &Rc<Shared>,
    project: &str,
    repo: &bongos_project_repo::ProjectRepo,
    cx: &mut App,
) {
    if shared.watched.borrow().contains(project) {
        return;
    }
    let Some(mut events) = repo
        .state()
        .and_then(|state| state.opened_writer())
        .map(|writer| writer.subscribe())
    else {
        return;
    };
    shared.watched.borrow_mut().insert(project.to_string());
    let project = project.to_string();
    cx.spawn(async move |cx| {
        while events.next().await.is_some() {
            // Events that came meanwhile are covered by the same poke.
            while events.try_recv().is_ok() {}
            cx.update(|cx| {
                if enabled(cx) {
                    WaitGraph::poke(&project, cx);
                }
            });
        }
    })
    .detach();
}

/// Registers the lanes' source with the wait graph and starts following task changes, once, when
/// `wait_graph.enabled` is on and the wait graph is installed. Cheap and idempotent: call it again
/// after [`WaitGraph::init`] or when the setting changes. With the setting off it does nothing.
pub fn sync_wait_graph_source(cx: &mut App) {
    let shared = cx.default_global::<WaitGraphLanesSlot>().0.clone();
    if !enabled(cx) {
        return;
    }
    if !shared.registered.get() && cx.has_global::<WaitGraph>() {
        shared.registered.set(true);
        WaitGraph::register_source(
            Rc::new(LanesEdgeSource {
                shared: shared.clone(),
            }),
            cx,
        );
    }
    if !shared.observing_tasks.get()
        && let Some(store) = bongos_work_engine::WorkStore::global(cx)
    {
        shared.observing_tasks.set(true);
        cx.observe(&store, move |_, cx| poke_watched(&shared, cx))
            .detach();
    }
}

#[derive(Default)]
struct WaitGraphLanesSlot(Rc<Shared>);

impl Global for WaitGraphLanesSlot {}

/// Wires the source into the crate's init: it registers (and follows the lanes' changes) only
/// while `wait_graph.enabled` is on.
pub(crate) fn init(cx: &mut App) {
    sync_wait_graph_source(cx);
    cx.observe_global::<SettingsStore>(sync_wait_graph_source)
        .detach();
}

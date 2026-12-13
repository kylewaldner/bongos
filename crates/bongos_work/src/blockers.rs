//! The `task: show blockers` buffer: every task holding a task back, by its own edges and its
//! ancestors', with where each blocker stands. Another crate that runs work registers a
//! [`BlockerSource`] to say who owns a blocker and what it does now; without one the buffer shows
//! the edges alone.

use std::rc::Rc;

use bongos_work_model::UnblockPoint;
use bongos_work_model::deps::DepGraph;
use bongos_work_model::derive;
use bongos_work_model::graph::state_label;
use bongos_work_model::rules::Place;
use bongos_work_model::store::{Task, WorkTree};
use gpui::{App, Global};

use crate::wait_arrival::ItemArrival;

/// The title of the blockers buffer.
pub const BLOCKERS_TITLE: &str = "Blockers";

/// Where a blocker stands, as far as the source knows. Every field is optional; one the source
/// does not know is left out of the line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Standing {
    /// The lane that owns the blocker's top-level task.
    pub owner_lane: Option<String>,
    /// The owner record's state, such as `active`.
    pub owner_state: Option<String>,
    /// The blocker's active run.
    pub run: Option<String>,
    /// The node of that run in flight.
    pub node: Option<String>,
    /// Why nothing is working on the blocker now, when nothing is.
    pub picker_reason: Option<String>,
}

/// A source of [`Standing`]s.
pub trait BlockerSource {
    /// The standing of `task` of `project`, whose top-level task is `top`. `None` when the source
    /// knows nothing of it.
    fn standing(&self, project: &str, task: &str, top: &str, cx: &App) -> Option<Standing>;
}

/// The registered blocker sources, asked in the order they were registered.
#[derive(Clone, Default)]
pub struct BlockerSources(Vec<Rc<dyn BlockerSource>>);

impl Global for BlockerSources {}

impl BlockerSources {
    pub fn register(source: Rc<dyn BlockerSource>, cx: &mut App) {
        cx.default_global::<Self>().0.push(source);
    }

    /// The first standing a source gives.
    pub fn standing(&self, project: &str, task: &str, top: &str, cx: &App) -> Option<Standing> {
        self.0
            .iter()
            .find_map(|source| source.standing(project, task, top, cx))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

fn point_text(point: UnblockPoint) -> &'static str {
    match point {
        UnblockPoint::Review => "review",
        UnblockPoint::Implemented => "implemented",
        UnblockPoint::Merged => "merged",
    }
}

/// The point at which `blocker` stops holding `holder` back, by the edge `holder` has to it.
fn point_of(holder: &Task, blocker: &Task) -> Option<UnblockPoint> {
    let file = holder.file.as_ref()?;
    let sibling = blocker.dir.parent() == holder.dir.parent();
    file.after
        .iter()
        .find(|edge| sibling && edge.task == blocker.slug)
        .map(|edge| edge.unblock)
        .or_else(|| {
            file.stacked_on
                .as_ref()
                .filter(|edge| sibling && edge.task == blocker.slug)
                .map(|edge| edge.unblock)
        })
        .or_else(|| {
            file.depends_on()
                .iter()
                .find(|edge| blocker.id() == Some(edge.id.as_str()))
                .map(|edge| edge.unblock)
        })
}

fn standing_line(standing: &Standing) -> Option<String> {
    let mut parts = Vec::new();
    match (&standing.owner_lane, &standing.owner_state) {
        (Some(lane), Some(state)) => parts.push(format!("owner {lane} ({state})")),
        (Some(lane), None) => parts.push(format!("owner {lane}")),
        (None, Some(state)) => parts.push(format!("owner {state}")),
        (None, None) => {}
    }
    if let Some(run) = &standing.run {
        parts.push(format!("run {run}"));
    }
    if let Some(node) = &standing.node {
        parts.push(format!("node {node}"));
    }
    if let Some(reason) = &standing.picker_reason {
        parts.push(format!("not running: {reason}"));
    }
    (!parts.is_empty()).then(|| format!("  standing: {}", parts.join(", ")))
}

/// The text of the blockers buffer for the task `id`: each task holding it back (through its own
/// edges or an ancestor's), by display path, with the point it must reach, its state, and the
/// line `standing` gives for it as `(project, task, top-level task)`. Pure: it reads only `tree`
/// and `standing`.
pub fn blockers_text(
    tree: &WorkTree,
    id: &str,
    standing: &dyn Fn(&str, &str, &str) -> Option<Standing>,
) -> String {
    blockers_text_with(tree, id, standing, &|_, _| None)
}

/// [`blockers_text`] with what the wait graph says of each blocker: `arrival` gives the verdict on
/// `(project, task)`. It adds an `arrival:` line to a blocker and, for one that cannot arrive, a
/// `because:` line with the chain, and an `item:` line with the key the wait graph names it by; a blocker `arrival` knows nothing of keeps its lines as they
/// are.
pub fn blockers_text_with(
    tree: &WorkTree,
    id: &str,
    standing: &dyn Fn(&str, &str, &str) -> Option<Standing>,
    arrival: &dyn Fn(&str, &str) -> Option<ItemArrival>,
) -> String {
    let Ok(place) = Place::locate(tree, id) else {
        return format!("no task has the id {id}");
    };
    let blockers = derive::blocking_targets(place.task, tree);
    let graph = place
        .project
        .map(|project| DepGraph::from_project(&project.task));
    let name = |task: &Task| match (&graph, task.id()) {
        (Some(graph), Some(id)) => graph.display_path(id),
        _ => task.named_goal(),
    };
    if blockers.is_empty() {
        return format!("{} is not blocked by any edge", name(place.task));
    }
    // The task and its ancestors, nearest first: whose edges can name a blocker.
    let holders: Vec<&Task> = std::iter::once(place.task)
        .chain(place.ancestors.iter().copied())
        .collect();
    let mut out = format!("Blockers of {}\n", name(place.task));
    let mut seen: Vec<&std::path::Path> = Vec::new();
    for blocker in blockers {
        if seen.contains(&blocker.dir.as_path()) {
            continue;
        }
        seen.push(&blocker.dir);
        out.push('\n');
        out.push_str(&name(blocker));
        out.push('\n');
        if let Some(point) = holders.iter().find_map(|holder| point_of(holder, blocker)) {
            out.push_str(&format!("  waits for: {}\n", point_text(point)));
        }
        out.push_str(&format!(
            "  state: {}\n",
            state_label(derive::state(blocker, tree))
        ));
        if let (Some(project), Some(blocker_id)) = (place.project, blocker.id()) {
            let top = top_level_of(&project.task, blocker)
                .and_then(Task::id)
                .unwrap_or(blocker_id);
            if let Some(line) = standing(&project.slug, blocker_id, top)
                .as_ref()
                .and_then(standing_line)
            {
                out.push_str(&line);
                out.push('\n');
            }
            if let Some(arrival) = arrival(&project.slug, blocker_id) {
                out.push_str(&format!("  arrival: {}\n", arrival.text));
                // The key the wait graph names the blocker by, for `wait: explain` at point.
                out.push_str(&format!("  item: task:{blocker_id}\n"));
                if let Some(chain) = &arrival.chain {
                    out.push_str(&format!("  because: {chain}\n"));
                }
            }
        }
    }
    out
}

/// The child of `top_group` that holds `task` (or is it).
fn top_level_of<'a>(top_group: &'a Task, task: &Task) -> Option<&'a Task> {
    top_group
        .children
        .iter()
        .find(|child| task.dir.starts_with(&child.dir))
}

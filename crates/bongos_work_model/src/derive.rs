//! Derived state as pure functions over the loaded tree: a task's shape, whether it is stackable,
//! its state and whether it is blocked. Nothing here reads or writes a file, and no derived value
//! is ever stored; every snapshot recomputes them, so reaching an unblock point clears a badge
//! without a reload.
//!
//! Todos are matched by `role`, never by `name`, so renaming the implement todo changes nothing.
//! The design's `state(task, tree, settings)` takes no settings here: nothing in the state depends
//! on them yet.

use std::path::Path;

use crate::deps::DepGraph;
pub use crate::graph::{child_order, level_graph};
use crate::store::{Task, WorkTree};
use crate::types::{
    Edge, Kind, ResultKind, ResultState, Status, TaskFile, Todo, TodoRole, TodoState, UnblockPoint,
};

/// Whether a task holds other tasks or does the work itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Shape {
    Group,
    Leaf,
}

/// The derived state of a task.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum State {
    Cancelled,
    Done,
    /// The PR is merged but the ships todo is still open.
    Merged,
    Blocked,
    Ready,
    InProgress,
    Review,
    Implemented,
}

/// A group when it has children, else a leaf. A project's top task is always a group, even while
/// it is empty.
pub fn shape(task: &Task, tree: &WorkTree) -> Shape {
    if !task.children.is_empty()
        || crate::groups::is_branch_group(task)
        || tree
            .projects
            .iter()
            .any(|project| project.task.dir == task.dir)
    {
        Shape::Group
    } else {
        Shape::Leaf
    }
}

/// Whether the task has a `produces-branch` todo and a `ships` todo, whatever they are named.
pub fn stackable(task: &Task) -> bool {
    task.file.as_ref().is_some_and(|file| {
        has_role(&file.todos, TodoRole::ProducesBranch) && has_role(&file.todos, TodoRole::Ships)
    })
}

/// The first todo still open.
pub fn current_todo(task: &Task) -> Option<&Todo> {
    task.file
        .as_ref()?
        .todos
        .iter()
        .find(|todo| todo.state == TodoState::Open)
}

/// A leaf whose todos are all closed and that no hold keeps from Done ([`Task::done_hold`]).
/// Cancelled and skipped todos never block. A leaf with no todos at all is not done: it has not
/// been set up yet, and calling it done would also mark the group around it done.
pub fn leaf_done(task: &Task) -> bool {
    task.done_hold.is_none() && task.file.as_ref().is_some_and(leaf_done_file)
}

/// The derived state of `task` within `tree`.
///
/// Leaves of the PR kinds (`pr-ship`, `pr-merge`) take the first match of: Cancelled, Done,
/// Merged, Blocked, Ready, In Progress, Review, Implemented. Other leaves take Cancelled, Done,
/// Blocked, Ready, In Progress. A leaf's Blocked includes blocking inherited from its parent
/// groups. A group takes Cancelled, Done, Blocked (by its own edges only), In Progress, Ready.
/// A task whose `task.toml` has never parsed is Ready.
///
/// A task with a [`Task::done_hold`] is never Done: its closed todos and a `status` of done do
/// not count, so it keeps the stage it had before Done (In Progress for a leaf that is not a PR
/// kind), and a group with one is never Done either.
pub fn state(task: &Task, tree: &WorkTree) -> State {
    let Some(file) = &task.file else {
        return State::Ready;
    };
    if shape(task, tree) == Shape::Group {
        return group_state(task, file, tree);
    }
    let held = is_held(task);
    let stage = if is_pr_kind(file.kind) {
        pr_stage(file, held)
    } else {
        other_stage(file, held)
    };
    match stage {
        State::Ready | State::InProgress | State::Review | State::Implemented => {
            if blocked(task, tree) {
                State::Blocked
            } else {
                stage
            }
        }
        State::Cancelled | State::Done | State::Merged | State::Blocked => stage,
    }
}

/// Whether the task is blocked. True when any `after` edge has not reached its unblock point,
/// when the `stacked_on` target has not reached its point or is Cancelled ("retarget needed", see
/// [`retarget_needed`]), or when its parent group is blocked: blocking inherits downward.
///
/// A target reaches a point as follows (the points order Implemented < Review < Merged). A PR
/// target reaches the points its own state has passed, and every point once Done or once its PR
/// is merged. A non-PR target reaches every point when Done. A group target reaches a point when
/// every non-cancelled leaf under it has. A Cancelled `after` target counts as reached, because
/// cancelled items never block.
///
/// A broken edge, one naming a sibling that does not exist, does not block. It would otherwise
/// block until someone edited the file, and the sibling may appear a moment later (an agent
/// creating it). The task is flagged through [`Task::broken_edges`] instead, which the loader
/// fills. A sibling whose `task.toml` has never parsed has reached nothing, so the edge on it
/// blocks until that file is fixed.
pub fn blocked(task: &Task, tree: &WorkTree) -> bool {
    let Some(context) = context(tree, task) else {
        return false;
    };
    own_edges_block(task, context.siblings)
        || !unreached_depends(task, tree).is_empty()
        || context.parent.is_some_and(|parent| blocked(parent, tree))
}

/// Whether `target` has reached `point`, as an edge sees it. A Cancelled target counts as reached
/// here; a `depends_on` edge treats a Cancelled target as unreached on its own.
pub fn edge_reached(target: &Task, point: UnblockPoint) -> bool {
    reached(target, point)
}

/// The tasks of the project (or activity) that holds `task`, every level.
fn scope_tasks<'a>(tree: &'a WorkTree, task: &Task) -> Vec<&'a Task> {
    for project in &tree.projects {
        let tasks = project.task.walk();
        if tasks.iter().any(|found| found.dir == task.dir) {
            return tasks;
        }
    }
    for activity in &tree.activities {
        let tasks: Vec<&Task> = activity.oneoffs.iter().flat_map(Task::walk).collect();
        if tasks.iter().any(|found| found.dir == task.dir) {
            return tasks;
        }
    }
    Vec::new()
}

/// The targets of the task's own `depends_on` edges that have not reached their unblock point.
/// An id naming no task in the project is a broken edge and is skipped; a Cancelled target never
/// counts as reached.
fn unreached_depends<'a>(task: &Task, tree: &'a WorkTree) -> Vec<&'a Task> {
    let Some(file) = &task.file else {
        return Vec::new();
    };
    let edges = file.depends_on();
    if edges.is_empty() {
        return Vec::new();
    }
    let scope = scope_tasks(tree, task);
    edges
        .iter()
        .filter_map(|edge| {
            scope
                .iter()
                .copied()
                .find(|target| target.id() == Some(edge.id.as_str()))
                .filter(|target| {
                    target.dir != task.dir
                        && (is_cancelled(target) || !reached(target, edge.unblock))
                })
        })
        .collect()
}

/// One `depends_on` edge of a task as a view shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrossLink {
    pub id: String,
    pub unblock: UnblockPoint,
    /// The target's goals from its top-level task down, joined " / "; the id when the project
    /// holds no such task.
    pub path: String,
    /// Whether the target is in the project.
    pub found: bool,
    /// Whether the target has reached the unblock point (never true for a Cancelled target or a
    /// missing one).
    pub reached: bool,
}

/// The task's `depends_on` edges, resolved within its project, in file order. A readable edge is
/// listed whatever the `work.cross_task_edges` setting says.
pub fn cross_links(task: &Task, tree: &WorkTree) -> Vec<CrossLink> {
    let Some(file) = &task.file else {
        return Vec::new();
    };
    let edges = file.depends_on();
    if edges.is_empty() {
        return Vec::new();
    }
    let project = tree.projects.iter().find(|project| {
        project
            .task
            .walk()
            .iter()
            .any(|found| found.dir == task.dir)
    });
    let tasks = project
        .map(|project| project.task.walk())
        .unwrap_or_default();
    let graph = project.map(|project| DepGraph::from_project(&project.task));
    edges
        .into_iter()
        .map(|edge| {
            let target = tasks
                .iter()
                .copied()
                .find(|target| target.id() == Some(edge.id.as_str()));
            let path = match (&graph, target) {
                (Some(graph), Some(_)) => graph.display_path(&edge.id),
                _ => edge.id.clone(),
            };
            CrossLink {
                found: target.is_some(),
                reached: target
                    .is_some_and(|target| !is_cancelled(target) && reached(target, edge.unblock)),
                id: edge.id,
                unblock: edge.unblock,
                path,
            }
        })
        .collect()
}

/// The row text of a task's `depends_on` edges: `needs <path>` for the first unreached target
/// (else the first), then `+n` for the others. `None` when there is no edge.
pub fn needs_text(links: &[CrossLink]) -> Option<String> {
    let shown = links.iter().find(|link| !link.reached).or(links.first())?;
    let mut text = format!("needs {}", shown.path);
    if links.len() > 1 {
        text.push_str(&format!(" +{}", links.len() - 1));
    }
    Some(text)
}

/// Whether the task's `stacked_on` target is Cancelled and so needs a new target.
pub fn retarget_needed(task: &Task, tree: &WorkTree) -> bool {
    let Some(file) = &task.file else {
        return false;
    };
    let Some(stacked_on) = &file.stacked_on else {
        return false;
    };
    context(tree, task)
        .and_then(|context| sibling(context.siblings, &stacked_on.task))
        .is_some_and(is_cancelled)
}

fn has_role(todos: &[Todo], role: TodoRole) -> bool {
    todos.iter().any(|todo| todo.role == Some(role))
}

fn is_pr_kind(kind: Kind) -> bool {
    matches!(kind, Kind::PrShip | Kind::PrMerge | Kind::Review)
}

/// Whether a hold keeps the task from Done.
fn is_held(task: &Task) -> bool {
    task.done_hold.is_some()
}

pub(crate) fn leaf_done_file(file: &TaskFile) -> bool {
    !file.todos.is_empty() && file.todos.iter().all(|todo| todo.state != TodoState::Open)
}

/// A todo that has begun: it has a start time, or it was closed as done (an agent editing the
/// file may complete a todo without writing `started`).
fn todo_started(todo: &Todo) -> bool {
    todo.started.is_some() || todo.state == TodoState::Done
}

/// Whether `file` has begun. A `plans` todo counts only while it is open and started: planning
/// done does not make the leaf In Progress, so the implement todo can still be Ready.
fn leaf_started(file: &TaskFile) -> bool {
    file.worktree.is_some()
        || file.todos.iter().any(|todo| {
            if todo.role == Some(TodoRole::Plans) {
                todo.state == TodoState::Open && todo.started.is_some()
            } else {
                todo_started(todo)
            }
        })
}

fn result_merged(file: &TaskFile) -> bool {
    file.result
        .as_ref()
        .is_some_and(|result| result.state == Some(ResultState::Merged))
}

/// The state of a PR-kind leaf before Blocked is considered: the Blocked step sits between Merged
/// and Ready in the order, so [`state`] applies it to the four states after it. A `held` task is
/// never Done: it takes the stage it would have before Done.
fn pr_stage(file: &TaskFile, held: bool) -> State {
    if file.status == Status::Cancelled {
        return State::Cancelled;
    }
    let merged = result_merged(file);
    if !held
        && (file.status == Status::Done
            || leaf_done_file(file)
            || (file.kind == Kind::PrMerge && merged))
    {
        return State::Done;
    }
    let ships_open = file
        .todos
        .iter()
        .any(|todo| todo.role == Some(TodoRole::Ships) && todo.state == TodoState::Open);
    if file.kind == Kind::PrShip && merged && ships_open {
        return State::Merged;
    }
    if !leaf_started(file) {
        return State::Ready;
    }
    let produces = file
        .todos
        .iter()
        .position(|todo| todo.role == Some(TodoRole::ProducesBranch));
    if produces.is_some_and(|index| {
        file.todos
            .get(index)
            .is_some_and(|todo| todo.state == TodoState::Open)
    }) {
        return State::InProgress;
    }
    let later_started = produces.is_some_and(|index| {
        file.todos
            .iter()
            .skip(index + 1)
            .any(|todo| todo_started(todo))
    });
    let pr_open = file.result.as_ref().is_some_and(|result| {
        matches!(result.kind, ResultKind::Pr | ResultKind::Prs)
            && matches!(
                result.state,
                Some(ResultState::Open | ResultState::Approved)
            )
    });
    if later_started || pr_open {
        return State::Review;
    }
    if produces.is_some() {
        State::Implemented
    } else {
        // Without a produces-branch todo there is no branch to be done with.
        State::InProgress
    }
}

/// The state of a leaf of the other kinds before Blocked is considered. A `held` leaf whose files
/// say it is finished is In Progress.
fn other_stage(file: &TaskFile, held: bool) -> State {
    let finished = file.status == Status::Done || leaf_done_file(file);
    if file.status == Status::Cancelled {
        State::Cancelled
    } else if finished && !held {
        State::Done
    } else if finished || leaf_started(file) {
        State::InProgress
    } else {
        State::Ready
    }
}

fn group_state(task: &Task, file: &TaskFile, tree: &WorkTree) -> State {
    if is_cancelled(task) {
        return State::Cancelled;
    }
    let held = is_held(task);
    if file.status == Status::Done && !held {
        return State::Done;
    }
    let branch_group = crate::groups::is_branch_group(task);
    if branch_group && !held && result_merged(file) {
        return State::Done;
    }
    let mut live = task.children.iter().filter(|child| !is_cancelled(child));
    if !branch_group
        && !held
        && live.clone().next().is_some()
        && live.all(|child| state(child, tree) == State::Done)
    {
        return State::Done;
    }
    if let Some(context) = context(tree, task)
        && (own_edges_block(task, context.siblings) || !unreached_depends(task, tree).is_empty())
    {
        return State::Blocked;
    }
    if branch_group
        || task
            .children
            .iter()
            .any(|child| !is_cancelled(child) && has_started(child))
    {
        State::InProgress
    } else {
        State::Ready
    }
}

/// Whether work has begun on the task or under it, ignoring Blocked.
fn has_started(task: &Task) -> bool {
    if !task.children.is_empty() {
        return task
            .children
            .iter()
            .any(|child| !is_cancelled(child) && has_started(child));
    }
    task.file
        .as_ref()
        .is_some_and(|file| file.status == Status::Done || leaf_started(file))
}

/// A task is cancelled when its `status` says so, or when it has children and all are cancelled.
fn is_cancelled(task: &Task) -> bool {
    if task
        .file
        .as_ref()
        .is_some_and(|file| file.status == Status::Cancelled)
    {
        return true;
    }
    !task.children.is_empty() && task.children.iter().all(is_cancelled)
}

fn rank(point: UnblockPoint) -> u8 {
    match point {
        UnblockPoint::Implemented => 1,
        UnblockPoint::Review => 2,
        UnblockPoint::Merged => 3,
    }
}

/// Whether `target` has reached `point`. A Cancelled target counts as reached, and a group
/// counts its cancelled children as reached; a caller that must tell a cancelled target from a
/// reached one decides Cancelled first.
pub fn reached(target: &Task, point: UnblockPoint) -> bool {
    if is_cancelled(target) {
        return true;
    }
    if crate::groups::is_branch_group(target) {
        return target.file.as_ref().is_some_and(|file| {
            (file.status == Status::Done && !is_held(target)) || result_merged(file)
        });
    }
    if !target.children.is_empty() {
        return target.children.iter().all(|child| reached(child, point));
    }
    let Some(file) = &target.file else {
        return false;
    };
    if file
        .result
        .as_ref()
        .is_some_and(|result| result.landed().is_some())
    {
        return true;
    }
    let held = is_held(target);
    let stage = if is_pr_kind(file.kind) {
        pr_stage(file, held)
    } else {
        other_stage(file, held)
    };
    let stage_rank = match stage {
        State::Done => return true,
        State::Merged => 3,
        State::Review => 2,
        State::Implemented => 1,
        _ => 0,
    };
    let merged_rank = if is_pr_kind(file.kind) && result_merged(file) {
        3
    } else {
        0
    };
    stage_rank.max(merged_rank) >= rank(point)
}

fn own_edges_block(task: &Task, siblings: &[Task]) -> bool {
    !unreached_targets(task, siblings).is_empty()
}

/// The siblings the task's own edges point at that have not reached their unblock point, `after`
/// targets first and the `stacked_on` target last (a Cancelled stacked-on target always counts).
fn unreached_targets<'a>(task: &Task, siblings: &'a [Task]) -> Vec<&'a Task> {
    let Some(file) = &task.file else {
        return Vec::new();
    };
    let mut targets: Vec<&Task> = file
        .after
        .iter()
        .filter_map(|edge: &Edge| {
            sibling(siblings, &edge.task)
                .filter(|target| target.dir != task.dir && !reached(target, edge.unblock))
        })
        .collect();
    if let Some(edge) = &file.stacked_on
        && let Some(target) = sibling(siblings, &edge.task)
        && target.dir != task.dir
        && (is_cancelled(target) || !reached(target, edge.unblock))
    {
        targets.push(target);
    }
    targets
}

/// The tasks holding `task` back: the unreached targets of its own edges and of its ancestors',
/// since blocking inherits downward. Empty when the task is not blocked by an edge.
pub fn blocking_targets<'a>(task: &Task, tree: &'a WorkTree) -> Vec<&'a Task> {
    let Some(context) = context(tree, task) else {
        return Vec::new();
    };
    let mut targets = unreached_targets(task, context.siblings);
    targets.extend(unreached_depends(task, tree));
    if let Some(parent) = context.parent {
        targets.extend(blocking_targets(parent, tree));
    }
    targets
}

fn sibling<'a>(siblings: &'a [Task], slug: &str) -> Option<&'a Task> {
    siblings.iter().find(|task| task.slug == slug)
}

/// Where a task sits: its parent group and the tasks sharing its parent directory.
struct Context<'a> {
    parent: Option<&'a Task>,
    siblings: &'a [Task],
}

fn context<'a>(tree: &'a WorkTree, task: &Task) -> Option<Context<'a>> {
    for project in &tree.projects {
        if let Some(found) = find_context(std::slice::from_ref(&project.task), None, &task.dir) {
            return Some(found);
        }
    }
    for activity in &tree.activities {
        if let Some(found) = find_context(&activity.oneoffs, None, &task.dir) {
            return Some(found);
        }
    }
    None
}

fn find_context<'a>(
    siblings: &'a [Task],
    parent: Option<&'a Task>,
    dir: &Path,
) -> Option<Context<'a>> {
    for task in siblings {
        if task.dir == dir {
            return Some(Context { parent, siblings });
        }
        if let Some(found) = find_context(&task.children, Some(task), dir) {
            return Some(found);
        }
    }
    None
}

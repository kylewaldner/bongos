//! What the system filers know about where a fix lands: the task a stop is about and, later, the
//! check a failure is about. The scope rule itself is `bongos_pools_model::scope::scope`; this is
//! where its hint's facts come from.

use bongos_lanes_model::TaskId;
use bongos_pools_model::scope::{CheckScope, Scope, ScopeHint, TaskScope, scope};

use crate::queue_links::{Links, TasksSource};

/// Why a stop that names a task has no areas when the project's task graph is not open.
pub const GRAPH_UNREADABLE: &str = "the task graph could not be read";

/// The facts a system filer reads to place a fix.
pub trait ScopeFacts: Send + Sync {
    /// The task with this id: its name and its own and inherited areas, or `None` when it is not
    /// known.
    fn task(&self, id: &str) -> Option<TaskScope>;

    /// The check with this name and the paths of its inputs, or `None` when it is not known.
    fn check(&self, name: &str) -> Option<CheckScope>;
}

/// The facts read from the project's pick graph.
pub struct GraphScopeFacts {
    tasks: Option<TasksSource>,
}

impl GraphScopeFacts {
    /// Facts over the graph `tasks` gives now; with no source no task is known.
    pub fn new(tasks: Option<TasksSource>) -> GraphScopeFacts {
        GraphScopeFacts { tasks }
    }
}

impl ScopeFacts for GraphScopeFacts {
    fn task(&self, id: &str) -> Option<TaskScope> {
        let graph = self.tasks.as_ref().and_then(|source| source())?;
        let id = TaskId::new(id);
        let task = graph.task(&id)?;
        Some(TaskScope {
            id: id.0.clone(),
            name: task.name.clone(),
            areas: graph.areas(&id).into_iter().collect(),
        })
    }

    /// Always `None`: checks are not read yet.
    fn check(&self, _name: &str) -> Option<CheckScope> {
        None
    }
}

/// The scope of a stop that names `task` (when it does), as the filer knows it. `graph_open` is
/// whether the project's task graph could be read.
pub(crate) fn stop_scope(facts: &dyn ScopeFacts, task: Option<&str>, graph_open: bool) -> Scope {
    let known = task.and_then(|id| facts.task(id));
    let unknown = (task.is_some() && known.is_none() && !graph_open)
        .then(|| GRAPH_UNREADABLE.to_string());
    scope(&ScopeHint {
        task: known,
        unknown,
        ..ScopeHint::default()
    })
}

/// Sets `links` to carry `scope`: its areas, paths and source.
pub(crate) fn scope_links(links: &mut Links, scope: Scope) {
    links.areas = scope.areas;
    links.paths = scope.paths;
    links.scope = Some(scope.source);
}

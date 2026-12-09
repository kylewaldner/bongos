//! The reach of a workflow step's tools: which tasks, notes and lists a session may act on.

use crate::{Scope, SessionIdentity, SessionKind};

/// What a tool call acts on, resolved by the caller from the work store.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScopeTarget {
    /// The project the target belongs to.
    pub project: Option<String>,
    /// The target task, or `None` for a project-level target (its notes and lists).
    pub task: Option<String>,
    /// The target task's own id first, then the ids of its ancestors up to the root.
    pub task_ancestors: Vec<String>,
}

/// Decides whether `identity` may act on `target`. Chats and manual sessions reach everything; a
/// workflow step reaches its own task, its descendants and its project's notes and lists, or its
/// whole project with `mcp_scope = "project"`. The refusal names the allowed scope.
pub fn check(identity: &SessionIdentity, target: &ScopeTarget) -> Result<(), String> {
    let scope = match &identity.kind {
        SessionKind::Chat { .. } | SessionKind::Manual => return Ok(()),
        SessionKind::Step { scope, .. } => *scope,
    };
    let same_project = identity.project.is_some() && target.project == identity.project;
    match scope {
        Scope::Project => {
            if same_project {
                return Ok(());
            }
            Err(match &identity.project {
                Some(project) => format!(
                    "outside this step's scope: a step with project scope may act only on its \
                     own project (`{project}`)"
                ),
                None => "outside this step's scope: this step has no project, so its project \
                         scope reaches nothing"
                    .to_string(),
            })
        }
        Scope::Task => {
            let Some(own_task) = &identity.task else {
                return Err(
                    "outside this step's scope: this step has no task, so its task \
                            scope reaches nothing"
                        .to_string(),
                );
            };
            let allowed = match &target.task {
                Some(task) => task == own_task || target.task_ancestors.contains(own_task),
                None => same_project,
            };
            if allowed {
                return Ok(());
            }
            Err(format!(
                "outside this step's scope: a step with task scope may act on its own task \
                 (`{own_task}`), its descendants and its project's notes and lists; set \
                 mcp_scope = \"project\" in the workflow to widen"
            ))
        }
    }
}

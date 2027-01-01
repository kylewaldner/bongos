//! The `workflow: validate` check of a `projects` graph edits scope (D1): each listed name must
//! name exactly one open project, by title or id. An unknown or ambiguous name is an error on its
//! line. With no project open there is nothing to resolve against, and nothing is reported.

use bongos_work_engine::project_repos::OpenProjectRepos;
use bongos_workflow_model::definition::{Definition, Scope};
use bongos_workflow_model::{DefinitionSource, Diagnostic, Severity, ValidationHook};

/// `(id, title)` of each project open in `projects`.
fn open_projects(projects: &OpenProjectRepos) -> Vec<(String, String)> {
    projects
        .list()
        .into_iter()
        .map(|loaded| {
            let title = loaded
                .definitions()
                .project
                .as_ref()
                .map(|project| project.title.clone())
                .unwrap_or_default();
            (loaded.repo().location().id.clone(), title)
        })
        .collect()
}

/// The identity of the `projects` check: a hook with no open projects to resolve against, which
/// reports nothing. [`projects_hook`] is the same hook bound to a context.
pub fn check_projects(definition: &Definition, _source: &dyn DefinitionSource) -> Vec<Diagnostic> {
    check_projects_against(definition, &[])
}

/// The check a rule set holds while graph edits are on, resolving names against `projects` (read
/// at each run). It reads no file: the open projects are this machine's.
pub fn projects_hook(projects: OpenProjectRepos) -> ValidationHook {
    ValidationHook::bound(check_projects, move |definition, _source| {
        check_projects_against(definition, &open_projects(&projects))
    })
}

/// The problems of the `projects` names of `definition` against the open projects `open`, as
/// `(id, title)`.
pub fn check_projects_against(
    definition: &Definition,
    open: &[(String, String)],
) -> Vec<Diagnostic> {
    let Some(decl) = &definition.graph_edits else {
        return Vec::new();
    };
    if decl.scope.value != Scope::Projects || open.is_empty() {
        return Vec::new();
    }
    decl.projects
        .iter()
        .filter_map(|name| {
            let matches = open
                .iter()
                .filter(|(id, title)| *id == name.value || *title == name.value)
                .count();
            let message = match matches {
                1 => return None,
                0 => format!(
                    "graph_edits project '{}' is not an open project (a title or an id)",
                    name.value
                ),
                count => format!(
                    "graph_edits project '{}' is ambiguous: it names {count} open projects; use its id",
                    name.value
                ),
            };
            Some(Diagnostic {
                node: None,
                line: name.line,
                severity: Severity::Error,
                message,
            })
        })
        .collect()
}

/// The `workflow: validate` check of a project's own rebalancer: a workflow named `rebalance`,
/// which a project layer may define to override the shipped one, keeps the contract the
/// `rebalance` amending check reads, a node using `rebalance-verify`.
pub fn check_rebalancer(
    definition: &Definition,
    _source: &dyn DefinitionSource,
) -> Vec<Diagnostic> {
    if definition.name != bongos_workflow::shipped::REBALANCE {
        return Vec::new();
    }
    let verifies = definition.nodes.iter().any(|node| {
        node.use_node
            .as_ref()
            .is_some_and(|used| used.value == bongos_graph_model::REBALANCE_VERIFY)
    });
    if verifies {
        return Vec::new();
    }
    vec![Diagnostic {
        node: None,
        line: 1,
        severity: Severity::Error,
        message: crate::rebalance_check::NO_VERIFY_NODE.to_string(),
    }]
}

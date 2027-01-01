//! The `workflow: validate` check of a `projects` graph edits scope (D1): each listed name must
//! name exactly one open project, by title or id. An unknown or ambiguous name is an error on its
//! line. With no project open there is nothing to resolve against, and nothing is reported.

use std::sync::Arc;

use bongos_project_repo::{OpenProject, OpenProjects};
use bongos_work_engine::project_repos::OpenProjectRepos;
use bongos_workflow_model::definition::{Definition, Scope};
use bongos_workflow_model::{DefinitionSource, Diagnostic, NamedHook, Severity};

/// The name of the `workflow: validate` hook of a `projects` scope.
pub const GRAPH_PROJECTS_HOOK: &str = "graph-projects";

/// The open projects of `projects`, listed afresh on each call. The list is read once and no
/// lock is held after it, so a project opening meanwhile is in the next call's list.
pub fn open_projects_of(projects: OpenProjectRepos) -> OpenProjects {
    Arc::new(move || {
        projects
            .list()
            .into_iter()
            .map(|loaded| OpenProject {
                id: loaded.repo().location().id.clone(),
                title: loaded
                    .definitions()
                    .project
                    .as_ref()
                    .map(|project| project.title.clone())
                    .unwrap_or_default(),
            })
            .collect()
    })
}

/// The hook of a `projects` scope over the open projects `open`, which it reads once per call.
/// It reads no file: the open projects are this machine's.
pub fn projects_hook(open: OpenProjects) -> NamedHook {
    NamedHook::new(GRAPH_PROJECTS_HOOK, move |definition, _source| {
        let open: Vec<(String, String)> = open()
            .into_iter()
            .map(|project| (project.id, project.title))
            .collect();
        check_projects_against(definition, &open)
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

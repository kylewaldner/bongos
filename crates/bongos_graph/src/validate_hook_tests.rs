//! The `workflow: validate` check of a `projects` scope: each name resolves to one open project.

use bongos_workflow_model::parse;

use crate::validate_hook::check_projects_against;

fn definition(graph_edits: &str) -> bongos_workflow_model::Definition {
    parse(&format!(
        r#"
schema = 1
name = "cross"
start = "plan"

{graph_edits}

[nodes.plan]
kind = "agent"
output = {{ edits = {{ type = "graph_edits" }} }}
routes = [{{ to = "done" }}]

[ends.done]
kind = "success"
"#
    ))
    .unwrap()
}

fn open() -> Vec<(String, String)> {
    vec![
        ("p-1".to_string(), "Website".to_string()),
        ("p-2".to_string(), "Docs".to_string()),
        ("p-3".to_string(), "Docs".to_string()),
    ]
}

#[test]
fn project_names_resolve_by_title_or_id_and_unknown_or_ambiguous_ones_are_errors_on_their_line() {
    let definition = definition(
        "[graph_edits]\nscope = \"projects\"\nprojects = [\n  \"Website\",\n  \"p-2\",\n  \"Docs\",\n  \"Shop\",\n]",
    );

    let problems = check_projects_against(&definition, &open());

    let found: Vec<(usize, &str)> = problems
        .iter()
        .map(|problem| (problem.line, problem.message.as_str()))
        .collect();
    let line_of = |name: &str| {
        definition
            .graph_edits
            .as_ref()
            .unwrap()
            .projects
            .iter()
            .find(|project| project.value == name)
            .unwrap()
            .line
    };
    assert_eq!(
        found,
        vec![
            (
                line_of("Docs"),
                "graph_edits project 'Docs' is ambiguous: it names 2 open projects; use its id"
            ),
            (
                line_of("Shop"),
                "graph_edits project 'Shop' is not an open project (a title or an id)"
            ),
        ]
    );
    assert!(problems.iter().all(|problem| problem.is_error()));
}

#[test]
fn other_scopes_and_no_open_project_report_nothing() {
    let subtree = definition("[graph_edits]\nscope = \"own-subtree\"");
    assert!(check_projects_against(&subtree, &open()).is_empty());
    let projects = definition("[graph_edits]\nscope = \"projects\"\nprojects = [\"Shop\"]");
    assert!(check_projects_against(&projects, &[]).is_empty());
}

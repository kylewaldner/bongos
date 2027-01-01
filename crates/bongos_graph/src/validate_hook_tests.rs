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

const PROJECTS_SCOPE: &str = "[graph_edits]\nscope = \"projects\"\nprojects = [\"Alpha\"]";

/// The messages the hook `hook` reports on a definition naming the project `Alpha`.
fn reported(hook: &bongos_workflow_model::ValidationHook) -> Vec<String> {
    hook.run(
        &definition(PROJECTS_SCOPE),
        &bongos_workflow_model::FsSource::new("."),
    )
    .into_iter()
    .map(|problem| problem.message)
    .collect()
}

/// A context with the project `id` titled `title` open, and the hook bound to it.
async fn context_with(
    root: &tempfile::TempDir,
    id: &str,
    title: &str,
    cx: &mut gpui::TestAppContext,
) -> bongos_workflow_model::ValidationHook {
    let repo = crate::test_support::project_in(root, id, id, title, &[]);
    let loaded = bongos_project_repo::LoadedProject::new(repo);
    loaded.load().await.unwrap();
    cx.update(|cx| {
        bongos_work_engine::project_repos::OpenProjectRepos::list_for_test(loaded, cx);
        crate::validate_hook::projects_hook(
            bongos_work_engine::project_repos::OpenProjectRepos::global(cx),
        )
    })
}

#[test]
fn a_fresh_context_has_no_open_projects_and_reports_nothing() {
    let hook = crate::validate_hook::projects_hook(Default::default());

    assert!(reported(&hook).is_empty());
}

#[gpui::test]
async fn two_contexts_with_different_open_projects_do_not_see_each_other(
    first: &mut gpui::TestAppContext,
    second: &mut gpui::TestAppContext,
) {
    first.executor().allow_parking();
    second.executor().allow_parking();
    let root = tempfile::TempDir::new().unwrap();
    let alpha = context_with(&root, "p-alpha", "Alpha", first).await;
    let beta = context_with(&root, "p-beta", "Beta", second).await;

    assert!(reported(&alpha).is_empty(), "Alpha is open in the first");
    let refused = reported(&beta);
    assert_eq!(
        refused.len(),
        1,
        "Alpha is not open in the second: {refused:?}"
    );
    assert!(refused[0].contains("'Alpha' is not an open project"));
    // Same identity: a registry holds one of them, whatever it is bound to.
    assert!(alpha == beta);
}

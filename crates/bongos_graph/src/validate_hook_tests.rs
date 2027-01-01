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

fn projects_scope() -> bongos_workflow_model::Definition {
    definition("[graph_edits]\nscope = \"projects\"\nprojects = [\"Shop\", \"Website\"]")
}

fn fixed(list: &[(&str, &str)]) -> bongos_project_repo::OpenProjects {
    let list: Vec<bongos_project_repo::OpenProject> = list
        .iter()
        .map(|(id, title)| bongos_project_repo::OpenProject {
            id: id.to_string(),
            title: title.to_string(),
        })
        .collect();
    std::sync::Arc::new(move || list.clone())
}

fn rules(
    enabled: bool,
    open: Option<bongos_project_repo::OpenProjects>,
) -> bongos_project_repo::DefinitionRuleSet {
    let settings =
        bongos_project_repo::CheckSettings::empty().with("graph_edits.enabled", enabled.into());
    let mut context = bongos_project_repo::RuleContext::new(settings);
    if let Some(open) = open {
        context = context.with_open_projects(open);
    }
    let mut set = bongos_project_repo::DefinitionRuleSet::new(context.clone());
    crate::contribute(&mut set, &context);
    set
}

struct NoFiles;

impl bongos_workflow_model::DefinitionSource for NoFiles {
    fn read(&self, _path: &str) -> std::io::Result<Vec<u8>> {
        Err(std::io::ErrorKind::NotFound.into())
    }

    fn list(&self, _dir: &str) -> std::io::Result<Vec<String>> {
        Ok(Vec::new())
    }
}

#[test]
fn the_hook_judges_names_against_a_fixed_provider() {
    let set = rules(true, Some(fixed(&[("p-1", "Website")])));
    let hook = set.hook(crate::validate_hook::GRAPH_PROJECTS_HOOK).unwrap();
    let problems = hook.run(&projects_scope(), &NoFiles);
    let messages: Vec<&str> = problems.iter().map(|p| p.message.as_str()).collect();
    assert_eq!(
        messages,
        ["graph_edits project 'Shop' is not an open project (a title or an id)"]
    );
}

#[test]
fn no_provider_or_graph_edits_off_means_no_hook() {
    let open = Some(fixed(&[("p-1", "Website")]));
    assert!(
        rules(true, None)
            .hook(crate::validate_hook::GRAPH_PROJECTS_HOOK)
            .is_none()
    );
    assert!(
        rules(false, open)
            .hook(crate::validate_hook::GRAPH_PROJECTS_HOOK)
            .is_none()
    );
    // The rebalancer check stays whatever the settings say.
    assert_eq!(rules(true, None).hooks().len(), 1);
}

#[test]
fn an_empty_provider_reports_nothing() {
    let set = rules(true, Some(fixed(&[])));
    let hook = set.hook(crate::validate_hook::GRAPH_PROJECTS_HOOK).unwrap();
    assert!(hook.run(&projects_scope(), &NoFiles).is_empty());
}

#[test]
fn the_provider_is_read_once_per_hook_call_and_afresh_on_the_next() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let reads = std::sync::Arc::new(AtomicUsize::new(0));
    let counted = reads.clone();
    let provider: bongos_project_repo::OpenProjects = std::sync::Arc::new(move || {
        // A project opens with each read: the second call sees one more.
        let seen = counted.fetch_add(1, Ordering::SeqCst);
        let mut list = vec![bongos_project_repo::OpenProject {
            id: "p-1".into(),
            title: "Website".into(),
        }];
        if seen > 0 {
            list.push(bongos_project_repo::OpenProject {
                id: "p-2".into(),
                title: "Shop".into(),
            });
        }
        list
    });
    let set = rules(true, Some(provider));
    let hook = set.hook(crate::validate_hook::GRAPH_PROJECTS_HOOK).unwrap();
    assert_eq!(hook.run(&projects_scope(), &NoFiles).len(), 1);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert!(hook.run(&projects_scope(), &NoFiles).is_empty());
    assert_eq!(reads.load(Ordering::SeqCst), 2);
}

const PROJECTS_SCOPE: &str = "[graph_edits]\nscope = \"projects\"\nprojects = [\"Alpha\"]";

/// The messages the hook `hook` reports on a definition naming the project `Alpha`.
fn reported(hook: &bongos_workflow_model::NamedHook) -> Vec<String> {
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
) -> bongos_workflow_model::NamedHook {
    let repo = crate::test_support::project_in(root, id, id, title, &[]);
    let loaded = bongos_project_repo::LoadedProject::new(repo);
    loaded.load().await.unwrap();
    cx.update(|cx| {
        bongos_work_engine::project_repos::OpenProjectRepos::list_for_test(loaded, cx);
        crate::validate_hook::projects_hook(crate::validate_hook::open_projects_of(
            bongos_work_engine::project_repos::OpenProjectRepos::global(cx),
        ))
    })
}

#[test]
fn a_fresh_context_has_no_open_projects_and_reports_nothing() {
    let hook = crate::validate_hook::projects_hook(crate::validate_hook::open_projects_of(
        Default::default(),
    ));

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
    assert_eq!(alpha.name, beta.name);
}

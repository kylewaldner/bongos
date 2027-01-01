//! Tests of starts whose subject is a project, and of the runs on disk that hold a task.

use std::fs;

use bongos_workflow_model::InputValue;
use bongos_workflow_model::layers::DEFINITION_FILE;

use std::collections::BTreeMap;

use crate::lifecycle::{RefusalKind, RunSubject, StartRequest, active_runs_on_disk};
use crate::lifecycle_tests::project_request;
use crate::test_world::*;

/// `SINGLE` with the inputs `inputs` (lines of the `[inputs]` table), named `name`.
fn with_inputs(name: &str, inputs: &str) -> String {
    SINGLE
        .replace("\"single\"", &format!("\"{name}\""))
        .replace(
            "start = \"work\"\n",
            &format!("start = \"work\"\n\n[inputs]\n{inputs}\n"),
        )
}

#[test]
fn a_project_subject_start_of_a_workflow_that_reads_the_task_is_refused_naming_the_input() {
    let world = World::new();
    write_definition(
        world.profile(),
        "goaled",
        &with_inputs("goaled", r#"goal = { type = "text", from = "task.goal" }"#),
    );
    let mut lifecycle = world.lifecycle();
    let mut request = project_request("goaled");
    // An override does not make a task source usable: the workflow reads the task.
    request
        .overrides
        .insert("goal".to_string(), InputValue::Text("Tidy".to_string()));
    let refusal = world.start(&mut lifecycle, request).unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::NeedsTask);
    assert_eq!(
        refusal.message,
        "input goal reads task.goal; a run with no task cannot use it"
    );
    let text = fs::read_to_string(world.profile().join("goaled").join(DEFINITION_FILE)).unwrap();
    let problems = bongos_workflow_model::project_subject_problems(
        &bongos_workflow_model::parse(&text).unwrap(),
    );
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].message, refusal.message);
    assert!(lifecycle.all_runs().is_empty(), "nothing started");
}

#[test]
fn a_project_subject_start_resolves_its_inputs_from_overrides_alone() {
    let world = World::new();
    write_definition(
        world.profile(),
        "briefed",
        &with_inputs(
            "briefed",
            r#"brief = { type = "text", from = "literal:draft" }
mode = { type = "text", from = "literal:fast" }"#,
        ),
    );
    let mut lifecycle = world.lifecycle();
    // Every input resolves from the override or its literal, with no task.
    let mut request = project_request("briefed");
    request
        .overrides
        .insert("brief".to_string(), InputValue::Text("Tidy".to_string()));
    let run = world.start(&mut lifecycle, request).unwrap();
    let inputs: Vec<(String, Option<InputValue>)> = lifecycle
        .record(&run)
        .unwrap()
        .inputs
        .iter()
        .map(|input| (input.name.clone(), input.value.clone()))
        .collect();
    assert_eq!(
        inputs,
        vec![
            (
                "brief".to_string(),
                Some(InputValue::Text("Tidy".to_string()))
            ),
            (
                "mode".to_string(),
                Some(InputValue::Text("fast".to_string()))
            ),
        ]
    );
    lifecycle.cancel(&run).unwrap();

    // An unknown project and a start with no workflow named are refused first.
    let refusal = world
        .start(&mut lifecycle, StartRequest::project("nowhere"))
        .unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::UnknownProject);
    let refusal = world
        .start(&mut lifecycle, StartRequest::project(GROUP))
        .unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::UnknownWorkflow);
}

#[test]
fn a_dispatcher_is_never_started_as_a_run() {
    let world = World::new();
    let dir = world.profile().join("lanes");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join(DEFINITION_FILE),
        "schema = 1\nname = \"lanes\"\ndispatcher = true\n",
    )
    .unwrap();
    let mut lifecycle = world.lifecycle();
    let refusal = world
        .start(&mut lifecycle, with_workflow("lanes"))
        .unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::Unsupported, "{refusal}");
    assert!(lifecycle.all_runs().is_empty());
}

/// The lanes' dispatcher starts as a project run, the one way a dispatcher runs.
#[test]
fn a_dispatcher_starts_as_a_project_run_but_not_as_a_task_run() {
    let world = World::new();
    let dir = world.profile().join("lanes");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join(DEFINITION_FILE),
        "schema = 1\nname = \"lanes\"\ndispatcher = true\n",
    )
    .unwrap();
    let mut lifecycle = world.lifecycle();
    let refusal = world
        .start(&mut lifecycle, with_workflow("lanes"))
        .unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::Unsupported, "{refusal}");
    assert!(lifecycle.all_runs().is_empty());

    let run = world
        .start(&mut lifecycle, project_request("lanes"))
        .unwrap();
    assert_eq!(lifecycle.all_runs(), vec![run.clone()]);
    let record = lifecycle.record(&run).unwrap();
    assert_eq!(record.workflow, "lanes");
    assert_eq!(
        record.subject,
        RunSubject::Project {
            id: GROUP.to_string()
        }
    );
}

#[test]
fn the_active_runs_on_disk_name_each_task_with_a_run_that_holds_it() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    assert!(active_runs_on_disk(&world.tree).is_empty());
    let run = world
        .start(&mut lifecycle, with_workflow("single"))
        .unwrap();
    assert_eq!(
        active_runs_on_disk(&world.tree),
        BTreeMap::from([(LEAF.to_string(), run.clone())])
    );
    lifecycle.cancel(&run).unwrap();
    assert!(active_runs_on_disk(&world.tree).is_empty());
}

// A task that names no repository runs in the one it inherits, as its worktree was cut from: the
// project's only one. One that names its own keeps it.
#[test]
fn a_task_that_names_no_repository_runs_in_its_projects_only_one() {
    use bongos_work_model::fixtures::{file_mut, id_of, pr_ship, tree};
    let mut work = tree(vec![pr_ship("bare"), pr_ship("named")]);
    work.projects[0].file.as_mut().unwrap().repositories = vec!["demo".to_string()];
    let named = work.projects[0]
        .task
        .children
        .iter_mut()
        .find(|task| task.slug == "named")
        .unwrap();
    file_mut(named).repository = Some("app".to_string());
    let bare = id_of(&work, "bare");
    let named = id_of(&work, "named");
    assert_eq!(crate::lifecycle::run_repositories(&work, &bare), ["demo"]);
    assert_eq!(crate::lifecycle::run_repositories(&work, &named), ["app"]);
    assert!(crate::lifecycle::run_repositories(&work, "no-such-task").is_empty());
}

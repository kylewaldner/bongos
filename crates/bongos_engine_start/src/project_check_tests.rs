//! The check of a project's definitions when it opens: off, or with no check installed, a project
//! opens as it always did; on, a project whose definitions have a problem is refused, with the
//! writer let go, and a clean one opens.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use bongos_definitions_check::{MachineFacts, check};
use bongos_definitions_check_model::{DefinitionFiles, Group};
use bongos_project_repo::{
    BackupOptions, CheckSettings, CreateRequest, Git, GitError, Identity, LayoutTemplates,
    Location, ProjectRepo, RepositoryLocations, StateApplyHooks, StateStore,
};
use bongos_project_repo_model::DefinitionTree;
use bongos_work::oneoffs_engine::load_location;
use bongos_work::{OpenCheck, ProjectOpenCheck};
use futures::executor::block_on;
use gpui::{App, TestAppContext};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::engine_host::apply_user_settings;
use crate::project_check::{COMMAND, ProjectCheckSettings, init, open_check, refusal};

const TASK: &str = "schema = 1\nid = \"g1\"\ngoal = \"g1\"\nkind = \"other\"\n\
                    created = 2026-01-01T10:00:00Z\n";

const LANE_TABLE: &str = "schema = 1\n\n[[kind]]\nname = \"build\"\ncount = 2\n\
                          rules = [\"implement\"]\n\n[rules.implement]\nworkflow = \"implement\"\n";

const IMPLEMENT: &str = "schema = 1\nname = \"implement\"\nstart = \"work\"\n\n[nodes.work]\n\
                         kind = \"agent\"\nprompt = \"work.md\"\nroutes = [{ to = \"done\" }]\n\n\
                         [ends.done]\nkind = \"success\"\n";

const HOSTED_PROJECT: &str = "schema = 1\nid = \"project-1\"\ntitle = \"Solo\"\n\
                              repositories = [\"app\"]\n[release]\nversion = \"0.4.7\"\n\
                              [code_repository.app]\nurl = \"https://example.com/owner/app.git\"\n\
                              token = \"APP_TOKEN\"\n";

const HOSTED_SETTINGS: &str = "schema = 1\ntrigger_kind = \"implement\"\n[caps]\n\
                               kind = { implement = 4 }\n[tokens]\nproject = \"PROJECT_TOKEN\"\n\
                               project_repository = \"PROJECT_REPOSITORY\"\nactions = \"job\"\n\
                               agent = \"AGENT_TOKEN\"\n";

const HOSTED_LANES: &str =
    "schema = 1\n[[kind]]\nname = \"implement\"\nrunner = \"ubuntu-24.04\"\n";

const PULLING_LANES: &str = "schema = 1\n\n[[kind]]\nname = \"build\"\ncount = 2\n\
                             rules = [\"implement\"]\n\
                             pulls = [{ queue = \"tasked\", workflow = \"my-flow\" }]\n\n\
                             [rules.implement]\nworkflow = \"implement\"\n";

const TASKED_QUEUE: &str = "schema = 1\n\n[[queue]]\nname = \"tasked\"\nsource = \"tasks\"\n\
                            task_field = \"task\"\n";

/// A lane table with a pin of a kind it does not have: a problem of the `lanes` rule.
fn lanes_with_a_problem() -> String {
    format!("{LANE_TABLE}\n[[pin]]\nkind = \"ghost\"\n")
}

fn isolated_git() -> Result<Git, GitError> {
    Git::locate().map(Git::isolated)
}

fn write(root: &Path, path: &str, text: &str) {
    let file = root.join(path);
    std::fs::create_dir_all(file.parent().expect("a parent")).expect("a folder");
    std::fs::write(file, text).expect("a file");
}

/// A project repository under `root` with `files` (paths relative to `definitions/`) committed on
/// top of its creation commit, which it then shows as its verified commit.
fn project(root: &Path, files: &[(&str, String)]) -> Location {
    let folder = root.join("projects").join("invoicing");
    let mut locations =
        RepositoryLocations::load(root.join("state").join("project-repositories.toml"))
            .expect("the record loads");
    let repo = block_on(ProjectRepo::create_with(
        CreateRequest {
            title: "Invoicing".to_string(),
            folder,
            layout: LayoutTemplates::default(),
            repositories: Vec::new(),
            remote: None,
        },
        &mut locations,
        isolated_git,
    ))
    .expect("the project is made");
    let location = repo.location().clone();
    for (path, text) in files {
        write(&location.repository, &format!("definitions/{path}"), text);
    }
    let git = isolated_git().expect("git is installed");
    let commit = block_on(git.commit_all(&location.repository, "files", &Identity::default()))
        .expect("the files are committed");
    let writer = StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new())
        .expect("the writer opens");
    writer
        .transact(|tx| tx.set_verified_commit(&commit, Arc::new(DefinitionTree::default())))
        .expect("the commit is recorded");
    location
}

/// A project whose lane table has a problem.
fn flawed(root: &Path) -> Location {
    project(root, &[("lanes/lanes.toml", lanes_with_a_problem())])
}

/// A project every rule accepts.
fn clean(root: &Path) -> Location {
    project(
        root,
        &[
            ("lanes/lanes.toml", LANE_TABLE.to_string()),
            ("workflows/implement/workflow.toml", IMPLEMENT.to_string()),
            (
                "workflows/implement/work.md",
                "Read the plan.\n".to_string(),
            ),
        ],
    )
}

/// What opening `location` gives back: nothing on success, else the reason.
fn opened(location: &Location, check: Option<OpenCheck>) -> Result<(), String> {
    block_on(load_location(
        location.clone(),
        BackupOptions::default(),
        None,
        check,
    ))
    .map(|_| ())
    .map_err(|error| format!("{error:#}"))
}

/// Registers the settings with the user settings `text` and starts the check.
fn started(text: &str, cx: &mut App) {
    let store = SettingsStore::test(cx);
    cx.set_global(store);
    init(cx);
    apply(text, cx);
}

fn apply(text: &str, cx: &mut App) {
    if let Err(exit) = apply_user_settings(text, Path::new("settings.json"), cx) {
        panic!("the settings load: {exit:?}");
    }
}

const ON: &str = r#"{ "project_check": { "refuse_at_start": true } }"#;
const OFF: &str = r#"{ "project_check": { "refuse_at_start": false } }"#;

fn check_of(cx: &mut TestAppContext) -> Option<OpenCheck> {
    cx.update(|cx| ProjectOpenCheck::get(cx))
}

#[gpui::test]
fn with_the_setting_off_a_project_opens_as_it_always_did(cx: &mut TestAppContext) {
    let root = TempDir::new().expect("a temporary directory");
    let location = flawed(root.path());
    cx.update(|cx| started(OFF, cx));
    // Off installs no check, so an open reads nothing for it.
    assert!(check_of(cx).is_none());
    assert_eq!(opened(&location, check_of(cx)), Ok(()));

    // On installs it, and off takes it away again.
    cx.update(|cx| apply(ON, cx));
    assert!(check_of(cx).is_some());
    cx.update(|cx| apply(OFF, cx));
    assert!(check_of(cx).is_none());
    assert_eq!(opened(&location, check_of(cx)), Ok(()));

    // A check an open already took ends up with nothing to say once the setting went off.
    let flag = Arc::new(AtomicBool::new(false));
    let files = files_of(&[("lanes/lanes.toml", lanes_with_a_problem())]);
    assert_eq!(open_check(flag)(&files), Ok(()));
}

#[gpui::test]
fn refuse_at_start_is_true_by_default(cx: &mut TestAppContext) {
    cx.update(|cx| started("{}", cx));
    assert!(cx.update(|cx| ProjectCheckSettings::get_global(cx).refuse_at_start));
    assert!(check_of(cx).is_some());
}

#[test]
fn with_no_check_installed_a_project_opens_as_it_always_did() {
    let root = TempDir::new().expect("a temporary directory");
    assert_eq!(opened(&flawed(root.path()), None), Ok(()));
    let root = TempDir::new().expect("a temporary directory");
    assert_eq!(opened(&clean(root.path()), None), Ok(()));
}

#[gpui::test]
fn with_the_setting_on_a_lanes_problem_refuses_the_open_and_names_the_rule(
    cx: &mut TestAppContext,
) {
    let root = TempDir::new().expect("a temporary directory");
    let location = flawed(root.path());
    cx.update(|cx| started(ON, cx));
    let refused = opened(&location, check_of(cx)).expect_err("the open is refused");
    assert!(refused.contains("lanes ("), "{refused}");
    assert!(
        refused.contains("definitions/lanes/lanes.toml"),
        "{refused}"
    );
    // The refusal let the writer go: the project opens again, and a new writer can be taken.
    drop(
        StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new())
            .expect("the writer was let go"),
    );
    assert_eq!(opened(&location, None), Ok(()));
}

#[gpui::test]
fn with_the_setting_on_a_clean_project_opens(cx: &mut TestAppContext) {
    let root = TempDir::new().expect("a temporary directory");
    let location = clean(root.path());
    cx.update(|cx| started(ON, cx));
    assert!(check_of(cx).is_some());
    assert_eq!(opened(&location, check_of(cx)), Ok(()));
}

fn files_of(files: &[(&str, String)]) -> DefinitionFiles {
    let mut found = DefinitionFiles::new();
    for (path, text) in files {
        found.insert(format!("definitions/{path}"), text.as_bytes());
    }
    found
}

/// The clean project's files with `changes` laid over them.
fn clean_with(changes: &[(&str, &str)]) -> DefinitionFiles {
    let mut texts: BTreeMap<&str, &str> = BTreeMap::from([
        (
            "project.toml",
            "schema = 1\nid = \"project-1\"\ntitle = \"Invoicing\"\n",
        ),
        ("task.toml", TASK),
        ("lanes/lanes.toml", LANE_TABLE),
        ("workflows/implement/workflow.toml", IMPLEMENT),
        ("workflows/implement/work.md", "Read the plan.\n"),
    ]);
    texts.extend(changes.iter().copied());
    let mut found = DefinitionFiles::new();
    for (path, text) in texts {
        found.insert(format!("definitions/{path}"), text.as_bytes());
    }
    found
}

#[test]
fn machine_and_hosted_problems_never_refuse() {
    let settings = CheckSettings::shipped();

    let hosted = clean_with(&[
        ("project.toml", HOSTED_PROJECT),
        ("github/github.toml", HOSTED_SETTINGS),
        ("lanes/lanes.toml", HOSTED_LANES),
    ]);
    let report = check(&hosted, &MachineFacts::none(), &settings);
    assert!(
        report.count(Group::HostedOffline) > 0,
        "{:?}",
        report.problems
    );
    assert_eq!(report.count(Group::Definitions), 0, "{:?}", report.problems);
    assert_eq!(refusal(&hosted), Ok(()));

    // A workflow only a profile may hold is a problem that depends on this machine; it is not
    // listed among the problems that refuse.
    let pulling = clean_with(&[
        ("lanes/lanes.toml", PULLING_LANES),
        ("queues/queues.toml", TASKED_QUEUE),
    ]);
    let report = check(&pulling, &MachineFacts::none(), &settings);
    assert!(report.count(Group::Machine) > 0, "{:?}", report.problems);
    let machine = report
        .problems
        .iter()
        .find(|(group, _)| *group == Group::Machine)
        .map(|(_, problem)| problem)
        .expect("a machine problem");
    // The fixture also has definitions problems (of `pool-references`: it has no lane tree), so it
    // is refused, and only for those: the lane table accepts `pulls` while pools are on.
    assert!(
        report.count(Group::Definitions) > 0,
        "{:?}",
        report.problems
    );
    assert!(
        report
            .problems
            .iter()
            .all(|(_, problem)| problem.rule != "lanes"),
        "{:?}",
        report.problems
    );
    let refused = refusal(&pulling).expect_err("definitions problems refuse");
    assert!(
        !refused.contains(&machine.message),
        "{refused} lists a machine problem"
    );
    assert!(
        refused.starts_with(&format!(
            "the project's definitions have {} problem",
            report.count(Group::Definitions)
        )),
        "{refused}"
    );
}

#[test]
fn the_refusal_names_the_command_that_shows_every_problem() {
    assert_eq!(COMMAND, "bongos-headless project check");
    let flawed = files_of(&[
        (
            "project.toml",
            "schema = 1\nid = \"p\"\ntitle = \"Invoicing\"\n".to_string(),
        ),
        ("lanes/lanes.toml", lanes_with_a_problem()),
    ]);
    let refused = refusal(&flawed).expect_err("a lanes problem refuses");
    assert!(
        refused.contains("`bongos-headless project check`"),
        "{refused}"
    );
    assert!(
        refused.contains("project_check.refuse_at_start"),
        "{refused}"
    );
}

#[test]
fn a_file_the_reader_left_out_refuses_the_open_as_a_load_problem() {
    let mut files = clean_with(&[]);
    assert_eq!(refusal(&files), Ok(()));
    files.skip(
        "definitions/link.toml",
        "a symbolic link; links are not followed",
    );
    files.skip("definitions/binary.dat", "not valid UTF-8 text");
    let refused = refusal(&files).expect_err("skipped files refuse");
    assert!(refused.contains("2 problems"), "{refused}");
    assert!(
        refused.contains("load (definitions/link.toml): a symbolic link"),
        "{refused}"
    );
    assert!(
        refused.contains("load (definitions/binary.dat): not valid UTF-8 text"),
        "{refused}"
    );
}

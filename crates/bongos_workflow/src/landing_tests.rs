//! Tests of feature 20 in a project repository: the `workflow` landing check kind (its run starts
//! with `StartedBy::Landing`), check 5 (`workflow-valid`, naming node and line), the commit a run
//! reads its definition from (a run started before a landing keeps its prompt, a restart reads
//! the new one), `workflow: edit definition` opening a working copy, and what runs tell the
//! project (live source, activity, `runs.toml`). Real git and SQLite in a `TempDir`; the runs are
//! the scripted ones of the lifecycle tests, a child of which this is.

use std::sync::Mutex as StdMutex;

use bongos_project_repo::{
    ActivitySource as _, ChangeFilter, CheckOutcome, Git, Identity, LandMode, LandRequest,
    LandingResult, LiveSource as _, LoadedProject, Location, MAIN_BRANCH, ProjectRepo,
    ProjectRepositorySettings, RUNS_NAMESPACE, StateApplyHooks, StateHandle, StateStore,
};
use bongos_project_repo_model::ChangeMeta;
use bongos_work_model::PersonAtKeyboard;
use bongos_work_model::commands::Context;
use bongos_workflow_model::record::{RunToml, StartedBy};
use chrono::{DateTime, Utc};
use futures::channel::oneshot;
use futures::executor::block_on;
use futures::future::BoxFuture;

use super::task_link_tests::{Linked, linked};
use super::*;
use crate::engine::EditTarget;
use crate::extensions::EngineWiring;
use crate::landing::{
    self, LandingRunEnd, LandingRuns, WORKFLOW_KIND, WorkflowValid, parse_workflow, workflow_parser,
};

const PROJECT_TOML: &str = "schema = 1\nid = \"project-1\"\ntitle = \"Repo project\"\n";

/// A project that declares a `workflow` check named `judge`.
const JUDGING_PROJECT_TOML: &str = "schema = 1\nid = \"project-1\"\ntitle = \"Repo project\"\n\n\
    [[landing.checks]]\nname = \"judge\"\nrun = { workflow = \"single\" }\n";

fn review(name: &str) -> String {
    SINGLE.replace("\"single\"", &format!("\"{name}\""))
}

fn at() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-03-01T10:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn definition(id: &str, goal: &str) -> String {
    format!(
        "schema = 1\nid = \"{id}\"\ngoal = \"{goal}\"\nkind = \"other\"\n\
         created = 2026-01-01T10:00:00Z\n\n[[todos]]\nid = \"{id}-t\"\nname = \"do it\"\n"
    )
}

/// A new-format project in a real git repository inside `temp`: the top group, `project_toml`
/// and `files` (paths under `definitions/`) committed on `main`, its state store open.
fn project(temp: &TempDir, project_toml: &str, files: &[(&str, String)]) -> ProjectRepo {
    let folder = temp.path().canonicalize().unwrap().join("project");
    let location = Location {
        id: "project-1".to_string(),
        folder: folder.clone(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        state: folder.join("state"),
        files: folder.join("files"),
        remote: None,
        converted_from: None,
    };
    let definitions = location.repository.join("definitions");
    let mut all = vec![
        ("project.toml", project_toml.to_string()),
        ("task.toml", definition("g1", "Repo project")),
    ];
    all.extend(files.iter().map(|(path, text)| (*path, text.clone())));
    for (path, text) in all {
        let path = definitions.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    fs::create_dir_all(&location.state).unwrap();
    fs::create_dir_all(&location.files).unwrap();
    let git = Git::locate().expect("git is installed").isolated();
    block_on(async {
        git.init_repo(&location.repository, MAIN_BRANCH)
            .await
            .unwrap();
        git.commit_all(&location.repository, "create", &Identity::default())
            .await
            .unwrap();
    });
    let writer =
        Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap());
    bongos_project_repo::test_signer::with_test_signer(
        ProjectRepo::new(location, git).with_state(StateHandle::Writer(writer)),
    )
}

fn person() -> Context {
    Context::at_keyboard(PersonAtKeyboard::for_test())
}

fn main_commit(repo: &ProjectRepo) -> String {
    block_on(
        repo.git()
            .run(&repo.location().repository, &["rev-parse", "main"]),
    )
    .unwrap()
}

/// A working copy of `repo` by a person, with `files` (under `definitions/`) written in it.
async fn copy_with(repo: &ProjectRepo, name: &str, files: &[(&str, &str)]) -> String {
    let copy = repo
        .create_working_copy(name, "work/", &person().author, at())
        .await
        .unwrap();
    for (path, text) in files {
        let path = copy.path.join("definitions").join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    copy.change_id
}

fn request(mode: LandMode) -> LandRequest {
    LandRequest {
        meta: ChangeMeta::new("the change", person().author),
        mode,
    }
}

/// The checks a check-only landing ran, by name.
async fn checked(repo: &ProjectRepo, change: &str) -> Vec<(String, CheckOutcome)> {
    match repo
        .land_now(change, request(LandMode::CheckOnly), at())
        .await
        .unwrap()
    {
        LandingResult::Checked { checks, .. } => checks
            .into_iter()
            .map(|result| (result.check, result.outcome))
            .collect(),
        other => panic!("expected the results of the checks, got {other:?}"),
    }
}

fn outcome_of<'a>(checks: &'a [(String, CheckOutcome)], name: &str) -> &'a CheckOutcome {
    &checks
        .iter()
        .find(|(check, _)| check == name)
        .unwrap_or_else(|| panic!("no check {name} in {checks:?}"))
        .1
}

/// Starts nothing: every run ends as `end`.
struct EndsAs(LandingRunEnd);

impl LandingRuns for EndsAs {
    fn run(&self, _: &str, _: &str) -> BoxFuture<'static, LandingRunEnd> {
        let end = self.0.clone();
        Box::pin(async move { end })
    }
}

/// Forwards to the engine's own bridge and says when the first request went by.
struct Signalling {
    inner: Arc<dyn LandingRuns>,
    first: StdMutex<Option<oneshot::Sender<()>>>,
}

impl LandingRuns for Signalling {
    fn run(&self, workflow: &str, task_id: &str) -> BoxFuture<'static, LandingRunEnd> {
        let end = self.inner.run(workflow, task_id);
        if let Some(first) = self.first.lock().unwrap().take() {
            first.send(()).ok();
        }
        end
    }
}

#[gpui::test]
async fn a_workflow_landing_check_starts_its_run_as_a_landing_run(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::new();
    let temp = TempDir::new().unwrap();
    let repo = project(&temp, JUDGING_PROJECT_TOML, &[]);
    let linked = linked(&world, FakeRunner::new(), cx);
    let wiring = linked.engine.wiring().clone();
    repo.add_definition_rules(|rules| rules.add_kind(WORKFLOW_KIND, workflow_parser(&wiring)));
    cx.update(|cx| linked.engine.install_landing_runs(cx));
    let (first, started) = oneshot::channel();
    wiring.set_landing_runs(Some(Arc::new(Signalling {
        inner: wiring
            .landing_runs()
            .expect("the engine installed its runs"),
        first: StdMutex::new(Some(first)),
    })));

    // The change adds the task the world's engine knows, so that is the task the check runs on.
    let task = definition(LEAF, "Add login");
    let change = copy_with(&repo, "judged", &[("tasks/login/task.toml", &task)]).await;
    let checking = {
        let repo = repo.clone();
        cx.executor()
            .spawn(async move { checked(&repo, &change).await })
    };
    started.await.unwrap();
    cx.run_until_parked();

    let run = linked
        .engine
        .active_run_id(LEAF)
        .expect("the landing check started a run");
    let run_dir = linked
        .engine
        .lifecycle()
        .run_dir(&run)
        .unwrap()
        .to_path_buf();
    let text = fs::read_to_string(run_dir.join("run.toml")).unwrap();
    assert!(text.contains("started_by = \"landing\""), "{text}");
    let record = RunToml::parse(&text).unwrap();
    assert_eq!(record.started_by, StartedBy::Landing);
    assert_eq!(record.workflow, "single");

    // The check waits on the run: cancelling it is the check's end, with no verdict.
    cx.update(|cx| linked.engine.cancel(&run, cx)).unwrap();
    let checks = checking.await;
    assert_eq!(
        outcome_of(&checks, "judge"),
        &CheckOutcome::no_verdict("workflow single was cancelled")
    );
}

#[gpui::test]
async fn the_installed_rules_workflow_checks_start_their_runs_in_the_engines_wiring(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let world = World::new();
    let linked = linked(&world, FakeRunner::new(), cx);
    let wiring = linked.engine.wiring().clone();
    cx.update(|cx| bongos_project_repo::install_contributor(landing::RULES, cx));
    let installed_kind = |cx: &mut TestAppContext| {
        cx.update(|cx| bongos_project_repo::installed_rules(cx).kind(WORKFLOW_KIND))
            .expect("the installed rules have the workflow kind")
    };
    let task = definition("t1", "Add one");
    let judged = |name: &str, kind: bongos_project_repo::CheckKindParser| {
        let temp = TempDir::new().unwrap();
        let repo = project(&temp, JUDGING_PROJECT_TOML, &[]);
        repo.add_definition_rules(|rules| rules.add_kind(WORKFLOW_KIND, kind));
        let change = block_on(copy_with(&repo, name, &[("tasks/one/task.toml", &task)]));
        block_on(checked(&repo, &change))
    };

    // Before the engine starts, the installed kind's checks have no engine to run in.
    wiring.set_landing_runs(Some(Arc::new(EndsAs(LandingRunEnd::Succeeded))));
    let checks = judged("before", installed_kind(cx));
    assert_eq!(
        outcome_of(&checks, "judge"),
        &CheckOutcome::no_verdict("the workflow engine is not running")
    );

    // Once it starts, they start their runs through the engine's wiring.
    cx.update(|cx| linked.engine.install_landing_runs(cx));
    wiring.set_landing_runs(Some(Arc::new(EndsAs(LandingRunEnd::Failed(
        "it said no".to_string(),
    )))));
    let checks = judged("after", installed_kind(cx));
    assert_eq!(
        outcome_of(&checks, "judge"),
        &CheckOutcome::fail("workflow single failed: it said no")
    );

    // With the engine's parser gone from the rules, nothing runs them again.
    cx.update(|cx| bongos_project_repo::set_workflow_kind(None, cx));
    let checks = judged("gone", installed_kind(cx));
    assert_eq!(
        outcome_of(&checks, "judge"),
        &CheckOutcome::no_verdict("the workflow engine is not running")
    );
}

#[test]
fn the_landing_resolver_finds_a_user_workflow_and_refuses_a_missing_one() {
    let temp = TempDir::new().unwrap();
    let profile = temp.path().join("profile");
    fs::create_dir_all(profile.join("review")).unwrap();
    fs::write(profile.join("review/workflow.toml"), review("review")).unwrap();
    let wiring = Arc::new(EngineWiring::new());
    let resolver = wiring.workflow_resolver();
    assert!(resolver("ghost"), "with no folders set every name resolves");
    wiring.set_resolver_dirs(Some(LayerDirs {
        shipped: None,
        profile: Some(profile),
        project: None,
    }));
    let found = resolver("review");
    let missing = resolver("ghost");
    assert!(found);
    assert!(!missing);
}

#[test]
fn a_workflow_check_turns_the_end_of_its_run_into_its_verdict() {
    let temp = TempDir::new().unwrap();
    let repo = project(&temp, JUDGING_PROJECT_TOML, &[]);
    let wiring = Arc::new(EngineWiring::new());
    repo.add_definition_rules(|rules| rules.add_kind(WORKFLOW_KIND, workflow_parser(&wiring)));
    let cases = [
        (LandingRunEnd::Succeeded, CheckOutcome::Pass),
        (
            LandingRunEnd::Failed("it said no".to_string()),
            CheckOutcome::fail("workflow single failed: it said no"),
        ),
        (
            LandingRunEnd::Cancelled,
            CheckOutcome::no_verdict("workflow single was cancelled"),
        ),
        (
            LandingRunEnd::NotStarted("This task has no worktree.".to_string()),
            CheckOutcome::no_verdict("workflow single did not start: This task has no worktree."),
        ),
    ];
    let task = definition("t1", "Add one");
    for (index, (end, expected)) in cases.into_iter().enumerate() {
        wiring.set_landing_runs(Some(Arc::new(EndsAs(end))));
        let path = format!("tasks/one-{index}/task.toml");
        let change = block_on(copy_with(
            &repo,
            &format!("case-{index}"),
            &[(&path, &task)],
        ));
        let checks = block_on(checked(&repo, &change));
        assert_eq!(outcome_of(&checks, "judge"), &expected, "case {index}");
    }

    // No engine, no task to run on: no verdict either way.
    wiring.set_landing_runs(None);
    let change = block_on(copy_with(
        &repo,
        "no-engine",
        &[("tasks/two/task.toml", &definition("t2", "Add two"))],
    ));
    let checks = block_on(checked(&repo, &change));
    assert_eq!(
        outcome_of(&checks, "judge"),
        &CheckOutcome::no_verdict("the workflow engine is not running")
    );
    wiring.set_landing_runs(Some(Arc::new(EndsAs(LandingRunEnd::Succeeded))));
    let change = block_on(copy_with(
        &repo,
        "no-task",
        &[("documents/note.md", "a note\n")],
    ));
    let checks = block_on(checked(&repo, &change));
    assert_eq!(
        outcome_of(&checks, "judge"),
        &CheckOutcome::no_verdict(
            "the change adds or redefines no task for workflow single to run on"
        )
    );
}

fn a_change() -> landing::ChangeRun {
    landing::ChangeRun {
        project: "p".to_string(),
        snapshot: std::path::PathBuf::new(),
        inputs: Default::default(),
        failure_text: None,
        result_of: None,
    }
}

#[test]
fn two_engines_wirings_do_not_see_each_others_landing_state() {
    let first = Arc::new(EngineWiring::new());
    let second = Arc::new(EngineWiring::new());
    assert!(first.landing_runs().is_none() && second.landing_runs().is_none());
    first.set_landing_runs(Some(Arc::new(EndsAs(LandingRunEnd::Succeeded))));
    assert!(first.landing_runs().is_some());
    assert!(second.landing_runs().is_none(), "the runs are the first's");
    assert!(first.run_on_change("w", a_change()).is_some());
    assert!(second.run_on_change("w", a_change()).is_none());

    let temp = TempDir::new().unwrap();
    let profile = temp.path().join("profile");
    fs::create_dir_all(profile.join("review")).unwrap();
    fs::write(profile.join("review/workflow.toml"), review("review")).unwrap();
    first.set_resolver_dirs(Some(LayerDirs {
        shipped: None,
        profile: Some(profile),
        project: None,
    }));
    assert!(second.resolver_dirs().is_none());
    assert!(
        second.workflow_resolver()("ghost"),
        "the second has no folders set"
    );
    assert!(!first.workflow_resolver()("ghost"));

    // A set during use is seen by the next read.
    first.set_landing_runs(None);
    assert!(first.landing_runs().is_none());
}

#[test]
fn a_workflow_check_entry_must_name_a_workflow() {
    let wiring = Arc::new(EngineWiring::new());
    for bad in [
        toml::Value::String(String::new()),
        toml::Value::String("  ".to_string()),
        toml::Value::Integer(3),
        toml::Value::String("a\nb".to_string()),
        toml::Value::String("x".repeat(81)),
    ] {
        assert!(parse_workflow(Some(&wiring), &bad).is_err(), "{bad:?}");
    }
    let check =
        parse_workflow(Some(&wiring), &toml::Value::String(" review ".to_string())).unwrap();
    assert_eq!(check.name(), "workflow review");
}

#[test]
fn workflow_valid_names_the_workflow_the_node_and_the_line() {
    let temp = TempDir::new().unwrap();
    let repo = project(&temp, PROJECT_TOML, &[]);
    repo.add_landing_check(Arc::new(WorkflowValid));
    let broken = "schema = 1\nname = \"broken\"\nstart = \"only\"\n\n[nodes.only]\n\
                  kind = \"program\"\nuse = \"wait\"\nroutes = [{ to = \"nowhere\" }]\n\n\
                  [ends.done]\nkind = \"success\"\n";
    let change = block_on(copy_with(
        &repo,
        "broken",
        &[
            ("workflows/broken/workflow.toml", broken),
            ("workflows/fine/workflow.toml", &review("fine")),
            ("workflows/fine/work.md", "Do the work\n"),
        ],
    ));
    let checks = block_on(checked(&repo, &change));
    let CheckOutcome::Fail { message, .. } = outcome_of(&checks, "workflow-valid") else {
        panic!("expected a failure, got {checks:?}");
    };
    // One line per error; the valid workflow is not named.
    assert!(!message.contains("workflow fine"), "{message}");
    let lines: Vec<&str> = message.lines().collect();
    assert!(!lines.is_empty(), "{message}");
    for line in &lines {
        assert!(line.starts_with("workflow broken: "), "{line}");
    }
    // The error of a node names the node and its line; one of the whole definition has no node.
    let node_line = lines
        .iter()
        .find(|line| line.starts_with("workflow broken: node only, line "))
        .unwrap_or_else(|| panic!("an error names the node: {message}"));
    assert_eq!(
        *node_line,
        "workflow broken: node only, line 5: node 'only' cannot reach any end"
    );
    let number = node_line
        .strip_prefix("workflow broken: node only, line ")
        .and_then(|rest| rest.split_once(": "))
        .map(|(number, _)| number.parse::<usize>().unwrap())
        .unwrap();
    // `[nodes.only]` is the fifth line of the file.
    assert_eq!(number, 5, "{message}");
}

#[test]
fn workflow_valid_checks_a_workflow_whose_prompt_changed() {
    let temp = TempDir::new().unwrap();
    // `other` was already missing its prompt in master; the change does not touch it.
    let repo = project(
        &temp,
        PROJECT_TOML,
        &[
            ("workflows/fine/workflow.toml", review("fine")),
            ("workflows/fine/work.md", "Do the work\n".to_string()),
            ("workflows/other/workflow.toml", review("other")),
        ],
    );
    repo.add_landing_check(Arc::new(WorkflowValid));
    // The change touches only the prompt of `fine`, and removes it: the node names a file that
    // is gone.
    let change = block_on(async {
        let copy = repo
            .create_working_copy("prompt", "work/", &person().author, at())
            .await
            .unwrap();
        fs::remove_file(copy.path.join("definitions/workflows/fine/work.md")).unwrap();
        copy.change_id
    });
    let checks = block_on(checked(&repo, &change));
    let CheckOutcome::Fail { message, .. } = outcome_of(&checks, "workflow-valid") else {
        panic!("expected a failure, got {checks:?}");
    };
    assert!(
        message.contains("workflow fine: node work, line "),
        "{message}"
    );
    assert!(message.contains("work.md"), "{message}");
    assert!(!message.contains("workflow other"), "{message}");
}

#[test]
fn workflow_valid_applies_only_to_a_change_that_touches_a_workflow() {
    let temp = TempDir::new().unwrap();
    let repo = project(&temp, PROJECT_TOML, &[]);
    repo.add_landing_check(Arc::new(WorkflowValid));
    let change = block_on(copy_with(
        &repo,
        "doc",
        &[("documents/note.md", "a note\n")],
    ));
    let checks = block_on(checked(&repo, &change));
    assert!(
        checks.iter().all(|(name, _)| name != "workflow-valid"),
        "{checks:?}"
    );
}

#[test]
fn a_workflow_naming_the_retired_agent_is_one_problem_line() {
    let temp = TempDir::new().unwrap();
    let workflows = temp.path().join("workflows");
    fs::create_dir_all(workflows.join("retired")).unwrap();
    let retired = review("retired").replace(
        "kind = \"agent\"\n",
        "kind = \"agent\"\nagent = \"codex\"\n",
    );
    fs::write(workflows.join("retired/workflow.toml"), retired).unwrap();
    fs::write(workflows.join("retired/work.md"), "Do the work\n").unwrap();
    let lines = landing::problems(&workflows, &["retired".to_string()], &[], None);
    assert_eq!(
        lines,
        [format!(
            "workflow retired: node work, line 8: {}",
            bongos_workflow_model::RETIRED_AGENT_TEXT
        )]
    );
    assert_eq!(
        lines[0],
        "workflow retired: node work, line 8: the codex agent kind was retired; use claude"
    );
}

#[test]
fn problems_skip_a_removed_workflow_and_a_folder_name_that_is_not_plain() {
    let temp = TempDir::new().unwrap();
    let workflows = temp.path().join("workflows");
    fs::create_dir_all(workflows.join("leftover")).unwrap();
    fs::write(workflows.join("leftover/work.md"), "no workflow.toml\n").unwrap();
    assert!(
        landing::problems(
            &workflows,
            &["leftover".to_string(), "gone".to_string()],
            &[],
            None
        )
        .is_empty()
    );
    let lines = landing::problems(
        &workflows,
        &["../escape".to_string(), "a/b".to_string(), "..".to_string()],
        &[],
        None,
    );
    assert_eq!(lines.len(), 3, "{lines:?}");
    // A definition that does not parse is a line of its own, with no node.
    fs::create_dir_all(workflows.join("torn")).unwrap();
    fs::write(
        workflows.join("torn/workflow.toml"),
        "schema = 1\nname = \n",
    )
    .unwrap();
    let lines = landing::problems(&workflows, &["torn".to_string()], &[], None);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with("workflow torn: "), "{lines:?}");
}

/// The world's leaf as a task of `repo`, and an engine over the world with a scripted runner;
/// the repository is open in the app, with check 5 registered before it opened.
struct Setup {
    repo: ProjectRepo,
    linked: Linked,
    _world: World,
    _temp: TempDir,
    _open: gpui::Task<()>,
}

async fn setup(cx: &mut TestAppContext, prompt: &str) -> Setup {
    setup_files(
        cx,
        &[
            ("workflows/review/workflow.toml", review("review")),
            ("workflows/review/work.md", prompt.to_string()),
        ],
    )
    .await
}

async fn setup_files(cx: &mut TestAppContext, files: &[(&str, String)]) -> Setup {
    cx.executor().allow_parking();
    let mut world = World::new();
    let temp = TempDir::new().unwrap();
    let repo = project(&temp, PROJECT_TOML, files);
    let leaf = &mut world.tree.projects[0].task.children[0];
    leaf.dir = repo.location().files.join(LEAF);
    leaf.definition = Some(PathBuf::from("tasks/login"));
    // The project's top task is the repository's, so a start on the project finds the repository.
    let top = &mut world.tree.projects[0].task;
    top.dir = repo.location().files.clone();
    top.definition = Some(PathBuf::from("."));
    let linked = linked(&world, FakeRunner::new(), cx);
    let open = cx.update(|cx| {
        ProjectRepositorySettings::register(cx);
        landing::register(cx);
        bongos_work::project_repos::register_project_repo(LoadedProject::new(repo.clone()), cx)
    });
    Setup {
        repo,
        linked,
        _world: world,
        _temp: temp,
        _open: open,
    }
}

fn review_request() -> StartRequest {
    StartRequest {
        workflow: Some("review".to_string()),
        ..StartRequest::new(LEAF)
    }
}

/// The prompt copied into attempt `n` of `run`.
fn attempt_prompt(linked: &Linked, run: &str, n: u32) -> String {
    let run_dir = linked
        .engine
        .lifecycle()
        .run_dir(run)
        .unwrap()
        .to_path_buf();
    fs::read_to_string(definition_copy_dir(&attempt_dir(&run_dir, n), 0).join("work.md")).unwrap()
}

fn attempt_commits(linked: &Linked, run: &str) -> Vec<Option<String>> {
    let run_dir = linked
        .engine
        .lifecycle()
        .run_dir(run)
        .unwrap()
        .to_path_buf();
    let record = RunToml::parse(&fs::read_to_string(run_dir.join("run.toml")).unwrap()).unwrap();
    record
        .attempts
        .iter()
        .map(|attempt| attempt.definition_commit.clone())
        .collect()
}

#[gpui::test]
async fn a_run_started_before_a_landing_reads_the_old_prompt_and_restart_reads_the_new(
    cx: &mut TestAppContext,
) {
    let setup = setup(cx, "the old prompt\n").await;
    let before = main_commit(&setup.repo);
    let run = setup.linked.start(review_request(), cx);
    assert_eq!(attempt_prompt(&setup.linked, &run, 1), "the old prompt\n");
    assert_eq!(attempt_commits(&setup.linked, &run), [Some(before.clone())]);

    // A landing edits the prompt; check 5 validates the workflow on the way in.
    let change = copy_with(
        &setup.repo,
        "better-prompt",
        &[("workflows/review/work.md", "the new prompt\n")],
    )
    .await;
    let landed = setup
        .repo
        .land_as_person(&change, request(LandMode::Land), person(), at())
        .await
        .unwrap();
    let LandingResult::Landed { commit } = landed else {
        panic!("expected a landing, got {landed:?}");
    };
    assert_ne!(commit, before);
    assert_eq!(
        setup.repo.verified_commit().unwrap().map(|commit| commit.0),
        Some(commit.clone())
    );

    // The run in flight keeps what it started with.
    assert_eq!(attempt_prompt(&setup.linked, &run, 1), "the old prompt\n");
    assert_eq!(attempt_commits(&setup.linked, &run), [Some(before.clone())]);

    // `workflow: restart` reads the commit that is verified now.
    cx.update(|cx| setup.linked.engine.restart(&run, cx))
        .unwrap();
    assert_eq!(attempt_prompt(&setup.linked, &run, 2), "the new prompt\n");
    assert_eq!(attempt_prompt(&setup.linked, &run, 1), "the old prompt\n");
    assert_eq!(
        attempt_commits(&setup.linked, &run),
        [Some(before), Some(commit)]
    );
}

#[gpui::test]
async fn a_landing_that_breaks_a_workflow_is_refused_and_a_started_run_is_not_touched(
    cx: &mut TestAppContext,
) {
    let setup = setup(cx, "the prompt\n").await;
    let run = setup.linked.start(review_request(), cx);
    let before = main_commit(&setup.repo);
    // The change deletes the prompt the workflow names.
    let change = {
        let copy = setup
            .repo
            .create_working_copy("no-prompt", "work/", &person().author, at())
            .await
            .unwrap();
        fs::remove_file(copy.path.join("definitions/workflows/review/work.md")).unwrap();
        copy.change_id
    };
    let result = setup
        .repo
        .land_as_person(&change, request(LandMode::Land), person(), at())
        .await
        .unwrap();
    let LandingResult::Refused { reasons } = result else {
        panic!("expected a refusal, got {result:?}");
    };
    assert!(
        reasons.iter().any(|reason| reason
            .to_string()
            .contains("workflow review: node work, line ")),
        "{reasons:?}"
    );
    assert_eq!(main_commit(&setup.repo), before);
    assert_eq!(attempt_prompt(&setup.linked, &run, 1), "the prompt\n");
}

#[gpui::test]
async fn edit_definition_opens_a_project_definition_in_a_working_copy(cx: &mut TestAppContext) {
    let setup = setup(cx, "the prompt\n").await;
    let task = setup.linked.writes.leaf();
    let master = main_commit(&setup.repo);
    let target = cx
        .update(|cx| {
            setup
                .linked
                .engine
                .edit_target(Some("review"), Some(&task), cx)
        })
        .unwrap();
    let EditTarget::WorkingCopy { repo, folder } = target else {
        panic!("a definition of a project repository is edited in a working copy");
    };
    assert_eq!(folder, PathBuf::from("workflows/review"));

    let author = bongos_work_model::Author::agent("tester");
    let made = cx
        .background_executor
        .spawn(async move {
            repo.create_working_copy("edit-review", "work/", &author, chrono::Utc::now())
                .await
        })
        .await
        .unwrap();
    let opened = made.path.join("definitions").join(folder);
    let copy = setup.repo.working_copy_path("edit-review");
    assert_eq!(opened, copy.join("definitions/workflows/review"));
    assert_eq!(
        fs::read_to_string(opened.join("work.md")).unwrap(),
        "the prompt\n"
    );
    let changes = setup.repo.changes(&ChangeFilter::default()).unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].branch, "work/edit-review");
    assert!(!opened.starts_with(&setup.repo.location().repository));
    assert_eq!(
        main_commit(&setup.repo),
        master,
        "master is not edited in place"
    );

    // A definition of another layer, or no task at point, is a file to open as before.
    for (name, task) in [("single", Some(&task)), ("single", None)] {
        let target = cx
            .update(|cx| setup.linked.engine.edit_target(Some(name), task, cx))
            .unwrap();
        let EditTarget::File(file) = target else {
            panic!("{name} is a profile definition");
        };
        assert!(file.ends_with("single/workflow.toml"), "{file:?}");
    }
    // Without a task the project's workflows are not read.
    let error = cx
        .update(|cx| setup.linked.engine.edit_target(Some("review"), None, cx))
        .err()
        .expect("review is only in the project layer");
    assert_eq!(error, "There is no workflow named 'review'");
}

#[gpui::test]
async fn a_run_tells_the_project_its_state_and_holds_back_work_during_a_restore(
    cx: &mut TestAppContext,
) {
    let setup = setup(cx, "the prompt\n").await;
    let engine = &setup.linked.engine;
    let live = engine.live_source();
    let activity = engine.activity_source();
    assert!(!live.started(LEAF));
    assert!(activity.activity("project-1").is_empty());

    let run = setup.linked.start(review_request(), cx);
    // The task counts as started and the run counts as work in flight.
    assert!(live.started(LEAF));
    assert_eq!(activity.activity("project-1").len(), 1);
    assert!(activity.activity("another-project").is_empty());
    let row = |state: &bongos_project_repo::StateRead| {
        state.kv(RUNS_NAMESPACE).get(&run).unwrap().unwrap()
    };
    let rows = setup
        .repo
        .state()
        .unwrap()
        .read(|state| Ok(row(state)))
        .unwrap();
    assert_eq!(rows.get("task").and_then(|v| v.as_str()), Some(LEAF));
    assert_eq!(
        rows.get("workflow").and_then(|v| v.as_str()),
        Some("review")
    );
    // The start ticked once, so the run is already running.
    assert_eq!(rows.get("state").and_then(|v| v.as_str()), Some("running"));
    assert!(rows.get("outcome").is_none());

    // A restore holds new work back: nothing restarts or resumes while it does.
    activity.hold_new_work("project-1");
    let refusal = cx.update(|cx| engine.restart(&run, cx)).unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::Held);
    activity.release_new_work("project-1");

    // Stopping at the job boundary pauses the run, which then is no activity.
    // The started node is still work in flight until it finishes; then nothing more starts.
    activity.stop_at_job_boundary("project-1").unwrap();
    assert_eq!(setup.linked.status(&run), RunStatus::Pausing);
    assert_eq!(activity.activity("project-1").len(), 1);
    setup.linked.release(cx);
    assert_eq!(setup.linked.status(&run), RunStatus::WaitingOnYou);
    assert!(activity.activity("project-1").is_empty());
    assert!(live.started(LEAF), "a stopped run still holds its task");

    // The end of the run is written as its outcome.
    cx.update(|cx| engine.cancel(&run, cx)).unwrap();
    let rows = setup
        .repo
        .state()
        .unwrap()
        .read(|state| Ok(row(state)))
        .unwrap();
    assert_eq!(
        rows.get("state").and_then(|v| v.as_str()),
        Some("cancelled")
    );
    assert_eq!(
        rows.get("outcome").and_then(|v| v.as_str()),
        Some("cancelled")
    );
    assert!(!live.started(LEAF));
}

/// A world whose project layer is the plain directory `layer`, holding `two` with `prompt`.
fn world_with_layer(layer: &str, prompt: &str) -> World {
    let mut world = World::new();
    let dir = world.root.join(layer);
    write_definition(&dir, "two", TWO);
    fs::write(dir.join("two").join("work.md"), prompt).unwrap();
    world.dirs.project = Some(dir);
    world
}

fn commit(digit: char) -> String {
    digit.to_string().repeat(40)
}

fn recorded(lifecycle: &Lifecycle<FakeRunner>, run: &str) -> Vec<Option<String>> {
    lifecycle
        .record(run)
        .unwrap()
        .attempts
        .iter()
        .map(|attempt| attempt.definition_commit.clone())
        .collect()
}

#[test]
fn an_attempt_records_the_commit_of_the_project_layer_it_read() {
    let world = world_with_layer("layer-1", "version 1\n");
    let mut lifecycle = world.lifecycle();
    lifecycle.runtime_mut().runner_mut().fail("work", 2);
    let context = StartContext {
        tree: &world.tree,
        active_run: None,
        checks: &world.checks,
        definition_commit: Some(commit('1')),
        definitions: None,
        repos: Vec::new(),
    };
    let run = lifecycle
        .start(with_workflow("two"), &world.dirs, &context)
        .unwrap();
    assert_eq!(recorded(&lifecycle, &run), [Some(commit('1'))]);
    settle(&mut lifecycle);
    finish_all(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Failed));

    // A retry that reads nothing again keeps the attempt's commit, whatever the caller offers.
    let newer = world_with_layer("layer-2", "version 2\n");
    lifecycle
        .retry(&run, None, false, &newer.dirs, Some(commit('2')))
        .unwrap();
    assert_eq!(recorded(&lifecycle, &run), [Some(commit('1'))]);
    settle(&mut lifecycle);
    finish_all(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Failed));

    // A fresh retry reads the layer again and records the commit it came from, in run.toml too.
    lifecycle
        .retry(&run, None, true, &newer.dirs, Some(commit('2')))
        .unwrap();
    assert_eq!(recorded(&lifecycle, &run), [Some(commit('2'))]);
    let on_disk = RunToml::parse(
        &fs::read_to_string(lifecycle.run_dir(&run).unwrap().join("run.toml")).unwrap(),
    )
    .unwrap();
    assert_eq!(on_disk.attempts[0].definition_commit, Some(commit('2')));
    let attempt = attempt_dir(lifecycle.run_dir(&run).unwrap(), 1);
    assert_eq!(
        fs::read_to_string(definition_copy_dir(&attempt, 1).join("work.md")).unwrap(),
        "version 2\n"
    );
    assert_eq!(
        fs::read_to_string(definition_copy_dir(&attempt, 0).join("work.md")).unwrap(),
        "version 1\n"
    );

    // A restart is a new attempt with the commit then verified; the first keeps its own.
    let newest = world_with_layer("layer-3", "version 3\n");
    lifecycle
        .restart(&run, &newest.dirs, Some(commit('3')))
        .unwrap();
    assert_eq!(
        recorded(&lifecycle, &run),
        [Some(commit('2')), Some(commit('3'))]
    );
}

#[test]
fn a_definition_of_another_layer_records_no_commit() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    let context = StartContext {
        tree: &world.tree,
        active_run: None,
        checks: &world.checks,
        // The caller read a project layer, but `single` comes from the profile layer.
        definition_commit: Some(commit('1')),
        definitions: None,
        repos: Vec::new(),
    };
    let run = lifecycle
        .start(with_workflow("single"), &world.dirs, &context)
        .unwrap();
    assert_eq!(recorded(&lifecycle, &run), [None]);
    let text = fs::read_to_string(lifecycle.run_dir(&run).unwrap().join("run.toml")).unwrap();
    assert!(!text.contains("definition_commit"), "{text}");
    lifecycle
        .restart(&run, &world.dirs, Some(commit('2')))
        .unwrap();
    assert_eq!(recorded(&lifecycle, &run), [None, None]);
}

/// Cancels every run at its first event, the way a run that ends the moment it starts reads.
#[gpui::test]
fn a_landing_run_that_ends_while_it_starts_still_gives_the_check_its_verdict(
    cx: &mut TestAppContext,
) {
    let world = World::new();
    let linked = linked(&world, FakeRunner::new(), cx);
    let engine = &linked.engine;
    cx.update(|cx| {
        let engine = engine.clone();
        WorkflowEngine::observe(cx, move |event, cx| {
            let WorkflowEvent::Changed { run, state, .. } = event;
            if *state == RunStatus::Queued {
                engine.cancel(run, cx).unwrap();
            }
        });
    });
    let (reply, end) = oneshot::channel();
    cx.update(|cx| {
        engine.start_landing_run(
            crate::engine::LandingRequest {
                workflow: "single".to_string(),
                target: crate::engine::LandingTarget::Task(LEAF.to_string()),
                reply: reply.into(),
            },
            cx,
        );
    });
    cx.run_until_parked();
    assert!(matches!(block_on(end).unwrap(), LandingRunEnd::Cancelled));
}

/// A review of a change: `judge` says `ship` or `revise` with its notes.
const REVIEWING: &str = r#"
schema = 1
name = "reviewing"
start = "judge"

[inputs]
change_tree = { type = "text", from = "landing.change_tree" }

[nodes.judge]
kind = "agent"
prompt = "work.md"
output = { verdict = { type = "choice", values = ["ship", "revise"] }, notes = { type = "text" } }
routes = [
  { when = { verdict = "ship" }, to = "shipped" },
  { when = { verdict = "revise" }, to = "revise" },
]

[ends.shipped]
kind = "success"

[ends.revise]
kind = "failure"
reason = "the review asks for changes"
"#;

/// Starts `reviewing` on a change of the world's project, its `judge` answering `verdict`; the
/// run's record and the report the check heard: how it ended, its id and `judge`'s last result.
fn review_a_change(verdict: &str, cx: &mut TestAppContext) -> (RunToml, landing::LandingRunReport) {
    let world = World::new();
    write_definition(world.profile(), "reviewing", REVIEWING);
    let snapshot = world.root.join("change-snapshot");
    fs::create_dir_all(snapshot.join("definitions")).unwrap();
    let mut runner = super::task_link_tests::auto_runner();
    runner.script(
        "judge",
        serde_json::json!({ "verdict": verdict, "notes": "  split task b first \n" }),
    );
    let linked = linked(&world, runner, cx);
    let started: Rc<RefCell<Option<String>>> = Rc::default();
    cx.update(|cx| {
        let started = started.clone();
        WorkflowEngine::observe(cx, move |event, _| {
            let WorkflowEvent::Changed { run, .. } = event;
            started.borrow_mut().get_or_insert_with(|| run.clone());
        });
    });
    let (reply, end) = oneshot::channel();
    let change = landing::ChangeRun {
        project: GROUP.to_string(),
        snapshot: snapshot.clone(),
        inputs: [(
            landing::CHANGE_TREE_INPUT.to_string(),
            InputValue::Text("tree-1".to_string()),
        )]
        .into_iter()
        .collect(),
        failure_text: Some("notes".to_string()),
        result_of: Some("judge".to_string()),
    };
    cx.update(|cx| {
        linked.engine.start_landing_run(
            crate::engine::LandingRequest {
                workflow: "reviewing".to_string(),
                target: crate::engine::LandingTarget::Change(change),
                reply: crate::engine::LandingReply::Report(reply),
            },
            cx,
        );
    });
    linked.drive(cx);
    let run = started.borrow().clone().expect("the review started");
    let record = linked.engine.lifecycle().record(&run).unwrap().clone();
    assert_eq!(
        record.tree,
        Some(RunTreeRecord::Snapshot { path: snapshot }),
        "the review reads the change's tree"
    );
    let report = block_on(end).unwrap();
    assert_eq!(report.run.as_deref(), Some(run.as_str()));
    (record, report)
}

#[gpui::test]
fn a_review_of_a_change_runs_on_its_snapshot_and_its_revise_carries_the_notes(
    cx: &mut TestAppContext,
) {
    let (record, report) = review_a_change("revise", cx);
    assert_eq!(record.started_by, StartedBy::Landing);
    assert!(
        report.failure_end,
        "the run failed by reaching a failure end"
    );
    assert_eq!(
        record.subject,
        RunSubject::Project {
            id: GROUP.to_string()
        }
    );
    let input = record
        .inputs
        .iter()
        .find(|input| input.name == landing::CHANGE_TREE_INPUT)
        .unwrap();
    assert_eq!(input.value, Some(InputValue::Text("tree-1".to_string())));
    assert_eq!(
        report.end,
        LandingRunEnd::Failed(
            "revise: the review asks for changes: split task b first".to_string()
        )
    );
    // The report carries the last result of the node it names, even on a failure.
    assert_eq!(
        report
            .result
            .and_then(|result| result.get("verdict").cloned()),
        Some(serde_json::json!("revise"))
    );
}

#[gpui::test]
fn a_review_of_a_change_that_ships_succeeds(cx: &mut TestAppContext) {
    let (_, report) = review_a_change("ship", cx);
    assert_eq!(report.end, LandingRunEnd::Succeeded);
    assert!(!report.failure_end);
    assert_eq!(
        report
            .result
            .and_then(|result| result.get("verdict").cloned()),
        Some(serde_json::json!("ship"))
    );
}

/// Takes the restore's hold on the project while the run's worktree is made, which is after
/// the engine checked the hold and before the run is known to the project.
struct HoldingWorktrees {
    inner: DirWorktrees,
    activity: Arc<StdMutex<Option<crate::project_sources::WorkflowActivity>>>,
}

impl RunWorktrees for HoldingWorktrees {
    fn create(
        &mut self,
        task: &TaskCheckout,
        run_id: &str,
        attempt: u32,
        settings: &WorkflowsSettings,
    ) -> Result<RunWorktree, WorktreeError> {
        if let Some(activity) = self.activity.lock().unwrap().as_ref() {
            activity.hold_new_work("project-1");
        }
        self.inner.create(task, run_id, attempt, settings)
    }
}

#[gpui::test]
async fn a_restore_that_starts_while_a_run_starts_cancels_the_run(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let mut world = World::new();
    let temp = TempDir::new().unwrap();
    let repo = project(
        &temp,
        PROJECT_TOML,
        &[
            ("workflows/review/workflow.toml", review("review")),
            ("workflows/review/work.md", "the prompt\n".to_string()),
        ],
    );
    let leaf = &mut world.tree.projects[0].task.children[0];
    leaf.dir = repo.location().files.join(LEAF);
    leaf.definition = Some(PathBuf::from("tasks/login"));
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        WorkflowsSettings::register(cx);
    });
    let activity_slot = Arc::new(StdMutex::new(None));
    let worktrees = HoldingWorktrees {
        inner: DirWorktrees {
            root: world.root.join("runs"),
            error: world.worktree_error.clone(),
        },
        activity: activity_slot.clone(),
    };
    let lifecycle = Lifecycle::new(
        Box::new(FakeRunner::new()) as EngineRunner,
        Box::new(worktrees),
        world.settings(),
    );
    let writes = super::task_link_tests::MemoryWrites::new(world.tree.clone());
    let engine = WorkflowEngine::with_lifecycle(world.dirs.clone(), lifecycle)
        .with_task_writes(writes.clone());
    *activity_slot.lock().unwrap() = Some(engine.activity_source());
    let _open = cx.update(|cx| {
        ProjectRepositorySettings::register(cx);
        landing::register(cx);
        bongos_work::project_repos::register_project_repo(LoadedProject::new(repo.clone()), cx)
    });
    cx.run_until_parked();

    let tree = writes.tree.lock().unwrap().clone();
    let refusal = cx
        .update(|cx| engine.start_in(review_request(), &tree, cx))
        .unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::Held);
    assert!(
        engine.active_runs().is_empty(),
        "the refused run is not active"
    );
    assert!(engine.activity_source().activity("project-1").is_empty());
}

#[gpui::test]
async fn a_start_with_a_definition_commit_reads_that_commits_prompt(cx: &mut TestAppContext) {
    let setup = setup(cx, "the old prompt\n").await;
    let before = main_commit(&setup.repo);
    let change = copy_with(
        &setup.repo,
        "newer-prompt",
        &[("workflows/review/work.md", "the new prompt\n")],
    )
    .await;
    let landed = setup
        .repo
        .land_as_person(&change, request(LandMode::Land), person(), at())
        .await
        .unwrap();
    let LandingResult::Landed { commit } = landed else {
        panic!("expected a landing, got {landed:?}");
    };
    assert_ne!(commit, before);

    // The verified commit has the new prompt; the request names the commit before the landing.
    let request = StartRequest {
        definition_commit: Some(bongos_project_repo::CommitId(before.clone())),
        ..review_request()
    };
    let run = setup.linked.start(request, cx);
    assert_eq!(attempt_prompt(&setup.linked, &run, 1), "the old prompt\n");
    assert_eq!(attempt_commits(&setup.linked, &run), [Some(before)]);
}

#[gpui::test]
async fn a_lane_run_starts_on_a_branch_only_further_repository_and_a_hand_start_is_refused(
    cx: &mut TestAppContext,
) {
    use bongos_graph_model::repos::{REPOS_NAMESPACE, RepoWork, repo_key};

    cx.executor().allow_parking();
    let mut world = World::new();
    let temp = TempDir::new().unwrap();
    let repo = project(
        &temp,
        PROJECT_TOML,
        &[
            ("workflows/review/workflow.toml", review("review")),
            ("workflows/review/work.md", "the prompt\n".to_string()),
        ],
    );
    let leaf = &mut world.tree.projects[0].task.children[0];
    leaf.dir = repo.location().files.join(LEAF);
    leaf.definition = Some(PathBuf::from("tasks/login"));
    let file = world.leaf_file();
    file.repository = Some("app".to_string());
    file.repositories = vec!["app".to_string(), "docs".to_string()];
    let linked = linked(&world, FakeRunner::new(), cx);
    let _open = cx.update(|cx| {
        ProjectRepositorySettings::register(cx);
        landing::register(cx);
        bongos_work::project_repos::register_project_repo(LoadedProject::new(repo.clone()), cx)
    });
    cx.run_until_parked();

    // The task's start in docs cut the branch alone, as a lane leaf's does: no worktree there.
    let row = toml::Value::try_from(RepoWork {
        branch: TASK_BRANCH.to_string(),
        base: "main".to_string(),
        base_sha: "0123".to_string(),
        worktree: None,
    })
    .unwrap();
    repo.state()
        .unwrap()
        .writer()
        .unwrap()
        .transact(|tx| tx.kv(REPOS_NAMESPACE).put(&repo_key(LEAF, "docs"), row))
        .unwrap();

    // A hand start needs the task's own tree in docs, which it has not.
    let tree = linked.writes.tree.lock().unwrap().clone();
    let refusal = cx
        .update(|cx| linked.engine.start_in(review_request(), &tree, cx))
        .unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::NoTaskWorktree);
    assert!(
        refusal.message.contains("cut the branch alone"),
        "{}",
        refusal.message
    );

    // A lane run takes the trees its job made in each repository.
    let lane_app = world.root.join("lane/app");
    let lane_docs = world.root.join("lane/docs");
    fs::create_dir_all(&lane_app).unwrap();
    fs::create_dir_all(&lane_docs).unwrap();
    let request = StartRequest {
        lane: Some(LaneRef {
            id: "build-1".to_string(),
            kind: "build".to_string(),
        }),
        tree: RunTree::Lane {
            path: lane_app.clone(),
            common_dir: None,
            base: None,
            start: None,
            merge_into: None,
        },
        trees: vec![
            RepoTree {
                repo: "app".to_string(),
                path: lane_app.clone(),
                branch: "run-branch".to_string(),
            },
            RepoTree {
                repo: "docs".to_string(),
                path: lane_docs.clone(),
                branch: "run-branch".to_string(),
            },
        ],
        ..review_request()
    };
    let run = linked.start(request, cx);
    let lifecycle = linked.engine.lifecycle();
    let trees = &lifecycle.record(&run).unwrap().attempts[0].trees;
    assert_eq!(trees.len(), 2, "{trees:?}");
    assert_eq!(trees[0].path, lane_app);
    assert_eq!(trees[1].path, lane_docs);
}

#[test]
fn the_recorded_task_worktrees_are_those_of_the_repos_rows_that_have_one() {
    use bongos_graph_model::repos::{REPOS_NAMESPACE, RepoWork, repo_key};

    let temp = TempDir::new().unwrap();
    let repo = project(&temp, PROJECT_TOML, &[]);
    let row = |worktree: Option<&str>| {
        toml::Value::try_from(RepoWork {
            branch: TASK_BRANCH.to_string(),
            base: "main".to_string(),
            base_sha: "0123".to_string(),
            worktree: worktree.map(PathBuf::from),
        })
        .unwrap()
    };
    let writer = repo.state().unwrap().writer().unwrap();
    writer
        .transact(|tx| {
            let mut kv = tx.kv(REPOS_NAMESPACE);
            kv.put(&repo_key("t-1", "docs"), row(Some("/w/docs")))?;
            kv.put(&repo_key("t-2", "docs"), row(None))?;
            kv.put(&repo_key("t-3", "wiki"), row(Some("/w/wiki")))
        })
        .unwrap();
    let mut worktrees = crate::repo_trees::recorded_task_worktrees(&repo);
    worktrees.sort();
    assert_eq!(
        worktrees,
        [PathBuf::from("/w/docs"), PathBuf::from("/w/wiki")]
    );
}

/// A rebalancer: its verify node uses the built-in, whatever the rest of the definition is.
fn rebalancer(inputs: &str) -> String {
    format!(
        r#"schema = 1
name = "rebalance"
start = "verify"
{inputs}
[nodes.verify]
kind = "program"
use = "rebalance-verify"
output = {{ result = {{ type = "choice", values = ["ok", "revise"] }}, problems = {{ type = "text" }} }}
routes = [{{ to = "done" }}]

[ends.done]
kind = "success"
"#
    )
}

/// The inputs the shipped rebalancer declares, which only a landing check's run fills.
const CHECK_INPUTS: &str = "[inputs]\nchange_tree = { type = \"text\", from = \"landing.change_tree\", required = false }\n\
    master = { type = \"text\", from = \"landing.change_master\", required = false }\n";

fn rebalance_start(started_by: StartedBy) -> StartRequest {
    StartRequest {
        workflow: Some("rebalance".to_string()),
        started_by,
        ..StartRequest::project(GROUP)
    }
}

/// Starts the rebalancer of a project that has `definition` as its `rebalance` and checks what
/// the engine gave it: the snapshot of the pinned master, held until the run ends.
async fn a_project_start_runs_a_rebalancer_on_the_snapshot_of_its_master(
    cx: &mut TestAppContext,
    definition: String,
) {
    let setup = setup_files(cx, &[("workflows/rebalance/workflow.toml", definition)]).await;
    cx.run_until_parked();
    let master = main_commit(&setup.repo);
    let run = setup.linked.start(rebalance_start(StartedBy::Host), cx);

    let (record, lands) = {
        let lifecycle = setup.linked.engine.lifecycle();
        let record = lifecycle.record(&run).unwrap().clone();
        let definition = lifecycle.runtime().definition(&run).unwrap();
        let lands = bongos_graph_model::lands_at_end(definition, &record);
        (record, lands)
    };
    assert_eq!(
        record.subject,
        RunSubject::Project {
            id: GROUP.to_string()
        }
    );
    assert!(
        record.inputs.iter().all(|input| input.value.is_none()),
        "{:?}",
        record.inputs
    );
    let Some(RunTreeRecord::Snapshot { path }) = record.tree.clone() else {
        panic!("expected a snapshot, got {:?}", record.tree);
    };
    // The snapshot is the pinned master's files, definitions included, and the run reads them
    // there, not in a code tree.
    assert!(path.join("definitions/project.toml").is_file());
    assert_eq!(record.definitions, Some(path.clone()));
    assert!(path.starts_with(setup.repo.location().state.join("pins")));
    assert_eq!(
        record.attempts[0].definition_commit.as_deref(),
        Some(master.as_str())
    );
    // Whoever started it, the run lands its change from `before_end`.
    assert!(lands);

    // The engine holds the snapshot while the run lives and lets it go when it is cancelled.
    assert!(path.is_dir());
    cx.update(|cx| setup.linked.engine.cancel(&run, cx))
        .unwrap();
    setup.linked.drive(cx);
    assert!(!path.exists(), "the snapshot is removed once the run ends");
}

#[gpui::test]
async fn the_rebalance_workflow_started_on_a_project_runs_on_the_snapshot_of_its_master(
    cx: &mut TestAppContext,
) {
    a_project_start_runs_a_rebalancer_on_the_snapshot_of_its_master(cx, rebalancer(CHECK_INPUTS))
        .await;
}

#[gpui::test]
async fn a_project_override_without_the_check_inputs_works_the_same(cx: &mut TestAppContext) {
    a_project_start_runs_a_rebalancer_on_the_snapshot_of_its_master(cx, rebalancer("")).await;
}

#[gpui::test]
async fn a_project_run_finds_its_repository_though_its_subject_id_is_another(
    cx: &mut TestAppContext,
) {
    // As in a project the product made: the run's subject is the project's top task, whose id
    // is not the id `project.toml` gives the repository.
    let setup = setup_files(
        cx,
        &[(
            "workflows/rebalance/workflow.toml",
            rebalancer(CHECK_INPUTS),
        )],
    )
    .await;
    cx.run_until_parked();
    let run = setup.linked.start(rebalance_start(StartedBy::Host), cx);
    assert_ne!(GROUP, setup.repo.location().id);

    let repo = setup.linked.engine.run_project_repo(&run).unwrap();
    assert_eq!(repo.location().id, setup.repo.location().id);
    assert_eq!(
        setup.linked.engine.run_project_id(&run).as_deref(),
        Some("project-1")
    );
    assert!(
        setup
            .linked
            .engine
            .run_project_repo("no-such-run")
            .is_none()
    );
    cx.update(|cx| setup.linked.engine.cancel(&run, cx))
        .unwrap();
    setup.linked.drive(cx);

    // A start naming the project by its repository's id, as lanes and triggers do, runs on the
    // project's top task in the same repository.
    let by_repo = setup.linked.start(
        StartRequest {
            workflow: Some("rebalance".to_string()),
            started_by: StartedBy::Host,
            ..StartRequest::project("project-1")
        },
        cx,
    );
    let subject = setup
        .linked
        .engine
        .lifecycle()
        .record(&by_repo)
        .unwrap()
        .subject
        .clone();
    assert_eq!(
        subject,
        RunSubject::Project {
            id: GROUP.to_string()
        }
    );
    assert_eq!(
        setup
            .linked
            .engine
            .run_project_repo(&by_repo)
            .map(|repo| repo.location().id.clone()),
        Some("project-1".to_string())
    );
    cx.update(|cx| setup.linked.engine.cancel(&by_repo, cx))
        .unwrap();
    setup.linked.drive(cx);
}

#[gpui::test]
async fn the_shipped_rebalance_workflow_records_the_master_it_was_pinned_to(
    cx: &mut TestAppContext,
) {
    // No project override: the definition comes from a layer other than the project's.
    let setup = setup_files(cx, &[]).await;
    write_definition(
        setup._world.profile(),
        "rebalance",
        &rebalancer(CHECK_INPUTS),
    );
    cx.run_until_parked();
    let master = main_commit(&setup.repo);
    let run = setup.linked.start(rebalance_start(StartedBy::Host), cx);
    let record = setup
        .linked
        .engine
        .lifecycle()
        .record(&run)
        .unwrap()
        .clone();
    assert_ne!(record.layer, "project");
    assert_eq!(
        record.attempts[0].definition_commit.as_deref(),
        Some(master.as_str())
    );
}

#[gpui::test]
async fn restarting_a_rebalancer_of_another_layer_records_the_master_again(
    cx: &mut TestAppContext,
) {
    // No project override: the definition comes from a layer other than the project's.
    let setup = setup_files(cx, &[]).await;
    write_definition(
        setup._world.profile(),
        "rebalance",
        &rebalancer(CHECK_INPUTS),
    );
    cx.run_until_parked();
    let master = main_commit(&setup.repo);
    let run = setup.linked.start(rebalance_start(StartedBy::Host), cx);
    let dirs = setup.linked.engine.dirs().clone();
    let mut lifecycle = setup.linked.engine.lifecycle();
    let restarted = lifecycle
        .restart(&run, &dirs, Some(master.clone()))
        .unwrap();
    let record = lifecycle.record(&restarted).unwrap().clone();
    assert_ne!(record.layer, "project");
    assert_eq!(record.attempts.len(), 2);
    assert_eq!(
        record.attempts[1].definition_commit.as_deref(),
        Some(master.as_str())
    );
}

#[gpui::test]
async fn a_rebalancer_started_by_a_landing_lands_nothing_from_before_end(cx: &mut TestAppContext) {
    let setup = setup_files(cx, &[("workflows/rebalance/workflow.toml", rebalancer(""))]).await;
    cx.run_until_parked();
    let snapshot = tempfile::tempdir().unwrap();
    let run = setup.linked.start(
        StartRequest {
            tree: RunTree::Snapshot {
                path: snapshot.path().canonicalize().unwrap(),
            },
            ..rebalance_start(StartedBy::Landing)
        },
        cx,
    );
    let lifecycle = setup.linked.engine.lifecycle();
    let record = lifecycle.record(&run).unwrap();
    let definition = lifecycle.runtime().definition(&run).unwrap();
    assert!(!bongos_graph_model::lands_at_end(definition, record));
    // The engine gave it no second snapshot: the one the check made is the run's.
    assert!(matches!(
        &record.tree,
        Some(RunTreeRecord::Snapshot { path }) if path == &snapshot.path().canonicalize().unwrap()
    ));
}

#[gpui::test]
async fn workflow_run_of_the_rebalancer_on_a_task_is_refused_and_makes_no_worktree(
    cx: &mut TestAppContext,
) {
    let setup = setup_files(cx, &[("workflows/rebalance/workflow.toml", rebalancer(""))]).await;
    cx.run_until_parked();
    let tree = setup.linked.writes.tree.lock().unwrap().clone();
    let refusal = cx
        .update(|cx| {
            setup.linked.engine.start_in(
                StartRequest {
                    workflow: Some("rebalance".to_string()),
                    ..StartRequest::new(LEAF)
                },
                &tree,
                cx,
            )
        })
        .unwrap_err();
    assert_eq!(
        refusal.message,
        "the rebalancer runs on a project, not a task: use graph: rebalance"
    );
    assert!(setup.linked.engine.active_runs().is_empty());
    assert!(
        !setup._world.root.join("runs").exists()
            || fs::read_dir(setup._world.root.join("runs"))
                .unwrap()
                .next()
                .is_none(),
        "no run branch or worktree was made"
    );
}

#[gpui::test]
async fn a_snapshot_run_with_a_merge_node_is_refused_at_start(cx: &mut TestAppContext) {
    let merging = rebalancer("").replace("use = \"rebalance-verify\"", "use = \"merge\"");
    let setup = setup_files(
        cx,
        &[(
            "workflows/other/workflow.toml",
            merging.replace("\"rebalance\"", "\"other\""),
        )],
    )
    .await;
    cx.run_until_parked();
    let snapshot = tempfile::tempdir().unwrap();
    let tree = setup.linked.writes.tree.lock().unwrap().clone();
    let refusal = cx
        .update(|cx| {
            setup.linked.engine.start_in(
                StartRequest {
                    workflow: Some("other".to_string()),
                    tree: RunTree::Snapshot {
                        path: snapshot.path().canonicalize().unwrap(),
                    },
                    ..StartRequest::project(GROUP)
                },
                &tree,
                cx,
            )
        })
        .unwrap_err();
    assert!(refusal.message.contains("merge node"), "{refusal}");
}

#[gpui::test]
async fn a_failed_rebalancer_run_keeps_its_snapshot_until_it_is_cancelled(cx: &mut TestAppContext) {
    // The rebalancer reaches its verify node through an agent node, which the fake runner fails.
    let failing = rebalancer("")
        .replace("start = \"verify\"", "start = \"work\"")
        .replace(
            "[nodes.verify]",
            "[nodes.work]\nkind = \"agent\"\nprompt = \"work.md\"\n\
             output = { summary = { type = \"text\" } }\nroutes = [{ to = \"verify\" }]\n\n[nodes.verify]",
        );
    let setup = setup_files(
        cx,
        &[
            ("workflows/rebalance/workflow.toml", failing),
            ("workflows/rebalance/work.md", "work".to_string()),
        ],
    )
    .await;
    cx.run_until_parked();
    {
        let mut runner = setup.linked.runner.lock().unwrap();
        runner.auto_finish = true;
        runner.fail("work", 100);
    }
    let run = setup.linked.start(rebalance_start(StartedBy::Host), cx);
    let Some(RunTreeRecord::Snapshot { path }) = setup
        .linked
        .engine
        .lifecycle()
        .record(&run)
        .unwrap()
        .tree
        .clone()
    else {
        panic!("expected a snapshot");
    };
    setup.linked.drive(cx);
    assert_eq!(setup.linked.status(&run), RunStatus::Failed);
    // A failed run counts as active: clearing leaves it and its snapshot, which a retry reads.
    assert!(path.is_dir());
    let outcome = cx.update(|cx| setup.linked.engine.clear_finished(cx));
    assert!(outcome.cleared.is_empty(), "{:?}", outcome.cleared);
    assert!(path.is_dir());

    // Cancelling it ends it for good: the snapshot goes, and clearing then takes the run.
    cx.update(|cx| setup.linked.engine.cancel(&run, cx))
        .unwrap();
    setup.linked.drive(cx);
    assert!(!path.exists(), "the snapshot goes with the ended run");
    let outcome = cx.update(|cx| setup.linked.engine.clear_finished(cx));
    assert_eq!(outcome.cleared, vec![run]);
}

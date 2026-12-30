use bongos_hosted_model::plan::PlanRepository;
use serde_json::json;

use super::*;

#[test]
fn the_payload_names_the_request_round_and_index() {
    let job =
        job_of(&json!({ "request": "f0123456789abcdef0123", "round": 2, "index": 7 })).unwrap();
    assert_eq!(
        job,
        BranchJob {
            request: "f0123456789abcdef0123".to_string(),
            round: 2,
            index: 7,
        }
    );
    for payload in [
        json!({ "round": 2, "index": 7 }),
        json!({ "request": "not-an-id", "round": 2, "index": 7 }),
        json!({ "request": "f0123456789abcdef0123", "index": 7 }),
        json!({ "request": "f0123456789abcdef0123", "round": 2, "index": -1 }),
    ] {
        assert!(job_of(&payload).is_err(), "{payload}");
    }
}

#[test]
fn the_declared_repositories_carry_the_plans_token_names() {
    let repository = |name: &str, token: &str, read_token: Option<&str>| PlanRepository {
        name: name.to_string(),
        url: format!("https://example.com/owner/{name}.git"),
        default_branch: None,
        merge_method: "squash".to_string(),
        merge_is_ship: false,
        deployments: false,
        token: token.to_string(),
        read_token: read_token.map(str::to_string),
        is_host: false,
        tokens: Vec::new(),
    };
    let plan = HostedPlan {
        repositories: vec![
            repository("actions-host", "HOST_TOKEN", None),
            repository("app", "APP_TOKEN", Some("APP_READ_TOKEN")),
        ],
        ..HostedPlan::default()
    };
    let declared = declared(&plan);
    let tokens: Vec<(&str, Option<&str>, Option<&str>)> = declared
        .iter()
        .map(|repository| {
            (
                repository.name.as_str(),
                repository.token.as_deref(),
                repository.read_token.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        tokens,
        [
            ("actions-host", Some("HOST_TOKEN"), None),
            ("app", Some("APP_TOKEN"), Some("APP_READ_TOKEN")),
        ]
    );
}

#[test]
fn the_declared_repositories_carry_every_named_token_of_the_plan() {
    let fixture = bongos_hosted_model::plan::fixtures::named_tokens();
    let plan = fixture.build().unwrap();
    let declared = declared(&plan);
    assert_eq!(
        declared,
        bongos_project_repo_model::declared_repositories(&fixture.project)
    );
    assert_eq!(declared[0].token.as_deref(), Some("APP_WORK_TOKEN"));
    assert_eq!(
        declared[0].token_secrets(),
        ["APP_WORK_TOKEN", "APP_SHIP_TOKEN"]
    );
}

#[test]
fn an_item_and_the_frozen_inputs_reach_the_node_as_a_run_gives_them() {
    assert_eq!(item_text(&json!("alpha")), "alpha");
    assert_eq!(item_text(&json!({ "name": "beta" })), r#"{"name":"beta"}"#);
    let request = FanRequest {
        inputs: [
            ("topic".to_string(), json!("login")),
            ("tags".to_string(), json!(["a", "b"])),
            ("fast".to_string(), json!(true)),
        ]
        .into_iter()
        .collect(),
        ..request()
    };
    let inputs = inputs_of(&request);
    let values: Vec<(&str, Option<InputValue>)> = inputs
        .iter()
        .map(|input| (input.name.as_str(), input.value.clone()))
        .collect();
    assert_eq!(
        values,
        [
            ("fast", Some(InputValue::Bool(true))),
            ("tags", Some(InputValue::List(vec!["a".into(), "b".into()]))),
            ("topic", Some(InputValue::Text("login".into()))),
        ]
    );
    assert!(
        inputs
            .iter()
            .all(|input| !input.missing && input.source == INPUT_SOURCE)
    );
}

const DEFINITION_TOML: &str = "schema = 1\n\
name = \"ship\"\n\
description = \"Ship\"\n\
start = \"work\"\n\
\n\
[inputs]\n\
goal = { type = \"text\", from = \"task.goal\" }\n\
\n\
[nodes.work]\n\
kind = \"agent\"\n\
purpose = \"Do the work\"\n\
prompt = \"work.md\"\n\
output = { summary = { type = \"text\" } }\n\
routes = [{ to = \"done\" }]\n\
\n\
[ends.done]\n\
kind = \"success\"\n";

/// A layer directory holding the definition `ship`.
fn layer_with_ship(root: &Path, layer: &str) -> PathBuf {
    let dir = root.join(layer);
    std::fs::create_dir_all(dir.join("ship")).unwrap();
    std::fs::write(dir.join("ship").join("workflow.toml"), DEFINITION_TOML).unwrap();
    dir
}

#[test]
fn the_definition_commit_is_the_project_layers_whichever_layer_the_workflow_is_in() {
    let root = tempfile::tempdir().unwrap();
    let shipped = layer_with_ship(root.path(), "shipped");
    let profile = layer_with_ship(root.path(), "profile");
    let empty_project = root.path().join("empty-project");
    std::fs::create_dir_all(&empty_project).unwrap();
    let project = layer_with_ship(root.path(), "project");
    let commit = "d".repeat(40);
    let layered = |profile: Option<&PathBuf>| LayerDirs {
        shipped: Some(shipped.clone()),
        profile: profile.cloned(),
        project: None,
    };
    // A shipped workflow of a project with a repository: the attempt recorded the project
    // layer's commit, and so does the branch.
    let shipped_request = FanRequest {
        layer: "shipped".to_string(),
        ..request()
    };
    let read = resolve_in(
        layered(None),
        Some((empty_project.clone(), commit.clone())),
        &shipped_request,
    )
    .unwrap();
    assert_eq!(read.commit, commit);
    assert_eq!(read.dir, shipped.join("ship"));
    assert_eq!(read.definition.name, "ship");
    // A profile one too.
    let profile_request = FanRequest {
        layer: "profile".to_string(),
        ..request()
    };
    let read = resolve_in(
        layered(Some(&profile)),
        Some((empty_project, commit.clone())),
        &profile_request,
    )
    .unwrap();
    assert_eq!(
        (read.commit.as_str(), read.dir),
        (commit.as_str(), profile.join("ship"))
    );
    // A project one.
    let read = resolve_in(
        layered(Some(&profile)),
        Some((project.clone(), commit.clone())),
        &request(),
    )
    .unwrap();
    assert_eq!(
        (read.commit.as_str(), read.dir),
        (commit.as_str(), project.join("ship"))
    );
    // No project layer read: no commit.
    let read = resolve_in(layered(None), None, &shipped_request).unwrap();
    assert_eq!(read.commit, "");
    // The workflow resolves in another layer than the request recorded.
    let error = resolve_in(layered(None), Some((project, commit)), &shipped_request)
        .err()
        .unwrap();
    assert_eq!(
        error,
        "the workflow is in the project layer here, not the shipped layer"
    );
}

#[test]
fn kinds_sharing_a_label_give_a_branch_only_the_edits_they_all_give() {
    let set = |name: &str, value: &str| EnvEdit::Set {
        name: name.to_string(),
        value: value.to_string(),
    };
    let path = EnvEdit::PrependPath {
        dirs: vec!["/opt/bin".into()],
    };
    let env = label_env_of([
        (
            "ubuntu-24.04".to_string(),
            vec![
                set("SHARED", "1"),
                set("ONLY_IMPLEMENT", "x"),
                path.clone(),
                set("DIFFERS", "a"),
            ],
        ),
        ("ubuntu-latest".to_string(), vec![set("OTHER", "y")]),
        (
            "ubuntu-24.04".to_string(),
            vec![path.clone(), set("DIFFERS", "b"), set("SHARED", "1")],
        ),
    ]);
    assert_eq!(
        env,
        BTreeMap::from([
            ("ubuntu-24.04".to_string(), vec![set("SHARED", "1"), path]),
            ("ubuntu-latest".to_string(), vec![set("OTHER", "y")]),
        ])
    );
}

fn git() -> Git {
    Git::new("git")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    smol::block_on(git().run(dir, args)).unwrap()
}

#[test]
fn a_rerun_of_one_index_and_round_on_one_machine_can_add_its_worktree_again() {
    let root = tempfile::tempdir().unwrap();
    let repository = root.path().join("clone");
    std::fs::create_dir_all(&repository).unwrap();
    run_git(&repository, &["init", "--quiet"]);
    run_git(
        &repository,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "one",
        ],
    );
    let head = run_git(&repository, &["rev-parse", "HEAD"]);
    let branch = fan_branch::local_branch("f0123456789abcdef0123", 2, 1);
    let dir = root.path().join("work");
    let add = |dir: &Path| {
        smol::block_on(git().run(
            &repository,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                &branch,
                &dir.join("tree").to_string_lossy(),
                &head,
            ],
        ))
    };
    // Nothing there yet.
    fresh_work_dir(&git(), &repository, &dir, &branch).unwrap();
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    add(&dir).unwrap();
    std::fs::write(dir.join("records.json"), "{}").unwrap();
    // The same index and round again: the old worktree and branch are in the way.
    assert!(add(&dir).is_err());
    fresh_work_dir(&git(), &repository, &dir, &branch).unwrap();
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    let local = format!("refs/heads/{branch}");
    assert!(
        smol::block_on(git().run(&repository, &["rev-parse", "--verify", "--quiet", &local]))
            .is_err()
    );
    add(&dir).unwrap();
    assert_eq!(run_git(&dir.join("tree"), &["rev-parse", "HEAD"]), head);
}

fn request() -> FanRequest {
    let items = vec![json!("alpha")];
    FanRequest {
        run: "run-one".to_string(),
        attempt: 1,
        workflow: "ship".to_string(),
        layer: "project".to_string(),
        definition_commit: "d".repeat(40),
        fan: "tests".to_string(),
        node: "run-suite".to_string(),
        head: "a".repeat(40),
        repository: "app".to_string(),
        label: "ubuntu-24.04".to_string(),
        created_at: 1,
        class: bongos_hosted_model::dispatch::WorkClass::Step,
        branch_list: bongos_hosted_model::fan::branch_list(&items),
        indexes: vec![bongos_hosted_model::fan::IndexState::Requested; items.len()],
        items,
        inputs: BTreeMap::new(),
        upstream: BTreeMap::new(),
        driver: bongos_hosted_model::note::HostedRun {
            run_id: "4242".to_string(),
            attempt: 1,
            url: "https://example.invalid/runs/4242".to_string(),
        },
        rounds: Vec::new(),
        started_by: String::new(),
        nodes: Vec::new(),
        sides: Vec::new(),
        task: None,
        results: BTreeMap::new(),
        branch: String::new(),
        run_branch: String::new(),
        base_branch: String::new(),
        frozen: BTreeMap::new(),
        files: Default::default(),
    }
}

/// A fan's definition with an agent node, a program node and a checks node capped at 150 min.
const KINDS_TOML: &str = r#"
schema = 1
name = "ship"
start = "work"

[nodes.work]
kind = "agent"
purpose = "Do the work"
prompt = "work.md"
output = { summary = { type = "text" } }
routes = [{ to = "build" }]

[nodes.build]
kind = "program"
script = "build.py"
output = { status = { type = "text" } }
routes = [{ to = "tests" }]

[nodes.tests]
kind = "program"
use = "checks"
max_minutes = 150
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

fn kinds_definition() -> Definition {
    bongos_workflow_model::parse(KINDS_TOML).unwrap()
}

#[test]
fn only_an_agent_branch_waits_for_the_agent() {
    let definition = kinds_definition();
    assert_eq!(kind_of(&definition, "work"), Some(BranchKind::Agent));
    assert_eq!(kind_of(&definition, "build"), Some(BranchKind::Program));
    assert_eq!(kind_of(&definition, "tests"), Some(BranchKind::Checks));
    assert_eq!(kind_of(&definition, "missing"), None);
    let of = |node: &str| FanRequest {
        node: node.to_string(),
        ..request()
    };
    assert!(runs_agent(&of("work"), 0, &definition));
    assert!(!runs_agent(&of("build"), 0, &definition));
    assert!(!runs_agent(&of("tests"), 0, &definition));
    // A node this job does not know may be an agent: it waits as before.
    assert!(runs_agent(&of("missing"), 0, &definition));
    let listed = FanRequest {
        nodes: vec!["build".into(), "work".into()],
        ..request()
    };
    assert!(!runs_agent(&listed, 0, &definition));
    assert!(runs_agent(&listed, 1, &definition));
}

/// A host whose calls go nowhere, for a node that is only built.
fn idle_host() -> Arc<MainThreadHost> {
    Arc::new(MainThreadHost {
        builtins: DetachedBuiltins::default(),
        calls: mpsc::unbounded().0,
        clock: Arc::new(SystemClock),
    })
}

fn branch_run(request: FanRequest, node: &str, kind: BranchKind, item: Option<Value>) -> BranchRun {
    BranchRun {
        id: request.id(),
        index: 3,
        round: 1,
        head: "a".repeat(40),
        node: node.to_string(),
        kind,
        item,
        branch: fan_branch::local_branch(&request.id(), 3, 1),
        env: Vec::new(),
        request,
    }
}

#[test]
fn a_branch_node_runs_under_the_requests_frozen_identity() {
    let read = BranchDefinition {
        commit: "d".repeat(40),
        definition: kinds_definition(),
        dir: PathBuf::from("/definitions/ship"),
    };
    let frozen_request = FanRequest {
        fan: "split".to_string(),
        task: Some("T-7".to_string()),
        branch: "feature/login".to_string(),
        run_branch: "bongos/run-one".to_string(),
        base_branch: "main".to_string(),
        results: BTreeMap::from([("plan".to_string(), json!({ "one": { "files": 3 } }))]),
        frozen: BTreeMap::from([("tests".to_string(), "history = []\n".to_string())]),
        ..request()
    };
    let node = |node: &str, kind: BranchKind, item: Option<Value>| {
        detached_node(
            &read,
            &branch_run(frozen_request.clone(), node, kind, item),
            Git::new("git"),
            PathBuf::from("/clone"),
            PathBuf::from("/work"),
            BTreeMap::new(),
            idle_host(),
        )
    };
    let checks = node("tests", BranchKind::Checks, None);
    assert_eq!(checks.node, "tests");
    assert_eq!(checks.item, None);
    assert_eq!(checks.task.as_deref(), Some("T-7"));
    assert_eq!(checks.repo.as_deref(), Some("app"));
    assert_eq!(checks.base_branch.as_deref(), Some("main"));
    assert_eq!(checks.builtin_frozen.as_deref(), Some("history = []\n"));
    assert_eq!(
        checks.frozen,
        Some(FrozenBranch {
            run: "run-one".to_string(),
            workflow: "ship".to_string(),
            task_id: "T-7".to_string(),
            branch: "feature/login".to_string(),
            run_branch: "bongos/run-one".to_string(),
            label: "branch 3 of 'split'".to_string(),
            results: frozen_request.results.clone(),
        })
    );
    // The checks node's own cap and the grace, not the hour a detached node waits by default.
    assert_eq!(
        checks.deadline,
        Some(std::time::Duration::from_secs(150 * 60) + bongos_workflow::detached::DEADLINE_GRACE)
    );
    assert!(checks.host.is_some() && checks.clock.is_some());
    // A program branch: its document is built from the same frozen identity.
    let program = node("build", BranchKind::Program, Some(json!("alpha")));
    assert_eq!(program.item.as_deref(), Some("alpha"));
    assert_eq!(program.builtin_frozen, None);
    assert_eq!(
        program
            .frozen
            .as_ref()
            .map(|frozen| (frozen.task_id.as_str(), frozen.branch.as_str())),
        Some(("T-7", "feature/login"))
    );
    assert_eq!(
        program.deadline,
        Some(bongos_workflow::detached::DEFAULT_DEADLINE)
    );
    // A request with no task, base branch or repository gives none.
    let bare = detached_node(
        &read,
        &branch_run(
            FanRequest {
                repository: String::new(),
                ..request()
            },
            "build",
            BranchKind::Program,
            None,
        ),
        Git::new("git"),
        PathBuf::from("/clone"),
        PathBuf::from("/work"),
        BTreeMap::new(),
        idle_host(),
    );
    assert_eq!((bare.task, bare.repo, bare.base_branch), (None, None, None));
}

/// A project repository the built-in is handed; nothing reads it.
fn project_repo(root: &Path) -> ProjectRepo {
    let folder = root.join("project");
    let location = bongos_project_repo::Location {
        id: "project-1".to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state: folder.join("state"),
        folder,
        remote: None,
        converted_from: None,
    };
    ProjectRepo::new(location, bongos_project_repo::Git::at(PathBuf::from("git")))
}

/// A detached built-in that records where and with what it ran, and either answers at once or
/// never ends (and records that its run was dropped).
#[derive(Default)]
struct FakeBuiltin {
    endless: bool,
    ran: std::sync::Mutex<Vec<(std::thread::ThreadId, DetachedBuiltinJob)>>,
    dropped: Arc<std::sync::atomic::AtomicUsize>,
}

struct DropGuard(Arc<std::sync::atomic::AtomicUsize>);

impl Drop for DropGuard {
    fn drop(&mut self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl bongos_workflow::builtin_nodes::DetachedBuiltin for FakeBuiltin {
    fn run(&self, job: DetachedBuiltinJob, cx: &mut App) -> Task<DetachedBuiltinOutcome> {
        self.ran
            .lock()
            .unwrap()
            .push((std::thread::current().id(), job));
        if !self.endless {
            return Task::ready(DetachedBuiltinOutcome {
                result: Some(json!({ "verdict": "pass" })),
                failure: None,
                bundle: Some("schema = 1\n".to_string()),
            });
        }
        let guard = DropGuard(self.dropped.clone());
        cx.spawn(async move |_| {
            let _guard = guard;
            futures::future::pending::<DetachedBuiltinOutcome>().await
        })
    }

    fn freeze(
        &self,
        _subject: &bongos_workflow::builtin_nodes::NodeSubject,
        _node: &str,
        _with: &toml::Table,
        _cx: &mut App,
    ) -> std::result::Result<Option<String>, String> {
        Ok(None)
    }

    fn adopt(
        &self,
        _key: &NodeKey,
        _subject: &bongos_workflow::builtin_nodes::NodeSubject,
        _bundle: &str,
        _cx: &mut App,
    ) -> Task<std::result::Result<Value, String>> {
        Task::ready(Err("not adopted here".to_string()))
    }
}

/// A clock that stands still: a wait on it ends only by its answer.
struct StillClock(std::time::Instant);

impl DetachedClock for StillClock {
    fn now(&self) -> std::time::Instant {
        self.0
    }

    fn pause(&self, _pause: std::time::Duration) {
        std::thread::yield_now();
    }
}

/// A clock each wait moves forward by the pause, but only once the built-in has started its run,
/// so the deadline can never pass before there is a run to drop.
struct MovingClock {
    now: std::sync::Mutex<std::time::Instant>,
    builtin: Arc<FakeBuiltin>,
}

impl DetachedClock for MovingClock {
    fn now(&self) -> std::time::Instant {
        *self.now.lock().unwrap()
    }

    fn pause(&self, pause: std::time::Duration) {
        if !self.builtin.ran.lock().unwrap().is_empty() {
            *self.now.lock().unwrap() += pause;
        }
        std::thread::yield_now();
    }
}

fn builtin_job(root: &Path, deadline: std::time::Duration) -> DetachedBuiltinJob {
    let work_dir = root.join("work");
    DetachedBuiltinJob {
        node: "tests".to_string(),
        label: "branch 3 of 'split'".to_string(),
        item: None,
        with: toml::Table::new(),
        tree: work_dir.join("tree"),
        scratch: work_dir.join("scratch"),
        run: None,
        task: Some("T-7".to_string()),
        repo: Some("app".to_string()),
        base_branch: Some("main".to_string()),
        project: None,
        code_repository: root.join("clone"),
        frozen: None,
        deadline,
        max_minutes: Some(150),
        env: Vec::new(),
    }
}

/// Runs `job` on a branch thread through `host`, driving the main thread until it answers.
fn run_on_branch_thread(
    host: &Arc<MainThreadHost>,
    job: DetachedBuiltinJob,
    cx: &mut gpui::TestAppContext,
) -> DetachedBuiltinOutcome {
    // The branch thread wakes the main thread's tasks from outside the test scheduler.
    cx.executor().allow_parking();
    let branch = std::thread::spawn({
        let host = host.clone();
        move || host.run(CHECKS_PROGRAM, job)
    });
    while !branch.is_finished() {
        cx.run_until_parked();
        std::thread::yield_now();
    }
    branch.join().unwrap()
}

#[gpui::test]
fn a_checks_branch_runs_on_the_main_thread_in_the_branch_tree(cx: &mut gpui::TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let builtin = Arc::new(FakeBuiltin::default());
    let builtins = DetachedBuiltins::default();
    builtins.insert(CHECKS_PROGRAM, builtin.clone());
    let (calls, receiver) = mpsc::unbounded();
    let project = project_repo(root.path());
    let _server = cx.update(|cx| serve_builtins(builtins.clone(), project, receiver, cx));
    let host = Arc::new(MainThreadHost {
        builtins,
        calls,
        clock: Arc::new(StillClock(std::time::Instant::now())),
    });
    assert!(host.serves(CHECKS_PROGRAM));
    assert!(!host.serves("deploy"));

    let main = std::thread::current().id();
    let outcome = run_on_branch_thread(
        &host,
        builtin_job(root.path(), std::time::Duration::from_secs(60)),
        cx,
    );
    assert_eq!(outcome.result, Some(json!({ "verdict": "pass" })));
    assert_eq!(outcome.bundle.as_deref(), Some("schema = 1\n"));
    let ran = builtin.ran.lock().unwrap();
    assert_eq!(ran.len(), 1);
    let (thread, job) = &ran[0];
    assert_eq!(*thread, main, "the built-in ran off the main thread");
    assert_eq!(job.tree, root.path().join("work").join("tree"));
    assert_eq!(job.code_repository, root.path().join("clone"));
    assert_eq!(job.repo.as_deref(), Some("app"));
    assert_eq!(job.base_branch.as_deref(), Some("main"));
    assert_eq!(job.task.as_deref(), Some("T-7"));
    // The project repository the job refreshed.
    assert_eq!(
        job.project
            .as_ref()
            .map(|project| project.location().id.clone()),
        Some("project-1".to_string())
    );
}

#[gpui::test]
fn a_built_in_past_its_deadline_fails_and_its_run_is_dropped(cx: &mut gpui::TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let builtin = Arc::new(FakeBuiltin {
        endless: true,
        ..FakeBuiltin::default()
    });
    let builtins = DetachedBuiltins::default();
    builtins.insert(CHECKS_PROGRAM, builtin.clone());
    let (calls, receiver) = mpsc::unbounded();
    let _server =
        cx.update(|cx| serve_builtins(builtins.clone(), project_repo(root.path()), receiver, cx));
    let host = Arc::new(MainThreadHost {
        builtins,
        calls,
        clock: Arc::new(MovingClock {
            now: std::sync::Mutex::new(std::time::Instant::now()),
            builtin: builtin.clone(),
        }),
    });
    let outcome = run_on_branch_thread(
        &host,
        builtin_job(root.path(), std::time::Duration::from_secs(2)),
        cx,
    );
    let failure = outcome.failure.expect("the run is cut");
    assert_eq!(failure.reason, FailureReason::TimeCapHit);
    assert_eq!(
        failure.detail,
        "branch 3 of 'split' did not end within 2 seconds"
    );
    assert_eq!(outcome.result, None);
    // The main thread drops the run it started once the branch thread stopped waiting.
    cx.run_until_parked();
    let started = builtin.ran.lock().unwrap().len();
    assert_eq!(started, 1);
    assert_eq!(builtin.dropped.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn a_taskless_branch_clones_and_reads_what_a_task_branch_of_its_repository_does() {
    let root = tempfile::tempdir().unwrap();
    let declared = |name: &str| Repository {
        name: name.to_string(),
        url: format!("https://example.com/owner/{name}.git"),
        token_variable: format!("{}_TOKEN", name.to_uppercase()),
        keep: Vec::new(),
    };
    let repositories = vec![declared("docs"), declared("app")];
    let with_task = FanRequest {
        task: Some("T-7".to_string()),
        branch: "feature/login".to_string(),
        base_branch: "main".to_string(),
        ..request()
    };
    let taskless = FanRequest {
        task: None,
        branch: String::new(),
        ..with_task.clone()
    };
    let state = root.path().join("state");
    // The same clone of the same declared repository.
    let clone = clone_of(&state, &repositories, &with_task).unwrap();
    assert_eq!(
        clone_of(&state, &repositories, &taskless),
        Ok(clone.clone())
    );
    assert_eq!(clone, checkouts::clone_path(&state, &repositories[1]));
    // An undeclared name is refused for both: a project's slug never reaches a clone.
    for request in [&with_task, &taskless] {
        let slug = FanRequest {
            repository: "app-project".to_string(),
            ..request.clone()
        };
        assert_eq!(
            clone_of(&state, &repositories, &slug),
            Err("the code repository app-project is not declared".to_string())
        );
    }
    // The same definition read from the same materialized project layer.
    let project = layer_with_ship(root.path(), "project");
    let layered = || LayerDirs {
        shipped: Some(layer_with_ship(root.path(), "shipped")),
        profile: None,
        project: None,
    };
    let commit = "d".repeat(40);
    let read = |request: &FanRequest| {
        let read = resolve_in(layered(), Some((project.clone(), commit.clone())), request).unwrap();
        (read.commit, read.dir, read.definition)
    };
    assert_eq!(read(&taskless), read(&with_task));
    assert_eq!(read(&taskless).1, project.join("ship"));
    // The node is cut in that clone with the same repository and base; only the task differs.
    let definition = BranchDefinition {
        commit: commit.clone(),
        definition: kinds_definition(),
        dir: project.join("ship"),
    };
    let node = |request: &FanRequest| {
        detached_node(
            &definition,
            &branch_run(request.clone(), "tests", BranchKind::Checks, None),
            Git::new("git"),
            clone.clone(),
            root.path().join("work"),
            BTreeMap::new(),
            idle_host(),
        )
    };
    let (task_node, project_node) = (node(&with_task), node(&taskless));
    assert_eq!(project_node.repository, task_node.repository);
    assert_eq!(project_node.repo.as_deref(), Some("app"));
    assert_eq!(project_node.repo, task_node.repo);
    assert_eq!(project_node.base_branch.as_deref(), Some("main"));
    assert_eq!(project_node.env, task_node.env);
    assert_eq!(
        (project_node.task, task_node.task.as_deref()),
        (None, Some("T-7"))
    );
}

#[test]
fn a_node_that_asks_for_a_named_token_is_left_to_the_starting_job() {
    let text = |workflow_token: &str, node_token: &str| {
        format!(
            "schema = 1\nname = \"w\"\ndescription = \"d\"\nstart = \"a\"\n{workflow_token}\n\
             [nodes.a]\nkind = \"program\"\npurpose = \"p\"\nscript = \"a.py\"\nlanguage = \"python\"\n{node_token}\n\
             permissions = {{ commands = [], network = [], mcp = [] }}\nroutes = [{{ to = \"done\" }}]\n\n\
             [ends.done]\nkind = \"success\"\n"
        )
    };
    let parse = |text: String| bongos_workflow_model::parse(&text).unwrap();
    assert_eq!(named_token_ask(&parse(text("", "")), "a"), None);
    assert_eq!(
        named_token_ask(&parse(text("", "token = \"ship\"")), "a").as_deref(),
        Some("ship")
    );
    assert_eq!(
        named_token_ask(&parse(text("token = \"ship\"", "")), "a").as_deref(),
        Some("ship")
    );
}

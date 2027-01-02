//! Tests of the `publish` built-in: a bare local git remote in a temporary directory of its own,
//! and a [`FakeForge`] that records each call.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_forge::{FakeForge, ForgeError, PrInfo, PrState, RepoInfo};
use bongos_work_model::{Kind, ResultKind, ResultState, TaskFile, TaskResult};
use bongos_workflow_model::definition::parse;
use bongos_workflow_model::inputs::{Input, InputValue};
use bongos_workflow_model::state_doc::{Paths, RunIdentity, build};
use bongos_workflow_model::{Event, Failure, FailureReason, NodeKey, RunState, replay};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::builtin_nodes::{BuiltinNode, BuiltinStart};
use crate::builtin_publish::{PublishNode, title_and_body};
use crate::outcomes;
use crate::repo_access::RepoAccess;
use crate::runtime::{RunBinding, TaskSource};
use crate::worktrees::{Git, RunWorktree, TaskCheckout};

const RUN: &str = "01890a5d-ac96-774b-bcce-b30200000001";
const REPO: &str = "acme/widgets";
const PR_URL: &str = "https://github.com/acme/widgets/pull/7";

fn temp() -> TempDir {
    let base = std::env::var_os("TMPDIR")
        .map(PathBuf::from)
        .filter(|path| path != Path::new("/tmp"));
    match base {
        Some(base) => TempDir::new_in(base).unwrap(),
        None => TempDir::new().unwrap(),
    }
}

fn test_git(home: &Path) -> Git {
    Git::new("git")
        .env("HOME", home)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
}

/// A repository on branch `task` with a commit, whose `origin` is a bare repository next to it.
struct World {
    _temp: TempDir,
    home: PathBuf,
    dir: PathBuf,
    remote: PathBuf,
}

impl World {
    fn git(&self, dir: &Path, args: &[&str]) -> String {
        futures::executor::block_on(test_git(&self.home).run(dir, args)).unwrap()
    }

    /// Whether the bare remote has branch `task`.
    fn pushed(&self) -> bool {
        futures::executor::block_on(test_git(&self.home).run(
            &self.remote,
            &["rev-parse", "--verify", "--quiet", "refs/heads/task"],
        ))
        .is_ok()
    }
}

fn world() -> World {
    let temp = temp();
    let home = temp.path().join("home");
    let dir = temp.path().join("repo");
    let remote = temp.path().join("origin.git");
    for path in [&home, &dir, &remote] {
        fs::create_dir_all(path).unwrap();
    }
    let world = World {
        _temp: temp,
        home,
        dir,
        remote,
    };
    world.git(&world.remote, &["init", "-q", "--bare"]);
    world.git(&world.dir, &["init", "-q", "-b", "task"]);
    fs::write(world.dir.join("a.txt"), "a\n").unwrap();
    world.git(&world.dir, &["add", "a.txt"]);
    world.git(&world.dir, &["commit", "-q", "-m", "a"]);
    let url = world.remote.to_string_lossy().into_owned();
    world.git(&world.dir, &["remote", "add", "origin", &url]);
    world
}

fn input(name: &str, source: &str, value: &str) -> Input {
    Input {
        name: name.to_string(),
        value: Some(InputValue::Text(value.to_string())),
        source: source.to_string(),
        missing: false,
    }
}

fn binding(dir: &Path, inputs: Vec<Input>, task: Option<TaskFile>) -> RunBinding {
    RunBinding {
        workflow: "ship".to_string(),
        task_id: "todo-1".to_string(),
        task_dir: dir.to_path_buf(),
        run_dir: dir.to_path_buf(),
        attempt_dir: dir.to_path_buf(),
        worktree: RunWorktree {
            run_dir: dir.to_path_buf(),
            path: dir.to_path_buf(),
            branch: "run".to_string(),
            git_dir: dir.join(".git"),
        },
        checkout: TaskCheckout {
            slug: "todo".to_string(),
            worktree: Some(dir.to_path_buf()),
            branch: Some("task".to_string()),
        },
        inputs,
        setup: crate::runtime::RunSetup {
            task_source: task.map(|file| TaskSource {
                task_toml: dir.join("task.toml"),
                file,
                parent_goal: None,
            }),
            ..Default::default()
        },
    }
}

fn definition(with: &str) -> bongos_workflow_model::Definition {
    parse(&format!(
        r#"
schema = 1
name = "t"
start = "publish"

[nodes.publish]
kind = "program"
use = "publish"
with = {with}
output = {{ pr = {{ type = "text", outcome = "pr" }} }}
routes = [{{ to = "done" }}]

[ends.done]
kind = "success"
"#
    ))
    .unwrap()
}

fn info(number: u64, state: PrState) -> PrInfo {
    PrInfo {
        number,
        url: format!("https://github.com/{REPO}/pull/{number}"),
        state,
        head_branch: "task".to_string(),
        base_branch: "main".to_string(),
        merge_commit: None,
    }
}

struct Case {
    world: World,
    forge: Arc<FakeForge>,
    node: PublishNode,
}

fn case() -> Case {
    let world = world();
    let forge = FakeForge::new();
    let node = PublishNode::new(forge.clone())
        .with_git(test_git(&world.home))
        .with_vars(Arc::new(|_| None));
    Case { world, forge, node }
}

impl Case {
    /// One try of the node with `with`, and what it ended in.
    fn try_publish(&self, with: &str, inputs: Vec<Input>) -> Result<Value, Failure> {
        self.try_publish_task(with, inputs, None)
    }

    /// [`Self::try_publish`] for a task whose file is `task`.
    fn try_publish_task(
        &self,
        with: &str,
        inputs: Vec<Input>,
        task: Option<TaskFile>,
    ) -> Result<Value, Failure> {
        self.try_publish_with(&self.node, with, inputs, task)
    }

    fn try_publish_with(
        &self,
        node: &PublishNode,
        with: &str,
        inputs: Vec<Input>,
        task: Option<TaskFile>,
    ) -> Result<Value, Failure> {
        let binding = binding(&self.world.dir, inputs, task);
        let definition = definition(with);
        let state = RunState::default();
        let key = NodeKey::new("publish", 1);
        node.start(BuiltinStart {
            run: RUN,
            definition: &definition,
            state: &state,
            key: &key,
            try_number: 1,
            binding: Some(&binding),
            facts: crate::runtime::RunFacts::default(),
            permit: Default::default(),
            mode: Default::default(),
            unattended_approvals: false,
        })?;
        node.wait_finished(1).remove(0).outcome
    }

    fn methods(&self) -> Vec<&'static str> {
        self.forge.calls().iter().map(|call| call.method).collect()
    }

    fn opened(&self) -> usize {
        self.methods()
            .iter()
            .filter(|method| **method == "pr_open")
            .count()
    }
}

const WITH: &str = r#"{ repo = "acme/widgets" }"#;

fn goal(text: &str) -> Input {
    input("goal", "task.goal", text)
}

/// A task file whose result is the pull request `url` in `state`.
fn task_with_result(url: &str, state: ResultState) -> TaskFile {
    let mut file = TaskFile::new("Task goal", Kind::PrShip);
    file.result = Some(TaskResult {
        kind: ResultKind::Pr,
        url: Some(url.to_string()),
        state: Some(state),
        urls: Vec::new(),
        extra: Default::default(),
    });
    file
}

fn finished(result: Value) -> Event {
    Event::NodeFinished {
        key: NodeKey::new("publish", 1),
        try_number: 1,
        failure: None,
        result: Some(result),
        cost_usd: 0.0,
        turns: None,
        elapsed_ms: 0,
        session_id: None,
        confinement_refusals: Vec::new(),
        tokens: None,
        stop: Default::default(),
    }
}

#[test]
fn a_task_with_no_pull_request_gets_its_branch_pushed_and_one_opened() {
    let case = case();
    case.forge.push_pr_find(Ok(None));
    case.forge.push_pr_open(Ok(info(7, PrState::Open)));
    assert!(!case.world.pushed());
    let result = case.try_publish(WITH, vec![goal("Add widgets")]).unwrap();
    assert_eq!(result, json!({ "pr": PR_URL }));
    assert!(case.world.pushed());
    assert_eq!(case.opened(), 1);
    // The engine writes the result of the output's `pr` outcome: the URL, state open.
    let state = replay(&[Event::Created, finished(result)]);
    let reported = outcomes::collect(&definition(WITH), &state);
    assert_eq!(reported.len(), 1);
    let outcomes::RunOutcome::Pr { url, .. } = &reported[0].outcome else {
        panic!("not a pr outcome: {reported:?}");
    };
    let written = outcomes::pr_result(url, None, None, None);
    assert_eq!(written.kind, ResultKind::Pr);
    assert_eq!(written.url.as_deref(), Some(PR_URL));
    assert_eq!(written.state, Some(ResultState::Open));
}

#[test]
fn a_result_that_is_already_a_pull_request_of_the_repository_opens_nothing() {
    let case = case();
    let result = case
        .try_publish_task(
            WITH,
            vec![goal("g")],
            Some(task_with_result(PR_URL, ResultState::Open)),
        )
        .unwrap();
    assert_eq!(result, json!({ "pr": PR_URL }));
    assert_eq!(case.opened(), 0);
    assert!(case.methods().is_empty(), "{:?}", case.methods());
    // The branch is still pushed, so the pull request has the latest work.
    assert!(case.world.pushed());
}

#[test]
fn an_approved_result_is_still_the_tasks_pull_request_and_opens_nothing() {
    let case = case();
    let result = case
        .try_publish_task(
            WITH,
            vec![goal("g")],
            Some(task_with_result(PR_URL, ResultState::Approved)),
        )
        .unwrap();
    assert_eq!(result, json!({ "pr": PR_URL }));
    assert_eq!(case.opened(), 0);
    assert!(case.methods().is_empty(), "{:?}", case.methods());
}

#[test]
fn a_pull_request_of_another_repository_is_not_the_tasks() {
    let case = case();
    case.forge.push_pr_find(Ok(None));
    case.forge.push_pr_open(Ok(info(9, PrState::Open)));
    let other = "https://github.com/other/thing/pull/3";
    let result = case
        .try_publish_task(
            WITH,
            vec![goal("g")],
            Some(task_with_result(other, ResultState::Open)),
        )
        .unwrap();
    assert_eq!(result["pr"], "https://github.com/acme/widgets/pull/9");
    assert_eq!(case.opened(), 1);
}

#[test]
fn an_open_pull_request_for_the_branch_is_adopted() {
    let case = case();
    case.forge.push_pr_find(Ok(Some(info(3, PrState::Open))));
    let result = case.try_publish(WITH, vec![goal("g")]).unwrap();
    assert_eq!(result["pr"], "https://github.com/acme/widgets/pull/3");
    assert_eq!(case.opened(), 0);
}

#[test]
fn a_closed_pull_request_for_the_branch_is_not_adopted() {
    let case = case();
    case.forge.push_pr_find(Ok(Some(info(3, PrState::Closed))));
    case.forge.push_pr_open(Ok(info(4, PrState::Open)));
    let result = case.try_publish(WITH, vec![goal("g")]).unwrap();
    assert_eq!(result["pr"], "https://github.com/acme/widgets/pull/4");
    assert_eq!(case.opened(), 1);
}

#[test]
fn the_delivered_text_gives_the_title_and_body_and_the_goal_is_the_fallback() {
    assert_eq!(
        title_and_body("Add widgets\n\nMakes them.\nTwo lines.\n", "Goal", "task"),
        (
            "Add widgets".to_string(),
            "Makes them.\nTwo lines.".to_string()
        )
    );
    assert_eq!(
        title_and_body("", "The goal", "task"),
        ("The goal".to_string(), String::new())
    );
    assert_eq!(
        title_and_body("  \n ", "", "task"),
        ("task".to_string(), String::new())
    );
    let titled = |with: &str, inputs: Vec<Input>| {
        let case = case();
        case.forge.push_pr_find(Ok(None));
        case.forge.push_pr_open(Ok(info(7, PrState::Open)));
        case.try_publish(with, inputs).unwrap();
        let calls = case.forge.calls();
        let open = calls.iter().find(|call| call.method == "pr_open").unwrap();
        open.args.clone()
    };
    // The arguments the fake records are the repository, head, base and title.
    let args = titled(
        r#"{ repo = "acme/widgets", text = "Add {{inputs.what}}\n\nBody" }"#,
        vec![goal("Goal title"), input("what", "literal:x", "widgets")],
    );
    assert_eq!(args, [REPO, "task", "main", "Add widgets"]);
    let args = titled(WITH, vec![goal("Goal title")]);
    assert_eq!(args, [REPO, "task", "main", "Goal title"]);
    let args = titled(
        r#"{ repo = "acme/widgets", base = "develop" }"#,
        vec![goal("Goal title"), input("base", "task.base", "release")],
    );
    assert_eq!(args[2], "develop");
    let args = titled(
        WITH,
        vec![goal("Goal title"), input("base", "task.base", "release")],
    );
    assert_eq!(args[2], "release");
}

#[test]
fn a_script_node_reads_settings_from_the_result_of_publish() {
    let with: toml::Table = toml::from_str(
        r#"
pr = "{{nodes.publish.pr}}"
label = "for {{inputs.goal}}"
later = "{{nodes.nobody.pr}}"
plain = "kept"
list = ["{{nodes.publish.pr}}", 3]
"#,
    )
    .unwrap();
    let state = replay(&[Event::Created, finished(json!({ "pr": PR_URL }))]);
    let inputs = vec![goal("Add widgets")];
    let settings = crate::dispatch_program::program_settings(&with, &inputs, &state);
    let doc = build(
        &inputs,
        &state,
        RunIdentity {
            id: RUN.to_string(),
            workflow: "ship".to_string(),
            todo: None,
            task_id: "todo-1".to_string(),
            task_dir: PathBuf::from("/t"),
            branch: "task".to_string(),
            run_branch: "run".to_string(),
        },
        &settings,
        Paths {
            worktree: PathBuf::from("/w"),
            scratch: PathBuf::from("/s"),
            trees: Default::default(),
            files_dir: None,
        },
    );
    assert_eq!(doc.settings["pr"], PR_URL);
    assert_eq!(doc.settings["label"], "for Add widgets");
    // A name with no value stays as written for a script to deal with.
    assert_eq!(doc.settings["later"], "{{nodes.nobody.pr}}");
    assert_eq!(doc.settings["plain"], "kept");
    assert_eq!(doc.settings["list"], json!([PR_URL, 3]));
}

#[test]
fn a_forge_failure_fails_the_node_with_its_class() {
    let classes = [
        (
            ForgeError::RateLimited { resets_at: None },
            "rate-limited",
            FailureReason::HostingRateLimit,
        ),
        (
            ForgeError::Denied,
            "denied",
            FailureReason::ForgeAccessRefused,
        ),
        (
            ForgeError::Forbidden,
            "denied",
            FailureReason::ForgeAccessRefused,
        ),
        (
            ForgeError::Offline,
            "offline",
            FailureReason::ServiceUnavailable,
        ),
        (
            ForgeError::NotFound,
            "not-found",
            FailureReason::RepositoryUnavailable,
        ),
        (
            ForgeError::Other("boom".to_string()),
            "other",
            FailureReason::ServiceUnavailable,
        ),
    ];
    for (error, class, reason) in classes {
        // In the lookup, and in the opening.
        for opening in [false, true] {
            let case = case();
            if opening {
                case.forge.push_pr_find(Ok(None));
                case.forge.push_pr_open(Err(error.clone()));
            } else {
                case.forge.push_pr_find(Err(error.clone()));
            }
            let failure = case.try_publish(WITH, vec![goal("g")]).unwrap_err();
            assert_eq!(failure.reason, reason, "{class}");
            assert!(
                failure.detail.starts_with(&format!("forge {class}:")),
                "{failure:?}"
            );
        }
    }
}

#[test]
fn a_failed_push_fails_the_node_and_a_retry_succeeds() {
    let case = case();
    let good = case.world.remote.to_string_lossy().into_owned();
    let missing = case.world.remote.with_file_name("nowhere.git");
    case.world.git(
        &case.world.dir,
        &["remote", "set-url", "origin", &missing.to_string_lossy()],
    );
    let failure = case.try_publish(WITH, vec![goal("g")]).unwrap_err();
    assert!(failure.detail.contains("failed twice"), "{failure:?}");
    assert!(case.methods().is_empty(), "no pull request before the push");
    case.world
        .git(&case.world.dir, &["remote", "set-url", "origin", &good]);
    case.forge.push_pr_find(Ok(None));
    case.forge.push_pr_open(Ok(info(7, PrState::Open)));
    let result = case.try_publish(WITH, vec![goal("g")]).unwrap();
    assert_eq!(result["pr"], PR_URL);
    assert!(case.world.pushed());
    assert_eq!(case.opened(), 1);
}

#[test]
fn a_failed_open_is_retried_by_adopting_the_pull_request_that_now_exists() {
    let case = case();
    case.forge.push_pr_find(Ok(None));
    case.forge.push_pr_open(Err(ForgeError::Offline));
    case.try_publish(WITH, vec![goal("g")]).unwrap_err();
    // The branch is on the remote already; the retry finds the pull request and opens none.
    assert!(case.world.pushed());
    case.forge.push_pr_find(Ok(Some(info(7, PrState::Open))));
    let result = case.try_publish(WITH, vec![goal("g")]).unwrap();
    assert_eq!(result["pr"], PR_URL);
    assert_eq!(case.opened(), 1);
}

#[test]
fn a_crash_between_opening_and_recording_never_opens_twice() {
    let case = case();
    case.forge.push_pr_find(Ok(None));
    case.forge.push_pr_open(Ok(info(7, PrState::Open)));
    let first = case.try_publish(WITH, vec![goal("g")]).unwrap();
    assert_eq!(first["pr"], PR_URL);
    // The result never reached the task. The pull request exists, so the lookup finds it.
    case.forge.push_pr_find(Ok(Some(info(7, PrState::Open))));
    let second = case.try_publish(WITH, vec![goal("g")]).unwrap();
    assert_eq!(second["pr"], PR_URL);
    assert_eq!(case.opened(), 1);
    assert_eq!(
        case.methods(),
        ["pr_find", "repo_view", "pr_open", "pr_find"],
        "the lookup comes before every opening"
    );
}

#[test]
fn a_closed_or_merged_result_is_not_the_tasks_open_pull_request() {
    for state in [ResultState::Closed, ResultState::Merged] {
        let case = case();
        case.forge.push_pr_find(Ok(None));
        case.forge.push_pr_open(Ok(info(8, PrState::Open)));
        let result = case
            .try_publish_task(WITH, vec![goal("g")], Some(task_with_result(PR_URL, state)))
            .unwrap();
        assert_eq!(result["pr"], "https://github.com/acme/widgets/pull/8");
        assert_eq!(case.methods(), ["pr_find", "repo_view", "pr_open"]);
    }
}

#[test]
fn a_definition_with_no_task_inputs_takes_base_title_and_result_from_the_task() {
    // No `task.*` input is declared: the facts come from the task itself.
    let mut file = task_with_result(PR_URL, ResultState::Open);
    file.goal = "The task goal".to_string();
    file.base = Some("release".to_string());
    let case = case();
    let result = case
        .try_publish_task(WITH, Vec::new(), Some(file.clone()))
        .unwrap();
    assert_eq!(
        result["pr"], PR_URL,
        "the open result is the task's pull request"
    );
    assert!(case.methods().is_empty(), "{:?}", case.methods());

    file.result = None;
    let case = self::case();
    case.forge.push_pr_find(Ok(None));
    case.forge.push_pr_open(Ok(info(7, PrState::Open)));
    case.try_publish_task(WITH, Vec::new(), Some(file)).unwrap();
    let calls = case.forge.calls();
    let open = calls.iter().find(|call| call.method == "pr_open").unwrap();
    assert_eq!(open.args, [REPO, "task", "release", "The task goal"]);
    assert!(!case.methods().contains(&"repo_view"));
}

#[test]
fn a_task_with_no_base_opens_against_the_repositorys_default_branch() {
    let repo = |branch: &str| RepoInfo {
        default_branch: branch.to_string(),
        visibility: "public".to_string(),
        private: false,
        allow_merge_commit: true,
        allow_squash_merge: true,
        allow_rebase_merge: true,
    };
    let case = case();
    case.forge.push_pr_find(Ok(None));
    case.forge.push_repo_view(Ok(repo("trunk")));
    case.forge.push_pr_open(Ok(info(7, PrState::Open)));
    case.try_publish(WITH, vec![goal("g")]).unwrap();
    let calls = case.forge.calls();
    let open = calls.iter().find(|call| call.method == "pr_open").unwrap();
    assert_eq!(open.args[2], "trunk");
    // When the forge cannot say, the base is `main`.
    let case = self::case();
    case.forge.push_pr_find(Ok(None));
    case.forge.push_repo_view(Err(ForgeError::Offline));
    case.forge.push_pr_open(Ok(info(7, PrState::Open)));
    case.try_publish(WITH, vec![goal("g")]).unwrap();
    let calls = case.forge.calls();
    let open = calls.iter().find(|call| call.method == "pr_open").unwrap();
    assert_eq!(open.args[2], "main");
}

#[test]
fn under_github_authority_the_push_and_the_forge_calls_carry_the_repositorys_token() {
    let case = case();
    let access = RepoAccess {
        name: "widgets".to_string(),
        url: case.world.remote.to_string_lossy().into_owned(),
        token: "WIDGETS_TOKEN".to_string(),
        other_tokens: Vec::new(),
    };
    let node = PublishNode::new(case.forge.clone())
        .with_git(test_git(&case.world.home))
        .with_declared(vec![access])
        .with_vars(Arc::new(|name| {
            (name == "WIDGETS_TOKEN").then(|| "secret-value".to_string())
        }));
    case.forge.push_pr_find(Ok(None));
    case.forge.push_pr_open(Ok(info(7, PrState::Open)));
    let result = case
        .try_publish_with(&node, WITH, vec![goal("g")], None)
        .unwrap();
    assert_eq!(result["pr"], PR_URL);
    assert!(case.world.pushed());
    let calls = case.forge.calls();
    assert!(!calls.is_empty());
    assert!(
        calls.iter().all(|call| call.had_token),
        "every forge call carries the token: {calls:?}"
    );
    // Without a declared repository the same try carries none.
    let plain = self::case();
    plain.forge.push_pr_find(Ok(None));
    plain.forge.push_pr_open(Ok(info(7, PrState::Open)));
    plain.try_publish(WITH, vec![goal("g")]).unwrap();
    assert!(plain.forge.calls().iter().all(|call| !call.had_token));
}

#[test]
fn under_github_authority_the_pull_request_is_opened_in_the_declared_repository() {
    // `origin` is the bare repository, as git's `insteadOf` gives it for the declared GitHub URL
    // (a runner that reaches the URL elsewhere): the slug comes from the declared URL, where the
    // branch is pushed, with no `with.repo`.
    let case = case();
    let declared_url = "https://github.com/acme/widgets.git";
    let bare = case.world.remote.to_string_lossy().into_owned();
    case.world.git(
        &case.world.dir,
        &["config", &format!("url.{bare}.insteadOf"), declared_url],
    );
    let access = RepoAccess {
        name: "widgets".to_string(),
        url: declared_url.to_string(),
        token: "WIDGETS_TOKEN".to_string(),
        other_tokens: Vec::new(),
    };
    let node = PublishNode::new(case.forge.clone())
        .with_git(test_git(&case.world.home))
        .with_declared(vec![access])
        .with_vars(Arc::new(|_| None));
    case.forge.push_pr_find(Ok(None));
    case.forge.push_pr_open(Ok(info(7, PrState::Open)));
    let result = case
        .try_publish_with(&node, "{}", vec![goal("g")], None)
        .unwrap();
    assert_eq!(result["pr"], PR_URL);
    assert!(case.world.pushed());
    let calls = case.forge.calls();
    let find = calls.iter().find(|call| call.method == "pr_find").unwrap();
    assert_eq!(find.args[0], REPO);
    // Without the declaration a local `origin` names no GitHub repository.
    let plain = self::case();
    let failure = plain.try_publish("{}", vec![goal("g")]).unwrap_err();
    assert!(
        failure.detail.contains("cannot tell which repository"),
        "{failure:?}"
    );
}

/// The shipped `ship PR` definition.
fn ship_pr() -> bongos_workflow_model::Definition {
    let file = crate::shipped::FILES
        .iter()
        .find(|file| file.path == "ship-pr/workflow.toml")
        .unwrap();
    parse(file.contents).unwrap()
}

/// On a PC (local authority: no declared repository, no token, no hosted lanes), `ship PR` on a
/// task whose branch already has an open pull request: `publish` pushes the branch, adopts that
/// pull request and opens nothing, every later node reads it from `nodes.publish.pr`, a person
/// approves the merge, and the run ends as it did before `publish` led it.
#[test]
fn ship_pr_on_a_pc_adopts_the_open_pull_request_and_ends_as_before() {
    let case = case();
    let existing = "https://github.com/acme/widgets/pull/3";
    case.forge.push_pr_find(Ok(Some(info(3, PrState::Open))));
    // The task repository names its GitHub origin; the worktree pushes to a local bare remote
    // standing in for it.
    let primary = case.world._temp.path().join("primary");
    fs::create_dir_all(&primary).unwrap();
    case.world.git(&primary, &["init", "-q", "-b", "main"]);
    case.world.git(
        &primary,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/acme/widgets.git",
        ],
    );
    let node = PublishNode::new(case.forge.clone())
        .with_git(test_git(&case.world.home))
        .with_declared(Vec::new())
        .with_vars(Arc::new(|_| None));
    let inputs = vec![input("merge_method", "task.merge_method", "rebase")];
    let mut binding = binding(&case.world.dir, inputs.clone(), None);
    binding.worktree.git_dir = primary.join(".git");
    let definition = ship_pr();
    assert_eq!(definition.start_node(), "publish");
    let key = NodeKey::new("publish", 1);
    node.start(BuiltinStart {
        run: RUN,
        definition: &definition,
        state: &RunState::default(),
        key: &key,
        try_number: 1,
        binding: Some(&binding),
        facts: crate::runtime::RunFacts::default(),
        permit: Default::default(),
        mode: Default::default(),
        unattended_approvals: false,
    })
    .unwrap();
    let published = node.wait_finished(1).remove(0).outcome.unwrap();
    assert_eq!(published, json!({ "pr": existing }));
    assert!(case.world.pushed());
    assert_eq!(case.methods(), ["pr_find"], "nothing is opened");
    assert!(case.forge.calls().iter().all(|call| !call.had_token));

    // The rest of the run, with the merge gate closed by a person.
    let mut run = bongos_workflow_model::fake::FakeRunner::new(
        definition.clone(),
        bongos_workflow_model::Limits::default(),
    );
    let ok = bongos_workflow_model::fake::Scripted::ok;
    run.script("publish", [ok(published)])
        .script("rebase", [ok(json!({ "result": "unchanged" }))])
        .script("ci", [ok(json!({ "result": "green" }))])
        .script("merge", [ok(json!({ "result": "merged" }))])
        .script("deploy", [ok(json!({ "result": "satisfied" }))]);
    let state = run.run();
    assert_eq!(
        state.ended,
        Some((bongos_workflow_model::record::EndState::Succeeded, None)),
        "{state:#?}"
    );
    let order: Vec<_> = run.started.iter().map(|key| key.node.as_str()).collect();
    assert_eq!(order, ["publish", "rebase", "ci", "merge", "deploy"]);
    assert!(
        run.events.iter().any(|event| matches!(
            event,
            Event::GateClosed { key, by, .. } if key.node == "merge" && by == "person"
        )),
        "a person approved the merge"
    );

    // Every script and the deploy wait read the adopted pull request, and the merge reads the
    // repository's declared method.
    for name in ["rebase", "ci", "merge", "deploy"] {
        let with = &definition.node(name).unwrap().with;
        let settings = crate::dispatch_program::program_settings(with, &inputs, &state);
        assert_eq!(settings["pr"].as_str(), Some(existing), "{name}");
    }
    let merge = &definition.node("merge").unwrap().with;
    let settings = crate::dispatch_program::program_settings(merge, &inputs, &state);
    assert_eq!(settings["method"].as_str(), Some("rebase"));

    // The task's result is the adopted pull request, open, as when the run settles.
    let reported = outcomes::collect(&definition, &state);
    assert_eq!(reported.len(), 1, "{reported:?}");
    let outcomes::RunOutcome::Pr { url, .. } = &reported[0].outcome else {
        panic!("not a pr outcome: {reported:?}");
    };
    assert_eq!(url, existing);
}

#[test]
fn the_branch_is_pushed_and_its_pull_request_looked_for_before_one_is_opened() {
    let case = case();
    case.forge.push_pr_find(Ok(None));
    case.forge.push_pr_open(Ok(info(7, PrState::Open)));
    case.try_publish(WITH, vec![goal("Add widgets")]).unwrap();
    assert!(case.world.pushed());
    let methods = case.methods();
    let find = methods.iter().position(|method| *method == "pr_find");
    let open = methods.iter().position(|method| *method == "pr_open");
    assert!(
        matches!((find, open), (Some(find), Some(open)) if find < open),
        "{methods:?}"
    );
    assert_eq!(case.opened(), 1);
}

fn group_inputs(landing: &str) -> Vec<Input> {
    vec![
        goal("Goal title"),
        input("group", "task.group_branch.name", "group/feature"),
        input("landing", "task.group_branch.landing", landing),
    ]
}

#[test]
fn a_pull_request_leaf_opens_its_pull_request_against_the_group_branch() {
    let case = case();
    case.forge.push_pr_find(Ok(None));
    case.forge.push_pr_open(Ok(info(7, PrState::Open)));
    let mut inputs = group_inputs("pull-request");
    // The leaf's own base is the group branch's base: the group branch wins.
    inputs.push(input("base", "task.base", "main"));

    let output = case.try_publish(WITH, inputs).unwrap();

    assert_eq!(output, json!({ "pr": PR_URL, "target": "group" }));
    let calls = case.forge.calls();
    let open = calls.iter().find(|call| call.method == "pr_open").unwrap();
    assert_eq!(open.args[..3], [REPO, "task", "group/feature"]);
    assert!(case.world.pushed(), "the branch was pushed");
}

#[test]
fn a_worked_ahead_leaf_opens_its_pull_request_against_its_parents_branch() {
    let case = case();
    case.forge.push_pr_find(Ok(None));
    case.forge.push_pr_open(Ok(info(7, PrState::Open)));
    let mut file = TaskFile::new("Task goal", Kind::PrShip);
    file.base = Some("parent/branch".to_string());
    file.work_ahead_parent = Some("parent-task".into());

    case.try_publish_task(WITH, group_inputs("pull-request"), Some(file))
        .unwrap();

    let calls = case.forge.calls();
    let open = calls.iter().find(|call| call.method == "pr_open").unwrap();
    assert_eq!(open.args[..3], [REPO, "task", "parent/branch"]);
}

#[test]
fn a_leaf_whose_parent_landed_since_setup_opens_against_the_group_branch() {
    let case = case();
    case.forge.push_pr_find(Ok(None));
    case.forge.push_pr_open(Ok(info(7, PrState::Open)));
    let mut stale = TaskFile::new("Task goal", Kind::PrShip);
    stale.base = Some("parent/branch".to_string());
    stale.work_ahead_parent = Some("parent-task".into());
    // The landing cleared the parent and reset the base on disk after the run began.
    let mut landed = stale.clone();
    landed.base = Some("main".to_string());
    landed.work_ahead_parent = None;
    fs::write(
        case.world.dir.join("task.toml"),
        bongos_work_model::io::serialize_task(&landed).unwrap(),
    )
    .unwrap();

    case.try_publish_task(WITH, group_inputs("pull-request"), Some(stale))
        .unwrap();

    let calls = case.forge.calls();
    let open = calls.iter().find(|call| call.method == "pr_open").unwrap();
    assert_eq!(open.args[..3], [REPO, "task", "group/feature"]);
}

#[test]
fn a_direct_leaf_pushes_nothing_and_opens_nothing() {
    let case = case();

    let output = case.try_publish(WITH, group_inputs("direct")).unwrap();

    assert_eq!(output, json!({ "pr": "", "target": "direct" }));
    assert!(case.methods().is_empty(), "no forge call");
    assert!(!case.world.pushed(), "nothing was pushed");
}

#[test]
fn a_group_with_no_landing_lands_directly_and_a_task_outside_a_group_is_unchanged() {
    let case = case();
    let inputs = vec![input("group", "task.group_branch.name", "group/feature")];
    assert_eq!(
        case.try_publish(WITH, inputs).unwrap(),
        json!({ "pr": "", "target": "direct" })
    );

    let case = crate::builtin_publish_tests::case();
    case.forge.push_pr_find(Ok(None));
    case.forge.push_pr_open(Ok(info(7, PrState::Open)));
    let output = case.try_publish(WITH, vec![goal("Goal title")]).unwrap();
    assert_eq!(output, json!({ "pr": PR_URL }), "no target outside a group");
}

#[test]
fn a_group_that_names_no_landing_follows_the_users_default() {
    let case = case();
    case.forge.push_pr_find(Ok(None));
    case.forge.push_pr_open(Ok(info(7, PrState::Open)));
    let node = PublishNode::new(case.forge.clone())
        .with_git(test_git(&case.world.home))
        .with_vars(Arc::new(|_| None))
        .with_default_pull_request(true);
    let inputs = vec![input("group", "task.group_branch.name", "group/feature")];

    let output = case.try_publish_with(&node, WITH, inputs, None).unwrap();

    assert_eq!(output, json!({ "pr": PR_URL, "target": "group" }));
    assert_eq!(
        case.forge
            .calls()
            .iter()
            .filter(|call| call.method == "pr_open")
            .count(),
        1
    );
}

#[test]
fn test_mode_publish_reports_the_target_of_a_group_leaf() {
    use crate::runtime::test_mode::publish_result;
    let case = case();
    let target = |inputs: Vec<Input>| {
        let binding = binding(&case.world.dir, inputs, None);
        publish_result(Some(&binding), &toml::Table::new())
            .get("target")
            .cloned()
    };
    assert_eq!(target(group_inputs("direct")), Some(json!("direct")));
    assert_eq!(target(group_inputs("pull-request")), Some(json!("group")));
    assert_eq!(target(vec![goal("Goal title")]), None);
    assert_eq!(
        publish_result(None, &toml::Table::new()).get("target"),
        None,
        "an unbound run is outside a group"
    );
}

/// The branch-owning group's own file, as its finish run reads it.
fn group_file() -> TaskFile {
    let mut file = TaskFile::new("Ship the feature", Kind::Other);
    file.group_branch = Some(Box::new(bongos_work_model::GroupBranch {
        name: "group/feature".to_string(),
        repository: None,
        landing: None,
        landing_retries: None,
        update_when_behind: None,
        design_workflow: None,
        finish_workflow: None,
        extra: Default::default(),
    }));
    file
}

/// The `with` of `ship group`'s publish: marked as the group's finish.
const FINISH_WITH: &str = r#"{ repo = "acme/widgets", group_finish = true }"#;

fn finish_with() -> toml::Table {
    toml::from_str("group_finish = true").unwrap()
}

/// The inputs of a group's finish: its own `task.group_branch.*` facts, landing directly.
fn finish_inputs() -> Vec<Input> {
    let mut inputs = group_inputs("direct");
    inputs.push(input("default", "task.group_branch.default_branch", "main"));
    inputs
}

#[test]
fn a_group_finish_opens_one_pull_request_from_the_group_branch_into_the_default_branch() {
    let case = case();
    case.forge.push_pr_find(Ok(None));
    case.forge.push_pr_open(Ok(info(7, PrState::Open)));

    let output = case
        .try_publish_task(FINISH_WITH, finish_inputs(), Some(group_file()))
        .unwrap();

    // `pr` alone: a group's landing mode is its leaves', never its own finish's.
    assert_eq!(output, json!({ "pr": PR_URL }));
    let calls = case.forge.calls();
    let find = calls.iter().find(|call| call.method == "pr_find").unwrap();
    assert_eq!(find.args, [REPO, "group/feature"]);
    let opened: Vec<_> = calls
        .iter()
        .filter(|call| call.method == "pr_open")
        .collect();
    assert_eq!(opened.len(), 1, "exactly one pull request");
    assert_eq!(opened[0].args[..3], [REPO, "group/feature", "main"]);
    // The group branch lives on the remote: nothing is pushed from the checkout.
    assert!(!case.world.pushed());
    assert!(
        futures::executor::block_on(
            test_git(&case.world.home)
                .run(&case.world.remote, &["for-each-ref", "--format=%(refname)"],)
        )
        .unwrap()
        .trim()
        .is_empty()
    );
}

#[test]
fn a_group_finish_that_opened_its_pull_request_before_a_crash_adopts_it() {
    let case = case();
    case.forge.push_pr_find(Ok(Some(info(7, PrState::Open))));

    let output = case
        .try_publish_task(FINISH_WITH, finish_inputs(), Some(group_file()))
        .unwrap();

    assert_eq!(output, json!({ "pr": PR_URL }));
    assert_eq!(case.opened(), 0);
}

#[test]
fn a_group_finish_whose_result_is_its_open_pull_request_opens_nothing() {
    let case = case();
    let mut file = group_file();
    file.result = task_with_result(PR_URL, ResultState::Open).result;

    let output = case
        .try_publish_task(FINISH_WITH, finish_inputs(), Some(file))
        .unwrap();

    assert_eq!(output, json!({ "pr": PR_URL }));
    assert!(case.methods().is_empty(), "{:?}", case.methods());
}

#[test]
fn test_mode_publish_of_a_group_finish_names_no_target() {
    use crate::runtime::test_mode::publish_result;
    let case = case();
    let binding = binding(&case.world.dir, finish_inputs(), Some(group_file()));
    let result = publish_result(Some(&binding), &finish_with());
    assert_eq!(result.get("target"), None);
    assert_ne!(result["pr"], json!(""));
}

#[test]
fn of_a_groups_leaves_and_its_finish_only_the_finish_opens_into_the_default_branch() {
    let mut bases = Vec::new();
    for (with, inputs, task) in [
        (WITH, group_inputs("direct"), None),
        (WITH, group_inputs("pull-request"), None),
        (FINISH_WITH, finish_inputs(), Some(group_file())),
    ] {
        let case = case();
        case.forge.push_pr_find(Ok(None));
        case.forge.push_pr_open(Ok(info(7, PrState::Open)));
        case.try_publish_task(with, inputs, task).unwrap();
        bases.extend(
            case.forge
                .calls()
                .iter()
                .filter(|call| call.method == "pr_open")
                .map(|call| call.args[2].clone()),
        );
    }
    assert_eq!(bases, ["group/feature", "main"]);
}

#[test]
fn a_publish_not_marked_as_the_finish_refuses_a_branch_owning_group() {
    // `ship PR` run on the group itself: no pull request into the default branch skips the guard.
    let case = case();
    let failure = case
        .try_publish_task(WITH, finish_inputs(), Some(group_file()))
        .unwrap_err();
    assert_eq!(failure.reason, FailureReason::UnfinishedWork);
    assert!(case.methods().is_empty(), "{:?}", case.methods());
    assert!(!case.world.pushed());
    // A node marked as the finish on a task that owns no group branch is refused too.
    let failure = case
        .try_publish_task(FINISH_WITH, finish_inputs(), None)
        .unwrap_err();
    assert_eq!(failure.reason, FailureReason::ProgramResultInvalid);
}

#[test]
fn a_group_finish_adopts_only_a_pull_request_into_the_default_branch() {
    let case = case();
    case.forge.push_pr_find(Ok(Some(PrInfo {
        base_branch: "release".to_string(),
        ..info(5, PrState::Open)
    })));
    case.forge.push_pr_open(Ok(info(7, PrState::Open)));

    let output = case
        .try_publish_task(FINISH_WITH, finish_inputs(), Some(group_file()))
        .unwrap();

    assert_eq!(output, json!({ "pr": PR_URL }));
    let calls = case.forge.calls();
    let opened: Vec<_> = calls
        .iter()
        .filter(|call| call.method == "pr_open")
        .collect();
    assert_eq!(opened.len(), 1, "one into the default branch is opened");
    assert_eq!(opened[0].args[..3], [REPO, "group/feature", "main"]);
}

//! Tests of the `merge` and `wait` built-ins: a temporary git repository, and a fake clock so no
//! wait really sleeps.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bongos_workflow_model::definition::parse;
use bongos_workflow_model::{FailureReason, NodeKey, RunState};
use tempfile::TempDir;

use crate::builtin_merge::DIRTY_TASK_WORKTREE;
use crate::builtin_nodes::{BuiltinNode, BuiltinStart};
use crate::builtin_run::{MergeNode, WaitClock, WaitNode};
use crate::runtime::RunBinding;
use crate::worktrees::{Git, RunWorktree, TaskCheckout};

const RUN: &str = "01890a5d-ac96-774b-bcce-b30200000001";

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

fn git(home: &Path, dir: &Path, args: &[&str]) -> String {
    futures::executor::block_on(test_git(home).run(dir, args)).unwrap()
}

fn commit(home: &Path, dir: &Path, file: &str, text: &str) {
    fs::write(dir.join(file), text).unwrap();
    git(home, dir, &["add", file]);
    git(home, dir, &["commit", "-q", "-m", file]);
}

/// A repository on branch `task` with a second branch `run` one commit ahead.
struct Repo {
    _temp: TempDir,
    home: PathBuf,
    dir: PathBuf,
}

fn repo() -> Repo {
    let temp = temp();
    let home = temp.path().join("home");
    let dir = temp.path().join("repo");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&dir).unwrap();
    git(&home, &dir, &["init", "-q", "-b", "task"]);
    commit(&home, &dir, "base.txt", "base\n");
    git(&home, &dir, &["branch", "run"]);
    git(&home, &dir, &["checkout", "-q", "run"]);
    commit(&home, &dir, "run.txt", "run\n");
    git(&home, &dir, &["checkout", "-q", "task"]);
    Repo {
        _temp: temp,
        home,
        dir,
    }
}

fn binding(dir: &Path) -> RunBinding {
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
        inputs: Vec::new(),
        setup: Default::default(),
    }
}

fn definition(node: &str, with: &str) -> bongos_workflow_model::Definition {
    parse(&format!(
        r#"
schema = 1
name = "t"
start = "{node}"

[nodes.{node}]
kind = "program"
use = "{node}"
with = {with}
routes = [{{ to = "done" }}]

[ends.done]
kind = "success"
"#
    ))
    .unwrap()
}

fn start(
    node: &dyn BuiltinNode,
    name: &str,
    with: &str,
    binding: Option<&RunBinding>,
) -> Result<(), bongos_workflow_model::Failure> {
    let definition = definition(name, with);
    let state = RunState::default();
    let key = NodeKey::new(name, 1);
    node.start(BuiltinStart {
        run: RUN,
        definition: &definition,
        state: &state,
        key: &key,
        try_number: 1,
        binding,
        facts: crate::runtime::RunFacts::default(),
        permit: Default::default(),
        mode: Default::default(),
        unattended_approvals: false,
    })
}

fn merge_node(repo: &Repo) -> MergeNode {
    MergeNode::new(test_git(&repo.home))
}

#[test]
fn merge_fast_forwards_the_task_branch() {
    let repo = repo();
    let node = merge_node(&repo);
    let binding = binding(&repo.dir);
    start(&node, "merge", "{}", Some(&binding)).unwrap();
    let finished = node.wait_finished(1);
    let result = finished[0].outcome.as_ref().unwrap();
    assert_eq!(result["result"], "merged");
    // The shipped definitions declare only `result`, and a schema rejects any other field.
    assert_eq!(result.as_object().unwrap().len(), 1, "{result}");
    assert_eq!(
        git(&repo.home, &repo.dir, &["rev-parse", "task"]),
        git(&repo.home, &repo.dir, &["rev-parse", "run"])
    );
    assert!(repo.dir.join("run.txt").exists());
    assert!(node.poll().is_empty());
}

#[test]
fn merge_refuses_a_dirty_task_worktree() {
    let repo = repo();
    fs::write(repo.dir.join("scratch.txt"), "dirty").unwrap();
    let node = merge_node(&repo);
    let binding = binding(&repo.dir);
    start(&node, "merge", "{}", Some(&binding)).unwrap();
    let failure = node.wait_finished(1).remove(0).outcome.unwrap_err();
    assert!(failure.detail.contains(DIRTY_TASK_WORKTREE), "{failure:?}");
    assert!(!repo.dir.join("run.txt").exists());
}

#[test]
fn merge_conflict_aborts_and_names_the_files() {
    let repo = repo();
    // Both branches change base.txt differently.
    git(&repo.home, &repo.dir, &["checkout", "-q", "run"]);
    commit(&repo.home, &repo.dir, "base.txt", "run side\n");
    git(&repo.home, &repo.dir, &["checkout", "-q", "task"]);
    commit(&repo.home, &repo.dir, "base.txt", "task side\n");
    let node = merge_node(&repo);
    let binding = binding(&repo.dir);
    start(&node, "merge", "{}", Some(&binding)).unwrap();
    let failure = node.wait_finished(1).remove(0).outcome.unwrap_err();
    assert_eq!(failure.reason, FailureReason::MergeConflict);
    assert!(failure.detail.contains("base.txt"), "{failure:?}");
    assert_eq!(git(&repo.home, &repo.dir, &["status", "--porcelain"]), "");
    assert_eq!(
        fs::read_to_string(repo.dir.join("base.txt")).unwrap(),
        "task side\n"
    );
}

#[test]
fn a_node_with_no_binding_fails_to_start() {
    let repo = repo();
    let node = merge_node(&repo);
    let failure = start(&node, "merge", "{}", None).unwrap_err();
    assert!(failure.detail.contains("not bound"), "{failure:?}");
}

#[test]
fn recover_aborts_a_half_done_merge() {
    let repo = repo();
    git(&repo.home, &repo.dir, &["checkout", "-q", "run"]);
    commit(&repo.home, &repo.dir, "base.txt", "run side\n");
    git(&repo.home, &repo.dir, &["checkout", "-q", "task"]);
    commit(&repo.home, &repo.dir, "base.txt", "task side\n");
    let node = merge_node(&repo);
    let binding = binding(&repo.dir);
    // The node records the task worktree of a run it started, which recover finds it by.
    start(&node, "merge", "{}", Some(&binding)).unwrap();
    node.wait_finished(1);
    // Half a merge: a conflicted merge nobody aborted.
    let output = futures::executor::block_on(
        test_git(&repo.home).output(&repo.dir, &["merge", "--no-ff", "-m", "m", "run"]),
    )
    .unwrap();
    assert!(!output.status.success());
    assert!(repo.dir.join(".git/MERGE_HEAD").exists());
    node.recover(RUN, &[NodeKey::new("merge", 1)]);
    node.join_recoveries();
    assert!(!repo.dir.join(".git/MERGE_HEAD").exists());
    assert_eq!(git(&repo.home, &repo.dir, &["status", "--porcelain"]), "");
    // With nothing half done, recovering again changes nothing.
    node.recover(RUN, &[NodeKey::new("merge", 1)]);
    node.join_recoveries();
}

/// A clock whose `sleep` moves time forward and runs a hook, without waiting.
struct FakeClock {
    now: Mutex<Duration>,
    sleeps: Mutex<u32>,
    on_sleep: Box<dyn Fn(u32) + Send + Sync>,
}

impl FakeClock {
    fn new(on_sleep: impl Fn(u32) + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            now: Mutex::default(),
            sleeps: Mutex::default(),
            on_sleep: Box::new(on_sleep),
        })
    }
}

impl WaitClock for FakeClock {
    fn now(&self) -> Duration {
        *self.now.lock().unwrap()
    }

    fn sleep(&self, duration: Duration) {
        *self.now.lock().unwrap() += duration;
        let count = {
            let mut sleeps = self.sleeps.lock().unwrap();
            *sleeps += 1;
            *sleeps
        };
        (self.on_sleep)(count);
    }
}

fn wait_with(marker: &Path, extra: &str) -> String {
    format!(
        r#"{{ condition = "command", command = ["test", "-f", "{}"], interval_minutes = 5{extra} }}"#,
        marker.display()
    )
}

#[test]
fn wait_reports_waiting_then_satisfied_when_the_clock_advances() {
    let repo = repo();
    let marker = repo.dir.join("ready");
    let created = marker.clone();
    // The marker appears once the clock has moved a few minutes.
    let clock = FakeClock::new(move |count| {
        if count >= 2 {
            fs::write(&created, "").unwrap();
        }
    });
    let node = WaitNode::new(clock.clone(), "gh");
    let binding = binding(&repo.dir);
    start(&node, "wait", &wait_with(&marker, ""), Some(&binding)).unwrap();
    let finished = node.wait_finished(1);
    assert_eq!(finished[0].outcome.as_ref().unwrap()["result"], "satisfied");
    assert!(*clock.sleeps.lock().unwrap() >= 2, "it waited first");
    assert!(clock.now() >= Duration::from_secs(60));
}

#[test]
fn a_wait_with_names_a_landed_file_by_its_absolute_path() {
    let repo = repo();
    let binding = binding(&repo.dir);
    let landed = repo.dir.join("files/perf/timings");
    fs::create_dir_all(landed.parent().unwrap()).unwrap();
    fs::write(&landed, "12ms").unwrap();
    let key = NodeKey::new("perf", 1);
    let mut state = RunState::default();
    state
        .finished
        .push(bongos_workflow_model::record::FinishedNode {
            key: key.clone(),
            try_number: 1,
            result: None,
            failure: None,
            cost_usd: 0.0,
            turns: None,
            elapsed_ms: 0,
            session_id: None,
            tokens: None,
            stop: Default::default(),
            had_start: true,
        });
    state
        .files_landed
        .push(bongos_workflow_model::record::LandedFiles {
            key,
            try_number: 1,
            round: 1,
            files: vec![bongos_workflow_model::branch_files::FileEntry {
                name: "timings".to_string(),
                path: "perf/timings.txt".to_string(),
                bytes: 4,
                missing: false,
                sha256: String::new(),
                branch: None,
            }],
        });
    // `test -f` is satisfied only when the name was filled with the file's absolute path.
    let with = r#"{ condition = "command", command = ["test", "-f", "{{files.perf.timings}}"], give_up_minutes = 5 }"#;
    let definition = definition("wait", with);
    let key = NodeKey::new("wait", 1);
    let node = WaitNode::new(FakeClock::new(|_| {}), "gh");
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
    })
    .unwrap();
    let finished = node.wait_finished(1);
    assert_eq!(finished[0].outcome.as_ref().unwrap()["result"], "satisfied");
}

/// Starts a wait passing `name` in `with.env`: its result and the names it looked up.
fn start_wait_with_env(
    name: &str,
) -> (
    Result<(), bongos_workflow_model::Failure>,
    Vec<String>,
    Repo,
) {
    start_wait_with_env_on(name, |node| node)
}

/// [`start_wait_with_env`] on a node `configure` changed.
fn start_wait_with_env_on(
    name: &str,
    configure: impl FnOnce(WaitNode) -> WaitNode,
) -> (
    Result<(), bongos_workflow_model::Failure>,
    Vec<String>,
    Repo,
) {
    let repo = repo();
    let marker = repo.dir.join("ready");
    fs::write(&marker, "").unwrap();
    let looked_up = Arc::new(Mutex::new(Vec::new()));
    let seen = looked_up.clone();
    let node = configure(
        WaitNode::new(FakeClock::new(|_| {}), "gh").with_vars(Arc::new(move |name| {
            seen.lock().unwrap().push(name.to_string());
            Some("secret-value".to_string())
        })),
    );
    let binding = binding(&repo.dir);
    let result = start(
        &node,
        "wait",
        &wait_with(&marker, &format!(", env = [\"{name}\"]")),
        Some(&binding),
    )
    .map(|_| ());
    if result.is_ok() {
        node.wait_finished(1);
    }
    let names = looked_up.lock().unwrap().clone();
    (result, names, repo)
}

fn assert_refused(name: &str) {
    assert_refused_on(name, |node| node);
}

fn assert_refused_on(name: &str, configure: impl FnOnce(WaitNode) -> WaitNode) {
    let (result, looked_up, _repo) = start_wait_with_env_on(name, configure);
    let failure = result.unwrap_err();
    assert!(failure.detail.contains(name), "{}", failure.detail);
    assert!(
        !looked_up.iter().any(|n| n == name),
        "the value of {name} was never read"
    );
}

#[test]
fn wait_env_refuses_engine_only_secrets() {
    assert_refused("PROJECT_TOKEN");
    assert_refused("ACTIONS_TOKEN");
    assert_refused("ACTIONS_RUNTIME_TOKEN");
}

#[test]
fn wait_env_refuses_a_project_declared_token_name() {
    // The node's own set, never the process's, so no other test sees it.
    assert_refused_on("MY_PAT", |node| {
        node.with_engine_only_secrets(["MY_PAT".to_string()])
    });
    // The fixed names stay refused with a declared set.
    assert_refused_on("PROJECT_TOKEN", |node| {
        node.with_engine_only_secrets(["MY_PAT".to_string()])
    });
    // Without it, the name is an ordinary one.
    let (result, looked_up, _repo) = start_wait_with_env("MY_PAT");
    result.unwrap();
    assert!(looked_up.iter().any(|n| n == "MY_PAT"), "{looked_up:?}");
}

/// Repository `app` whose `ship` token is in the secret `APP_SHIP_TOKEN`, as read with a grant of
/// it to workflow `t` of the project layer.
fn app_ship_grants() -> crate::token_policy::TokenGrants {
    let mut app = crate::token_policy_tests::app_repository();
    for token in &mut app.named_tokens {
        if token.name == "ship" {
            token.secret = "APP_SHIP_TOKEN".to_string();
        }
    }
    crate::token_policy::TokenGrants::Read {
        repositories: vec![app],
        grants: vec![crate::token_policy_tests::ship_grant("t", "project", "h1")],
        source: crate::token_policy::GrantSource::VerifiedProjectFile,
    }
}

/// Starts a wait of workflow `t` passing `name` in `with.env`, its node asking for `token`, with
/// `grants` and a profile binding `SHIP_PAT` to `APP_SHIP_TOKEN`; the start's answer.
fn start_wait_with_token_env(
    name: &str,
    token: Option<&str>,
    grants: crate::token_policy::TokenGrants,
) -> Result<(), bongos_workflow_model::Failure> {
    let repo = repo();
    let marker = repo.dir.join("ready");
    fs::write(&marker, "").unwrap();
    let node = WaitNode::new(FakeClock::new(|_| {}), "gh")
        .with_vars(Arc::new(|_| Some("secret-value".to_string())));
    let mut binding = binding(&repo.dir);
    binding.setup.env = vec![
        bongos_workflow_model::EnvEdit::secret(
            "GH_TOKEN".to_string(),
            "WORK_TOKEN".to_string(),
            "work-value".to_string(),
        ),
        bongos_workflow_model::EnvEdit::secret(
            "SHIP_PAT".to_string(),
            "APP_SHIP_TOKEN".to_string(),
            "ship-value".to_string(),
        ),
    ];
    binding.setup.repositories = vec!["app".to_string()];
    binding.setup.gate = Some(crate::token_policy_tests::token_facts("t", "project"));
    binding.setup.token_grants = grants;
    let token = token.map_or(String::new(), |token| format!("token = \"{token}\"\n"));
    let with = wait_with(&marker, &format!(", env = [\"{name}\"]"));
    let definition = parse(&format!(
        r#"
schema = 1
name = "t"
start = "wait"

[nodes.wait]
kind = "program"
use = "wait"
{token}with = {with}
routes = [{{ to = "done" }}]

[ends.done]
kind = "success"
"#
    ))
    .unwrap();
    let state = RunState::default();
    let key = NodeKey::new("wait", 1);
    let result = node
        .start(BuiltinStart {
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
        })
        .map(|_| ());
    if result.is_ok() {
        node.wait_finished(1);
    }
    result
}

#[test]
fn wait_env_refuses_a_token_the_node_did_not_choose() {
    for name in ["APP_SHIP_TOKEN", "SHIP_PAT"] {
        let failure = start_wait_with_token_env(name, None, app_ship_grants()).unwrap_err();
        assert_eq!(
            failure.reason,
            FailureReason::ProgramResultInvalid,
            "{name}"
        );
        assert!(
            failure
                .detail
                .contains("`with.env` cannot pass token ship of app"),
            "{name}: {}",
            failure.detail
        );
    }
    // The node that chose `ship` may pass it.
    start_wait_with_token_env("APP_SHIP_TOKEN", Some("ship"), app_ship_grants()).unwrap();
}

#[test]
fn wait_env_passes_any_token_with_the_setting_off() {
    let off = crate::token_policy::TokenGrants::Off;
    start_wait_with_token_env("APP_SHIP_TOKEN", None, off.clone()).unwrap();
    start_wait_with_token_env("APP_SHIP_TOKEN", Some("ship"), off).unwrap();
}

#[test]
fn wait_env_copies_an_ordinary_name() {
    let (result, looked_up, _repo) = start_wait_with_env("ORDINARY_VAR");
    result.unwrap();
    assert!(
        looked_up.iter().any(|n| n == "ORDINARY_VAR"),
        "{looked_up:?}"
    );
}

#[test]
fn wait_times_out_at_give_up() {
    let repo = repo();
    let marker = repo.dir.join("never");
    let clock = FakeClock::new(|_| {});
    let node = WaitNode::new(clock.clone(), "gh");
    let binding = binding(&repo.dir);
    start(
        &node,
        "wait",
        &wait_with(&marker, ", give_up_minutes = 30"),
        Some(&binding),
    )
    .unwrap();
    let failure = node.wait_finished(1).remove(0).outcome.unwrap_err();
    assert_eq!(failure.reason, FailureReason::WaitTimedOut);
    assert_eq!(failure.detail, "wait timed out");
    assert_eq!(clock.now(), Duration::from_secs(30 * 60));
}

/// A checks key inside a fan-out branch gets the branch's worktree before it starts, as a program
/// or agent key does; a checks key outside a fan and another built-in in a branch get none.
#[test]
fn a_checks_key_in_a_fan_out_branch_gets_its_branch_worktree_before_it_starts() {
    let repo = repo();
    let run_dir = repo.home.parent().unwrap().join("run-dir");
    fs::create_dir_all(&run_dir).unwrap();
    let mut binding = binding(&repo.dir);
    binding.worktree.run_dir = run_dir.clone();
    let definition = parse(
        r#"
schema = 1
name = "shards"
start = "list"

[nodes.list]
kind = "program"
run = "true"
output = { shards = { type = "list", of = "text" } }
routes = [{ fan_out = { over = "shards", to = "suite" } }]

[nodes.suite]
kind = "program"
use = "checks"
routes = [{ to = "gather" }]

[nodes.gather]
kind = "program"
use = "merge"
join = { wait = "all" }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#,
    )
    .unwrap();
    let branch = crate::worktrees::branch_worktree_path(&run_dir, "list", 2);
    let tree = |key: &NodeKey| crate::runtime::checks_branch_tree(&definition, Some(&binding), key);

    tree(&NodeKey::new("suite", 1)).unwrap();
    tree(&NodeKey::new("gather", 1).in_branch("list", 2)).unwrap();
    tree(&NodeKey::new("suite", 1).in_branch("list", 2)).unwrap();
    crate::runtime::checks_branch_tree(&definition, None, &NodeKey::new("suite", 1)).unwrap();

    assert!(branch.is_dir(), "{}", branch.display());
    assert_eq!(fs::read_to_string(branch.join("run.txt")).unwrap(), "run\n");
    let made: Vec<_> = fs::read_dir(branch.parent().unwrap())
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name())
        .collect();
    assert_eq!(made.len(), 1, "{made:?}");
    // Made once: the next start finds it.
    tree(&NodeKey::new("suite", 1).in_branch("list", 2)).unwrap();
}

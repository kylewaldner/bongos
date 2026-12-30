//! Tests of the detached node: a program node of a definition at a commit runs in a worktree cut
//! there, with the item, inputs and upstream results the caller gave, through the program node
//! kind. Each test that spawns a script skips when no Python 3.8+ is on `PATH`. The OS sandbox is
//! replaced by a probe that says it is unavailable, so the tests allow a start without it; every
//! directory is a temp dir.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use bongos_workflow_model::inputs::{Input, InputValue};
use bongos_workflow_model::record::StartedBy;
use bongos_workflow_model::unsandboxed::Mode;
use bongos_workflow_model::{EnvEdit, NodeKey, parse};
use serde_json::json;
use tempfile::TempDir;

use crate::detached::{DetachedNode, DetachedOutcome, run_detached};
use crate::dispatch::{AppRunner, RunnerInputs, RunnerSnapshot};
use crate::dispatch_program::ProgramNodes;
use crate::runner_program::{Clock, Interpreter, ProgramSettings, SandboxProbe};
use crate::runtime::RunFacts;
use crate::token_policy::TokenGrants;
use crate::token_policy_tests::{
    SHIP_VALUE, WORK_VALUE, read_grants, ship_grant, token_edits, token_facts,
};
use crate::worktrees::Git;

const FLOW: &str = r#"
schema = 1
name = "flow"
start = "up"

[nodes.up]
kind = "program"
script = "up.py"
output = { val = { type = "text" } }
routes = [{ to = "check" }]

[nodes.check]
kind = "program"
script = "check.py"
with = { greeting = "hi-{{item}}-{{nodes.up.val}}-{{inputs.topic}}" }
permissions = { commands = ["git"] }
output = { status = { type = "choice", values = ["ready"] } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

/// Writes the rendered `greeting`, commits it, and answers `ready`.
const COMMITTING: &str = "import json, os, subprocess\n\
state = json.load(open(os.environ['BONGOS_STATE']))\n\
open('out.txt', 'w').write(state['settings']['greeting'])\n\
subprocess.run(['git', 'add', 'out.txt'], check=True)\n\
subprocess.run(['git', 'commit', '-q', '-m', 'node output'], check=True)\n\
json.dump({'status': 'ready'}, open(os.environ['BONGOS_RESULT'], 'w'))\n";

const FAILING: &str = "import sys\nsys.exit(3)\n";

struct FakeClock(Mutex<Instant>);

impl Clock for FakeClock {
    fn now(&self) -> Instant {
        *self.0.lock().unwrap()
    }
}

fn git(home: &Path) -> Git {
    Git::new("git")
        .env("HOME", home)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
}

fn run_git(home: &Path, dir: &Path, args: &[&str]) -> String {
    futures::executor::block_on(git(home).run(dir, args)).unwrap()
}

/// What a test runs against: the caller's repository with two commits and an untracked file, the
/// first commit holding the definition's files.
struct Fixture {
    root: TempDir,
    repo: PathBuf,
    first: String,
    snapshot: RunnerSnapshot,
}

impl Fixture {
    fn new(script: &str) -> Option<Self> {
        let root = TempDir::new().unwrap();
        let env = BTreeMap::from([
            (
                "PATH".to_string(),
                std::env::var("PATH").unwrap_or_default(),
            ),
            (
                "HOME".to_string(),
                root.path().to_string_lossy().into_owned(),
            ),
            ("LANG".to_string(), "C.UTF-8".to_string()),
        ]);
        let interpreter = match Interpreter::find(None, &env) {
            Ok(interpreter) => interpreter,
            Err(failure) => {
                eprintln!("skipped: {failure}");
                return None;
            }
        };
        let snapshot = RunnerSnapshot {
            interpreter: Some(Ok(interpreter)),
            base_env: env,
            programs: ProgramSettings {
                unsandboxed: Mode::Allow,
                ..ProgramSettings::default()
            },
            ..RunnerSnapshot::default()
        };
        let repo = root.path().join("repo");
        fs::create_dir_all(repo.join("flow")).unwrap();
        let home = root.path();
        run_git(home, &repo, &["init", "-q", "-b", "main"]);
        fs::write(repo.join("flow/check.py"), script).unwrap();
        fs::write(repo.join("flow/up.py"), "").unwrap();
        fs::write(repo.join("tracked.txt"), "tracked").unwrap();
        run_git(home, &repo, &["add", "."]);
        let commit = |message: &str| {
            run_git(
                home,
                &repo,
                &[
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@example.org",
                    "commit",
                    "-q",
                    "-m",
                    message,
                ],
            );
            run_git(home, &repo, &["rev-parse", "HEAD"])
        };
        let first = commit("first");
        fs::write(repo.join("later.txt"), "later").unwrap();
        run_git(home, &repo, &["add", "later.txt"]);
        commit("second");
        fs::write(repo.join("untracked.txt"), "only on the caller's disk").unwrap();
        Some(Self {
            root,
            repo,
            first,
            snapshot,
        })
    }

    fn request(&self, name: &str) -> DetachedNode {
        let home = self.root.path();
        let identity = |name: &str, value: &str| EnvEdit::Set {
            name: name.to_string(),
            value: value.to_string(),
        };
        DetachedNode {
            git: git(home),
            repository: self.repo.clone(),
            commit: self.first.clone(),
            branch: format!("fan/{name}"),
            work_dir: home.join("work").join(name),
            definition: parse(FLOW).unwrap(),
            definition_dir: PathBuf::from("flow"),
            node: "check".to_string(),
            pass: 1,
            item: Some("apple".to_string()),
            inputs: vec![Input {
                name: "topic".to_string(),
                value: Some(InputValue::Text("login".to_string())),
                source: "literal:login".to_string(),
                missing: false,
            }],
            upstream: BTreeMap::from([(NodeKey::new("up", 1), json!({ "val": "found" }))]),
            env: vec![
                identity("GIT_AUTHOR_NAME", "t"),
                identity("GIT_AUTHOR_EMAIL", "t@example.org"),
                identity("GIT_COMMITTER_NAME", "t"),
                identity("GIT_COMMITTER_EMAIL", "t@example.org"),
            ],
            facts: RunFacts {
                unattended: false,
                started_by: Some(StartedBy::Person),
                test_mode: false,
            },
            gate: None,
            token_grants: TokenGrants::Off,
            resume_session: None,
            deadline: None,
            host: None,
            task: None,
            repo: None,
            base_branch: None,
            frozen: None,
            builtin_frozen: None,
            clock: None,
        }
    }

    fn run(&self, request: DetachedNode) -> DetachedOutcome {
        let probe: SandboxProbe = Arc::new(|_, _| Err("no sandbox (test)".to_string()));
        let mut runner = AppRunner::new(RunnerInputs::new(self.snapshot.clone()));
        runner
            .kinds_mut()
            .set_program(Box::new(ProgramNodes::with_clock_and_probe(
                Arc::new(FakeClock(Mutex::new(Instant::now()))),
                probe,
            )));
        run_detached(&mut runner, request)
    }
}

fn finished(outcome: DetachedOutcome) -> crate::detached::DetachedFinish {
    match outcome {
        DetachedOutcome::Finished(finish) => finish,
        other => panic!("expected a finish, got {other:?}"),
    }
}

#[test]
fn detached_node_renders_item_and_upstream_and_commits_on_its_branch() {
    let Some(fixture) = Fixture::new(COMMITTING) else {
        return;
    };
    let finish = finished(fixture.run(fixture.request("commits")));
    assert_eq!(finish.failure, None);
    assert_eq!(finish.result, Some(json!({ "status": "ready" })));
    let tip = finish.branch_tip.expect("the branch has a tip");
    assert_ne!(tip, fixture.first, "the node's commit moved the branch");
    let home = fixture.root.path();
    let parent = run_git(home, &fixture.repo, &["rev-parse", &format!("{tip}^")]);
    assert_eq!(parent, fixture.first);
    let written = run_git(home, &fixture.repo, &["show", &format!("{tip}:out.txt")]);
    assert_eq!(written, "hi-apple-found-login");
    let contains = run_git(
        home,
        &fixture.repo,
        &["branch", "--contains", &tip, "--list", "fan/commits"],
    );
    assert!(contains.contains("fan/commits"), "{contains}");
}

#[test]
fn detached_node_that_fails_returns_its_failure() {
    let Some(fixture) = Fixture::new(FAILING) else {
        return;
    };
    let finish = finished(fixture.run(fixture.request("fails")));
    assert_eq!(finish.result, None);
    let failure = finish.failure.expect("the node failed");
    assert_eq!(failure.node, Some(NodeKey::new("check", 1)));
    assert_eq!(finish.branch_tip.as_deref(), Some(fixture.first.as_str()));
}

#[test]
fn detached_node_reading_an_absent_upstream_result_is_unavailable() {
    let Some(fixture) = Fixture::new(COMMITTING) else {
        return;
    };
    let mut request = fixture.request("absent");
    request.upstream.clear();
    match fixture.run(request) {
        DetachedOutcome::Unavailable { reason } => {
            assert!(reason.contains("nodes.up.val"), "{reason}");
        }
        other => panic!("expected unavailable, got {other:?}"),
    }
    // Nothing was left behind: no branch was made.
    let branches = run_git(
        fixture.root.path(),
        &fixture.repo,
        &["branch", "--list", "fan/absent"],
    );
    assert_eq!(branches, "");
}

#[test]
fn detached_node_that_needs_a_pool_or_resumes_a_session_is_unavailable() {
    let Some(fixture) = Fixture::new(COMMITTING) else {
        return;
    };
    let mut request = fixture.request("resumes");
    request.resume_session = Some("session-1".to_string());
    assert!(matches!(
        fixture.run(request),
        DetachedOutcome::Unavailable { .. }
    ));
    let mut request = fixture.request("refused");
    request.env.push(EnvEdit::Refused {
        name: "TOKEN".to_string(),
        secret: "project-token".to_string(),
    });
    assert!(matches!(
        fixture.run(request),
        DetachedOutcome::Unavailable { .. }
    ));
}

#[test]
fn detached_worktree_holds_only_the_given_commit() {
    let Some(fixture) = Fixture::new(FAILING) else {
        return;
    };
    let finish = finished(fixture.run(fixture.request("only")));
    let tree = &finish.worktree;
    assert_eq!(
        fs::read_to_string(tree.join("tracked.txt")).unwrap(),
        "tracked"
    );
    assert!(!tree.join("untracked.txt").exists(), "uncommitted file");
    assert!(!tree.join("later.txt").exists(), "a later commit's file");
    assert!(fixture.repo.join("untracked.txt").exists());
}

fn assert_nothing_left(fixture: &Fixture, name: &str) {
    let home = fixture.root.path();
    let branches = run_git(
        home,
        &fixture.repo,
        &["branch", "--list", &format!("fan/{name}")],
    );
    assert_eq!(branches, "");
    let trees = run_git(home, &fixture.repo, &["worktree", "list"]);
    assert_eq!(trees.lines().count(), 1, "{trees}");
}

#[test]
fn detached_item_holding_braces_is_unavailable_for_a_program_with() {
    let Some(fixture) = Fixture::new(COMMITTING) else {
        return;
    };
    let mut request = fixture.request("braces_with");
    request.item = Some("{{inputs.x}}".to_string());
    match fixture.run(request) {
        DetachedOutcome::Unavailable { reason } => assert!(reason.contains("{{"), "{reason}"),
        other => panic!("expected unavailable, got {other:?}"),
    }
    assert_nothing_left(&fixture, "braces_with");
}

const AGENT_FLOW: &str = r#"
schema = 1
name = "flow"
start = "check"

[nodes.check]
kind = "agent"
prompt = "ask.md"
output = { status = { type = "choice", values = ["ready"] } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

#[test]
fn detached_item_holding_braces_is_unavailable_for_an_agent_prompt() {
    let Some(fixture) = Fixture::new(COMMITTING) else {
        return;
    };
    let home = fixture.root.path();
    fs::write(fixture.repo.join("flow/ask.md"), "Look at {{item}}.").unwrap();
    run_git(home, &fixture.repo, &["add", "flow/ask.md"]);
    run_git(
        home,
        &fixture.repo,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.org",
            "commit",
            "-q",
            "-m",
            "prompt",
        ],
    );
    let mut request = fixture.request("braces_prompt");
    request.commit = run_git(home, &fixture.repo, &["rev-parse", "HEAD"]);
    request.definition = parse(AGENT_FLOW).unwrap();
    request.item = Some("${{ secrets.x }}".to_string());
    match fixture.run(request) {
        DetachedOutcome::Unavailable { reason } => assert!(reason.contains("{{"), "{reason}"),
        other => panic!("expected unavailable, got {other:?}"),
    }
    assert_nothing_left(&fixture, "braces_prompt");
}

#[test]
fn detached_node_that_outlives_its_deadline_fails_with_the_time_cap() {
    let Some(fixture) = Fixture::new(COMMITTING) else {
        return;
    };
    let mut request = fixture.request("deadline");
    request.deadline = Some(std::time::Duration::ZERO);
    let finish = finished(fixture.run(request));
    let failure = finish.failure.expect("the deadline failed the node");
    assert_eq!(
        failure.reason,
        bongos_workflow_model::FailureReason::TimeCapHit
    );
}

// A materialized project layer's files are read-only: the prompt rendered into the attempt's copy
// replaces the copy, so the node is not refused for its worktree.
#[test]
fn detached_agent_prompt_from_a_read_only_layer_is_rendered() {
    use std::os::unix::fs::PermissionsExt as _;
    let Some(fixture) = Fixture::new(COMMITTING) else {
        return;
    };
    let layer = fixture.root.path().join("layer");
    fs::create_dir_all(&layer).unwrap();
    let prompt = layer.join("ask.md");
    fs::write(&prompt, "Look at {{item}}.").unwrap();
    fs::set_permissions(&prompt, fs::Permissions::from_mode(0o444)).unwrap();
    let mut request = fixture.request("read_only");
    request.definition = parse(AGENT_FLOW).unwrap();
    request.definition_dir = layer;
    let work_dir = request.work_dir.clone();
    let outcome = fixture.run(request);
    if let DetachedOutcome::Finished(finish) = &outcome {
        assert_ne!(
            finish.failure.as_ref().map(|failure| failure.reason),
            Some(bongos_workflow_model::FailureReason::WorktreeUnavailable),
            "{outcome:?}"
        );
    }
    let copied = crate::lifecycle::definition_copy_dir(&work_dir.join("attempt"), 0).join("ask.md");
    assert_eq!(fs::read_to_string(copied).unwrap(), "Look at apple.");
}

/// A clock that moves only when the node is waited on: each pause advances it by the pause. Only
/// for tests that never wait on a real child, which would race it.
struct PausingClock(Mutex<Instant>);

impl crate::detached::DetachedClock for PausingClock {
    fn now(&self) -> Instant {
        *self.0.lock().unwrap()
    }

    fn pause(&self, pause: std::time::Duration) {
        *self.0.lock().unwrap() += pause;
        std::thread::yield_now();
    }
}

fn pausing_clock() -> Arc<dyn crate::detached::DetachedClock> {
    Arc::new(PausingClock(Mutex::new(Instant::now())))
}

const USE_FLOW: &str = r#"
schema = 1
name = "flow"
start = "shard"

[nodes.shard]
kind = "program"
use = "shard_check"
with = { target = "{{item}}" }
max_minutes = 150
output = { status = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

/// A host that serves the programs it was given and records the jobs it ran.
struct FakeHost {
    serves: Vec<String>,
    jobs: Mutex<Vec<(String, crate::builtin_nodes::DetachedBuiltinJob)>>,
}

impl FakeHost {
    fn serving(programs: &[&str]) -> Arc<Self> {
        Arc::new(Self {
            serves: programs.iter().map(|program| program.to_string()).collect(),
            jobs: Mutex::new(Vec::new()),
        })
    }
}

impl crate::detached::DetachedHost for FakeHost {
    fn serves(&self, program: &str) -> bool {
        self.serves.iter().any(|served| served == program)
    }

    fn run(
        &self,
        program: &str,
        job: crate::builtin_nodes::DetachedBuiltinJob,
    ) -> crate::builtin_nodes::DetachedBuiltinOutcome {
        self.jobs.lock().unwrap().push((program.to_string(), job));
        crate::builtin_nodes::DetachedBuiltinOutcome {
            result: Some(json!({ "status": "green" })),
            failure: None,
            bundle: Some("bundle-of-shard".to_string()),
        }
    }
}

fn frozen_branch() -> bongos_workflow_model::state_doc::FrozenBranch {
    bongos_workflow_model::state_doc::FrozenBranch {
        run: "run-7".to_string(),
        workflow: "flow".to_string(),
        task_id: "task-9".to_string(),
        branch: "task/feature".to_string(),
        run_branch: "run/feature".to_string(),
        label: "branch 3 of 'shard'".to_string(),
        results: BTreeMap::from([("up".to_string(), json!({ "val": "frozen" }))]),
    }
}

fn use_request(fixture: &Fixture, name: &str) -> DetachedNode {
    let mut request = fixture.request(name);
    request.definition = parse(USE_FLOW).unwrap();
    request.node = "shard".to_string();
    request.upstream.clear();
    request.clock = Some(pausing_clock());
    request
}

#[test]
fn detached_builtin_runs_through_the_host_in_the_linked_worktree() {
    let Some(fixture) = Fixture::new(FAILING) else {
        return;
    };
    let host = FakeHost::serving(&["shard_check"]);
    let mut request = use_request(&fixture, "host");
    request.host = Some(host.clone());
    request.task = Some("task-9".to_string());
    request.repo = Some("owner/name".to_string());
    request.base_branch = Some("main".to_string());
    request.frozen = Some(frozen_branch());
    request.builtin_frozen = Some("frozen-by-builtin".to_string());
    let work_dir = request.work_dir.clone();
    let finish = finished(fixture.run(request));

    assert_eq!(finish.failure, None);
    assert_eq!(finish.result, Some(json!({ "status": "green" })));
    assert_eq!(finish.bundle.as_deref(), Some("bundle-of-shard"));
    let jobs = host.jobs.lock().unwrap();
    assert_eq!(jobs.len(), 1);
    let (program, job) = &jobs[0];
    assert_eq!(program, "shard_check");
    assert_eq!(job.tree, work_dir.join("tree"));
    assert_ne!(job.tree, work_dir);
    assert_eq!(
        fs::read_to_string(job.tree.join("tracked.txt")).unwrap(),
        "tracked",
        "the tree is the worktree cut at the commit"
    );
    assert_eq!(job.label, "branch 3 of 'shard'");
    assert_eq!(job.item.as_deref(), Some("apple"));
    assert_eq!(
        job.with.get("target").and_then(|value| value.as_str()),
        Some("apple")
    );
    assert_eq!(job.task.as_deref(), Some("task-9"));
    assert_eq!(job.repo.as_deref(), Some("owner/name"));
    assert_eq!(job.base_branch.as_deref(), Some("main"));
    assert_eq!(job.frozen.as_deref(), Some("frozen-by-builtin"));
    assert_eq!(job.code_repository, fixture.repo);
    assert_eq!(job.deadline, std::time::Duration::from_secs(152 * 60));
}

#[test]
fn a_detached_builtin_job_carries_the_run_of_its_request() {
    let Some(fixture) = Fixture::new(FAILING) else {
        return;
    };
    let host = FakeHost::serving(&["shard_check"]);
    let mut named = use_request(&fixture, "run_named");
    named.host = Some(host.clone());
    named.frozen = Some(frozen_branch());
    finished(fixture.run(named));
    let mut unnamed = use_request(&fixture, "run_unnamed");
    unnamed.host = Some(host.clone());
    finished(fixture.run(unnamed));

    let jobs = host.jobs.lock().unwrap();
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0].1.run.as_deref(), Some("run-7"));
    assert_eq!(jobs[1].1.run, None);
}

#[test]
fn detached_builtin_without_a_registration_or_a_host_is_unavailable() {
    let Some(fixture) = Fixture::new(FAILING) else {
        return;
    };
    let mut request = use_request(&fixture, "unregistered");
    request.host = Some(FakeHost::serving(&["other"]));
    match fixture.run(request) {
        DetachedOutcome::Unavailable { reason } => {
            assert!(reason.contains("shard_check"), "{reason}");
        }
        other => panic!("expected unavailable, got {other:?}"),
    }
    assert_nothing_left(&fixture, "unregistered");

    let request = use_request(&fixture, "hostless");
    assert!(matches!(
        fixture.run(request),
        DetachedOutcome::Unavailable { .. }
    ));
    assert_nothing_left(&fixture, "hostless");
}

#[test]
fn detached_deadline_is_the_nodes_own_cap_and_a_grace() {
    let definition = parse(USE_FLOW).unwrap();
    let node = definition.node("shard").unwrap();
    assert_eq!(
        crate::detached::deadline_for(node, None),
        std::time::Duration::from_secs(152 * 60)
    );
    assert_eq!(
        crate::detached::deadline_for(node, Some(std::time::Duration::from_secs(5))),
        std::time::Duration::from_secs(152 * 60),
        "the node's own cap fires first"
    );
    let plain = parse(FLOW).unwrap();
    let check = plain.node("check").unwrap();
    assert_eq!(
        crate::detached::deadline_for(check, None),
        crate::detached::DEFAULT_DEADLINE
    );
    assert_eq!(
        crate::detached::deadline_for(check, Some(std::time::Duration::from_secs(5))),
        std::time::Duration::from_secs(5)
    );
}

/// Writes the run and results of its state document to `doc.json` in its tree.
const DUMPING: &str = "import json, os\n\
state = json.load(open(os.environ['BONGOS_STATE']))\n\
open('doc.json', 'w').write(json.dumps({'run': state['run'], 'results': state['results']}))\n\
json.dump({'status': 'ready'}, open(os.environ['BONGOS_RESULT'], 'w'))\n";

#[test]
fn detached_program_branch_reads_its_frozen_document() {
    let Some(fixture) = Fixture::new(DUMPING) else {
        return;
    };
    let mut request = fixture.request("frozen_doc");
    request.frozen = Some(frozen_branch());
    // A real child is waited on, so the system clock: a virtual one would race it to the deadline.
    request.clock = None;
    let finish = finished(fixture.run(request));
    assert_eq!(finish.failure, None, "{finish:?}");
    let doc: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(finish.worktree.join("doc.json")).unwrap())
            .unwrap();
    assert_eq!(doc["run"]["id"], json!("run-7"));
    assert_eq!(doc["run"]["task_id"], json!("task-9"));
    assert_eq!(doc["run"]["branch"], json!("task/feature"));
    assert_eq!(doc["run"]["run_branch"], json!("run/feature"));
    assert_eq!(doc["results"]["up"], json!({ "val": "frozen" }));
    assert_ne!(doc["run"]["id"], json!("detached"));
    assert_ne!(doc["run"]["task_id"], json!("detached"));
}

/// Writes the node's environment to `env.json` in its tree and answers `ready`.
const ENV_DUMPING: &str = "import json, os\n\
open('env.json', 'w').write(json.dumps(dict(os.environ)))\n\
json.dump({'status': 'ready'}, open(os.environ['BONGOS_RESULT'], 'w'))\n";

/// [`FLOW`] with `token = "ship"` on its `check` node.
fn flow_asking_for_ship() -> bongos_workflow_model::Definition {
    let text = FLOW.replace(
        "script = \"check.py\"\n",
        "script = \"check.py\"\ntoken = \"ship\"\n",
    );
    parse(&text).unwrap()
}

/// The environment the program node of `request` ran with.
fn env_seen(fixture: &Fixture, mut request: DetachedNode) -> BTreeMap<String, String> {
    // A real child is waited on, so the system clock.
    request.clock = None;
    let finish = finished(fixture.run(request));
    assert_eq!(finish.failure, None, "{finish:?}");
    serde_json::from_str(&fs::read_to_string(finish.worktree.join("env.json")).unwrap()).unwrap()
}

#[test]
fn detached_program_node_holding_work_sees_only_work() {
    let Some(fixture) = Fixture::new(ENV_DUMPING) else {
        return;
    };
    let mut request = fixture.request("holds_work");
    request.env.extend(token_edits());
    request.gate = Some(token_facts("flow", "project"));
    request.token_grants = read_grants(Vec::new());
    let env = env_seen(&fixture, request);
    assert_eq!(env.get("GH_TOKEN").map(String::as_str), Some(WORK_VALUE));
    assert!(!env.contains_key("SHIP_PAT"), "{env:?}");
    assert!(env.values().all(|value| !value.contains(SHIP_VALUE)));
}

#[test]
fn detached_program_node_with_no_facts_holds_only_the_default() {
    let Some(fixture) = Fixture::new(ENV_DUMPING) else {
        return;
    };
    // The grant would give `ship` to a run whose facts match, but the caller has none.
    let grants = read_grants(vec![ship_grant("flow", "project", "h1")]);
    let mut request = fixture.request("no_facts");
    request.env.extend(token_edits());
    request.token_grants = grants.clone();
    let env = env_seen(&fixture, request);
    assert_eq!(env.get("GH_TOKEN").map(String::as_str), Some(WORK_VALUE));
    assert!(env.values().all(|value| !value.contains(SHIP_VALUE)));

    // A node asking for `ship` fails before anything starts.
    let mut request = fixture.request("no_facts_ship");
    request.definition = flow_asking_for_ship();
    request.env.extend(token_edits());
    request.token_grants = grants;
    let finish = finished(fixture.run(request));
    let failure = finish.failure.expect("the node is refused");
    assert_eq!(
        failure.reason,
        bongos_workflow_model::FailureReason::TokenNotHeld
    );
    assert!(failure.detail.contains("ship"), "{failure:?}");
    assert_eq!(finish.result, None);
    // Nothing started: no branch or worktree was made for it.
    let home = fixture.root.path();
    let branches = run_git(
        home,
        &fixture.repo,
        &["branch", "--list", "fan/no_facts_ship"],
    );
    assert_eq!(branches, "");
    let trees = run_git(home, &fixture.repo, &["worktree", "list"]);
    assert!(!trees.contains("no_facts_ship"), "{trees}");
}

#[test]
fn detached_program_node_with_the_setting_off_keeps_every_token() {
    let Some(fixture) = Fixture::new(ENV_DUMPING) else {
        return;
    };
    let mut request = fixture.request("setting_off");
    request.env.extend(token_edits());
    request.gate = Some(token_facts("flow", "project"));
    let env = env_seen(&fixture, request);
    assert_eq!(env.get("GH_TOKEN").map(String::as_str), Some(WORK_VALUE));
    assert_eq!(env.get("SHIP_PAT").map(String::as_str), Some(SHIP_VALUE));
}

/// The secrets of the edits a detached built-in job got, by variable.
fn job_secrets(job: &crate::builtin_nodes::DetachedBuiltinJob) -> Vec<(String, String)> {
    job.env
        .iter()
        .filter_map(|edit| match edit {
            EnvEdit::SetSecret { name, secret, .. } => Some((name.clone(), secret.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn detached_builtin_job_env_holds_one_token() {
    let Some(fixture) = Fixture::new(FAILING) else {
        return;
    };
    let host = FakeHost::serving(&["shard_check"]);
    let grants = read_grants(vec![ship_grant("flow", "project", "h1")]);

    let mut holds_work = use_request(&fixture, "job_work");
    holds_work.host = Some(host.clone());
    holds_work.env.extend(token_edits());
    holds_work.gate = Some(token_facts("flow", "project"));
    holds_work.token_grants = grants.clone();
    finished(fixture.run(holds_work));

    let mut holds_ship = use_request(&fixture, "job_ship");
    holds_ship.definition = parse(&USE_FLOW.replace(
        "use = \"shard_check\"\n",
        "use = \"shard_check\"\ntoken = \"ship\"\n",
    ))
    .unwrap();
    holds_ship.host = Some(host.clone());
    holds_ship.env.extend(token_edits());
    holds_ship.gate = Some(token_facts("flow", "project"));
    holds_ship.token_grants = grants.clone();
    finished(fixture.run(holds_ship));

    let mut no_facts = use_request(&fixture, "job_no_facts");
    no_facts.host = Some(host.clone());
    no_facts.env.extend(token_edits());
    no_facts.token_grants = grants;
    finished(fixture.run(no_facts));

    let jobs = host.jobs.lock().unwrap();
    assert_eq!(jobs.len(), 3);
    let gh_token = |secret: &str| vec![("GH_TOKEN".to_string(), secret.to_string())];
    assert_eq!(job_secrets(&jobs[0].1), gh_token("WORK_TOKEN"));
    assert_eq!(job_secrets(&jobs[1].1), gh_token("SHIP_TOKEN"));
    assert_eq!(job_secrets(&jobs[2].1), gh_token("WORK_TOKEN"));
    let seen: BTreeMap<String, String> = jobs[0].1.process_env(Vec::new()).into_iter().collect();
    assert_eq!(seen.get("GH_TOKEN").map(String::as_str), Some(WORK_VALUE));
    assert!(seen.values().all(|value| !value.contains(SHIP_VALUE)));
    let seen: BTreeMap<String, String> = jobs[1].1.process_env(Vec::new()).into_iter().collect();
    assert_eq!(seen.get("GH_TOKEN").map(String::as_str), Some(SHIP_VALUE));
    assert!(seen.values().all(|value| !value.contains(WORK_VALUE)));
}

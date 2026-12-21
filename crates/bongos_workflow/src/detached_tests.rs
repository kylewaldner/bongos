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
            resume_session: None,
            deadline: None,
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
    request.definition_dir = layer.clone();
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

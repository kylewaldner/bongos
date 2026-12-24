//! Test mode in the runtime: a test-mode run refuses its merge, its wait on the forge and an
//! agent's `git push` under the test-mode policy rules and records each refusal, with no merge, no
//! `gh` call and no push (a fake `gh` and a bare remote prove it); a `command` wait runs unless a
//! test-mode rule refuses it; graph edits are refused; a program's network denial is recorded and
//! still fails it; a test run consents to nothing; scripted agent nodes hold no session while live
//! ones count toward the cap; a person's test run waits under the run cap while a heal's does not. Runs use the scripted runner; git runs isolated from the real
//! configuration, in fresh temporary directories.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use bongos_unattended_model::enforcement::{PolicyFiles, Proof, Tally};
use bongos_unattended_model::hook;
use bongos_unattended_model::policy::{Mode, PolicyFile};
use bongos_workflow_model::record::{EndState, StartedBy};
use bongos_workflow_model::unsandboxed::{self, Permit};
use bongos_workflow_model::{Event, FailureReason, Limits, NodeKey, RunState, parse};
use gpui::TestAppContext;
use serde_json::json;
use tempfile::TempDir;

use crate::builtin_nodes::BuiltinNodes;
use crate::builtin_run::{MergeNode, SystemClock, WaitNode};
use crate::dispatch_program::{confine_for_test_mode, program_permit};
use crate::runtime::fake::FakeRunner;
use crate::runtime::test_mode::{command_refusal, network_denial};
use crate::runtime::{RunFacts, RunSpec, Runtime};
use crate::tool_policy::{ExtraPolicyRules, PolicyRun, TestModeRules};
use crate::worktrees::Git;

/// The test-mode rules in the shape the shipped file has: no push, no pull request created or
/// merged, no release, no `gh api` call that writes.
pub(crate) const TEST_RULES: &str = r#"
[[rules]]
id = "test-no-git-push"
match = { command = ["git"], args_regex = "(^| )push( |$)" }
action = "refuse"
message = "a test run pushes nothing"

[[rules]]
id = "test-no-pr-create"
match = { command = ["gh"], args_regex = "^pr create( |$)" }
action = "refuse"
message = "a test run opens no pull request"

[[rules]]
id = "test-no-pr-merge"
match = { command = ["gh"], args_regex = "^pr merge( |$)" }
action = "refuse"
message = "a test run merges no pull request"

[[rules]]
id = "test-no-release"
match = { command = ["gh"], args_regex = "^release( |$)" }
action = "refuse"
message = "a test run makes no release"

[[rules]]
id = "test-no-api-write"
match = { command = ["gh"], args_regex = "^api .*(-X ?|--method[ =])(POST|PUT|PATCH|DELETE|post|put|patch|delete)|^api .*(-f|-F|--field|--raw-field|--input)( |=)" }
action = "refuse"
message = "a test run writes nothing through the GitHub API"
"#;

const RUN: &str = "01890a5d-ac96-774b-bcce-b302000000a1";

const PUSHED: &str = r#"
schema = 1
name = "pushed"
start = "pusher"

[nodes.pusher]
kind = "agent"
prompt = "p"
retries = 0
output = { summary = { type = "text" } }
routes = [{ to = "merge" }]

[nodes.merge]
kind = "program"
use = "merge"
retries = 0
output = { result = { type = "choice", values = ["merged"] } }
routes = [{ to = "wait" }]

[nodes.wait]
kind = "program"
use = "wait"
retries = 0
with = { condition = "pr_merged", pr = "https://github.com/acme/app/pull/7" }
output = { result = { type = "choice", values = ["satisfied", "waiting"] } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

const SINGLE: &str = r#"
schema = 1
name = "single"
start = "work"

[nodes.work]
kind = "agent"
prompt = "p"
retries = 0
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

/// Runs git in `dir` with no system or global configuration.
#[allow(clippy::disallowed_methods)]
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn temp() -> TempDir {
    let base = std::env::var_os("TMPDIR")
        .map(PathBuf::from)
        .filter(|path| path != Path::new("/tmp"));
    match base {
        Some(base) => TempDir::new_in(base).unwrap(),
        None => TempDir::new().unwrap(),
    }
}

fn add(runtime: &mut Runtime<FakeRunner>, dir: &Path, id: &str, text: &str) {
    runtime
        .add(RunSpec {
            id: id.to_string(),
            definition: parse(text).unwrap(),
            attempt_dir: dir.join(id),
            loop_bound: 5,
        })
        .unwrap();
}

fn settle(runtime: &mut Runtime<FakeRunner>) {
    for _ in 0..20 {
        runtime.tick();
    }
}

fn refused(state: &RunState) -> Vec<String> {
    state
        .test_mode_refusals
        .iter()
        .map(|refusal| refusal.what.clone())
        .collect()
}

fn policy_run(test_mode: bool) -> PolicyRun {
    PolicyRun {
        id: RUN.to_string(),
        started_by: Some(StartedBy::Person),
        working_copy: None,
        test_mode,
    }
}

#[gpui::test]
fn a_test_run_records_its_merge_wait_and_push_refusals_and_merges_calls_and_pushes_nothing(
    cx: &mut TestAppContext,
) {
    let temp = temp();
    let root = temp.path();
    // A work repository whose `origin` is a bare remote with nothing in it.
    let remote = root.join("remote.git");
    fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "-q", "--bare"]);
    let work = root.join("work");
    fs::create_dir_all(&work).unwrap();
    git(&work, &["init", "-q", "-b", "main"]);
    fs::write(work.join("README"), "hello\n").unwrap();
    git(&work, &["add", "README"]);
    git(&work, &["commit", "-q", "-m", "start"]);
    git(
        &work,
        &["remote", "add", "origin", &remote.to_string_lossy()],
    );
    // A `gh` that records every call.
    let calls = root.join("gh-calls");
    let gh = root.join("gh");
    fs::write(
        &gh,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\necho '{{\"state\":\"MERGED\"}}'\n",
            calls.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
    }

    // The test-mode rules, set as the shipped file sets them, reach the agent step of a test run
    // in enforce mode, and nothing of any other run.
    cx.update(|cx| TestModeRules::set(TEST_RULES, cx).unwrap());
    let rules = cx.update(|cx| TestModeRules::rules(cx));
    assert_eq!(rules.len(), 5);
    let nodes = ["pusher".to_string()];
    let extra = cx.update(|cx| ExtraPolicyRules::of_run(&policy_run(true), &nodes, cx));
    assert_eq!(extra.forced_mode, Some(Mode::Enforce));
    assert_eq!(extra.nodes["pusher"], rules);
    let other = cx.update(|cx| ExtraPolicyRules::of_run(&policy_run(false), &nodes, cx));
    assert_eq!(other.forced_mode, None);
    assert!(other.nodes.is_empty());

    // The agent's `git push`, through the policy hook its try runs under: it runs only if the
    // hook lets it.
    let try_dir = root.join("try");
    fs::create_dir_all(&try_dir).unwrap();
    let file = PolicyFile {
        mode: Mode::Enforce,
        rules: extra.nodes["pusher"].clone(),
        ..PolicyFile::default()
    };
    let policy = PolicyFiles::location(&try_dir);
    fs::write(&policy, serde_json::to_string(&file).unwrap()).unwrap();
    let push = "git push origin HEAD:refs/heads/main";
    let input = json!({
        "session_id": "sess-1",
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": push },
        "tool_use_id": "toolu_1",
        "cwd": work,
    })
    .to_string();
    let at = chrono::DateTime::parse_from_rfc3339("2026-06-01T10:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    hook::run(&policy, &input, at);
    let lines = hook::read_log(&PolicyFiles::log(&try_dir));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].decision, "refuse");
    assert_eq!(lines[0].rule.as_deref(), Some("test-no-git-push"));
    if lines[0].decision == "allow" {
        git(&work, &["push", "-q", "origin", "HEAD:refs/heads/main"]);
    }

    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    runner.script("pusher", json!({ "summary": "tried to push" }));
    runner.policy_proofs.insert(
        ("pusher".to_string(), 1),
        Proof {
            mode: Mode::Enforce,
            tally: Tally::of(&lines),
            unpaired: Vec::new(),
            file_problem: None,
        },
    );
    let mut runtime = Runtime::new(Limits::default(), runner);
    let builtins = BuiltinNodes::default();
    builtins.insert("merge", Arc::new(MergeNode::new(Git::new("git"))));
    builtins.insert(
        "wait",
        Arc::new(WaitNode::new(Arc::new(SystemClock::new()), &gh)),
    );
    runtime.set_builtins(builtins);
    runtime.set_test_mode_rules(rules);
    add(&mut runtime, root, RUN, PUSHED);
    runtime.set_test_mode(RUN, true);
    assert!(runtime.is_test_mode(RUN));
    settle(&mut runtime);

    let state = runtime.state(RUN).unwrap();
    assert_eq!(
        state.ended.as_ref().map(|end| end.0),
        Some(EndState::Succeeded),
        "{:?}",
        state.ended
    );
    assert_eq!(
        refused(&state),
        vec!["test-no-git-push", "merge", "wait:pr_merged"]
    );
    let merge = state.last_finish(&NodeKey::new("merge", 1)).unwrap();
    assert_eq!(
        merge.result,
        Some(json!({ "result": "merged", "bongos_test_mode": true }))
    );
    let wait = state.last_finish(&NodeKey::new("wait", 1)).unwrap();
    assert_eq!(
        wait.result,
        Some(json!({ "result": "satisfied", "bongos_test_mode": true }))
    );
    // Nothing left the machine: no `gh` call, nothing pushed, and only the agent went to the
    // runner.
    assert!(!calls.exists(), "gh was called");
    assert_eq!(git(&remote, &["for-each-ref"]), "");
    assert_eq!(
        runtime.runner().started,
        vec![(RUN.to_string(), NodeKey::new("pusher", 1))]
    );
    // The refusals are in the log: a reload replays them.
    let events = runtime.events(RUN).unwrap().to_vec();
    assert_eq!(
        bongos_workflow_model::replay(&events).test_mode_refusals,
        state.test_mode_refusals
    );
}

const PUBLISHED: &str = r#"
schema = 1
name = "published"
start = "publish"

[nodes.publish]
kind = "program"
use = "publish"
retries = 0
output = { pr = { type = "text", outcome = "pr" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

#[test]
fn a_test_run_records_its_publish_refusal_and_pushes_and_opens_nothing() {
    let forge = bongos_forge::FakeForge::new();
    let mut runtime = Runtime::new(Limits::default(), FakeRunner::new());
    let builtins = BuiltinNodes::default();
    builtins.insert(
        "publish",
        Arc::new(crate::builtin_publish::PublishNode::new(forge.clone())),
    );
    runtime.set_builtins(builtins);
    let temp = temp();
    add(&mut runtime, temp.path(), RUN, PUBLISHED);
    runtime.set_test_mode(RUN, true);
    settle(&mut runtime);
    let state = runtime.state(RUN).unwrap();
    assert_eq!(
        state.ended.as_ref().map(|end| end.0),
        Some(EndState::Succeeded),
        "{:?}",
        state.ended
    );
    assert_eq!(refused(&state), vec!["publish"]);
    let publish = state.last_finish(&NodeKey::new("publish", 1)).unwrap();
    let result = publish.result.as_ref().unwrap();
    assert_eq!(result["bongos_test_mode"], json!(true));
    assert!(result["pr"].as_str().is_some_and(|pr| !pr.is_empty()));
    assert!(forge.calls().is_empty(), "{:?}", forge.calls());
}

#[test]
fn the_test_mode_rules_refuse_what_leaves_the_machine_and_let_the_rest_run() {
    let rules = TestModeRules::parse(TEST_RULES).unwrap();
    assert!(
        rules
            .iter()
            .all(|rule| rule.source == TestModeRules::SOURCE)
    );
    for (command, rule) in [
        ("git push origin main", "test-no-git-push"),
        ("git -C repo push", "test-no-git-push"),
        ("gh pr create --fill", "test-no-pr-create"),
        ("gh pr merge 7 --squash", "test-no-pr-merge"),
        ("gh release create v1", "test-no-release"),
        ("gh api -X POST repos/a/b/issues", "test-no-api-write"),
        ("gh api repos/a/b/issues -f title=x", "test-no-api-write"),
    ] {
        assert_eq!(
            command_refusal(&rules, command).map(|(id, _)| id),
            Some(rule.to_string()),
            "{command}"
        );
    }
    for command in [
        "git status",
        "git commit -m x",
        "gh pr view 7",
        "gh api repos/a/b",
        "gh api -X GET repos/a/b",
        "cargo test",
    ] {
        assert_eq!(command_refusal(&rules, command), None, "{command}");
    }
}

const COMMAND_WAITS: &str = r#"
schema = 1
name = "command-waits"
start = "pushes"

[nodes.pushes]
kind = "program"
use = "wait"
retries = 0
with = { condition = "command", command = ["git", "push", "origin", "main"] }
output = { result = { type = "choice", values = ["satisfied", "waiting"] } }
routes = [{ to = "checks" }]

[nodes.checks]
kind = "program"
use = "wait"
retries = 0
with = { condition = "command", command = ["true"] }
output = { result = { type = "choice", values = ["satisfied", "waiting"] } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

#[test]
fn a_command_wait_of_a_test_run_runs_unless_a_test_mode_rule_refuses_it() {
    let temp = temp();
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    runner.script("checks", json!({ "result": "satisfied" }));
    let mut runtime = Runtime::new(Limits::default(), runner);
    runtime.set_test_mode_rules(TestModeRules::parse(TEST_RULES).unwrap());
    add(&mut runtime, temp.path(), RUN, COMMAND_WAITS);
    runtime.set_test_mode(RUN, true);
    settle(&mut runtime);

    let state = runtime.state(RUN).unwrap();
    assert_eq!(
        state.ended.as_ref().map(|end| end.0),
        Some(EndState::Succeeded),
        "{:?}",
        state.ended
    );
    assert_eq!(refused(&state), vec!["test-no-git-push"]);
    assert!(
        state.test_mode_refusals[0]
            .detail
            .contains("git push origin main")
    );
    // The refused one never ran; the one no rule refuses went to be run.
    assert_eq!(
        runtime.runner().started,
        vec![(RUN.to_string(), NodeKey::new("checks", 1))]
    );
}

#[test]
fn a_command_wait_of_a_test_run_with_no_test_mode_rules_is_recorded_and_not_run() {
    let temp = temp();
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    runner.script("checks", json!({ "result": "satisfied" }));
    let mut runtime = Runtime::new(Limits::default(), runner);
    assert!(runtime.test_mode_rules().is_empty());
    add(&mut runtime, temp.path(), RUN, COMMAND_WAITS);
    runtime.set_test_mode(RUN, true);
    settle(&mut runtime);

    let state = runtime.state(RUN).unwrap();
    assert_eq!(
        state.ended.as_ref().map(|end| end.0),
        Some(EndState::Succeeded),
        "{:?}",
        state.ended
    );
    assert_eq!(
        refused(&state),
        vec!["no-test-mode-rules", "no-test-mode-rules"]
    );
    assert!(
        state.test_mode_refusals[0]
            .detail
            .contains("git push origin main")
    );
    // Neither command ran, not even the harmless one.
    assert!(runtime.runner().started.is_empty());
}

const PLANNER: &str = r#"
schema = 1
name = "planner"
start = "plan"

[graph_edits]
scope = "own-subtree"

[nodes.plan]
kind = "agent"
retries = 0
output = { edits = { type = "graph_edits" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

#[test]
fn graph_edits_of_a_test_run_are_refused_and_recorded() {
    let temp = temp();
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    runner.script(
        "plan",
        json!({ "edits": { "ops": [{ "op": "create", "parent": "t", "goal": "g" }] } }),
    );
    let mut runtime = Runtime::new(Limits::default(), runner);
    runtime.set_test_mode_rules(TestModeRules::parse(TEST_RULES).unwrap());
    // Even with a sink set, a test run lands nothing.
    runtime.set_graph_edits(true);
    add(&mut runtime, temp.path(), RUN, PLANNER);
    runtime.set_test_mode(RUN, true);
    settle(&mut runtime);

    assert!(runtime.take_graph_edit_submissions().is_empty());
    let state = runtime.state(RUN).unwrap();
    assert_eq!(refused(&state), vec!["graph-edits"]);
    let finish = state.last_finish(&NodeKey::new("plan", 1)).unwrap();
    assert_eq!(
        finish.failure.as_ref().map(|failure| failure.reason),
        Some(FailureReason::GraphEditRefused)
    );
    assert_eq!(
        state.ended.as_ref().map(|end| end.0),
        Some(EndState::Failed)
    );
}

const PROGRAM: &str = r#"
schema = 1
name = "fetch"
start = "fetch"

[nodes.fetch]
kind = "program"
script = "fetch.py"
retries = 0
permissions = { network = ["example.com"] }
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

/// A program node's run in the real sandbox needs a sandbox and an interpreter; this checks
/// what test mode does around it: the node's declared network is dropped (so the sandbox blocks
/// every connection), and the denial its try fails with is recorded and still fails it.
#[test]
fn a_network_denial_of_a_test_run_is_recorded_as_network_and_still_fails_the_node() {
    let definition = parse(PROGRAM).unwrap();
    let mut permissions = definition
        .node("fetch")
        .unwrap()
        .permissions
        .clone()
        .unwrap();
    assert_eq!(permissions.network, vec!["example.com".to_string()]);
    confine_for_test_mode(&mut permissions);
    assert!(permissions.network.is_empty());

    let temp = temp();
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    runner.fail_with(
        "fetch",
        1,
        FailureReason::PermissionDenied,
        "network 93.184.216.34:443",
    );
    let mut runtime = Runtime::new(Limits::default(), runner);
    add(&mut runtime, temp.path(), RUN, PROGRAM);
    runtime.set_test_mode(RUN, true);
    // The same denial in a run that is not in test mode records nothing.
    add(&mut runtime, temp.path(), "other", PROGRAM);
    settle(&mut runtime);

    let state = runtime.state(RUN).unwrap();
    assert_eq!(refused(&state), vec!["network"]);
    assert_eq!(
        state.test_mode_refusals[0].detail,
        "network 93.184.216.34:443"
    );
    let finish = state.last_finish(&NodeKey::new("fetch", 1)).unwrap();
    assert_eq!(
        finish.failure.as_ref().map(|failure| failure.reason),
        Some(FailureReason::PermissionDenied)
    );
    assert_eq!(
        state.ended.as_ref().map(|end| end.0),
        Some(EndState::Failed)
    );
    assert!(
        runtime
            .state("other")
            .unwrap()
            .test_mode_refusals
            .is_empty()
    );
    let other = bongos_workflow_model::Failure::new(
        FailureReason::PermissionDenied,
        None,
        "writing /etc/passwd",
    );
    assert_eq!(network_denial(&other), None);
}

#[test]
fn a_test_run_consents_to_nothing() {
    let test = RunFacts {
        unattended: false,
        started_by: Some(StartedBy::Person),
        test_mode: true,
    };
    for mode in [unsandboxed::Mode::Ask, unsandboxed::Mode::Allow] {
        assert_eq!(program_permit(&test, mode, None), Permit::Refuse);
    }
    let person = RunFacts {
        test_mode: false,
        ..test
    };
    assert_eq!(
        program_permit(&person, unsandboxed::Mode::Ask, None),
        Permit::Ask
    );

    // A grant in the store is never a test run's.
    let temp = temp();
    let mut runtime = Runtime::new(Limits::default(), FakeRunner::new());
    add(&mut runtime, temp.path(), RUN, SINGLE);
    runtime.consents().grant(
        RUN,
        crate::consent::ConsentScope::Sandbox,
        crate::consent::Grant {
            at: "2026-06-01T10:00:00Z".to_string(),
            by: "person".to_string(),
        },
    );
    assert!(runtime.sandbox_grant(RUN).is_some());
    runtime.set_test_mode(RUN, true);
    assert_eq!(runtime.sandbox_grant(RUN), None);
}

#[test]
fn a_scripted_agent_node_holds_no_session_and_a_live_one_counts_toward_the_cap() {
    let temp = temp();
    let limits = Limits {
        max_concurrent_runs: 10,
        max_concurrent_sessions: Some(1),
        ..Limits::default()
    };
    // The live run's try stays in flight, holding the one session.
    let mut runtime = Runtime::new(limits, FakeRunner::new());
    add(&mut runtime, temp.path(), "live", SINGLE);
    settle(&mut runtime);
    assert_eq!(runtime.sessions_in_flight(), 1);

    add(&mut runtime, temp.path(), RUN, SINGLE);
    runtime.set_test_mode(RUN, true);
    runtime.set_script(RUN, "work", vec![json!({ "summary": "scripted" })]);
    add(&mut runtime, temp.path(), "waiting", SINGLE);
    settle(&mut runtime);

    let state = runtime.state(RUN).unwrap();
    assert_eq!(
        state.ended.as_ref().map(|end| end.0),
        Some(EndState::Succeeded),
        "{:?}",
        state.ended
    );
    let finish = state.last_finish(&NodeKey::new("work", 1)).unwrap();
    assert_eq!(finish.result, Some(json!({ "summary": "scripted" })));
    // The scripted try ran no process: only the live run's try went to the runner, and the
    // other live run still waits for the session.
    assert_eq!(
        runtime.runner().started,
        vec![("live".to_string(), NodeKey::new("work", 1))]
    );
    assert_eq!(runtime.sessions_in_flight(), 1);
    assert!(runtime.state("waiting").unwrap().running.is_empty());
}

#[test]
fn a_scripted_node_with_no_result_left_or_one_that_does_not_match_fails() {
    let temp = temp();
    let mut runtime = Runtime::new(Limits::default(), FakeRunner::new());
    add(&mut runtime, temp.path(), RUN, SINGLE);
    runtime.set_script(RUN, "work", Vec::new());
    add(&mut runtime, temp.path(), "wrong", SINGLE);
    runtime.set_script("wrong", "work", vec![json!({ "verdict": "ship" })]);
    settle(&mut runtime);

    for run in [RUN, "wrong"] {
        let state = runtime.state(run).unwrap();
        let finish = state.last_finish(&NodeKey::new("work", 1)).unwrap();
        assert_eq!(
            finish.failure.as_ref().map(|failure| failure.reason),
            Some(FailureReason::NodeOutputInvalid),
            "{run}"
        );
    }
    assert!(runtime.runner().started.is_empty());
}

#[test]
fn a_live_agent_of_a_resumed_test_run_with_no_test_mode_rules_fails_and_starts_nothing() {
    let temp = temp();
    let mut runtime = Runtime::new(Limits::default(), FakeRunner::new());
    runtime.set_test_mode_rules(TestModeRules::parse(TEST_RULES).unwrap());
    add(&mut runtime, temp.path(), RUN, SINGLE);
    runtime.set_test_mode(RUN, true);
    settle(&mut runtime);
    let first = (RUN.to_string(), NodeKey::new("work", 1));
    assert_eq!(runtime.runner().started, vec![first.clone()]);
    runtime.halt(RUN).unwrap();

    // Resumed while no test-mode rules are loaded, past every check of the lifecycle: the live
    // agent node fails at its dispatch and no process starts.
    runtime.set_test_mode_rules(Vec::new());
    runtime.resume(RUN).unwrap();
    settle(&mut runtime);
    assert_eq!(runtime.runner().started, vec![first]);
    let state = runtime.state(RUN).unwrap();
    let failure = state
        .last_finish(&NodeKey::new("work", 1))
        .and_then(|finish| finish.failure.clone())
        .unwrap();
    assert_eq!(failure.reason, FailureReason::PermissionDenied);
    assert!(
        failure.detail.contains("test-mode rules are not loaded"),
        "{}",
        failure.detail
    );
    assert_eq!(
        state.ended.as_ref().map(|end| end.0),
        Some(EndState::Failed)
    );

    // A scripted agent of a test run, and a live agent of a run not in test mode, still go on.
    add(&mut runtime, temp.path(), "scripted", SINGLE);
    runtime.set_test_mode("scripted", true);
    runtime.set_script("scripted", "work", vec![json!({ "summary": "s" })]);
    add(&mut runtime, temp.path(), "person", SINGLE);
    settle(&mut runtime);
    assert_eq!(
        runtime
            .state("scripted")
            .unwrap()
            .ended
            .as_ref()
            .map(|end| end.0),
        Some(EndState::Succeeded)
    );
    assert_eq!(
        runtime.runner().started.last(),
        Some(&("person".to_string(), NodeKey::new("work", 1)))
    );
}

#[test]
fn a_test_mode_refusal_is_appended_before_the_finish_of_its_try() {
    let temp = temp();
    let mut runtime = Runtime::new(Limits::default(), FakeRunner::new());
    add(&mut runtime, temp.path(), RUN, PUSHED);
    runtime.set_test_mode(RUN, true);
    runtime.set_script(RUN, "pusher", vec![json!({ "summary": "s" })]);
    settle(&mut runtime);
    let events = runtime.events(RUN).unwrap();
    let merge = NodeKey::new("merge", 1);
    let refusal = events
        .iter()
        .position(|event| matches!(event, Event::TestModeRefused { key, .. } if *key == merge))
        .unwrap();
    let finish = events
        .iter()
        .position(|event| matches!(event, Event::NodeFinished { key, .. } if *key == merge))
        .unwrap();
    assert!(refusal < finish);
}

#[test]
fn a_persons_test_run_stays_under_the_run_cap_and_a_heals_test_run_does_not() {
    let temp = temp();
    let limits = Limits {
        max_concurrent_runs: 1,
        ..Limits::default()
    };
    // A person's run holds the one run slot: its try stays in flight.
    let mut runtime = Runtime::new(limits, FakeRunner::new());
    add(&mut runtime, temp.path(), "person", SINGLE);
    runtime.set_started_by("person", StartedBy::Person);
    settle(&mut runtime);
    assert_eq!(runtime.hand_started_executing(), 1);
    assert!(!runtime.admits_hand_started());

    // A person's test run (`workflow: run tests`) and a heal's test run, both scripted.
    for (id, by) in [(RUN, StartedBy::Person), ("heal-test", StartedBy::Healer)] {
        add(&mut runtime, temp.path(), id, SINGLE);
        runtime.set_started_by(id, by);
        runtime.set_test_mode(id, true);
        runtime.set_script(id, "work", vec![json!({ "summary": "scripted" })]);
    }
    settle(&mut runtime);

    // The person's test run waits for the slot; the heal's is outside the cap and ends.
    let person_test = runtime.state(RUN).unwrap();
    assert!(person_test.ended.is_none(), "{:?}", person_test.ended);
    assert!(person_test.queued);
    assert!(person_test.finished.is_empty());
    let heal_test = runtime.state("heal-test").unwrap();
    assert_eq!(
        heal_test.ended.as_ref().map(|end| end.0),
        Some(EndState::Succeeded),
        "{:?}",
        heal_test.ended
    );
    assert_eq!(runtime.hand_started_executing(), 1);
    assert_eq!(
        runtime.runner().started,
        vec![("person".to_string(), NodeKey::new("work", 1))]
    );
}

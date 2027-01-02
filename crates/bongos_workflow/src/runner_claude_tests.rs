//! Tests of the Claude runner: argv, the capability refusal, the clean environment, stream parsing
//! into a typed result or a named failure, the engine's time cap, and a routed run through the
//! runtime. The CLI is `test-fixtures/fake-claude-headless`, which replays recorded streams.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bongos_chat::model::{Agent, Capabilities};
use bongos_chat::{AgentCommand, Health, HealthState};
use bongos_confine::safe_git::linked_git_dir_from_record;
use bongos_confine::{HostGit, RULE, TreeAccess, TreeGit};
use bongos_unattended_model::enforcement;
use bongos_workflow_model::record::EndState;
use bongos_workflow_model::scheduler::Branch;
use bongos_workflow_model::{
    Definition, EnvEdit, Event, Failure, FailureReason, Limits, NodeKey, json_schema, parse,
};
use serde_json::{Value, json};
use tempfile::TempDir;

use sandbox::{GitSandboxPolicy, SandboxFsPolicy, SandboxNetPolicy, SandboxPolicy};

use crate::agent_confinement::{AgentJob, CONFINEMENT_LOG};
use crate::launch_extras::{
    MCP_ALLOW, MCP_CONFIG_FILE, MCP_CONFIG_FLAG, NodeLaunchExtras, NodeLaunchExtrasOutput,
    NodeLaunchInfo,
};
use crate::process::ProcessRecord;
use crate::runner_claude::{
    AgentDefaults, ClaudeCli, ClaudeNode, ClaudeRunner, ENV_NAMES, Exit, NodeCaps, PASSED_ENV,
    RESULT_FILE, Session, WorkAheadHook, classify, confined_env, launch_env, says_logged_out,
};
use crate::runner_program::{SandboxProbe, os_sandbox_probe};
use crate::runtime::{Finish, RunSpec, Runner, Runtime};

const FAKE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/test-fixtures/fake-claude-headless"
);

fn fixture(name: &str) -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("test-fixtures")
            .join(name),
    )
    .unwrap()
}

const TRIAGE: &str = r#"
schema = 1
name = "triage"
start = "triage"

[defaults]
model = "haiku"
permission_mode = "acceptEdits"
allowed_tools = ["Read", "Bash(cargo test:*)"]
max_turns = 3
max_cost_usd = 0.5
max_minutes = 2

[nodes.triage]
kind = "agent"
prompt = "triage.md"
output = { mode = { type = "choice", values = ["one-shot", "planned"] }, why = { type = "text" } }
routes = [
  { when = { mode = "one-shot" }, to = "implement" },
  { when = { mode = "planned" }, to = "plan" },
]

[nodes.implement]
kind = "agent"
prompt = "implement.md"
output = { mode = { type = "choice", values = ["one-shot", "planned"] }, why = { type = "text" } }
routes = [{ to = "done" }]

[nodes.plan]
kind = "agent"
prompt = "plan.md"
output = { mode = { type = "choice", values = ["one-shot", "planned"] }, why = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

const SESSION: &str = "00000000-0000-4000-8000-0000000000aa";

pub(crate) fn definition() -> Definition {
    parse(TRIAGE).unwrap()
}

// A test reads the fake's `--version` and `--help` once; blocking the thread is fine here.
#[allow(clippy::disallowed_methods)]
fn help_of_fake() -> (String, String) {
    let run = |arg: &str| {
        String::from_utf8(Command::new(FAKE).arg(arg).output().unwrap().stdout).unwrap()
    };
    (run("--version"), run("--help"))
}

fn fake_caps() -> Capabilities {
    let (version, help) = help_of_fake();
    Capabilities::from_help(&version, &help, &[])
}

fn ready(caps: Capabilities) -> Health {
    Health {
        agent: Agent::Claude,
        state: HealthState::Ready {
            version: caps.version().to_string(),
            login_checked: true,
        },
        fix: String::new(),
        caps: Some(caps),
        chat_caps: None,
    }
}

fn base_env(home: &Path) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    env.insert("PATH".into(), std::env::var("PATH").unwrap_or_default());
    env.insert("HOME".into(), home.to_string_lossy().into_owned());
    env.insert("LANG".into(), "C.UTF-8".into());
    env.insert("TMPDIR".into(), home.to_string_lossy().into_owned());
    env.insert("ANTHROPIC_API_KEY".into(), "not-a-real-key".into());
    env.insert("SECRET_TOKEN".into(), "do-not-pass".into());
    env
}

fn command(extra: &[&str]) -> AgentCommand {
    AgentCommand {
        command: FAKE.to_string(),
        extra_args: extra.iter().map(|arg| arg.to_string()).collect(),
    }
}

fn cli(extra: &[&str], home: &Path) -> ClaudeCli {
    ClaudeCli::check(&command(extra), &ready(fake_caps()), &base_env(home)).unwrap()
}

fn node(definition: &Definition, name: &str, root: &Path, try_number: u32) -> ClaudeNode {
    let declared = definition.node(name).unwrap();
    let worktree = root.join("worktree");
    std::fs::create_dir_all(&worktree).unwrap();
    let try_dir = root.join(format!("record/nodes/{name}/1-{try_number}"));
    ClaudeNode {
        git_credential: None,
        caps: NodeCaps::resolve(definition, declared, &AgentDefaults::default()),
        output: declared.output.clone(),
        schema: declared.schema.clone(),
        schema_text: declared.schema.document().to_string(),
        mcp_exclude: Vec::new(),
        mcp_installed: ["broken", "github", "linear"]
            .iter()
            .map(|server| server.to_string())
            .collect(),
        prompt: format!("Triage the task ({name}).\n"),
        system: "Task context: the goal.\n".to_string(),
        worktree,
        try_dir: try_dir.clone(),
        workflow: "triage".to_string(),
        project: None,
        outcome_channel: false,
        task_id: "task-1".to_string(),
        task_dir: root.join("task"),
        mcp_scope: definition.mcp_scope,
        own_subtree_edits: false,
        node_result: try_dir.join("node-result.json"),
        session: Session::New(SESSION.to_string()),
        usage_limit_patterns: Vec::new(),
        confinement: None,
        env: Vec::new(),
        fenced: false,
        policy: None,
        work_ahead: None,
    }
}

pub(crate) fn key(name: &str) -> NodeKey {
    NodeKey::new(name, 1)
}

/// Runs one try of `triage` with the fake in `scenario` and returns how it finished.
pub(crate) fn run_one(scenario: &str, tweak: impl FnOnce(&mut ClaudeNode)) -> (Finish, TempDir) {
    let root = TempDir::new().unwrap();
    let log = root.path().join("log");
    let log_arg = log.to_string_lossy().into_owned();
    let mut runner = ClaudeRunner::new(
        cli(
            &["--fake-scenario", scenario, "--fake-log", &log_arg],
            root.path(),
        ),
        base_env(root.path()),
    );
    let mut claude_node = node(&definition(), "triage", root.path(), 1);
    tweak(&mut claude_node);
    runner
        .start("run-1", &key("triage"), 1, claude_node)
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(finish) = runner.poll().pop() {
            return (finish, root);
        }
        assert!(Instant::now() < deadline, "the fake did not finish");
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub(crate) fn failure(finish: &Finish) -> &Failure {
    finish.outcome.as_ref().unwrap_err()
}

fn says(failure: &Failure) -> String {
    format!("{}: {}", failure.reason, failure.detail)
}

#[test]
fn argv_for_a_node() {
    let root = TempDir::new().unwrap();
    let definition = definition();
    let cli = cli(&["--fake-scenario", "success"], root.path());
    let mut claude_node = node(&definition, "triage", root.path(), 1);
    claude_node.mcp_exclude = vec!["github".to_string()];
    let system = Path::new("/record/system.md");
    let schema = json_schema(&definition.node("triage").unwrap().output).to_string();
    let expected: Vec<String> = [
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--model",
        "haiku",
        "--permission-mode",
        "acceptEdits",
        "--allowedTools",
        "Read",
        "Bash(cargo test:*)",
        "--disallowedTools",
        "mcp__github__*",
        "--max-turns",
        "3",
        "--max-budget-usd",
        "0.5",
        "--json-schema",
        &schema,
        "--append-system-prompt-file",
        "/record/system.md",
        "--session-id",
        SESSION,
        "--permission-prompts",
        "none",
        "--fake-scenario",
        "success",
    ]
    .iter()
    .map(|arg| arg.to_string())
    .collect();
    assert_eq!(cli.args(&claude_node, system), expected);

    // A CLI without the optional flags gets neither; the cost cap is then checked at the end.
    let caps = Capabilities::from_names(
        "2.1.322",
        &[
            "--print",
            "--output-format",
            "--verbose",
            "--model",
            "--permission-mode",
            "--allowedTools",
            "--json-schema",
            "--session-id",
        ],
        &[],
    );
    let bare = ClaudeCli::check(&command(&[]), &ready(caps), &base_env(root.path())).unwrap();
    claude_node.mcp_exclude.clear();
    let args = bare.args(&claude_node, system);
    assert!(!args.contains(&"--max-budget-usd".to_string()));
    assert!(!args.contains(&"--permission-prompts".to_string()));
    assert!(!args.contains(&"--disallowedTools".to_string()));

    // A node with no allowed tools gets no bare variadic flag, which would swallow `--max-turns`.
    claude_node.caps.allowed_tools.clear();
    let args = cli.args(&claude_node, system);
    assert!(!args.contains(&"--allowedTools".to_string()));
    let turns = args.iter().position(|arg| arg == "--max-turns").unwrap();
    assert_eq!(args[turns + 1], "3");
    assert!(args.contains(&"--json-schema".to_string()));
}

#[test]
fn argv_of_a_policy_try_carries_its_settings_file_before_the_extra_arguments() {
    let root = TempDir::new().unwrap();
    let definition = definition();
    let mut claude_node = node(&definition, "triage", root.path(), 1);
    claude_node.policy = Some(crate::tool_policy::StepPolicy {
        file: bongos_unattended_model::policy::PolicyFile::default(),
        hook_program: Some(PathBuf::from("/opt/bongos/bongos")),
    });
    let (version, help) = help_of_fake();
    let help = format!("{help}  --settings <file-or-json>\n");
    let caps = Capabilities::from_help(&version, &help, &[]);
    let cli = ClaudeCli::check(
        &command(&["--verbose"]),
        &ready(caps),
        &base_env(root.path()),
    )
    .unwrap();
    let args = cli.args(&claude_node, Path::new("/record/system.md"));
    let at = args.iter().position(|arg| arg == "--settings").unwrap();
    assert_eq!(
        Path::new(&args[at + 1]),
        claude_node.try_dir.join("claude-settings.json")
    );
    assert_eq!(args.last().map(String::as_str), Some("--verbose"));
    assert_eq!(cli.policy_refusal(&claude_node), None);

    // A try under no policy gets no settings file.
    claude_node.policy = None;
    assert!(
        !cli.args(&claude_node, Path::new("/record/system.md"))
            .contains(&"--settings".to_string())
    );
}

#[test]
fn the_policy_start_of_a_hooked_try_reaches_its_finish_and_proves_its_files() {
    use bongos_unattended_model::enforcement::{self, PolicyFiles};
    use bongos_unattended_model::policy::{Mode, PolicyFile};

    let root = TempDir::new().unwrap();
    let definition = definition();
    let mut claude_node = node(&definition, "triage", root.path(), 1);
    let file = PolicyFile {
        mode: Mode::Enforce,
        ..PolicyFile::default()
    };
    claude_node.policy = Some(crate::tool_policy::StepPolicy {
        file: file.clone(),
        hook_program: Some(PathBuf::from("/opt/bongos/bongos")),
    });
    let try_dir = claude_node.try_dir.clone();
    let (version, help) = help_of_fake();
    let help = format!("{help}  --settings <file-or-json>\n");
    let caps = Capabilities::from_help(&version, &help, &[]);
    let cli = ClaudeCli::check(
        &command(&["--fake-scenario", "success"]),
        &ready(caps),
        &base_env(root.path()),
    )
    .unwrap();
    assert!(cli.runs_hook(&claude_node));
    let mut runner = ClaudeRunner::new(cli, base_env(root.path()));
    runner
        .start("run-1", &key("triage"), 1, claude_node)
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let finish = loop {
        if let Some(finish) = runner.poll().pop() {
            break finish;
        }
        assert!(Instant::now() < deadline, "the fake did not finish");
        std::thread::sleep(Duration::from_millis(10));
    };

    // The start the runner recorded is the one the finish hands to the proof.
    let start = finish
        .agent
        .policy
        .expect("a hooked try hands its policy start on");
    assert_eq!(start.mode, Mode::Enforce);
    assert_eq!(start.log, PolicyFiles::log(&try_dir));
    assert_eq!(
        start.policy,
        std::fs::read_to_string(PolicyFiles::location(&try_dir)).unwrap()
    );
    let proof = enforcement::prove(
        &start,
        &try_dir,
        &try_dir.join(crate::runner_claude::STREAM_FILE),
    );
    assert_eq!(proof.mode, Mode::Enforce);
    assert_eq!(proof.file_problem, None);

    // A policy.json the agent rewrote is caught against that start.
    std::fs::write(
        PolicyFiles::location(&try_dir),
        serde_json::to_string_pretty(&PolicyFile {
            mode: Mode::Audit,
            ..file
        })
        .unwrap(),
    )
    .unwrap();
    let proof = enforcement::prove(
        &start,
        &try_dir,
        &try_dir.join(crate::runner_claude::STREAM_FILE),
    );
    assert!(proof.file_problem.is_some(), "{proof:?}");
}

#[test]
fn node_caps_take_the_node_over_defaults_over_settings() {
    let definition = parse(
        r#"
schema = 1
name = "caps"
start = "a"

[defaults]
max_turns = 10

[nodes.a]
kind = "agent"
model = "claude-opus-5-5"
allowed_tools = ["Read", "mcp__github__*", "mcp__linear__create_issue"]
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#,
    )
    .unwrap();
    let caps = NodeCaps::resolve(
        &definition,
        definition.node("a").unwrap(),
        &AgentDefaults::default(),
    );
    assert_eq!(caps.model, "claude-opus-5-5");
    assert_eq!(caps.max_turns, 10);
    assert_eq!(caps.max_cost_usd, 5.0);
    assert_eq!(caps.permission_mode, "acceptEdits");
    assert_eq!(caps.max_time, Duration::from_secs(30 * 60));
    assert_eq!(caps.mcp_servers(), vec!["github", "linear"]);
}

#[test]
fn a_missing_flag_refuses_the_start_with_fix_text() {
    let root = TempDir::new().unwrap();
    let env = base_env(root.path());
    let (version, help) = help_of_fake();
    let old_help: String = help
        .lines()
        .filter(|line| !line.contains("--json-schema"))
        .collect::<Vec<_>>()
        .join("\n");
    let caps = Capabilities::from_help(&version, &old_help, &[]);
    let refusal = ClaudeCli::check(&command(&[]), &ready(caps), &env).unwrap_err();
    assert_eq!(refusal.reason, FailureReason::AgentNotInstalledOrLoggedOut);
    assert_eq!(
        refusal.detail,
        "Claude Code 2.1.322 lacks --json-schema; update it"
    );

    // `--max-turns` is hidden from `--help`; it counts only from the version it was checked on.
    let older = Capabilities::from_help("2.1.319 (Claude Code)", &help, &[]);
    let refusal = ClaudeCli::check(&command(&[]), &ready(older), &env).unwrap_err();
    assert_eq!(
        refusal.detail,
        "Claude Code 2.1.319 lacks --max-turns; update it"
    );

    // Not installed, logged out and not checked yet refuse with 04's fix text.
    let mut health = ready(fake_caps());
    health.state = HealthState::NotFound;
    let refusal = ClaudeCli::check(&command(&[]), &health, &env).unwrap_err();
    assert_eq!(refusal.reason, FailureReason::AgentNotInstalledOrLoggedOut);
    assert!(
        refusal.detail.contains("was not found"),
        "{}",
        refusal.detail
    );
    health.state = HealthState::LoggedOut;
    let refusal = ClaudeCli::check(&command(&[]), &health, &env).unwrap_err();
    assert!(refusal.detail.contains("log in"), "{}", refusal.detail);
    let unchecked = Health {
        state: HealthState::Unchecked,
        caps: None,
        ..ready(fake_caps())
    };
    let refusal = ClaudeCli::check(&command(&[]), &unchecked, &env).unwrap_err();
    assert!(refusal.detail.contains("not checked"), "{}", refusal.detail);

    // A missing program is refused even when health had caps.
    let gone = AgentCommand {
        command: root.path().join("no-claude").to_string_lossy().into_owned(),
        extra_args: Vec::new(),
    };
    let refusal = ClaudeCli::check(&gone, &ready(fake_caps()), &env).unwrap_err();
    assert!(
        refusal.detail.contains("was not found"),
        "{}",
        refusal.detail
    );
}

#[test]
fn a_valid_result_is_typed_and_recorded() {
    let (finish, root) = run_one("success", |_| {});
    assert_eq!(
        finish.outcome,
        Ok(json!({ "mode": "one-shot", "why": "trivial" }))
    );
    assert!(finish.cost_usd > 0.0);
    assert_eq!(finish.turns, Some(3));
    assert_eq!(
        finish.session_id.as_deref(),
        Some("00000000-0000-4000-8000-000100000001")
    );
    let recorded: Value = serde_json::from_str(
        &std::fs::read_to_string(
            root.path()
                .join("record/nodes/triage/1-1")
                .join(RESULT_FILE),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(recorded, json!({ "mode": "one-shot", "why": "trivial" }));

    // The prompt went in on stdin and the system text through its file.
    let log = root.path().join("log");
    assert_eq!(
        std::fs::read_to_string(log.join("stdin")).unwrap(),
        "Triage the task (triage).\n"
    );
    let argv: Vec<String> = std::fs::read_to_string(log.join("argv"))
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    let at = argv
        .iter()
        .position(|arg| arg == "--append-system-prompt-file")
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&argv[at + 1]).unwrap(),
        "Task context: the goal.\n"
    );
}

#[test]
fn an_invalid_or_missing_result_fails_without_reading_the_text() {
    let (finish, _root) = run_one("invalid", |_| {});
    let invalid = failure(&finish);
    assert_eq!(invalid.reason, FailureReason::NodeOutputInvalid);
    assert!(invalid.detail.contains("mode"), "{}", invalid.detail);

    // The answer's text holds a valid result, but only `structured_output` counts.
    let (finish, root) = run_one("missing", |_| {});
    let missing = failure(&finish);
    assert_eq!(missing.reason, FailureReason::NodeOutputInvalid);
    assert_eq!(missing.detail, "the agent returned no structured result");
    assert!(
        !root
            .path()
            .join("record/nodes/triage/1-1")
            .join(RESULT_FILE)
            .exists()
    );

    // No result event at all, with a clean exit.
    let node = node(&definition(), "triage", root.path(), 2);
    let none = classify(
        &key("triage"),
        &node,
        "claude",
        true,
        "not json\n",
        "",
        Exit::Code(0),
    );
    // A crash is not the definition's fault: it is a task failure.
    assert_eq!(
        none.outcome.unwrap_err().reason,
        FailureReason::AgentExitedNonzero
    );
}

fn classify_outage(result: &str, stderr: &str, exit: Exit) -> Failure {
    let root = TempDir::new().unwrap();
    let node = node(&definition(), "triage", root.path(), 1);
    let stream = format!(
        "{}\n",
        json!({"type": "result", "subtype": "success", "is_error": true, "result": result})
    );
    classify(&key("triage"), &node, "claude", true, &stream, stderr, exit)
        .outcome
        .unwrap_err()
}

#[test]
fn an_overloaded_api_end_waits_on_the_network() {
    let failure = classify_outage(
        "API Error: 529 {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}",
        "",
        Exit::Code(1),
    );
    assert_eq!(failure.reason, FailureReason::NetworkUnavailable);
}

#[test]
fn an_unreachable_api_end_waits_on_the_network() {
    let failure = classify_outage(
        "API Error: Cant reach the API server (EAI_AGAIN)",
        "",
        Exit::Code(1),
    );
    assert_eq!(failure.reason, FailureReason::NetworkUnavailable);
    // With no result event, the text on stderr counts too.
    let root = TempDir::new().unwrap();
    let node = node(&definition(), "triage", root.path(), 1);
    let none = classify(
        &key("triage"),
        &node,
        "claude",
        true,
        "",
        "getaddrinfo EAI_AGAIN api.anthropic.com\n",
        Exit::Code(1),
    );
    assert_eq!(
        none.outcome.unwrap_err().reason,
        FailureReason::NetworkUnavailable
    );
}

#[test]
fn each_cap_names_itself() {
    let (finish, _root) = run_one("max-turns", |_| {});
    assert_eq!(failure(&finish).reason, FailureReason::TurnCapHit);
    assert_eq!(failure(&finish).reason.label(), "turn cap hit");
    assert_eq!(finish.turns, Some(2));

    let (finish, _root) = run_one("max-budget", |_| {});
    assert_eq!(failure(&finish).reason, FailureReason::CostCapHit);
    assert_eq!(failure(&finish).reason.label(), "cost cap hit");

    let started = Instant::now();
    let (finish, _root) = run_one("sleep", |node| {
        node.caps.max_time = Duration::from_millis(300);
    });
    assert_eq!(failure(&finish).reason, FailureReason::TimeCapHit);
    assert_eq!(failure(&finish).reason.label(), "time cap hit");
    assert!(started.elapsed() < Duration::from_secs(10));

    // Without --max-budget-usd the cost cap is checked when the node ends.
    let root = TempDir::new().unwrap();
    let mut node = node(&definition(), "triage", root.path(), 1);
    node.caps.max_cost_usd = 0.001;
    let stream = fixture("claude-success.jsonl");
    let after = classify(
        &key("triage"),
        &node,
        "claude",
        false,
        &stream,
        "",
        Exit::Code(0),
    );
    assert_eq!(after.outcome.unwrap_err().reason, FailureReason::CostCapHit);
    let enforced = classify(
        &key("triage"),
        &node,
        "claude",
        true,
        &stream,
        "",
        Exit::Code(0),
    );
    assert!(enforced.outcome.is_ok());
}

#[test]
fn a_denial_fails_naming_the_tool() {
    let (finish, _root) = run_one("permission-denied", |_| {});
    let denied = failure(&finish);
    assert_eq!(denied.reason, FailureReason::PermissionDenied);
    assert_eq!(
        says(denied),
        "permission denied: Bash: python3 -c \"print(41+1)\""
    );
}

/// The recorded success stream with its result event changed by `edit`.
fn success_with(edit: impl Fn(&mut Value)) -> String {
    fixture("claude-success.jsonl")
        .lines()
        .map(|line| match serde_json::from_str::<Value>(line) {
            Ok(mut event) if event["type"] == "result" => {
                edit(&mut event);
                event.to_string()
            }
            _ => line.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn denied_bash(result: &mut Value) {
    result["permission_denials"] = json!([{ "tool_name": "Bash", "tool_use_id": "toolu_1" }]);
}

fn classify_stream(stream: &str) -> crate::runner_claude::Outcome {
    let root = TempDir::new().unwrap();
    let node = node(&definition(), "triage", root.path(), 1);
    classify(
        &key("triage"),
        &node,
        "claude",
        true,
        stream,
        "",
        Exit::Code(0),
    )
}

#[test]
fn a_denial_the_agent_recovered_from_keeps_its_valid_result() {
    let outcome = classify_stream(&success_with(denied_bash));
    assert_eq!(
        outcome.outcome.unwrap(),
        json!({ "mode": "one-shot", "why": "trivial" })
    );
    assert_eq!(outcome.recovered_denials, vec!["Bash".to_string()]);

    // A result with no denial records none.
    let clean = classify_stream(&fixture("claude-success.jsonl"));
    assert!(clean.outcome.is_ok());
    assert!(clean.recovered_denials.is_empty());
}

#[test]
fn a_denial_still_fails_a_try_without_a_valid_result() {
    let streams = [
        success_with(|result| {
            denied_bash(result);
            result["is_error"] = json!(true);
        }),
        success_with(|result| {
            denied_bash(result);
            result["subtype"] = json!("error_max_turns");
        }),
        success_with(|result| {
            denied_bash(result);
            result["structured_output"] = json!({ "mode": "unknown" });
        }),
    ];
    for stream in streams {
        let outcome = classify_stream(&stream);
        let failure = outcome.outcome.unwrap_err();
        assert_eq!(failure.reason, FailureReason::PermissionDenied);
        assert_eq!(failure.detail, "Bash");
        assert!(outcome.recovered_denials.is_empty());
    }
}

const DENIED_COMMAND: &str = "BONGOS_TEST_FILTER=x script/bongos/test some_crate";

fn denied_with(denials: Value) -> impl Fn(&mut Value) {
    move |result| result["permission_denials"] = denials.clone()
}

fn bash_denial(command: &str) -> Value {
    json!([{ "tool_name": "Bash", "tool_use_id": "t1", "tool_input": { "command": command } }])
}

/// The refusals a finish records for `outcome`, built as the runner builds them.
fn recorded(outcome: &crate::runner_claude::Outcome) -> Vec<String> {
    crate::runner_claude::finish_refusals(Vec::new(), &outcome.recovered_denials)
}

#[test]
fn a_recovered_denial_is_recorded_with_its_command() {
    let outcome = classify_stream(&success_with(denied_with(bash_denial(DENIED_COMMAND))));
    assert!(outcome.outcome.is_ok(), "{:?}", outcome.outcome);
    assert_eq!(
        recorded(&outcome),
        vec![format!(
            "permission denied, recovered: Bash: {DENIED_COMMAND}"
        )]
    );
}

#[test]
fn a_denial_without_a_valid_result_fails_naming_the_command() {
    let outcome = classify_stream(&success_with(|result| {
        denied_with(bash_denial(DENIED_COMMAND))(result);
        result["is_error"] = json!(true);
    }));
    let failure = outcome.outcome.unwrap_err();
    assert_eq!(failure.reason, FailureReason::PermissionDenied);
    assert_eq!(
        says(&failure),
        format!("permission denied: Bash: {DENIED_COMMAND}")
    );

    // More than one denial: the first, then how many more.
    let mut two = bash_denial(DENIED_COMMAND);
    two.as_array_mut()
        .unwrap()
        .push(json!({ "tool_name": "Write", "tool_input": { "file_path": "/etc/x" } }));
    let outcome = classify_stream(&success_with(|result| {
        denied_with(two.clone())(result);
        result["is_error"] = json!(true);
    }));
    assert_eq!(
        outcome.outcome.unwrap_err().detail,
        format!("Bash: {DENIED_COMMAND} (and 1 more refused call)")
    );
}

#[test]
fn a_denied_file_tool_is_recorded_with_its_path_and_no_input_with_the_tool_alone() {
    let outcome = classify_stream(&success_with(denied_with(json!([
        { "tool_name": "Edit", "tool_use_id": "t1", "tool_input": { "file_path": "/etc/hosts", "old_string": "a", "new_string": "b" } },
        { "tool_name": "Read", "tool_use_id": "t2", "tool_input": { "path": "/root/notes" } },
        { "tool_name": "Bash", "tool_use_id": "t3" },
    ]))));
    assert_eq!(
        recorded(&outcome),
        vec![
            "permission denied, recovered: Edit: /etc/hosts".to_string(),
            "permission denied, recovered: Read: /root/notes".to_string(),
            "permission denied, recovered: Bash".to_string(),
        ]
    );
}

#[test]
fn a_secret_in_a_denied_command_is_redacted() {
    use bongos_unattended_model::policy::PolicyFile;
    use bongos_unattended_model::secrets::{PROJECT_LIST, PatternList};
    let root = TempDir::new().unwrap();
    let mut node = node(&definition(), "triage", root.path(), 1);
    node.policy = Some(crate::tool_policy::StepPolicy {
        file: PolicyFile {
            secret_patterns: vec![PatternList::new(
                PROJECT_LIST,
                &["tok-[a-z0-9]+".to_string()],
            )],
            ..Default::default()
        },
        hook_program: None,
    });
    let stream = success_with(denied_with(bash_denial("curl -H tok-91c2secret x")));
    let outcome = classify(
        &key("triage"),
        &node,
        "claude",
        true,
        &stream,
        "",
        Exit::Code(0),
    );
    let lines = recorded(&outcome);
    assert_eq!(
        lines,
        vec![
            "permission denied, recovered: Bash: curl -H \
             [redacted: secret pattern 1 (project_repository.secret_patterns)] x"
                .to_string()
        ]
    );
    assert!(!lines[0].contains("tok-91c2secret"));
}

#[test]
fn an_overlong_denied_command_is_cut_with_a_marker() {
    let long = "x".repeat(1000);
    let outcome = classify_stream(&success_with(denied_with(bash_denial(&long))));
    let line = recorded(&outcome).pop().unwrap();
    let kept = crate::runner_claude::MAX_DENIAL_CHARS;
    assert_eq!(
        line,
        format!(
            "permission denied, recovered: Bash: {}{}",
            "x".repeat(kept),
            crate::runner_claude::DENIAL_CUT
        )
    );
}

#[test]
fn an_allowed_mcp_server_that_failed_at_init_fails_the_node() {
    // The recorded init event reports the server `broken` as failed.
    let (finish, _root) = run_one("success", |node| {
        node.caps.allowed_tools.push("mcp__broken__*".to_string());
    });
    assert_eq!(says(failure(&finish)), "mcp server unavailable: broken");

    // A failed server the node does not allow does not matter.
    let (finish, _root) = run_one("success", |node| {
        node.caps.allowed_tools.push("mcp__github__*".to_string());
    });
    assert!(finish.outcome.is_ok());
}

#[test]
fn a_crash_and_a_logout_name_themselves() {
    let (finish, _root) = run_one("crash", |_| {});
    assert_eq!(
        says(failure(&finish)),
        "agent exited nonzero: exit code 3: boom: the fake crashed"
    );
    let (finish, _root) = run_one("logged-out", |_| {});
    assert_eq!(
        failure(&finish).reason,
        FailureReason::AgentNotInstalledOrLoggedOut
    );
}

#[test]
fn the_environment_holds_only_the_named_variables() {
    let root = TempDir::new().unwrap();
    let node = node(&definition(), "triage", root.path(), 1);
    let env = launch_env(&base_env(root.path()), "run-1", &key("triage"), &node);
    let names: BTreeSet<&str> = env.keys().map(String::as_str).collect();
    let expected: BTreeSet<&str> = PASSED_ENV.iter().chain(ENV_NAMES).copied().collect();
    assert_eq!(names, expected);
    assert_eq!(env["BONGOS_RUN_ID"], "run-1");
    assert_eq!(env["BONGOS_RUN_NODE"], "triage#1");
    assert_eq!(env["BONGOS_TASK_ID"], "task-1");

    // What the process sees, minus what `sh` sets for itself.
    let (_finish, root) = run_one("success", |_| {});
    let seen: BTreeSet<String> = std::fs::read_to_string(root.path().join("log/env"))
        .unwrap()
        .lines()
        .filter_map(|line| line.split_once('=').map(|(name, _)| name.to_string()))
        .filter(|name| !matches!(name.as_str(), "PWD" | "OLDPWD" | "SHLVL" | "_"))
        .collect();
    let expected: BTreeSet<String> = expected.iter().map(|name| name.to_string()).collect();
    assert_eq!(seen, expected);
}

#[test]
fn an_agent_node_with_a_bound_token_gets_the_git_credential_config_and_no_other_secret() {
    let root = TempDir::new().unwrap();
    let mut node = node(&definition(), "triage", root.path(), 1);
    let access = crate::repo_access::RepoAccess {
        name: "app".to_string(),
        url: "https://example.test/app.git".to_string(),
        token: "APP_TOKEN".to_string(),
        other_tokens: Vec::new(),
    };
    node.env = vec![EnvEdit::secret(
        "REPO_PAT".to_string(),
        "APP_TOKEN".to_string(),
        "the-token-value".to_string(),
    )];
    node.git_credential = crate::repo_access::git_credential(
        &access,
        &node.env,
        Path::new("/opt/bongos/bongos-headless"),
    );
    assert!(node.git_credential.is_some());
    let mut base = base_env(root.path());
    base.insert("SECRET_TOKEN".to_string(), "host-secret".to_string());
    base.insert("ANTHROPIC_API_KEY".to_string(), "host-key".to_string());
    let env = launch_env(&base, "run-1", &key("triage"), &node);

    assert_eq!(env["REPO_PAT"], "the-token-value");
    assert!(!env.contains_key("SECRET_TOKEN"));
    assert!(!env.contains_key("ANTHROPIC_API_KEY"));
    let count: usize = env["GIT_CONFIG_COUNT"].parse().unwrap();
    let values: Vec<&String> = (0..count)
        .map(|n| &env[&format!("GIT_CONFIG_VALUE_{n}")])
        .collect();
    assert!(values.iter().any(|value| value.contains("'REPO_PAT'")));
    assert!(!values.iter().any(|value| value.contains("the-token-value")));
    assert!(!env.values().any(|value| value == "host-secret"));
}

#[test]
fn an_agent_node_with_no_bound_token_gets_no_git_config() {
    let root = TempDir::new().unwrap();
    let mut node = node(&definition(), "triage", root.path(), 1);
    node.env = vec![EnvEdit::secret(
        "OTHER_PAT".to_string(),
        "OTHER_TOKEN".to_string(),
        "other-value".to_string(),
    )];
    node.git_credential = None;
    let env = launch_env(&base_env(root.path()), "run-1", &key("triage"), &node);
    assert!(!env.keys().any(|name| name.starts_with("GIT_CONFIG")));
}

#[test]
fn a_lane_run_adds_its_variables_and_edits_and_no_edit_changes_the_node_names() {
    let root = TempDir::new().unwrap();
    let mut node = node(&definition(), "triage", root.path(), 1);
    let base = base_env(root.path());
    let plain = launch_env(&base, "run-1", &key("triage"), &node);

    let setup = crate::runtime::RunSetup {
        lane: Some(bongos_workflow_model::LaneRef {
            id: "lane-2".to_string(),
            kind: "build".to_string(),
        }),
        lane_dirs: [("target".to_string(), PathBuf::from("/lanes/2/target"))].into(),
        env: vec![
            EnvEdit::Set {
                name: "CARGO_TARGET_DIR".to_string(),
                value: "/lanes/2/target".to_string(),
            },
            EnvEdit::Unset {
                name: "LANG".to_string(),
            },
            EnvEdit::PrependPath {
                dirs: vec![PathBuf::from("/lanes/2/bin")],
            },
            EnvEdit::Set {
                name: "BONGOS_WORKTREE".to_string(),
                value: "/elsewhere".to_string(),
            },
            EnvEdit::Set {
                name: "BONGOS_LANE".to_string(),
                value: "not-the-lane".to_string(),
            },
        ],
        ..Default::default()
    };
    node.env = setup.env_edits();
    let env = launch_env(&base, "run-1", &key("triage"), &node);
    assert_eq!(env["BONGOS_LANE"], "lane-2");
    assert_eq!(env["BONGOS_LANE_KIND"], "build");
    assert_eq!(env["BONGOS_LANE_DIR_TARGET"], "/lanes/2/target");
    assert_eq!(env["CARGO_TARGET_DIR"], "/lanes/2/target");
    assert!(!env.contains_key("LANG"));
    let expected: Vec<PathBuf> = std::iter::once(PathBuf::from("/lanes/2/bin"))
        .chain(std::env::split_paths(&plain["PATH"]).filter(|path| !path.as_os_str().is_empty()))
        .collect();
    assert_eq!(
        std::env::split_paths(&env["PATH"]).collect::<Vec<_>>(),
        expected
    );
    assert_eq!(env["BONGOS_WORKTREE"], plain["BONGOS_WORKTREE"]);
    assert!(!env.contains_key("SECRET_TOKEN"));

    // The same run with no lane gets no lane variable, only its edits.
    let edits_only = crate::runtime::RunSetup {
        lane: None,
        ..setup
    };
    node.env = edits_only.env_edits();
    let env = launch_env(&base, "run-1", &key("triage"), &node);
    assert!(env.keys().all(|name| !name.starts_with("BONGOS_LANE")));
    assert!(edits_only.writable_dirs().is_empty());
}

#[test]
fn a_run_in_a_hosted_job_gets_its_deadline_and_no_edit_spoofs_it() {
    let root = TempDir::new().unwrap();
    let mut node = node(&definition(), "triage", root.path(), 1);
    let base = base_env(root.path());
    let spoof = vec![EnvEdit::Set {
        name: "BONGOS_JOB_DEADLINE".to_string(),
        value: "1".to_string(),
    }];

    let hosted = crate::runtime::RunSetup {
        env: spoof.clone(),
        job_deadline: Some(1_700_000_000),
        ..Default::default()
    };
    node.env = hosted.env_edits();
    let env = launch_env(&base, "run-1", &key("triage"), &node);
    assert_eq!(env["BONGOS_JOB_DEADLINE"], "1700000000");

    // Outside a hosted job there is none, and the run's own edit never sets it.
    let local = crate::runtime::RunSetup {
        env: spoof,
        job_deadline: None,
        ..Default::default()
    };
    node.env = local.env_edits();
    let env = launch_env(&base, "run-1", &key("triage"), &node);
    assert!(!env.contains_key("BONGOS_JOB_DEADLINE"), "{env:#?}");
}

fn env_with_edits(edits: Vec<EnvEdit>) -> (BTreeMap<String, String>, String) {
    let root = TempDir::new().unwrap();
    let mut node = node(&definition(), "triage", root.path(), 1);
    let base = base_env(root.path());
    node.env = edits;
    let env = launch_env(&base, "run-1", &key("triage"), &node);
    let worktree = env["BONGOS_WORKTREE"].clone();
    (env, worktree)
}

fn set(name: &str, value: &str) -> EnvEdit {
    EnvEdit::Set {
        name: name.to_string(),
        value: value.to_string(),
    }
}

#[test]
fn sccache_use_makes_the_node_env_hash_paths_relative_to_the_tree() {
    let (env, worktree) = env_with_edits(vec![set("RUSTC_WRAPPER", "sccache")]);
    assert_eq!(env["SCCACHE_BASEDIRS"], worktree);
    let (env, worktree) = env_with_edits(vec![set("SCCACHE_DIR", "/cache")]);
    assert_eq!(env["SCCACHE_BASEDIRS"], worktree);
}

#[test]
fn a_set_sccache_basedirs_wins_in_the_node_env() {
    let (env, _) = env_with_edits(vec![
        set("RUSTC_WRAPPER", "/usr/bin/sccache"),
        set("SCCACHE_BASEDIRS", "/mine"),
    ]);
    assert_eq!(env["SCCACHE_BASEDIRS"], "/mine");
}

#[test]
fn no_sccache_means_no_sccache_basedirs_in_the_node_env() {
    let (env, _) = env_with_edits(vec![set("RUSTC_WRAPPER", "other-wrapper")]);
    assert!(!env.contains_key("SCCACHE_BASEDIRS"));
    let (env, _) = env_with_edits(Vec::new());
    assert!(!env.contains_key("SCCACHE_BASEDIRS"));
}

#[test]
fn a_confined_try_points_the_cli_config_at_home_dot_claude() {
    let home = "/job/home";
    let base = BTreeMap::from([("HOME".to_string(), home.to_string())]);

    // Unconfined: the launch environment has no CLAUDE_CONFIG_DIR.
    let root = TempDir::new().unwrap();
    let node = node(&definition(), "triage", root.path(), 1);
    let plain = launch_env(&base, "run-1", &key("triage"), &node);
    assert!(!plain.contains_key("CLAUDE_CONFIG_DIR"));
    assert!(!PASSED_ENV.contains(&"CLAUDE_CONFIG_DIR"));

    // Confined: the variable is `<HOME>/.claude`, the rest is unchanged.
    let confined = confined_env(plain.clone());
    assert_eq!(confined["CLAUDE_CONFIG_DIR"], "/job/home/.claude");
    let mut without = confined;
    without.remove("CLAUDE_CONFIG_DIR");
    assert_eq!(without, plain);

    // No HOME: nothing to point at, so it stays unset.
    assert!(!confined_env(BTreeMap::new()).contains_key("CLAUDE_CONFIG_DIR"));
}

#[test]
fn a_stopped_try_is_never_reported() {
    let root = TempDir::new().unwrap();
    let mut runner = ClaudeRunner::new(
        cli(&["--fake-scenario", "sleep"], root.path()),
        base_env(root.path()),
    );
    let record = runner
        .start(
            "run-1",
            &key("triage"),
            1,
            node(&definition(), "triage", root.path(), 1),
        )
        .unwrap();
    assert!(record.pid > 0);
    runner.stop(&[("run-1".to_string(), key("triage"))]);
    assert!(runner.in_flight().is_empty());
    assert!(runner.poll().is_empty());
}

/// The engine's runner for these tests: every node is a Claude node.
struct ClaudeOnly {
    claude: ClaudeRunner,
    root: PathBuf,
}

impl Runner for ClaudeOnly {
    fn start(
        &mut self,
        run: &str,
        definition: &Definition,
        key: &NodeKey,
        try_number: u32,
    ) -> Result<ProcessRecord, Failure> {
        let node = node(definition, &key.node, &self.root, try_number);
        self.claude.start(run, key, try_number, node)
    }

    fn poll(&mut self) -> Vec<Finish> {
        self.claude.poll()
    }

    fn stop(&mut self, tries: &[(String, NodeKey)]) {
        self.claude.stop(tries);
    }

    fn merge_branch(&mut self, _: &str, _: &str, _: &Branch) -> Result<String, Failure> {
        Ok("0000000".to_string())
    }
}

#[test]
fn a_valid_result_routes_through_the_runtime() {
    let root = TempDir::new().unwrap();
    let runner = ClaudeOnly {
        claude: ClaudeRunner::new(
            cli(&["--fake-scenario", "success"], root.path()),
            base_env(root.path()),
        ),
        root: root.path().to_path_buf(),
    };
    let mut runtime = Runtime::new(Limits::default(), runner);
    let id = "01890a5d-ac96-774b-bcce-b30200000001".to_string();
    runtime
        .add(RunSpec {
            id: id.clone(),
            definition: definition(),
            attempt_dir: root.path().join("runs/1/attempts/1"),
            loop_bound: 5,
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while runtime.state(&id).unwrap().ended.is_none() {
        runtime.tick();
        assert!(Instant::now() < deadline, "the run did not end");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        runtime.state(&id).unwrap().ended.map(|(state, _)| state),
        Some(EndState::Succeeded)
    );
    // `mode = "one-shot"` routed triage to implement; plan never ran.
    let events = runtime.events(&id).unwrap();
    let started: Vec<String> = events
        .iter()
        .filter_map(|event| match event {
            Event::NodeStarted { key, .. } => Some(key.node.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(started, vec!["triage", "implement"]);
    let finished: Vec<(String, f64, Option<String>)> = events
        .iter()
        .filter_map(|event| match event {
            Event::NodeFinished {
                key,
                cost_usd,
                session_id,
                ..
            } => Some((key.node.clone(), *cost_usd, session_id.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(finished.len(), 2);
    assert!(
        finished
            .iter()
            .all(|(_, cost, session)| *cost > 0.0 && session.is_some())
    );
}

#[test]
fn the_json_schema_flag_is_the_text_of_the_schema_file() {
    let root = TempDir::new().unwrap();
    let definition = definition();
    let declared = definition.node("triage").unwrap();
    let file = crate::lifecycle::schema_file(root.path(), 0, "triage");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(
        &file,
        "{ \"type\": \"object\",  \"title\": \"as written\" }\n",
    )
    .unwrap();
    let mut claude_node = node(&definition, "triage", root.path(), 1);
    claude_node.schema_text = crate::lifecycle::schema_text(root.path(), 0, declared).unwrap();
    let args = cli(&[], root.path()).args(&claude_node, Path::new("/record/system.md"));
    let at = args.iter().position(|arg| arg == "--json-schema").unwrap();
    assert_eq!(args[at + 1], std::fs::read_to_string(&file).unwrap());
}

#[test]
fn a_bad_structured_result_gets_the_one_validation_message() {
    let (finish, _root) = run_one("invalid", |_| {});
    let message = failure(&finish).detail.clone();
    // The same text a script's bad result gets: both go through `schema::check`.
    assert_eq!(
        message,
        "Result failed validation at `/mode`: expected one of \"one-shot\", \"planned\", got \"maybe\""
    );
}

#[test]
fn a_data_field_of_a_file_schema_reaches_the_recorded_result() {
    use bongos_workflow_model::definition::{FieldType, OutputField};
    let field = |name: &str, field_type| OutputField {
        name: name.to_string(),
        line: 0,
        field_type,
        optional: false,
        outcome: None,
    };
    let document = json!({
        "type": "object",
        "required": ["mode", "why"],
        "properties": { "mode": { "type": "string" }, "why": { "type": ["string", "number"] } },
    });
    let schema = bongos_workflow_model::OutputSchema::compile(
        document,
        vec![
            field("mode", FieldType::Text),
            field("why", FieldType::Data),
        ],
    )
    .unwrap();
    let (finish, root) = run_one("success", |node| {
        node.schema = std::sync::Arc::new(schema);
    });
    assert_eq!(
        finish.outcome,
        Ok(json!({ "mode": "one-shot", "why": "trivial" }))
    );
    let recorded: Value = serde_json::from_str(
        &std::fs::read_to_string(
            root.path()
                .join("record/nodes/triage/1-1")
                .join(RESULT_FILE),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(recorded["why"], json!("trivial"));
}

// Confined agent steps (`confinement.agent_steps`).

const NO_SANDBOX: &str = "bwrap not found (test)";

fn no_sandbox() -> SandboxProbe {
    Arc::new(|_, _| Err(NO_SANDBOX.to_string()))
}

/// The probe of the real OS sandbox, or `None` (the test skips) when it cannot be created for
/// `root`.
fn real_sandbox(root: &Path) -> Option<SandboxProbe> {
    // Bubblewrap hides the host's /tmp behind its own, so a fixture there cannot be sandboxed.
    if root.starts_with("/tmp") {
        eprintln!("skipped: the fixture is under /tmp");
        return None;
    }
    let policy = SandboxPolicy {
        fs: SandboxFsPolicy::Restricted {
            writable_paths: vec![root.to_path_buf()],
        },
        network: SandboxNetPolicy::Blocked,
        git: GitSandboxPolicy::default(),
        read_only_masks: Vec::new(),
    };
    let probe = os_sandbox_probe();
    if let Err(reason) = probe(&policy, root) {
        eprintln!("skipped: {reason}");
        return None;
    }
    Some(probe)
}

/// What `triage` may write under `root` when confined: its worktree (no git) and
/// `root/scratch`, plus `state_paths`.
fn job(root: &Path, state_paths: &[&str]) -> AgentJob {
    AgentJob {
        scratch: root.join("scratch/triage/1-1"),
        declared_dirs: Vec::new(),
        tree_access: TreeAccess::Writable,
        tree_git: TreeGit::None,
        host_git: HostGit::default(),
        state_paths: state_paths.iter().map(|path| path.to_string()).collect(),
        read_roots: Vec::new(),
    }
}

/// Runs one try of `triage` in `root` with the fake's `confined` scenario and `extra` knobs, on
/// `probe`.
fn run_confined(
    root: &Path,
    probe: SandboxProbe,
    extra: &[&str],
    tweak: impl FnOnce(&mut ClaudeNode),
) -> Finish {
    let args: Vec<&str> = ["--fake-scenario", "confined"]
        .into_iter()
        .chain(extra.iter().copied())
        .collect();
    let mut runner = ClaudeRunner::new(cli(&args, root), base_env(root)).with_sandbox_probe(probe);
    let mut claude_node = node(&definition(), "triage", root, 1);
    tweak(&mut claude_node);
    runner
        .start("run-1", &key("triage"), 1, claude_node)
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(finish) = runner.poll().pop() {
            return finish;
        }
        assert!(Instant::now() < deadline, "the fake did not finish");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn confinement_log(root: &Path) -> String {
    std::fs::read_to_string(root.join("record/nodes/triage/1-1").join(CONFINEMENT_LOG)).unwrap()
}

#[test]
fn an_unconfined_try_is_unchanged_by_confinement() {
    let (finish, root) = run_one("success", |_| {});
    assert!(finish.outcome.is_ok(), "{:?}", finish.outcome);
    assert!(finish.confinement_refusals.is_empty());
    let try_dir = root.path().join("record/nodes/triage/1-1");
    assert!(std::fs::symlink_metadata(try_dir.join(CONFINEMENT_LOG)).is_err());
    assert_eq!(
        std::fs::read_to_string(try_dir.join("system.md")).unwrap(),
        "Task context: the goal.\n"
    );
    // TMPDIR is the base environment's, and no scratch directory was made.
    let env = std::fs::read_to_string(root.path().join("log/env")).unwrap();
    assert!(
        env.lines()
            .any(|line| line == format!("TMPDIR={}", root.path().display())),
        "{env}"
    );
    assert!(std::fs::symlink_metadata(root.path().join("scratch")).is_err());
    // The event a finish records is written as before.
    let event = Event::NodeFinished {
        key: finish.key.clone(),
        try_number: 1,
        result: None,
        failure: None,
        cost_usd: 0.0,
        turns: None,
        elapsed_ms: 0,
        session_id: None,
        confinement_refusals: finish.confinement_refusals,
        tokens: None,
        stop: Default::default(),
    };
    assert!(!event.to_line().contains("confinement_refusals"));
}

#[test]
fn a_confined_try_writes_its_tree_and_state_but_not_home() {
    let root = TempDir::new().unwrap();
    let Some(probe) = real_sandbox(root.path()) else {
        return;
    };
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let outside = root.path().join("outside");
    let finish = run_confined(
        root.path(),
        probe,
        &[
            "--fake-state",
            &state.to_string_lossy(),
            "--fake-outside",
            &outside.to_string_lossy(),
        ],
        |node| node.confinement = Some(job(root.path(), &["~/state"])),
    );
    assert!(finish.outcome.is_ok(), "{:?}", finish.outcome);
    let worktree = root.path().join("worktree");
    assert_eq!(
        std::fs::read_to_string(worktree.join("tree-write")).unwrap(),
        "tree\n"
    );
    assert_eq!(
        std::fs::read_to_string(state.join("state-write")).unwrap(),
        "state\n"
    );
    assert!(std::fs::symlink_metadata(&outside).is_err());
    let refusal = format!("bongos: {RULE}: {}", outside.display());
    assert_eq!(finish.confinement_refusals, vec![refusal.clone()]);
    let log = confinement_log(root.path());
    assert!(log.lines().any(|line| line == "sandboxed"), "{log}");
    assert!(log.lines().any(|line| line == refusal), "{log}");
    let system =
        std::fs::read_to_string(root.path().join("record/nodes/triage/1-1/system.md")).unwrap();
    let line = system.lines().last().unwrap();
    assert!(
        line.contains(&*worktree.canonicalize().unwrap().to_string_lossy()),
        "{line}"
    );
    assert!(
        line.contains(&*state.canonicalize().unwrap().to_string_lossy()),
        "{line}"
    );
    assert!(line.contains(RULE), "{line}");
    assert!(system.starts_with("Task context: the goal.\n"), "{system}");
}

#[test]
fn a_missing_state_path_is_dropped_with_a_warning_and_the_try_starts() {
    let root = TempDir::new().unwrap();
    let log_arg = root.path().join("log").to_string_lossy().into_owned();
    let finish = run_confined(
        root.path(),
        no_sandbox(),
        &["--fake-log", &log_arg],
        |node| node.confinement = Some(job(root.path(), &["~/.missing", ""])),
    );
    assert!(finish.outcome.is_ok(), "{:?}", finish.outcome);
    assert!(root.path().join("worktree/tree-write").exists());
    let log = confinement_log(root.path());
    let missing = root.path().join(".missing");
    assert!(
        log.lines().any(|line| line
            == format!(
                "warning: the agent state path ~/.missing ({}) is dropped: it does not exist",
                missing.display()
            )),
        "{log}"
    );
    assert!(
        log.lines()
            .any(|line| line == format!("not sandboxed: {NO_SANDBOX}")),
        "{log}"
    );
    // Only the tree and the scratch directory are writable; TMPDIR is in the scratch.
    let scratch = root.path().join("scratch/triage/1-1");
    let writable = format!(
        "writable: {}, {}",
        scratch.canonicalize().unwrap().display(),
        root.path()
            .join("worktree")
            .canonicalize()
            .unwrap()
            .display()
    );
    assert!(log.lines().any(|line| line == writable), "{log}");
    let env = std::fs::read_to_string(root.path().join("log/env")).unwrap();
    assert!(
        env.lines()
            .any(|line| line == format!("TMPDIR={}", scratch.join("tmp").display())),
        "{env}"
    );
}

/// Runs host git in `dir` with a clean configuration; its output, or `None` when it failed.
#[allow(
    clippy::disallowed_methods,
    reason = "a test fixture runs git to make a real repository"
)]
fn git(home: &Path, dir: &Path, args: &[&str]) -> Option<String> {
    let isolation = bongos_test_support::git::Isolation::new();
    let output = isolation
        .command_in(dir)
        .env("HOME", home)
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

#[test]
fn a_confined_commit_reaches_the_shared_branch() {
    commit_reaches_the_shared_branch(|_| Some(no_sandbox()));
}

#[test]
fn a_confined_commit_in_the_sandbox_reaches_the_shared_branch() {
    commit_reaches_the_shared_branch(real_sandbox);
}

/// A try with private git in a linked worktree commits there, on the probe `probe` gives for
/// the fixture's root (none: the test skips); the commit is imported into the shared branch.
fn commit_reaches_the_shared_branch(probe: impl FnOnce(&Path) -> Option<SandboxProbe>) {
    let root = TempDir::new().unwrap();
    let home = root.path();
    let Some(probe) = probe(home) else {
        return;
    };
    let repo = home.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    if git(home, &repo, &["init", "-q", "-b", "main"]).is_none() {
        eprintln!("skipped: git is not installed");
        return;
    }
    git(
        home,
        &repo,
        &["commit", "-q", "--allow-empty", "-m", "start"],
    )
    .unwrap();
    let worktree = home.join("worktree");
    git(
        home,
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "run",
            &worktree.to_string_lossy(),
        ],
    )
    .unwrap();
    let common = repo.join(".git");
    let linked = linked_git_dir_from_record(&worktree, &common).unwrap();
    let records = home.join("records");
    std::fs::create_dir_all(&records).unwrap();
    let dot_git = std::fs::read(worktree.join(".git")).unwrap();
    let finish = run_confined(home, probe, &["--fake-commit"], |node| {
        let mut confined = job(home, &[]);
        confined.tree_git = TreeGit::Private;
        confined.host_git = HostGit {
            git_dirs: vec![common.clone(), linked],
            records_dir: Some(records),
            ..HostGit::default()
        };
        node.confinement = Some(confined);
    });
    assert!(finish.outcome.is_ok(), "{:?}", finish.outcome);
    assert_eq!(
        git(home, &repo, &["log", "-1", "--format=%s", "run", "--"]).as_deref(),
        Some("inside")
    );
    assert_eq!(
        git(home, &repo, &["log", "-1", "--format=%s", "main", "--"]).as_deref(),
        Some("start")
    );
    // The worktree is back on shared git.
    assert_eq!(std::fs::read(worktree.join(".git")).unwrap(), dot_git);
    let log = confinement_log(home);
    assert!(
        log.lines()
            .any(|line| line == "git imported: refs/heads/run"),
        "{log}"
    );
}

// The `bongos` MCP server seam (`NodeLaunchExtras`).

use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// A seam that answers like the real one will: an error while the `run/` directory is missing or
/// nothing listens on its socket, else a configuration with a token of its own per launch.
struct FakeSeam {
    run_dir: PathBuf,
    calls: AtomicUsize,
    next: AtomicUsize,
    fail_first: AtomicBool,
    seen: Mutex<Vec<NodeLaunchInfo>>,
}

impl FakeSeam {
    fn new(run_dir: &Path) -> Arc<Self> {
        Arc::new(Self {
            run_dir: run_dir.to_path_buf(),
            calls: AtomicUsize::new(0),
            next: AtomicUsize::new(0),
            fail_first: AtomicBool::new(false),
            seen: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl NodeLaunchExtras for Arc<FakeSeam> {
    fn prepare(&self, node: &NodeLaunchInfo) -> Result<NodeLaunchExtrasOutput, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().unwrap().push(node.clone());
        if self.fail_first.swap(false, Ordering::SeqCst) {
            return Err("transient failure".to_string());
        }
        if !self.run_dir.is_dir() {
            return Err("the bongos server has not started (no run directory)".to_string());
        }
        // A stale socket of a dead process refuses the connection and so never counts.
        UnixStream::connect(self.run_dir.join("bongos.sock"))
            .map_err(|error| format!("nothing listens on the bongos socket: {error}"))?;
        let token = format!("token-{}", self.next.fetch_add(1, Ordering::SeqCst));
        Ok(NodeLaunchExtrasOutput {
            config: format!(r#"{{"mcpServers":{{"bongos":{{"token":"{token}"}}}}}}"#),
            args: Vec::new(),
            env: vec![("BONGOS_MCP_TOKEN".to_string(), token)],
            guard: None,
        })
    }
}

/// The fake's capabilities with `--mcp-config` in its help.
fn caps_with_mcp_config() -> Capabilities {
    let (version, help) = help_of_fake();
    Capabilities::from_help(
        &version,
        &format!("{help}\n  --mcp-config <configs...>\n"),
        &[],
    )
}

fn seam_cli(root: &Path, caps: Capabilities) -> ClaudeCli {
    let log = root.join("log").to_string_lossy().into_owned();
    let args = ["--fake-scenario", "confined", "--fake-log", &log];
    ClaudeCli::check(&command(&args), &ready(caps), &base_env(root)).unwrap()
}

fn seam_runner(root: &Path, caps: Capabilities, seam: Option<&Arc<FakeSeam>>) -> ClaudeRunner {
    let runner =
        ClaudeRunner::new(seam_cli(root, caps), base_env(root)).with_sandbox_probe(no_sandbox());
    match seam {
        Some(seam) => runner.with_launch_extras(Arc::new(seam.clone())),
        None => runner,
    }
}

fn finish_all(runner: &mut ClaudeRunner) -> Vec<Finish> {
    // Polls until every try has finished; a real hang is caught by the test runner's timeout.
    let mut finished = Vec::new();
    while !runner.in_flight().is_empty() {
        finished.extend(runner.poll());
        std::thread::sleep(Duration::from_millis(10));
    }
    finished
}

/// Starts try `try_number` of `triage` and, when it started, waits for it to finish.
fn launch(
    runner: &mut ClaudeRunner,
    root: &Path,
    try_number: u32,
    tweak: impl FnOnce(&mut ClaudeNode),
) -> Result<Finish, Failure> {
    let mut claude_node = node(&definition(), "triage", root, try_number);
    tweak(&mut claude_node);
    runner.start("run-1", &key("triage"), try_number, claude_node)?;
    Ok(finish_all(runner).pop().unwrap())
}

fn argv(root: &Path) -> Vec<String> {
    std::fs::read_to_string(root.join("log/argv"))
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

fn listen(run_dir: &Path) -> UnixListener {
    std::fs::create_dir_all(run_dir).unwrap();
    UnixListener::bind(run_dir.join("bongos.sock")).unwrap()
}

fn config_of(root: &Path, try_number: u32) -> PathBuf {
    root.join(format!("record/nodes/triage/1-{try_number}"))
        .join(MCP_CONFIG_FILE)
}

#[test]
fn the_seam_answering_ok_adds_the_config_and_the_allow_rule_to_the_argv() {
    let root = TempDir::new().unwrap();
    let run_dir = root.path().join("data/run");
    let _server = listen(&run_dir);
    let seam = FakeSeam::new(&run_dir);
    let mut runner = seam_runner(root.path(), caps_with_mcp_config(), Some(&seam));
    let finish = launch(&mut runner, root.path(), 1, |_| {}).unwrap();
    assert!(finish.outcome.is_ok(), "{:?}", finish.outcome);
    let args = argv(root.path());
    let config = args.iter().position(|arg| arg == MCP_CONFIG_FLAG).unwrap();
    assert_eq!(
        args[config + 1],
        config_of(root.path(), 1).to_string_lossy()
    );
    let allowed = args.iter().position(|arg| arg == "--allowedTools").unwrap();
    assert_eq!(args[allowed + 3], MCP_ALLOW, "{args:?}");
    let env = std::fs::read_to_string(root.path().join("log/env")).unwrap();
    assert!(
        env.lines().any(|line| line == "BONGOS_MCP_TOKEN=token-0"),
        "{env}"
    );
    assert_eq!(
        seam.seen.lock().unwrap()[0].try_dir,
        config_of(root.path(), 1).parent().unwrap()
    );

    // The seam saying no (nothing listens) adds neither, and the node still runs.
    drop(_server);
    std::fs::remove_file(run_dir.join("bongos.sock")).unwrap();
    let finish = launch(&mut runner, root.path(), 2, |_| {}).unwrap();
    assert!(finish.outcome.is_ok(), "{:?}", finish.outcome);
    let args = argv(root.path());
    assert!(
        !args
            .iter()
            .any(|arg| arg == MCP_CONFIG_FLAG || arg == MCP_ALLOW),
        "{args:?}"
    );
    assert!(!config_of(root.path(), 2).exists());
    // No seam at all is the same as a seam saying no.
    let mut bare = seam_runner(root.path(), caps_with_mcp_config(), None);
    let finish = launch(&mut bare, root.path(), 3, |_| {}).unwrap();
    assert!(finish.outcome.is_ok(), "{:?}", finish.outcome);
    assert!(!argv(root.path()).iter().any(|arg| arg == MCP_CONFIG_FLAG));

    // The pure argv function: with no allowed tools the rule still gets its flag.
    let cli = cli(&[], root.path());
    let mut claude_node = node(&definition(), "triage", root.path(), 1);
    claude_node.caps.allowed_tools.clear();
    let extra = vec!["--x".to_string()];
    let args = cli.args_with(
        &claude_node,
        Path::new("/s"),
        Some((Path::new("/c.json"), &extra)),
    );
    let allowed = args.iter().position(|arg| arg == "--allowedTools").unwrap();
    assert_eq!(args[allowed + 1], MCP_ALLOW);
    assert!(args.iter().any(|arg| arg == "--x"));
    assert!(
        !cli.args(&claude_node, Path::new("/s"))
            .iter()
            .any(|arg| arg == MCP_ALLOW)
    );
}

#[test]
fn the_config_file_is_private_and_outside_the_writable_roots() {
    let root = TempDir::new().unwrap();
    let run_dir = root.path().join("data/run");
    let _server = listen(&run_dir);
    let seam = FakeSeam::new(&run_dir);
    let mut runner = seam_runner(root.path(), caps_with_mcp_config(), Some(&seam));
    let finish = launch(&mut runner, root.path(), 1, |node| {
        node.confinement = Some(job(root.path(), &[]));
    })
    .unwrap();
    assert!(finish.outcome.is_ok(), "{:?}", finish.outcome);
    let config = config_of(root.path(), 1);
    let mode = std::fs::metadata(&config).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert!(
        std::fs::read_to_string(&config)
            .unwrap()
            .contains("token-0")
    );
    let log = confinement_log(root.path());
    let writable = log
        .lines()
        .find_map(|line| line.strip_prefix("writable: "))
        .unwrap();
    let config = config.canonicalize().unwrap();
    for rootdir in writable.split(", ") {
        assert!(
            !config.starts_with(rootdir),
            "{config:?} is under {rootdir}"
        );
    }
}

#[test]
fn an_error_fails_only_the_nodes_declaring_an_outcome_channel() {
    let root = TempDir::new().unwrap();
    let run_dir = root.path().join("data/run");
    let seam = FakeSeam::new(&run_dir);
    let mut runner = seam_runner(root.path(), caps_with_mcp_config(), Some(&seam));
    // First use: there is no run directory yet.
    let finish = launch(&mut runner, root.path(), 1, |_| {}).unwrap();
    assert!(finish.outcome.is_ok(), "{:?}", finish.outcome);
    assert!(!argv(root.path()).iter().any(|arg| arg == MCP_CONFIG_FLAG));
    let refusal = launch(&mut runner, root.path(), 2, |node| {
        node.outcome_channel = true
    })
    .unwrap_err();
    assert_eq!(refusal.reason, FailureReason::McpServerUnavailable);
    assert!(
        refusal.detail.starts_with("needs the bongos MCP server: "),
        "{}",
        refusal.detail
    );
    assert!(runner.in_flight().is_empty());

    // A stale socket of a dead process does not pass the connect check either.
    std::fs::create_dir_all(&run_dir).unwrap();
    drop(UnixListener::bind(run_dir.join("bongos.sock")).unwrap());
    let finish = launch(&mut runner, root.path(), 3, |_| {}).unwrap();
    assert!(finish.outcome.is_ok(), "{:?}", finish.outcome);
    assert!(!argv(root.path()).iter().any(|arg| arg == MCP_CONFIG_FLAG));
    let refusal = launch(&mut runner, root.path(), 4, |node| {
        node.outcome_channel = true
    })
    .unwrap_err();
    assert!(
        refusal.detail.contains("nothing listens"),
        "{}",
        refusal.detail
    );

    // With a live server the declaring node starts.
    std::fs::remove_file(run_dir.join("bongos.sock")).unwrap();
    let _server = listen(&run_dir);
    let finish = launch(&mut runner, root.path(), 5, |node| {
        node.outcome_channel = true
    })
    .unwrap();
    assert!(finish.outcome.is_ok(), "{:?}", finish.outcome);
    assert!(argv(root.path()).iter().any(|arg| arg == MCP_CONFIG_FLAG));
}

#[test]
fn excluding_bongos_skips_the_seam() {
    let root = TempDir::new().unwrap();
    let run_dir = root.path().join("data/run");
    let _server = listen(&run_dir);
    let seam = FakeSeam::new(&run_dir);
    let mut runner = seam_runner(root.path(), caps_with_mcp_config(), Some(&seam));
    let finish = launch(&mut runner, root.path(), 1, |node| {
        node.mcp_exclude = vec!["bongos".to_string()];
    })
    .unwrap();
    assert!(finish.outcome.is_ok(), "{:?}", finish.outcome);
    assert_eq!(seam.calls(), 0);
    let args = argv(root.path());
    assert!(!args.iter().any(|arg| arg == MCP_CONFIG_FLAG), "{args:?}");
    let allowed = args.iter().position(|arg| arg == "--allowedTools").unwrap();
    let denied = args
        .iter()
        .position(|arg| arg == "--disallowedTools")
        .unwrap();
    assert!(
        !args[allowed..denied].contains(&MCP_ALLOW.to_string()),
        "{args:?}"
    );
    // Excluded and declared: the node cannot have its channel.
    let refusal = launch(&mut runner, root.path(), 2, |node| {
        node.mcp_exclude = vec!["bongos".to_string()];
        node.outcome_channel = true;
    })
    .unwrap_err();
    assert!(refusal.detail.contains("mcp_exclude"), "{}", refusal.detail);
    assert_eq!(seam.calls(), 0);
}

#[test]
fn a_cli_without_mcp_config_gives_an_error_only_declared_nodes_feel() {
    let root = TempDir::new().unwrap();
    let run_dir = root.path().join("data/run");
    let _server = listen(&run_dir);
    let seam = FakeSeam::new(&run_dir);
    let mut runner = seam_runner(root.path(), fake_caps(), Some(&seam));
    let finish = launch(&mut runner, root.path(), 1, |_| {}).unwrap();
    assert!(finish.outcome.is_ok(), "{:?}", finish.outcome);
    assert!(!argv(root.path()).iter().any(|arg| arg == MCP_CONFIG_FLAG));
    let refusal = launch(&mut runner, root.path(), 2, |node| {
        node.outcome_channel = true
    })
    .unwrap_err();
    assert!(
        refusal.detail.ends_with("claude lacks --mcp-config"),
        "{}",
        refusal.detail
    );
    assert_eq!(seam.calls(), 0);
    // `--mcp-config` stays optional: the CLI check still accepts the fake.
    assert!(!crate::runner_claude::REQUIRED_FLAGS.contains(&MCP_CONFIG_FLAG));
}

/// What a confined client sees of a `<data dir>/run/` directory, or `None` when the OS sandbox is
/// not available here. The directory holds a live socket, a stale one (its server is gone), a
/// file to unlink and nothing else; the sandbox does not list it as writable.
fn confined_client_of_run_dir() -> Option<String> {
    let root = TempDir::new().unwrap();
    let probe = real_sandbox(root.path())?;
    let run_dir = root.path().join("data/run");
    let _server = listen(&run_dir);
    drop(UnixListener::bind(run_dir.join("stale.sock")).unwrap());
    std::fs::write(run_dir.join("victim"), "x").unwrap();
    if run_dir.join("bongos.sock").as_os_str().len() > 100 {
        eprintln!("skipped: the socket path is too long");
        return None;
    }
    let dir = run_dir.to_string_lossy().into_owned();
    let finish = run_confined(root.path(), probe, &["--fake-run-dir", &dir], |node| {
        node.confinement = Some(job(root.path(), &[]));
    });
    assert!(finish.outcome.is_ok(), "{:?}", finish.outcome);
    assert!(run_dir.join("victim").exists());
    assert!(!run_dir.join("new").exists());
    Some(std::fs::read_to_string(root.path().join("worktree/run-dir-result")).unwrap())
}

#[test]
fn a_confined_node_connects_to_the_socket_in_the_run_directory() {
    let Some(result) = confined_client_of_run_dir() else {
        return;
    };
    assert!(result.lines().any(|line| line == "connect=ok"), "{result}");
    // A stale socket never connects.
    assert!(result.lines().any(|line| line == "stale=fail"), "{result}");
}

#[test]
fn a_confined_node_cannot_change_the_run_directory() {
    let Some(result) = confined_client_of_run_dir() else {
        return;
    };
    assert!(result.lines().any(|line| line == "unlink=fail"), "{result}");
    assert!(result.lines().any(|line| line == "create=fail"), "{result}");
}

#[test]
fn a_transient_error_costs_one_launch_and_concurrent_launches_get_distinct_configs() {
    let root = TempDir::new().unwrap();
    let run_dir = root.path().join("data/run");
    let _server = listen(&run_dir);
    let seam = FakeSeam::new(&run_dir);
    seam.fail_first.store(true, Ordering::SeqCst);
    let mut runner = seam_runner(root.path(), caps_with_mcp_config(), Some(&seam));
    let finish = launch(&mut runner, root.path(), 1, |_| {}).unwrap();
    assert!(finish.outcome.is_ok(), "{:?}", finish.outcome);
    assert!(!config_of(root.path(), 1).exists());
    // The refusal was not cached: two launches at once both ask again and both succeed.
    for try_number in [2, 3] {
        let claude_node = node(&definition(), "triage", root.path(), try_number);
        runner
            .start("run-1", &key("triage"), try_number, claude_node)
            .unwrap();
    }
    for finish in finish_all(&mut runner) {
        assert!(finish.outcome.is_ok(), "{:?}", finish.outcome);
    }
    assert_eq!(seam.calls(), 3);
    let first = std::fs::read_to_string(config_of(root.path(), 2)).unwrap();
    let second = std::fs::read_to_string(config_of(root.path(), 3)).unwrap();
    assert_ne!(first, second);
    assert_ne!(config_of(root.path(), 2), config_of(root.path(), 3));
}

/// The stream of a clean run whose final event has `text` and, when given, a structured output.
fn stream_of(text: &str, structured: Option<Value>) -> String {
    let mut result = json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "result": text,
        "session_id": SESSION,
        "total_cost_usd": 0.01,
    });
    if let Some(structured) = structured {
        result["structured_output"] = structured;
    }
    format!("{result}\n")
}

fn classify_text(node: &ClaudeNode, stream: &str) -> Result<Value, bongos_workflow_model::Failure> {
    classify(
        &key("triage"),
        node,
        "claude",
        true,
        stream,
        "",
        Exit::Code(0),
    )
    .outcome
}

#[test]
fn a_fenced_block_after_prose_is_the_result() {
    let root = TempDir::new().unwrap();
    let node = node(&definition(), "triage", root.path(), 1);
    let text = "Looks small.\n\n```json\n{\"mode\": \"one-shot\", \"why\": \"tiny\"}\n```\n";
    let value = classify_text(&node, &stream_of(text, None)).unwrap();
    assert_eq!(value, json!({ "mode": "one-shot", "why": "tiny" }));
}

#[test]
fn a_fenced_result_that_fails_the_schema_names_the_path_and_value() {
    let root = TempDir::new().unwrap();
    let node = node(&definition(), "triage", root.path(), 1);
    let text = "```json\n{\"mode\": \"maybe\", \"why\": \"tiny\"}\n```";
    let failure = classify_text(&node, &stream_of(text, None)).unwrap_err();
    assert_eq!(failure.reason, FailureReason::NodeOutputInvalid);
    assert!(
        failure.detail.contains("`/mode`") && failure.detail.contains("\"maybe\""),
        "{}",
        failure.detail
    );
}

#[test]
fn engine_fields_pass_the_schema_and_stay_in_the_result() {
    let root = TempDir::new().unwrap();
    let mut node = node(&definition(), "triage", root.path(), 1);
    let plain = classify_text(
        &node,
        &stream_of(
            "",
            Some(
                json!({ "mode": "planned", "why": "w", "bongos_stop": { "item": "a", "detail": "b" } }),
            ),
        ),
    );
    assert!(plain.is_err(), "the plain schema refuses engine fields");
    node.schema = std::sync::Arc::new(node.schema.with_engine_fields(false).unwrap());
    let value = classify_text(
        &node,
        &stream_of(
            "",
            Some(json!({ "mode": "planned", "why": "w", "bongos_stop": { "item": "a", "detail": "b" } })),
        ),
    )
    .unwrap();
    assert_eq!(value["bongos_stop"], json!({ "item": "a", "detail": "b" }));
    assert_eq!(value["mode"], "planned");
}

#[test]
fn a_fenced_result_node_gets_no_json_schema_flag() {
    let home = TempDir::new().unwrap();
    let cli = cli(&[], home.path());
    let root = TempDir::new().unwrap();
    let mut node = node(&definition(), "triage", root.path(), 1);
    assert!(
        cli.args(&node, Path::new("system.md"))
            .contains(&"--json-schema".to_string())
    );
    node.fenced = true;
    let args = cli.args(&node, Path::new("system.md"));
    assert!(!args.contains(&"--json-schema".to_string()));
    assert!(args.contains(&"--append-system-prompt-file".to_string()));
}

#[test]
fn a_routed_effort_is_passed_only_when_the_cli_lists_it() {
    let root = TempDir::new().unwrap();
    let definition = definition();
    let mut claude_node = node(&definition, "triage", root.path(), 1);
    claude_node.caps.effort = Some("high".to_string());
    let system = Path::new("/record/system.md");
    let mut cli = cli(&["--fake-scenario", "success"], root.path());
    let value_after = |args: &[String]| {
        args.iter()
            .position(|arg| arg == "--effort")
            .map(|at| args[at + 1].clone())
    };
    // The fake's help lists no `--effort`.
    assert_eq!(value_after(&cli.args(&claude_node, system)), None);
    cli.caps = Capabilities::from_names(cli.caps.version(), &["--effort"], &[]);
    assert_eq!(
        value_after(&cli.args(&claude_node, system)).as_deref(),
        Some("high")
    );
    claude_node.caps.effort = None;
    assert_eq!(value_after(&cli.args(&claude_node, system)), None);
}

fn settings_cli(root: &Path, extra: &[&str]) -> ClaudeCli {
    let (version, help) = help_of_fake();
    let help = format!("{help}  --settings <file-or-json>\n");
    let caps = Capabilities::from_help(&version, &help, &[]);
    ClaudeCli::check(&command(extra), &ready(caps), &base_env(root)).unwrap()
}

fn hook() -> WorkAheadHook {
    WorkAheadHook {
        program: PathBuf::from("/opt/bongos/bongos"),
    }
}

fn policy_of_node() -> crate::tool_policy::StepPolicy {
    crate::tool_policy::StepPolicy {
        file: bongos_unattended_model::policy::PolicyFile::default(),
        hook_program: Some(PathBuf::from("/opt/bongos/bongos")),
    }
}

/// Runs one try of `claude_node` to its end on the fake and returns its settings file, if any.
fn settings_written_by_a_try(root: &Path, claude_node: ClaudeNode) -> Option<String> {
    let settings = claude_node.try_dir.join("claude-settings.json");
    let cli = settings_cli(root, &["--fake-scenario", "success"]);
    let mut runner = ClaudeRunner::new(cli, base_env(root));
    runner
        .start("run-1", &key("triage"), 1, claude_node)
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if runner.poll().pop().is_some() {
            break;
        }
        assert!(Instant::now() < deadline, "the fake did not finish");
        std::thread::sleep(Duration::from_millis(10));
    }
    std::fs::read_to_string(settings).ok()
}

#[test]
fn argv_of_a_work_ahead_try_with_no_policy_carries_the_settings_file() {
    let root = TempDir::new().unwrap();
    let mut claude_node = node(&definition(), "triage", root.path(), 1);
    let cli = settings_cli(root.path(), &["--verbose"]);
    let system = Path::new("/record/system.md");
    let plain = cli.args(&claude_node, system);
    assert!(!plain.contains(&"--settings".to_string()));

    claude_node.work_ahead = Some(hook());
    assert!(cli.runs_hook(&claude_node));
    let args = cli.args(&claude_node, system);
    let at = args.iter().position(|arg| arg == "--settings").unwrap();
    assert_eq!(
        Path::new(&args[at + 1]),
        claude_node.try_dir.join("claude-settings.json")
    );
    assert_eq!(args.last().map(String::as_str), Some("--verbose"));
    assert_eq!(cli.policy_refusal(&claude_node), None);

    // A policy try gets the same arguments with or without a record.
    claude_node.policy = Some(policy_of_node());
    let with_record = cli.args(&claude_node, system);
    claude_node.work_ahead = None;
    assert_eq!(cli.args(&claude_node, system), with_record);
}

#[test]
fn a_cli_without_the_settings_flag_gets_no_work_ahead_hook_and_no_refusal() {
    let root = TempDir::new().unwrap();
    let mut claude_node = node(&definition(), "triage", root.path(), 1);
    claude_node.work_ahead = Some(hook());
    let (version, help) = help_of_fake();
    let help = help.replace("--settings", "--no-such-flag");
    let caps = Capabilities::from_help(&version, &help, &[]);
    let cli = ClaudeCli::check(&command(&[]), &ready(caps), &base_env(root.path())).unwrap();
    assert!(!cli.runs_hook(&claude_node));
    assert_eq!(cli.policy_refusal(&claude_node), None);
    assert!(
        !cli.args(&claude_node, Path::new("/record/system.md"))
            .contains(&"--settings".to_string())
    );
}

#[test]
fn a_try_with_no_policy_and_a_record_writes_the_two_work_ahead_entries() {
    let root = TempDir::new().unwrap();
    let mut claude_node = node(&definition(), "triage", root.path(), 1);
    claude_node.work_ahead = Some(hook());
    let command =
        enforcement::work_ahead_command(Path::new("/opt/bongos/bongos"), &claude_node.try_dir);
    let text = settings_written_by_a_try(root.path(), claude_node).expect("a settings file");
    let settings: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(settings, enforcement::settings_json(None, Some(&command)));
    let hooks = &settings["hooks"];
    assert_eq!(hooks["PreToolUse"].as_array().unwrap().len(), 1);
    assert_eq!(hooks["PreToolUse"][0]["hooks"][0]["command"], command);
    assert_eq!(hooks["Stop"][0]["hooks"][0]["command"], command);
    assert!(command.contains(" --work-ahead-hook "), "{command}");
}

#[test]
fn a_try_with_a_policy_and_a_record_writes_the_policy_entry_and_both_work_ahead_entries() {
    let root = TempDir::new().unwrap();
    let mut claude_node = node(&definition(), "triage", root.path(), 1);
    claude_node.policy = Some(policy_of_node());
    claude_node.work_ahead = Some(hook());
    let try_dir = claude_node.try_dir.clone();
    let policy = enforcement::hook_command(
        Path::new("/opt/bongos/bongos"),
        &enforcement::PolicyFiles::location(&try_dir),
    );
    let work_ahead = enforcement::work_ahead_command(Path::new("/opt/bongos/bongos"), &try_dir);
    let text = settings_written_by_a_try(root.path(), claude_node).expect("a settings file");
    let settings: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        settings,
        enforcement::settings_json(Some(&policy), Some(&work_ahead))
    );
    let hooks = &settings["hooks"];
    assert_eq!(hooks["PreToolUse"].as_array().unwrap().len(), 2);
    assert_eq!(hooks["PreToolUse"][0]["hooks"][0]["command"], policy);
    assert_eq!(hooks["PreToolUse"][1]["hooks"][0]["command"], work_ahead);
    assert_eq!(hooks["Stop"][0]["hooks"][0]["command"], work_ahead);
}

#[test]
fn a_policy_try_with_no_record_writes_the_settings_it_always_wrote() {
    let root = TempDir::new().unwrap();
    let mut claude_node = node(&definition(), "triage", root.path(), 1);
    claude_node.policy = Some(policy_of_node());
    let try_dir = claude_node.try_dir.clone();
    let policy = enforcement::hook_command(
        Path::new("/opt/bongos/bongos"),
        &enforcement::PolicyFiles::location(&try_dir),
    );
    let text = settings_written_by_a_try(root.path(), claude_node).expect("a settings file");
    let before = serde_json::to_string_pretty(&serde_json::json!({
        "disableAllHooks": false,
        "hooks": {
            "PreToolUse": [{
                "matcher": "*",
                "hooks": [{ "type": "command", "command": policy }],
            }],
        },
    }))
    .unwrap();
    assert_eq!(text, before);
    assert!(!text.contains("Stop"));
}

// A refused or expired agent token is a logged-out agent, in each of the CLI's wordings; text
// that only mentions a number or the word "token" is not.
#[test]
fn says_logged_out_knows_the_auth_error_wordings() {
    for said in [
        "Not logged in · Please run /login",
        "Invalid API key · Please run /login",
        r#"API Error: 401 {"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#,
        "Failed to authenticate. API Error: 401 Unauthorized",
        "OAuth token has expired. Please obtain a new token or refresh your existing token.",
        "OAuth token revoked · Please run /login",
        "Your OAuth token has been revoked",
        "error: HTTP 401",
        "request failed with status 401",
        "Error 401: invalid token",
        "AUTHENTICATION_ERROR",
        "noise\nAPI Error: 401 {\"error\":{\"type\":\"authentication_error\"}}",
    ] {
        assert!(says_logged_out(said), "{said}");
    }
    for said in [
        "",
        "the build finished in 401 seconds",
        "wrote 401 lines to src/main.rs",
        "the token budget was exceeded",
        "renamed the OAuth token refresh helper",
        "error: expected one of 401 items",
        "logged in as the bot",
        "status 4012",
        "error 4010",
        "got 401 lines\nthe api key is set",
        "the test checks that an expired session is reported",
    ] {
        assert!(!says_logged_out(said), "{said}");
    }
}

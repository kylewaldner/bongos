//! Tests of the agent node kind: what a node start puts on the Claude CLI's command line and
//! stdin, run against `test-fixtures/fake-claude-headless`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use bongos_chat::model::{Agent, Capabilities};
use bongos_chat::{AgentCommand, Health, HealthState};
use bongos_confine::RULE;
use bongos_workflow_model::definition::AgentKind;
use bongos_workflow_model::record::{ClosedGate, Route, RoutedTry};
use bongos_workflow_model::{Failure, FailureReason, NodeKey, RunState, parse};
use serde_json::json;
use tempfile::TempDir;

use crate::agent_confinement::{AgentConfinementSettings, CONFINEMENT_LOG};
use crate::dispatch::{NodeKind, RunnerSnapshot};
use crate::dispatch_agent::AgentNodes;
use crate::dispatch_tests::binding;
use crate::runner_claude::{AgentDefaults, ClaudeCli};
use crate::runtime::{NodeStart, RunBinding};

const FAKE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/test-fixtures/fake-claude-headless"
);

const FLOW: &str = r#"
schema = 1
name = "flow"
start = "triage"

[defaults]
model = "haiku"
allowed_tools = ["Read", "mcp__github__*"]
max_turns = 3
max_cost_usd = 0.5

[nodes.triage]
kind = "agent"
prompt = "triage.md"
output = { why = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

// A test reads the fake's `--version` and `--help` once; blocking the thread is fine here.
#[allow(clippy::disallowed_methods)]
fn fake_cli(log: &Path, home: &Path) -> Result<ClaudeCli, Failure> {
    let run = |arg: &str| {
        String::from_utf8(Command::new(FAKE).arg(arg).output().unwrap().stdout).unwrap()
    };
    let caps = Capabilities::from_help(&run("--version"), &run("--help"), &[]);
    let health = Health {
        agent: Agent::Claude,
        state: HealthState::Ready {
            version: caps.version().to_string(),
            login_checked: true,
        },
        fix: String::new(),
        caps: Some(caps),
        chat_caps: None,
    };
    ClaudeCli::check(
        &AgentCommand {
            command: FAKE.to_string(),
            extra_args: vec!["--fake-log".to_string(), log.to_string_lossy().into_owned()],
        },
        &health,
        &env(home),
    )
}

fn env(home: &Path) -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            "PATH".to_string(),
            std::env::var("PATH").unwrap_or_default(),
        ),
        ("HOME".to_string(), home.to_string_lossy().into_owned()),
    ])
}

struct World {
    root: TempDir,
    binding: RunBinding,
    snapshot: RunnerSnapshot,
}

fn world() -> World {
    let root = TempDir::new().unwrap();
    let binding = binding(root.path(), "flow");
    fs::create_dir_all(binding.task_dir.as_path()).unwrap();
    fs::write(binding.task_dir.join("task.toml"), "schema = 1\nid = \"task\"\ngoal = \"Add login\"\nkind = \"other\"\nstatus = \"open\"\ncreated = 2026-01-01T00:00:00Z\n").unwrap();
    fs::create_dir_all(&binding.worktree.path).unwrap();
    let prompts = binding.attempt_dir.join("definition/0");
    fs::create_dir_all(&prompts).unwrap();
    fs::write(prompts.join("triage.md"), "Triage {{inputs.topic}}.\n").unwrap();
    let mut binding = binding;
    binding.inputs.push(bongos_workflow_model::inputs::Input {
        name: "topic".to_string(),
        value: Some(bongos_workflow_model::inputs::InputValue::Text(
            "the login bug".to_string(),
        )),
        source: "literal:the login bug".to_string(),
        missing: false,
    });
    let snapshot = RunnerSnapshot {
        agents: AgentDefaults::default(),
        claude: Some(fake_cli(&root.path().join("log"), root.path())),
        mcp_installed: BTreeMap::from([(
            AgentKind::Claude,
            BTreeSet::from(["github".to_string()]),
        )]),
        mcp_exclude: Vec::new(),
        base_env: env(root.path()),
        prerequisite: true,
        ..RunnerSnapshot::default()
    };
    World {
        root,
        binding,
        snapshot,
    }
}

/// Starts `triage` and waits for it to end; the failure of the start, or the argv and stdin the
/// fake logged.
fn run(
    world: &World,
    state: &RunState,
    budget_left_usd: Option<f64>,
) -> Result<(Vec<String>, String), Failure> {
    run_flow(world, state, budget_left_usd, FLOW)
}

fn run_flow(
    world: &World,
    state: &RunState,
    budget_left_usd: Option<f64>,
    flow: &str,
) -> Result<(Vec<String>, String), Failure> {
    run_routed(world, state, budget_left_usd, flow, None)
}

fn run_routed(
    world: &World,
    state: &RunState,
    budget_left_usd: Option<f64>,
    flow: &str,
    routed: Option<RoutedTry>,
) -> Result<(Vec<String>, String), Failure> {
    let definition = parse(flow).unwrap();
    let key = NodeKey::new("triage", 1);
    let mut kind = AgentNodes::default();
    kind.start(
        &NodeStart {
            run: "run-1",
            definition: &definition,
            key: &key,
            try_number: 1,
            state,
            budget_left_usd,
            binding: Some(&world.binding),
            grant: None,
            resume: None,
            reply: None,
            routed,
            frozen: None,
        },
        &world.binding,
        &world.snapshot,
    )?;
    let deadline = Instant::now() + Duration::from_secs(20);
    while kind.poll().is_empty() {
        assert!(Instant::now() < deadline, "the fake did not finish");
        std::thread::sleep(Duration::from_millis(20));
    }
    let log = world.root.path().join("log");
    let argv = fs::read_to_string(log.join("argv"))
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    Ok((argv, fs::read_to_string(log.join("stdin")).unwrap()))
}

fn after<'a>(argv: &'a [String], flag: &str) -> &'a str {
    let at = argv.iter().position(|arg| arg == flag).unwrap();
    &argv[at + 1]
}

#[test]
fn a_node_gets_its_rendered_prompt_and_caps() {
    let world = world();
    let (argv, stdin) = run(&world, &RunState::default(), None).unwrap();
    assert_eq!(stdin, "Triage the login bug.\n");
    assert_eq!(after(&argv, "--model"), "haiku");
    assert_eq!(after(&argv, "--max-turns"), "3");
    assert_eq!(after(&argv, "--max-budget-usd"), "0.5");
    let system = fs::read_to_string(after(&argv, "--append-system-prompt-file")).unwrap();
    assert!(system.contains("Goal: Add login"), "{system}");
    // The try's record directory follows the record layout.
    assert!(
        world
            .binding
            .attempt_dir
            .join("nodes/triage/1-1/prompt.md")
            .is_file()
    );
}

#[test]
fn a_revision_comment_reaches_the_prompt() {
    let world = world();
    let key = NodeKey::new("triage", 1);
    let mut state = RunState::default();
    state.closed_gates.push(ClosedGate {
        key,
        by: "person".to_string(),
        edit: None,
        comment: Some("name the file".to_string()),
        person_only: false,
    });
    let (_, stdin) = run(&world, &state, None).unwrap();
    assert!(stdin.starts_with("Triage the login bug."), "{stdin}");
    assert!(
        stdin.contains("Revision requested:\nname the file"),
        "{stdin}"
    );
}

#[test]
fn an_earlier_result_fills_a_node_name() {
    let mut world = world();
    let prompts = world.binding.attempt_dir.join("definition/0");
    fs::write(prompts.join("triage.md"), "{{nodes.plan.why}}\n").unwrap();
    world.snapshot.mcp_exclude = Vec::new();
    let mut state = RunState::default();
    state
        .finished
        .push(bongos_workflow_model::record::FinishedNode {
            key: NodeKey::new("plan", 1),
            try_number: 1,
            result: Some(json!({ "why": "small" })),
            failure: None,
            cost_usd: 0.0,
            turns: None,
            elapsed_ms: 0,
            session_id: None,
            tokens: None,
            stop: Default::default(),
            had_start: true,
        });
    let (_, stdin) = run(&world, &state, None).unwrap();
    assert_eq!(stdin, "small\n");
}

#[test]
fn a_missing_allowed_server_fails_naming_it() {
    let mut world = world();
    world.snapshot.mcp_installed.clear();
    let failure = run(&world, &RunState::default(), None).unwrap_err();
    assert_eq!(failure.reason, FailureReason::McpServerUnavailable);
    assert!(failure.detail.contains("github"), "{}", failure.detail);
}

#[test]
fn a_variable_bound_to_an_engine_only_secret_fails_the_agent_node() {
    let mut world = world();
    world.binding.setup.env = vec![bongos_workflow_model::EnvEdit::Refused {
        name: "WAKE".to_string(),
        secret: "WAKE_TOKEN".to_string(),
    }];
    let failure = run(&world, &RunState::default(), None).unwrap_err();
    assert_eq!(failure.reason, FailureReason::PolicyUnenforced);
    assert!(failure.detail.contains("WAKE_TOKEN"), "{}", failure.detail);
    assert_eq!(failure.node, Some(NodeKey::new("triage", 1)));
}

#[test]
fn the_run_budget_lowers_the_cost_cap() {
    let world = world();
    let (argv, _) = run(&world, &RunState::default(), Some(0.25)).unwrap();
    assert_eq!(after(&argv, "--max-budget-usd"), "0.25");
}

#[test]
fn a_failed_cli_check_fails_the_node_with_its_failure() {
    let mut world = world();
    let check = Failure::new(
        FailureReason::AgentNotInstalledOrLoggedOut,
        None,
        "install Claude Code",
    );
    world.snapshot.claude = Some(Err(check));
    let failure = run(&world, &RunState::default(), None).unwrap_err();
    assert_eq!(failure.reason, FailureReason::AgentNotInstalledOrLoggedOut);
    assert_eq!(failure.detail, "install Claude Code");
    assert_eq!(failure.node, Some(NodeKey::new("triage", 1)));
}

#[test]
fn a_node_is_confined_only_while_agent_steps_is_on() {
    let definition = parse(FLOW).unwrap();
    let key = NodeKey::new("triage", 1);
    for agent_steps in [false, true] {
        let mut world = world();
        world.snapshot.agent_confinement = AgentConfinementSettings {
            agent_steps,
            claude_state_paths: vec!["~/.claude".to_string()],
            codex_state_paths: Vec::new(),
        };
        let mut kind = AgentNodes::default();
        let state = RunState::default();
        kind.start(
            &NodeStart {
                run: "run-1",
                definition: &definition,
                key: &key,
                try_number: 1,
                state: &state,
                budget_left_usd: None,
                binding: Some(&world.binding),
                grant: None,
                resume: None,
                reply: None,
                routed: None,
                frozen: None,
            },
            &world.binding,
            &world.snapshot,
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        // The fake's recorded result does not fit this flow's output; only the start matters.
        while kind.poll().is_empty() {
            assert!(Instant::now() < deadline, "the fake did not finish");
            std::thread::sleep(Duration::from_millis(20));
        }
        let try_dir = world.binding.attempt_dir.join("nodes/triage/1-1");
        let system = fs::read_to_string(try_dir.join("system.md")).unwrap();
        let log = try_dir.join(CONFINEMENT_LOG);
        let scratch = world.binding.worktree.run_dir.join("scratch/triage");
        if agent_steps {
            let tree = world.binding.worktree.path.canonicalize().unwrap();
            let line = system.lines().last().unwrap();
            assert!(line.contains(&*tree.to_string_lossy()), "{line}");
            assert!(line.contains(RULE), "{line}");
            // `~/.claude` does not exist in the fixture's HOME: dropped with a warning.
            let text = fs::read_to_string(&log).unwrap();
            assert!(
                text.starts_with("warning: the agent state path ~/.claude"),
                "{text}"
            );
            assert!(scratch.is_dir());
        } else {
            assert!(!system.contains(RULE), "{system}");
            assert!(fs::symlink_metadata(&log).is_err());
            assert!(fs::symlink_metadata(&scratch).is_err());
        }
    }
}

// A task of a new-format project has no `task.toml` in its files folder: its agents take their
// context from the task the work tree joined (`RunSetup.task_source`), with the definition's
// `task.toml` as the task file and the group's goal.
#[test]
fn an_agent_of_a_new_format_task_takes_its_context_from_the_joined_task() {
    let root = TempDir::new().unwrap();
    let mut binding = binding(root.path(), "single");
    fs::create_dir_all(&binding.task_dir).unwrap();
    let definition = root.path().join("definitions/tasks/cart-totals/task.toml");
    let file =
        bongos_work_model::TaskFile::new("Cart totals add up", bongos_work_model::Kind::Other);
    binding.setup.task_source = Some(crate::runtime::TaskSource {
        task_toml: definition.clone(),
        file,
        parent_goal: Some("Storefront".to_string()),
    });
    let text = crate::dispatch_agent::system_for(&binding).unwrap();
    assert!(text.contains("Goal: Cart totals add up\n"), "{text}");
    assert!(
        text.contains(&format!("Task file: {}\n", definition.display())),
        "{text}"
    );
    assert!(
        text.contains(&format!("Task directory: {}\n", binding.task_dir.display())),
        "{text}"
    );
    assert!(text.contains("Group goal: Storefront\n"), "{text}");

    // Without the joined task the files folder, which holds no `task.toml`, cannot be read.
    binding.setup.task_source = None;
    assert!(crate::dispatch_agent::system_for(&binding).is_err());
}

#[test]
fn every_agent_result_schema_offers_the_engine_fields() {
    let world = world();
    let (argv, _) = run(&world, &RunState::default(), None).unwrap();
    let schema: serde_json::Value = serde_json::from_str(after(&argv, "--json-schema")).unwrap();
    for name in ["why", "bongos_decisions", "bongos_question", "bongos_stop"] {
        assert!(schema["properties"].get(name).is_some(), "{name}");
    }
    assert_eq!(schema["required"], json!(["why"]));
    assert!(schema["properties"].get("bongos_failure").is_none());
}

#[test]
fn the_system_file_gets_the_result_text_for_the_runs_unattended_value() {
    for unattended in [true, false] {
        let mut world = world();
        world.snapshot.unattended_texts = crate::dispatch::UnattendedTexts {
            unattended: "TEXT-ON".to_string(),
            attended: "TEXT-OFF".to_string(),
            prerequisite: String::new(),
        };
        world.binding.setup.facts.unattended = unattended;
        let (argv, _) = run(&world, &RunState::default(), None).unwrap();
        let system = fs::read_to_string(after(&argv, "--append-system-prompt-file")).unwrap();
        assert!(system.contains("Goal: Add login"), "{system}");
        assert_eq!(system.contains("TEXT-ON"), unattended, "{system}");
        assert_eq!(system.contains("TEXT-OFF"), !unattended, "{system}");
    }
}

#[test]
fn the_prerequisite_text_is_appended_only_while_the_setting_is_on() {
    for enabled in [true, false] {
        let mut world = world();
        world.snapshot.unattended_texts = crate::dispatch::UnattendedTexts {
            unattended: "TEXT-ON".to_string(),
            attended: "TEXT-OFF".to_string(),
            prerequisite: "ABOUT-PREREQ".to_string(),
        };
        world.snapshot.prerequisite = enabled;
        let (argv, _) = run(&world, &RunState::default(), None).unwrap();
        let system = fs::read_to_string(after(&argv, "--append-system-prompt-file")).unwrap();
        assert_eq!(system.contains("ABOUT-PREREQ"), enabled, "{system}");
    }
}

#[test]
fn with_the_setting_off_neither_the_texts_nor_the_engine_fields_are_added() {
    let mut world = world();
    world.snapshot.unattended_texts = crate::dispatch::UnattendedTexts {
        unattended: "TEXT-ON".to_string(),
        attended: "TEXT-OFF".to_string(),
        prerequisite: "ABOUT-PREREQ".to_string(),
    };
    world.snapshot.prerequisite = false;
    let (argv, _) = run(&world, &RunState::default(), None).unwrap();
    let system = fs::read_to_string(after(&argv, "--append-system-prompt-file")).unwrap();
    for text in ["TEXT-ON", "TEXT-OFF", "ABOUT-PREREQ"] {
        assert!(!system.contains(text), "{text}: {system}");
    }
    let schema: serde_json::Value = serde_json::from_str(after(&argv, "--json-schema")).unwrap();
    for name in ["bongos_decisions", "bongos_question", "bongos_stop"] {
        assert!(schema["properties"].get(name).is_none(), "{name}");
    }
}

#[test]
fn a_fenced_result_workflow_drops_the_flag_and_ends_the_prompt_with_the_schema() {
    let world = world();
    let flow = format!("result = \"fenced\"\n{FLOW}");
    let (argv, stdin) = run_flow(&world, &RunState::default(), None, &flow).unwrap();
    assert!(!argv.contains(&"--json-schema".to_string()), "{argv:?}");
    assert!(stdin.starts_with("Triage the login bug."), "{stdin}");
    assert!(stdin.contains("\"bongos_stop\""), "{stdin}");
    assert!(
        stdin.trim_end().ends_with("write nothing after it."),
        "{stdin}"
    );
    assert!(stdin.contains("end with one fenced json block"), "{stdin}");
}

fn routed(model: Option<&str>, effort: Option<&str>, effort_dropped: bool) -> RoutedTry {
    RoutedTry {
        route: Route {
            tier: "light".to_string(),
            runner: "claude".to_string(),
            model: model.map(str::to_string),
            effort: effort.map(str::to_string),
            rule: "cheap work".to_string(),
            escalated_from: None,
        },
        commit: "c1".to_string(),
        effort_dropped,
    }
}

#[test]
fn a_routed_model_replaces_the_nodes_and_a_new_one_changes_the_next_try() {
    let world = world();
    let state = RunState::default();
    let argv = |routed| run_routed(&world, &state, None, FLOW, routed).unwrap().0;
    // No route, and a route with the runner's default model, keep the node's model.
    assert_eq!(after(&argv(None), "--model"), "haiku");
    assert_eq!(
        after(&argv(Some(routed(None, None, false))), "--model"),
        "haiku"
    );
    assert_eq!(
        after(&argv(Some(routed(Some(""), None, false))), "--model"),
        "haiku"
    );
    // A landed model string reaches the next try with nothing restarted.
    assert_eq!(
        after(&argv(Some(routed(Some("m-light"), None, false))), "--model"),
        "m-light"
    );
    assert_eq!(
        after(
            &argv(Some(routed(Some("m-light-2"), None, false))),
            "--model"
        ),
        "m-light-2"
    );
}

#[test]
fn an_effort_goes_on_the_command_line_only_when_the_cli_lists_it() {
    let world = world();
    let state = RunState::default();
    let asked = Some(routed(None, Some("high"), false));
    // The fake CLI's help lists no `--effort`: nothing is passed, whatever the record says.
    let (argv, _) = run_routed(&world, &state, None, FLOW, asked).unwrap();
    assert!(!argv.iter().any(|arg| arg == "--effort"), "{argv:?}");
}

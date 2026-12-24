//! The tool-call policy of agent steps as the runner applies it: the policy files of a Claude try,
//! the fail-closed refusals (a CLI with no settings file, extra arguments that turn the hook off,
//! a Codex step, declared or routed, under a rule it cannot enforce) and the run's consents.
//! Each test works in a fresh temporary directory; the Claude CLI is
//! `test-fixtures/fake-claude-headless`, stopped right after it starts. No test sleeps.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use bongos_chat::model::{Agent, Capabilities};
use bongos_chat::{AgentCommand, Health, HealthState};
use bongos_unattended_model::enforcement::PolicyFiles;
use bongos_unattended_model::hook;
use bongos_unattended_model::policy::{Mode, PolicyFile, TASK_UNHOOKED};
use bongos_workflow_model::record::{Route, RoutedTry};
use bongos_workflow_model::{Definition, Failure, FailureReason, NodeKey, RunState, parse};
use chrono::{TimeZone as _, Utc};
use serde_json::json;
use tempfile::TempDir;

use crate::dispatch::{AppRunner, NodeKind, RunnerInputs, RunnerSnapshot};
use crate::dispatch_agent::AgentNodes;
use crate::dispatch_tests::binding;
use crate::runner_claude::ClaudeCli;
use crate::runtime::{NodeStart, RunBinding, Runner};
use crate::tool_policy::{PolicyInputs, step_policy};

const FAKE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/test-fixtures/fake-claude-headless"
);

const RUN: &str = "run-1";

const FLOW: &str = r#"
schema = 1
name = "flow"
start = "work"

[defaults]
model = "haiku"
allowed_tools = ["Read", "Bash"]
max_turns = 3
max_cost_usd = 0.5

[nodes.work]
kind = "agent"
prompt = "work.md"
output = { done = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

const SEARCH_POLICY: &str = r#"
[[rules]]
id = "no-tree-search"
match = { command = ["grep", "rg"], operands = "not_all_files", skip_operands = 1 }
action = "refuse"
message = "search one named file, or use the project's search tool"
"#;

const COUNT_POLICY: &str = r#"
[[rules]]
id = "search-tool"
match = { tool = "mcp__search__*" }
action = "count"
"#;

const ASK_POLICY: &str = r#"
[[rules]]
id = "ask-deploy"
match = { command = ["deploy"] }
action = "ask_once"
message = "deploying needs a person"
"#;

/// A run of `FLOW` (or another definition) in a fresh directory, with a project whose
/// `definitions/policy/default.toml` is `policy` (none when empty).
struct World {
    root: TempDir,
    binding: RunBinding,
    definitions: PathBuf,
}

fn world(policy: &str) -> World {
    let root = TempDir::new().unwrap();
    let binding = binding(root.path(), "flow");
    fs::create_dir_all(&binding.task_dir).unwrap();
    fs::write(
        binding.task_dir.join("task.toml"),
        "schema = 1\nid = \"task\"\ngoal = \"Round taxes\"\nkind = \"other\"\nstatus = \"open\"\ncreated = 2026-01-01T00:00:00Z\n",
    )
    .unwrap();
    fs::create_dir_all(&binding.worktree.path).unwrap();
    fs::write(binding.worktree.path.join("README.md"), "# readme\n").unwrap();
    let prompts = binding.attempt_dir.join("definition/0");
    fs::create_dir_all(&prompts).unwrap();
    fs::write(prompts.join("work.md"), "Round the taxes.\n").unwrap();
    let definitions = root.path().join("project/definitions");
    fs::create_dir_all(definitions.join("policy")).unwrap();
    if !policy.is_empty() {
        fs::write(definitions.join("policy/default.toml"), policy).unwrap();
    }
    World {
        root,
        binding,
        definitions,
    }
}

impl World {
    fn inputs(&self) -> PolicyInputs {
        PolicyInputs {
            enabled: true,
            mode: None,
            secret_patterns: Vec::new(),
            definitions: BTreeMap::from([(RUN.to_string(), self.definitions.clone())]),
            hook_program: Some(PathBuf::from("/opt/bongos/bongos")),
        }
    }

    fn home(&self) -> &Path {
        self.root.path()
    }

    fn try_dir(&self) -> PathBuf {
        crate::run_view::try_dir(&self.binding.attempt_dir, &key(), 1)
    }
}

fn key() -> NodeKey {
    NodeKey::new("work", 1)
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

// A test reads the fake's `--version` and `--help` once; blocking the thread is fine here.
#[allow(clippy::disallowed_methods)]
fn fake_help() -> (String, String) {
    let run = |arg: &str| {
        String::from_utf8(Command::new(FAKE).arg(arg).output().unwrap().stdout).unwrap()
    };
    (run("--version"), run("--help"))
}

/// The fake CLI; with `settings` its help also lists `--settings`, as Claude Code 2.1.331's does.
fn fake_cli(home: &Path, settings: bool, extra: &[&str]) -> ClaudeCli {
    let (version, mut help) = fake_help();
    if settings {
        help.push_str("  --settings <file-or-json>             Settings file\n");
    }
    let caps = Capabilities::from_help(&version, &help, &[]);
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
            extra_args: extra.iter().map(|arg| arg.to_string()).collect(),
        },
        &health,
        &env(home),
    )
    .unwrap()
}

fn snapshot(world: &World, cli: ClaudeCli, policy: PolicyInputs) -> RunnerSnapshot {
    RunnerSnapshot {
        claude: Some(Ok(cli)),
        mcp_installed: BTreeMap::from([(
            bongos_workflow_model::definition::AgentKind::Claude,
            BTreeSet::new(),
        )]),
        base_env: env(world.home()),
        policy,
        ..RunnerSnapshot::default()
    }
}

fn start<'a>(
    definition: &'a Definition,
    key: &'a NodeKey,
    state: &'a RunState,
    binding: &'a RunBinding,
    routed: Option<RoutedTry>,
) -> NodeStart<'a> {
    NodeStart {
        run: RUN,
        definition,
        key,
        try_number: 1,
        state,
        budget_left_usd: None,
        binding: Some(binding),
        grant: None,
        resume: None,
        reply: None,
        routed,
        frozen: None,
    }
}

/// Starts the agent node of `world` with `cli`; the fake is stopped at once when it started.
fn start_claude(world: &World, cli: ClaudeCli, state: &RunState) -> Result<(), Failure> {
    start_claude_under(world, cli, state, world.inputs())
}

/// [`start_claude`] with these policy inputs.
fn start_claude_under(
    world: &World,
    cli: ClaudeCli,
    state: &RunState,
    policy: PolicyInputs,
) -> Result<(), Failure> {
    let definition = parse(FLOW).unwrap();
    let key = key();
    let mut kind = AgentNodes::default();
    let started = kind.start(
        &start(&definition, &key, state, &world.binding, None),
        &world.binding,
        &snapshot(world, cli, policy),
    );
    kind.stop(&[(RUN.to_string(), key.clone())]);
    started.map(|_| ())
}

fn policy_file(world: &World) -> PolicyFile {
    serde_json::from_str(&fs::read_to_string(PolicyFiles::location(&world.try_dir())).unwrap())
        .unwrap()
}

fn hook_input(tool: &str, tool_input: serde_json::Value, cwd: &Path) -> String {
    json!({
        "session_id": "sess-1",
        "hook_event_name": "PreToolUse",
        "tool_name": tool,
        "tool_input": tool_input,
        "tool_use_id": "toolu_1",
        "cwd": cwd,
    })
    .to_string()
}

fn refusal(result: Result<(), Failure>) -> Failure {
    let failure = result.unwrap_err();
    assert_eq!(
        failure.reason,
        FailureReason::PolicyUnenforced,
        "{failure:?}"
    );
    failure
}

#[test]
fn a_claude_try_writes_its_policy_and_the_hook_refuses_a_tree_search_and_allows_a_named_file() {
    let world = world(SEARCH_POLICY);
    start_claude(
        &world,
        fake_cli(world.home(), true, &[]),
        &RunState::default(),
    )
    .unwrap();

    let file = policy_file(&world);
    assert_eq!(file.mode, Mode::Enforce);
    let search = file
        .rules
        .iter()
        .find(|rule| rule.id == "no-tree-search")
        .unwrap();
    assert_eq!(search.source, "project policy/default.toml");
    assert_eq!(file.log, Some(PolicyFiles::log(&world.try_dir())));
    // The settings file runs the hook on this try's policy before every tool call.
    let settings: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(crate::runner_claude::settings_file(&world.try_dir())).unwrap(),
    )
    .unwrap();
    let entry = &settings["hooks"]["PreToolUse"][0];
    assert_eq!(entry["matcher"], "*");
    let command = entry["hooks"][0]["command"].as_str().unwrap();
    assert!(
        command.starts_with("/opt/bongos/bongos --policy-hook "),
        "{command}"
    );
    assert!(
        command.ends_with(
            &PolicyFiles::location(&world.try_dir())
                .to_string_lossy()
                .into_owned()
        ),
        "{command}"
    );

    // The hook, run on the written file as the CLI would: `rg pat` searches the tree and is
    // refused; a Read of one named file passes.
    let tree = &world.binding.worktree.path;
    let now = Utc.with_ymd_and_hms(2026, 3, 4, 5, 6, 7).unwrap();
    let location = PolicyFiles::location(&world.try_dir());
    let refused = hook::run(
        &location,
        &hook_input("Bash", json!({ "command": "rg pat" }), tree),
        now,
    );
    assert_eq!(refused.code, 2);
    assert!(
        refused.stderr.contains("no-tree-search"),
        "{}",
        refused.stderr
    );
    let read = hook::run(
        &location,
        &hook_input("Read", json!({ "file_path": tree.join("README.md") }), tree),
        now,
    );
    assert_eq!(read.code, 0, "{}", read.stderr);
}

#[test]
fn a_cli_without_settings_refuses_the_step() {
    // Even a step with only the built-in rules: nothing would run the hook.
    let world = world("");
    let failure = refusal(start_claude(
        &world,
        fake_cli(world.home(), false, &[]),
        &RunState::default(),
    ));
    assert!(
        failure.detail.contains("lacks --settings"),
        "{}",
        failure.detail
    );
    assert!(!PolicyFiles::location(&world.try_dir()).exists());
}

#[test]
fn extra_arguments_that_disable_the_hook_refuse_a_step_with_a_declared_rule() {
    for (extra, flag) in [
        (vec!["--bare"], "--bare"),
        (vec!["--safe-mode"], "--safe-mode"),
        (vec!["--settings", "/elsewhere/settings.json"], "--settings"),
    ] {
        let world = world(SEARCH_POLICY);
        let failure = refusal(start_claude(
            &world,
            fake_cli(world.home(), true, &extra),
            &RunState::default(),
        ));
        assert_eq!(
            failure.detail,
            format!("extra argument {flag} would disable workflow policy `no-tree-search`")
        );
        assert_eq!(failure.node, Some(key()));
    }
}

#[test]
fn extra_arguments_that_disable_the_hook_refuse_a_step_with_only_built_in_rules() {
    // No declared rule, but the built-in rules would be disabled all the same.
    let world = world("");
    let failure = refusal(start_claude(
        &world,
        fake_cli(world.home(), true, &["--bare"]),
        &RunState::default(),
    ));
    assert_eq!(
        failure.detail,
        "extra argument --bare would disable workflow policy `nested-agent`"
    );
    assert!(!PolicyFiles::location(&world.try_dir()).exists());
}

#[test]
fn with_the_policy_off_a_step_is_not_refused_for_its_extra_arguments() {
    // No rule at all is in force: nothing would be disabled.
    let world = world(SEARCH_POLICY);
    let off = PolicyInputs {
        enabled: false,
        ..world.inputs()
    };
    start_claude_under(
        &world,
        fake_cli(world.home(), true, &["--bare"]),
        &RunState::default(),
        off,
    )
    .unwrap();
    assert!(!PolicyFiles::location(&world.try_dir()).exists());
}

#[test]
fn the_task_tool_is_refused_under_task_unhooked_in_a_written_policy() {
    let world = world(SEARCH_POLICY);
    start_claude(
        &world,
        fake_cli(world.home(), true, &[]),
        &RunState::default(),
    )
    .unwrap();
    let now = Utc.with_ymd_and_hms(2026, 3, 4, 5, 6, 7).unwrap();
    let output = hook::run(
        &PolicyFiles::location(&world.try_dir()),
        &hook_input(
            "Task",
            json!({ "prompt": "look around" }),
            &world.binding.worktree.path,
        ),
        now,
    );
    assert_eq!(output.code, 2);
    assert!(
        output
            .stderr
            .starts_with(&format!("Refused by workflow policy `{TASK_UNHOOKED}`")),
        "{}",
        output.stderr
    );
}

#[test]
fn with_the_policy_off_a_step_runs_under_none() {
    let world = world(SEARCH_POLICY);
    let definition = parse(FLOW).unwrap();
    let key = key();
    let state = RunState::default();
    let node = start(&definition, &key, &state, &world.binding, None);
    let off = PolicyInputs {
        enabled: false,
        ..world.inputs()
    };
    assert_eq!(
        step_policy(&node, &world.binding, &off, Some("claude")),
        Ok(None)
    );
}

#[test]
fn an_attended_run_carries_its_consents_and_an_unattended_one_none() {
    let world = world(ASK_POLICY);
    let definition = parse(FLOW).unwrap();
    let key = key();
    let mut state = RunState::default();
    state.policy_consents.insert("ask-deploy".to_string());
    let node = start(&definition, &key, &state, &world.binding, None);
    let policy = step_policy(&node, &world.binding, &world.inputs(), Some("claude"))
        .unwrap()
        .unwrap();
    assert_eq!(policy.file.consent, vec!["ask-deploy".to_string()]);
    assert!(!policy.file.unattended);

    let mut unattended = world.binding.clone();
    unattended.setup.facts.unattended = true;
    let node = start(&definition, &key, &state, &unattended, None);
    let policy = step_policy(&node, &unattended, &world.inputs(), Some("claude"))
        .unwrap()
        .unwrap();
    assert!(policy.file.consent.is_empty());
    assert!(policy.file.unattended);

    // Another run starts with no consent: a consent is never remembered across runs.
    let fresh = RunState::default();
    let node = start(&definition, &key, &fresh, &world.binding, None);
    let policy = step_policy(&node, &world.binding, &world.inputs(), Some("claude"))
        .unwrap()
        .unwrap();
    assert!(policy.file.consent.is_empty());
}

/// An app runner with the policy on and `world`'s run bound.
fn app_runner(world: &World) -> AppRunner {
    app_runner_under(world, world.inputs())
}

/// An app runner with these policy inputs and `world`'s run bound.
fn app_runner_under(world: &World, policy: PolicyInputs) -> AppRunner {
    let mut runner = AppRunner::new(RunnerInputs::new(RunnerSnapshot {
        policy,
        ..RunnerSnapshot::default()
    }));
    runner.bind(RUN, world.binding.clone());
    runner
}

#[test]
fn the_app_runner_proves_a_try_only_from_the_record_of_its_start_with_the_hook() {
    // An enforce-mode try never starts without the hook (a CLI with no settings file is refused,
    // as `a_cli_without_settings_refuses_the_step` shows), so a try with no start record ran
    // under no hook the runner wrote: there is nothing to prove of it, whatever its directory
    // holds. With the record, a call that ran without a hook line is named.
    let world = world(SEARCH_POLICY);
    let dir = world.try_dir();
    let file = PolicyFile {
        mode: Mode::Enforce,
        ..PolicyFile::default()
    };
    let start = bongos_unattended_model::enforcement::write_try_files(
        &dir,
        &file,
        Path::new("/opt/bongos/bongos"),
        &crate::runner_claude::settings_file(&dir),
    )
    .unwrap();
    let stream = [
        json!({
            "type": "assistant",
            "message": { "content": [{ "type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {} }] },
        }),
        json!({
            "type": "user",
            "message": { "content": [{ "type": "tool_result", "tool_use_id": "toolu_1", "content": "ok" }] },
        }),
    ]
    .map(|event| event.to_string())
    .join("\n");
    fs::write(dir.join(crate::runner_claude::STREAM_FILE), stream).unwrap();
    let mut runner = app_runner(&world);
    assert_eq!(runner.policy_proof(RUN, &key(), 1, None), None);
    let proof = runner.policy_proof(RUN, &key(), 1, Some(&start)).unwrap();
    assert_eq!(proof.mode, Mode::Enforce);
    assert_eq!(
        proof.unenforced_detail().as_deref(),
        Some("tool Bash ran with no policy hook line (tool use toolu_1)")
    );
}

fn codex_flow() -> Definition {
    parse(&FLOW.replace("[nodes.work]\n", "[nodes.work]\nagent = \"codex\"\n")).unwrap()
}

#[test]
fn a_codex_step_with_a_refuse_rule_refuses_to_start_naming_it() {
    let world = world(SEARCH_POLICY);
    let definition = codex_flow();
    let key = key();
    let state = RunState::default();
    let failure = app_runner(&world)
        .start_node(start(&definition, &key, &state, &world.binding, None))
        .unwrap_err();
    assert_eq!(failure.reason, FailureReason::PolicyUnenforced);
    assert_eq!(
        failure.detail,
        "the codex runner cannot enforce policy `no-tree-search`; run this step on claude or set policy.mode = audit"
    );
}

#[test]
fn a_codex_step_with_only_a_count_rule_is_refused_for_the_built_in_rules() {
    // The built-in rules refuse (`nested-agent`) and stop (`secret-pattern`), which a runner
    // with no hook cannot do; the first is named.
    let world = world(COUNT_POLICY);
    let definition = codex_flow();
    let key = key();
    let state = RunState::default();
    let failure = app_runner(&world)
        .start_node(start(&definition, &key, &state, &world.binding, None))
        .unwrap_err();
    assert_eq!(failure.reason, FailureReason::PolicyUnenforced);
    assert_eq!(
        failure.detail,
        "the codex runner cannot enforce policy `nested-agent`; run this step on claude or set policy.mode = audit"
    );
}

#[test]
fn a_codex_step_in_audit_mode_is_not_refused_by_the_policy() {
    let world = world(SEARCH_POLICY);
    let definition = codex_flow();
    let key = key();
    let state = RunState::default();
    let audit = PolicyInputs {
        mode: Some(Mode::Audit),
        ..world.inputs()
    };
    let failure = app_runner_under(&world, audit)
        .start_node(start(&definition, &key, &state, &world.binding, None))
        .unwrap_err();
    // It goes on to the runner itself, which has no Codex support yet.
    assert_eq!(failure.reason, FailureReason::AgentNotInstalledOrLoggedOut);
    assert_eq!(failure.detail, "Codex nodes are not supported yet");
}

#[test]
fn a_claude_step_routed_to_codex_is_judged_by_the_codex_runner() {
    let world = world(SEARCH_POLICY);
    let definition = parse(FLOW).unwrap();
    let key = key();
    let state = RunState::default();
    let routed = RoutedTry {
        route: Route {
            tier: "heavy".to_string(),
            runner: "codex".to_string(),
            model: Some("m-heavy".to_string()),
            effort: None,
            rule: "rule-a".to_string(),
            escalated_from: None,
        },
        commit: "c0ffee".to_string(),
        effort_dropped: false,
    };
    let failure = app_runner(&world)
        .start_node(start(
            &definition,
            &key,
            &state,
            &world.binding,
            Some(routed),
        ))
        .unwrap_err();
    assert_eq!(failure.reason, FailureReason::PolicyUnenforced);
    assert!(
        failure.detail.contains("`no-tree-search`"),
        "{}",
        failure.detail
    );
}

fn log_line(tool: &str, command: &str, decision: &str, rule: Option<&str>) -> hook::LogLine {
    hook::LogLine {
        at: "2026-03-04T05:06:07.000Z".to_string(),
        tool: tool.to_string(),
        command: command.to_string(),
        rule: rule.map(str::to_string),
        decision: decision.to_string(),
        ..hook::LogLine::default()
    }
}

fn finished(key: &NodeKey, try_number: u32) -> bongos_workflow_model::record::FinishedNode {
    bongos_workflow_model::record::FinishedNode {
        key: key.clone(),
        try_number,
        result: Some(json!({ "done": "yes" })),
        failure: None,
        cost_usd: 0.0,
        turns: None,
        elapsed_ms: 0,
        session_id: None,
        tokens: None,
        stop: Default::default(),
        had_start: true,
    }
}

#[test]
fn the_tool_policy_buffer_lists_rules_refusals_counts_and_the_compliance_line() {
    let world = world(&format!("{SEARCH_POLICY}\n{COUNT_POLICY}"));
    let definition = parse(FLOW).unwrap();
    let key = key();
    let state = RunState::default();
    let node = start(&definition, &key, &state, &world.binding, None);
    let policy = step_policy(&node, &world.binding, &world.inputs(), Some("claude"))
        .unwrap()
        .unwrap();
    // Two tries of `work`, each with the hook's lines; the second is the step's current rules.
    let mut lines_of = BTreeMap::new();
    lines_of.insert(
        1,
        vec![
            log_line("Bash", "rg pat", "refuse", Some("no-tree-search")),
            log_line("mcp__search__find", "{}", "count", Some("search-tool")),
            log_line("Read", "/tree/README.md", "allow", None),
        ],
    );
    lines_of.insert(
        2,
        vec![
            log_line("Bash", "grep -r tax .", "refuse", Some("no-tree-search")),
            log_line("mcp__search__find", "{}", "count", Some("search-tool")),
            log_line("mcp__search__find", "{}", "count", Some("search-tool")),
        ],
    );
    let mut state = RunState::default();
    for (try_number, lines) in &lines_of {
        let dir = crate::run_view::try_dir(&world.binding.attempt_dir, &key, *try_number);
        bongos_unattended_model::enforcement::write_try_files(
            &dir,
            &policy.file,
            Path::new("/opt/bongos/bongos"),
            &crate::runner_claude::settings_file(&dir),
        )
        .unwrap();
        let text: String = lines
            .iter()
            .map(|line| format!("{}\n", serde_json::to_string(line).unwrap()))
            .collect();
        fs::write(PolicyFiles::log(&dir), text).unwrap();
        state.finished.push(finished(&key, *try_number));
    }
    // A step that is no agent step is left out, whatever its try directory holds.
    let other = NodeKey::new("merge", 1);
    let other_dir = crate::run_view::try_dir(&world.binding.attempt_dir, &other, 1);
    fs::create_dir_all(&other_dir).unwrap();
    fs::write(PolicyFiles::location(&other_dir), "{\"sandbox\": true}").unwrap();
    state.finished.push(finished(&other, 1));

    let tries = crate::tool_policy::read_tries(
        &definition,
        &state,
        &world.binding.attempt_dir,
        &Default::default(),
    );
    assert_eq!(tries.len(), 2);
    let text = crate::tool_policy::report(RUN, &tries);
    assert!(text.starts_with("Tool policy of run run-1\n"), "{text}");
    assert!(text.contains("  work#1 (try 2, enforce)\n"), "{text}");
    assert!(
        text.contains(
            "    no-tree-search  refuse  command grep, rg  [project policy/default.toml]\n"
        ),
        "{text}"
    );
    assert!(
        text.contains("    secret-pattern  stop  secret patterns  [built-in]\n"),
        "{text}"
    );
    assert!(
        text.contains("  2026-03-04T05:06:07.000Z  work#1  Bash  rg pat  no-tree-search\n"),
        "{text}"
    );
    assert!(
        text.contains("  2026-03-04T05:06:07.000Z  work#1  Bash  grep -r tax .  no-tree-search\n"),
        "{text}"
    );
    assert!(
        !text.contains("README.md"),
        "an allowed call is no refusal: {text}"
    );
    assert!(text.contains("  no-tree-search: refused 2\n"), "{text}");
    assert!(text.contains("  search-tool: counted 3\n"), "{text}");
    assert!(
        text.contains("\nCompliance\n  search-tool: preferred used 3, refused tool tried 2\n"),
        "{text}"
    );
}

// The refusals of the tries that finished are the ledger's rows (which outlive the try's files and
// carry the redacted command); the counted calls stay the files'. A key that runs now has its live
// try's refusals in its file, which the ledger's rows include too, so it is read from the files.
#[test]
fn the_tool_policy_buffer_reads_finished_refusals_from_the_ledger_and_live_ones_from_the_file() {
    let world = world(&format!("{SEARCH_POLICY}\n{COUNT_POLICY}"));
    let definition = parse(FLOW).unwrap();
    let key = key();
    let state = RunState::default();
    let node = start(&definition, &key, &state, &world.binding, None);
    let policy = step_policy(&node, &world.binding, &world.inputs(), Some("claude"))
        .unwrap()
        .unwrap();
    let write_try = |try_number: u32, lines: &[hook::LogLine]| {
        let dir = crate::run_view::try_dir(&world.binding.attempt_dir, &key, try_number);
        bongos_unattended_model::enforcement::write_try_files(
            &dir,
            &policy.file,
            Path::new("/opt/bongos/bongos"),
            &crate::runner_claude::settings_file(&dir),
        )
        .unwrap();
        let text: String = lines
            .iter()
            .map(|line| format!("{}\n", serde_json::to_string(line).unwrap()))
            .collect();
        fs::write(PolicyFiles::log(&dir), text).unwrap();
    };
    write_try(
        1,
        &[
            log_line("Bash", "rg from-the-file", "refuse", Some("no-tree-search")),
            log_line("mcp__search__find", "{}", "count", Some("search-tool")),
        ],
    );
    let mut state = RunState::default();
    state.finished.push(finished(&key, 1));
    let mut ledger = crate::tool_policy::FinishedRefusals::new();
    ledger.insert(
        key.to_string(),
        vec![log_line(
            "Bash",
            "rg from-the-ledger",
            "refuse",
            Some("no-tree-search"),
        )],
    );

    let tries =
        crate::tool_policy::read_tries(&definition, &state, &world.binding.attempt_dir, &ledger);
    let text = crate::tool_policy::report(RUN, &tries);
    assert!(text.contains("rg from-the-ledger"), "{text}");
    assert!(!text.contains("rg from-the-file"), "{text}");
    assert!(text.contains("  no-tree-search: refused 1\n"), "{text}");
    assert!(text.contains("  search-tool: counted 1\n"), "{text}");

    // A second try of the key is running: its file is read whole, and the ledger's rows (which
    // would repeat its refusals) are left out.
    write_try(
        2,
        &[log_line(
            "Bash",
            "rg live",
            "refuse",
            Some("no-tree-search"),
        )],
    );
    state.running.insert(
        key.clone(),
        bongos_workflow_model::record::RunningNode {
            try_number: 2,
            pid: 0,
            pid_start_time: 0,
        },
    );
    let tries =
        crate::tool_policy::read_tries(&definition, &state, &world.binding.attempt_dir, &ledger);
    let text = crate::tool_policy::report(RUN, &tries);
    assert!(text.contains("rg from-the-file"), "{text}");
    assert!(text.contains("rg live"), "{text}");
    assert!(!text.contains("rg from-the-ledger"), "{text}");
}

#[test]
fn the_tool_policy_buffer_of_a_run_with_no_policy_says_so() {
    let world = world("");
    let definition = parse(FLOW).unwrap();
    let mut state = RunState::default();
    state.finished.push(finished(&key(), 1));
    let tries = crate::tool_policy::read_tries(
        &definition,
        &state,
        &world.binding.attempt_dir,
        &Default::default(),
    );
    assert!(tries.is_empty());
    assert_eq!(
        crate::tool_policy::report(RUN, &tries),
        "Tool policy of run run-1\n\nNo step of this run ran under a tool-call policy.\n"
    );
}

//! The policy files of a try, the start refusals and the proof at node end, over synthetic
//! streams and hook logs in a fresh temporary directory. The hook runs in this process with a
//! fixed time; no process is started.

use std::path::Path;

use chrono::{DateTime, TimeZone as _, Utc};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::enforcement::{
    PolicyFiles, PolicyStart, StreamToolUse, Tally, codex_refusal, consents, disabling_extra_arg,
    extra_arg_refusal, hook_command, prove, settings_json, stream_tool_uses, unpaired,
    work_ahead_command, write_try_files,
};
use crate::hook::{self, LogLine};
use crate::policy::{
    Action, Builtins, Mode, PolicyFile, Rule, TASK_UNHOOKED, effective, parse_policy_file,
};

const RULES: &str = r#"
[[rules]]
id = "no-tree-search"
match = { command = ["grep", "rg"], operands = "not_all_files", skip_operands = 1 }
action = "refuse"
message = "search one named file, or use the project's search tool"

[[rules]]
id = "search-tool"
match = { tool = "mcp__search__*" }
action = "count"

[[rules]]
id = "ask-deploy"
match = { command = ["deploy"] }
action = "ask_once"
message = "deploying needs a person"
"#;

/// The settings file a test writes beside the policy files.
const SETTINGS: &str = "cli-settings.json";

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 3, 4, 5, 6, 7).unwrap()
}

fn declared() -> Vec<Rule> {
    parse_policy_file(RULES).unwrap().rules
}

fn rules_of(declared: &[Rule]) -> Vec<Rule> {
    let builtins = Builtins {
        runner_command: Some("claude".to_string()),
        ..Builtins::default()
    };
    effective(declared, &[], &[], &builtins)
}

fn only_count() -> Vec<Rule> {
    declared()
        .into_iter()
        .filter(|rule| rule.action == Action::Count)
        .collect()
}

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|arg| arg.to_string()).collect()
}

fn line(tool: &str, id: Option<&str>, decision: &str, rule: Option<&str>) -> LogLine {
    LogLine {
        at: "2026-03-04T05:06:07.000Z".to_string(),
        tool: tool.to_string(),
        tool_use_id: id.map(str::to_string),
        rule: rule.map(str::to_string),
        decision: decision.to_string(),
        ..LogLine::default()
    }
}

/// A call that ran (its stream holds a result that is no error).
fn tool_use(name: &str, id: Option<&str>) -> StreamToolUse {
    StreamToolUse {
        id: id.map(str::to_string),
        name: name.to_string(),
        child: false,
        ran: true,
    }
}

/// One user event answering tool use `id`, as an error when `is_error`.
fn result(id: &str, is_error: bool) -> String {
    json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [{ "type": "tool_result", "tool_use_id": id, "content": "out", "is_error": is_error }],
        },
        "session_id": "sess-1",
    })
    .to_string()
}

/// One user event answering tool use `id` with the CLI's rejection before its hooks.
fn rejected(id: &str) -> String {
    json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [{
                "type": "tool_result",
                "tool_use_id": id,
                "content": "<tool_use_error>File has not been read yet. Read it first before writing to it.</tool_use_error>",
                "is_error": true,
            }],
        },
        "session_id": "sess-1",
    })
    .to_string()
}

/// One assistant event with these `(id, name)` tool uses, under `parent` for a child agent.
fn assistant(uses: &[(&str, &str)], parent: Option<&str>) -> String {
    let content: Vec<Value> = uses
        .iter()
        .map(|(id, name)| json!({ "type": "tool_use", "id": id, "name": name, "input": {} }))
        .collect();
    json!({
        "type": "assistant",
        "message": { "role": "assistant", "content": content },
        "parent_tool_use_id": parent,
        "session_id": "sess-1",
    })
    .to_string()
}

/// A try directory with its policy files, and the runner's record of the start.
struct Try {
    temp: TempDir,
    start: PolicyStart,
}

impl Try {
    fn path(&self) -> &Path {
        self.temp.path()
    }
}

/// A try directory with the policy files the runner writes for `rules` in `mode`.
fn try_dir(rules: Vec<Rule>, mode: Mode, unattended: bool, consent: &[&str]) -> Try {
    let temp = TempDir::new().unwrap();
    let file = PolicyFile {
        mode,
        unattended,
        rules,
        consent: consent.iter().map(|id| id.to_string()).collect(),
        ..PolicyFile::default()
    };
    let start = write_try_files(
        temp.path(),
        &file,
        Path::new("/opt/bongos dir/bongos"),
        &temp.path().join(SETTINGS),
    )
    .unwrap();
    Try { temp, start }
}

fn hook_input(tool: &str, tool_input: Value, id: &str, agent: Option<&str>) -> String {
    let mut input = json!({
        "session_id": "sess-1",
        "hook_event_name": "PreToolUse",
        "tool_name": tool,
        "tool_input": tool_input,
        "tool_use_id": id,
    });
    if let Some(agent) = agent {
        input["agent_id"] = json!(agent);
        input["agent_type"] = json!("general-purpose");
    }
    input.to_string()
}

fn run_hook(dir: &Path, input: &str) -> hook::HookOutput {
    hook::run(&PolicyFiles::location(dir), input, now())
}

#[test]
fn the_try_files_hold_the_hook_of_the_try_and_its_log() {
    let dir = try_dir(rules_of(&declared()), Mode::Enforce, false, &[]);
    let settings: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join(SETTINGS)).unwrap()).unwrap();
    let location = PolicyFiles::location(dir.path());
    let command = hook_command(Path::new("/opt/bongos dir/bongos"), &location);
    assert_eq!(settings, settings_json(Some(&command), None));
    assert!(settings["hooks"].get("Stop").is_none());
    assert_eq!(settings["hooks"]["PreToolUse"][0]["matcher"], "*");
    assert_eq!(settings["disableAllHooks"], false);
    assert!(
        command.starts_with("'/opt/bongos dir/bongos' --policy-hook "),
        "{command}"
    );
    let file: PolicyFile =
        serde_json::from_str(&std::fs::read_to_string(&location).unwrap()).unwrap();
    assert_eq!(file.log, Some(PolicyFiles::log(dir.path())));
    assert_eq!(file.rules, rules_of(&declared()));
}

#[test]
fn a_policy_only_settings_file_has_the_shape_it_always_had() {
    let text = serde_json::to_string_pretty(&settings_json(Some("policy-cmd"), None)).unwrap();
    let before = serde_json::to_string_pretty(&json!({
        "disableAllHooks": false,
        "hooks": {
            "PreToolUse": [{
                "matcher": "*",
                "hooks": [{ "type": "command", "command": "policy-cmd" }],
            }],
        },
    }))
    .unwrap();
    assert_eq!(text, before);
    assert!(!text.contains("Stop"));
}

#[test]
fn work_ahead_entries_run_before_each_call_and_at_the_stop() {
    let command = work_ahead_command(Path::new("/opt/bongos dir/bongos"), Path::new("/t/try 1"));
    assert_eq!(
        command,
        "'/opt/bongos dir/bongos' --work-ahead-hook '/t/try 1'"
    );
    let alone = settings_json(None, Some(&command));
    assert_eq!(alone["hooks"]["PreToolUse"].as_array().unwrap().len(), 1);
    assert_eq!(alone["hooks"]["PreToolUse"][0]["matcher"], "*");
    assert_eq!(alone["hooks"]["Stop"][0]["hooks"][0]["command"], command);
    assert_eq!(alone["disableAllHooks"], false);

    let both = settings_json(Some("policy-cmd"), Some(&command));
    assert_eq!(
        both["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
        "policy-cmd"
    );
    assert_eq!(
        both["hooks"]["PreToolUse"][1]["hooks"][0]["command"],
        command
    );
    assert_eq!(both["hooks"]["Stop"], alone["hooks"]["Stop"]);
}

#[test]
fn a_flag_that_turns_hooks_off_is_found_in_the_extra_arguments() {
    assert_eq!(disabling_extra_arg(&args(&["--bare"])), Some("--bare"));
    assert_eq!(
        disabling_extra_arg(&args(&["--verbose", "--safe-mode"])),
        Some("--safe-mode")
    );
    assert_eq!(
        disabling_extra_arg(&args(&["--settings", "/tmp/x.json"])),
        Some("--settings")
    );
    assert_eq!(
        disabling_extra_arg(&args(&["--settings={}"])),
        Some("--settings")
    );
    assert_eq!(disabling_extra_arg(&args(&["--settings-sources"])), None);
    assert_eq!(disabling_extra_arg(&args(&["--model", "m-light"])), None);
}

#[test]
fn extra_arguments_refuse_under_any_rule_in_enforce_mode() {
    let rules = rules_of(&declared());
    assert_eq!(
        extra_arg_refusal(&rules, Mode::Enforce, &args(&["--bare"])).as_deref(),
        Some("extra argument --bare would disable workflow policy `no-tree-search`")
    );
    assert_eq!(
        extra_arg_refusal(&rules, Mode::Enforce, &args(&["--safe-mode"])).as_deref(),
        Some("extra argument --safe-mode would disable workflow policy `no-tree-search`")
    );
    assert_eq!(
        extra_arg_refusal(&rules, Mode::Enforce, &args(&["--settings", "other.json"])).as_deref(),
        Some("extra argument --settings would disable workflow policy `no-tree-search`")
    );
    assert_eq!(
        extra_arg_refusal(&rules, Mode::Audit, &args(&["--bare"])),
        None
    );
    // Only the built-in rules: they would be disabled too, and the refusal names the first.
    let built_in = rules_of(&[]);
    assert!(built_in.iter().all(Rule::is_built_in));
    assert_eq!(
        extra_arg_refusal(&built_in, Mode::Enforce, &args(&["--bare"])).as_deref(),
        Some("extra argument --bare would disable workflow policy `nested-agent`")
    );
    assert_eq!(
        extra_arg_refusal(&built_in, Mode::Enforce, &args(&["--model", "m-light"])),
        None
    );
    // No rule at all: nothing would be disabled.
    assert_eq!(
        extra_arg_refusal(&[], Mode::Enforce, &args(&["--bare"])),
        None
    );
}

#[test]
fn a_codex_step_refuses_under_a_refuse_or_stop_rule_naming_it_and_not_under_only_count_rules() {
    assert_eq!(
        codex_refusal(&rules_of(&declared()), Mode::Enforce).as_deref(),
        Some(
            "the codex runner cannot enforce policy `no-tree-search`; run this step on claude or set policy.mode = audit"
        )
    );
    // The built-in `secret-pattern` stops, so a set with it refuses even when every declared
    // rule only counts.
    let builtins = Builtins::default();
    assert_eq!(
        codex_refusal(
            &effective(&only_count(), &[], &[], &builtins),
            Mode::Enforce
        )
        .as_deref(),
        Some(
            "the codex runner cannot enforce policy `secret-pattern`; run this step on claude or set policy.mode = audit"
        )
    );
    assert_eq!(codex_refusal(&only_count(), Mode::Enforce), None);
    assert_eq!(codex_refusal(&[], Mode::Enforce), None);
    assert_eq!(codex_refusal(&rules_of(&declared()), Mode::Audit), None);
}

#[test]
fn a_yes_consents_and_anything_else_does_not() {
    for answer in ["yes", "Yes, go ahead", "y", "OK.", "allow it", "approved!"] {
        assert!(consents(answer), "{answer}");
    }
    for answer in ["no", "not now", "", "yesterday", "maybe yes"] {
        assert!(!consents(answer), "{answer}");
    }
}

#[test]
fn the_stream_tool_uses_are_read_in_order_with_child_calls_and_calls_that_ran_marked() {
    let dir = TempDir::new().unwrap();
    let stream = dir.path().join("stream.jsonl");
    let text = [
        r#"{"type":"system","subtype":"init","session_id":"sess-1"}"#.to_string(),
        assistant(&[("toolu_1", "Bash"), ("toolu_2", "Task")], None),
        "not json".to_string(),
        assistant(&[("toolu_3", "Read")], Some("toolu_2")),
        r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_1"}]}}"#
            .to_string(),
        rejected("toolu_3"),
        assistant(&[("toolu_4", "Bash")], None),
        result("toolu_4", true),
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Grep","input":{}}]}}"#
            .to_string(),
    ]
    .join("\n");
    std::fs::write(&stream, text).unwrap();
    // toolu_1 has a result that is no error and toolu_4 a plain error (it ran); toolu_2 has
    // none, toolu_3 the CLI's rejection before its hooks. The Grep call has no id to tell: it
    // counts as ran.
    assert_eq!(
        stream_tool_uses(&stream),
        vec![
            tool_use("Bash", Some("toolu_1")),
            StreamToolUse {
                ran: false,
                ..tool_use("Task", Some("toolu_2"))
            },
            StreamToolUse {
                child: true,
                ran: false,
                ..tool_use("Read", Some("toolu_3"))
            },
            tool_use("Bash", Some("toolu_4")),
            tool_use("Grep", None),
        ]
    );
}

#[test]
fn a_call_that_did_not_run_needs_no_hook_line() {
    let dir = try_dir(rules_of(&declared()), Mode::Enforce, false, &[]);
    let stream = dir.path().join("stream.jsonl");
    // The CLI rejected toolu_1 before its hooks (its `<tool_use_error>` result), and a kill cut
    // toolu_2 off before any result: neither ran, and the hook saw neither.
    std::fs::write(
        &stream,
        [
            assistant(&[("toolu_1", "Write")], None),
            rejected("toolu_1"),
            assistant(&[("toolu_2", "Write")], None),
        ]
        .join("\n"),
    )
    .unwrap();
    let proof = prove(&dir.start, dir.path(), &stream);
    assert_eq!(proof.unpaired, Vec::new());
    assert_eq!(proof.unenforced_detail(), None);
}

#[test]
fn a_command_that_exited_nonzero_ran_and_needs_a_hook_line() {
    let dir = try_dir(rules_of(&declared()), Mode::Enforce, false, &[]);
    let stream = dir.path().join("stream.jsonl");
    // A plain error result (the command's nonzero exit) is no rejection before the hooks.
    std::fs::write(
        &stream,
        [
            assistant(&[("toolu_1", "Bash")], None),
            result("toolu_1", true),
        ]
        .join("\n"),
    )
    .unwrap();
    let proof = prove(&dir.start, dir.path(), &stream);
    assert_eq!(proof.unpaired, vec![tool_use("Bash", Some("toolu_1"))]);
    assert_eq!(
        proof.unenforced_detail().as_deref(),
        Some("tool Bash ran with no policy hook line (tool use toolu_1)")
    );
}

/// One user event answering tool use `id` with an error result whose content is `content`.
fn error_result(id: &str, content: Value) -> String {
    json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [{ "type": "tool_result", "tool_use_id": id, "content": content, "is_error": true }],
        },
        "session_id": "sess-1",
    })
    .to_string()
}

#[test]
fn only_an_error_result_starting_with_the_rejection_marker_did_not_run() {
    let dir = try_dir(rules_of(&declared()), Mode::Enforce, false, &[]);
    let stream = dir.path().join("stream.jsonl");
    // toolu_1 and toolu_2 printed the marker mid-output and exited 1: they ran. toolu_3 and
    // toolu_4 are the CLI's own rejections (string and array content, leading whitespace).
    std::fs::write(
        &stream,
        [
            assistant(&[("toolu_1", "Bash"), ("toolu_2", "Bash")], None),
            error_result(
                "toolu_1",
                json!("Exit code 1\n<tool_use_error>nope</tool_use_error>"),
            ),
            error_result(
                "toolu_2",
                json!([
                    { "type": "text", "text": "Exit code 1" },
                    { "type": "text", "text": "<tool_use_error>nope</tool_use_error>" },
                ]),
            ),
            assistant(&[("toolu_3", "Write"), ("toolu_4", "Write")], None),
            error_result(
                "toolu_3",
                json!("  <tool_use_error>File has not been read yet.</tool_use_error>"),
            ),
            error_result(
                "toolu_4",
                json!([{ "type": "text", "text": "<tool_use_error>Invalid input</tool_use_error>" }]),
            ),
        ]
        .join("\n"),
    )
    .unwrap();
    let proof = prove(&dir.start, dir.path(), &stream);
    assert_eq!(
        proof.unpaired,
        vec![
            tool_use("Bash", Some("toolu_1")),
            tool_use("Bash", Some("toolu_2"))
        ]
    );
    assert_eq!(
        proof.unenforced_detail().as_deref(),
        Some("tool Bash ran with no policy hook line (tool use toolu_1)")
    );
}

#[test]
fn a_call_with_no_id_counts_as_ran_and_pairs_by_order_and_tool_name() {
    let dir = try_dir(rules_of(&declared()), Mode::Enforce, false, &[]);
    let stream = dir.path().join("stream.jsonl");
    std::fs::write(
        &stream,
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{}}]}}"#,
    )
    .unwrap();
    let proof = prove(&dir.start, dir.path(), &stream);
    assert_eq!(proof.unpaired, vec![tool_use("Bash", None)]);
    assert_eq!(
        proof.unenforced_detail().as_deref(),
        Some("tool Bash ran with no policy hook line")
    );
    // A hook line with no id for the same tool pairs with it.
    let uses = stream_tool_uses(&stream);
    assert_eq!(
        unpaired(&uses, &[line("Bash", None, "allow", None)]),
        Vec::new()
    );
}

#[test]
fn calls_pair_by_tool_use_id() {
    let uses = vec![
        tool_use("Bash", Some("toolu_1")),
        tool_use("Read", Some("toolu_2")),
    ];
    // The hook lines come in another order (two hooks ran at once): the ids pair them.
    let lines = vec![
        line("Read", Some("toolu_2"), "allow", None),
        line("Bash", Some("toolu_1"), "allow", None),
    ];
    assert_eq!(unpaired(&uses, &lines), Vec::new());
    // A line of another call does not stand in for a missing one.
    let lines = vec![line("Bash", Some("toolu_9"), "allow", None)];
    assert_eq!(
        unpaired(&uses[..1], &lines),
        vec![tool_use("Bash", Some("toolu_1"))]
    );
}

#[test]
fn calls_pair_by_order_and_tool_name_when_the_lines_have_no_id() {
    let uses = vec![
        tool_use("Bash", Some("toolu_1")),
        tool_use("Read", Some("toolu_2")),
        tool_use("Bash", Some("toolu_3")),
    ];
    let lines = vec![
        line("Bash", None, "allow", None),
        line("Read", None, "allow", None),
        line("Bash", None, "refuse", Some("no-tree-search")),
    ];
    assert_eq!(unpaired(&uses, &lines), Vec::new());
    // The last Bash call has no line left after the Read's.
    let lines = vec![
        line("Bash", None, "allow", None),
        line("Bash", None, "allow", None),
        line("Read", None, "allow", None),
    ];
    assert_eq!(
        unpaired(&uses, &lines),
        vec![tool_use("Bash", Some("toolu_3"))]
    );
}

#[test]
fn the_structured_result_tool_needs_no_hook_line() {
    let uses = vec![tool_use("StructuredOutput", Some("toolu_1"))];
    assert_eq!(unpaired(&uses, &[]), Vec::new());
}

#[test]
fn a_tool_use_with_no_hook_line_is_named_by_the_proof() {
    let dir = try_dir(rules_of(&declared()), Mode::Enforce, false, &[]);
    let stream = dir.path().join("stream.jsonl");
    std::fs::write(
        &stream,
        [
            assistant(&[("toolu_1", "Bash"), ("toolu_2", "Write")], None),
            result("toolu_1", false),
            result("toolu_2", false),
        ]
        .join("\n"),
    )
    .unwrap();
    // Both calls ran; the hook ran for the Bash call only.
    let output = run_hook(
        dir.path(),
        &hook_input("Bash", json!({ "command": "ls" }), "toolu_1", None),
    );
    assert_eq!(output.code, 0);
    let proof = prove(&dir.start, dir.path(), &stream);
    assert_eq!(proof.mode, Mode::Enforce);
    assert_eq!(proof.unpaired, vec![tool_use("Write", Some("toolu_2"))]);
    assert_eq!(
        proof.unenforced_detail().as_deref(),
        Some("tool Write ran with no policy hook line (tool use toolu_2)")
    );
}

#[test]
fn a_policy_file_in_the_same_mode_with_its_rules_emptied_is_flagged() {
    let dir = try_dir(rules_of(&declared()), Mode::Enforce, false, &[]);
    let stream = dir.path().join("stream.jsonl");
    std::fs::write(&stream, "").unwrap();
    let location = PolicyFiles::location(dir.path());
    let mut file: PolicyFile =
        serde_json::from_str(&std::fs::read_to_string(&location).unwrap()).unwrap();
    file.rules.clear();
    std::fs::write(&location, serde_json::to_string_pretty(&file).unwrap()).unwrap();
    let proof = prove(&dir.start, dir.path(), &stream);
    assert_eq!(proof.mode, Mode::Enforce);
    assert_eq!(
        proof.unenforced_detail(),
        Some(format!(
            "the try's policy file {} was changed from what the runner wrote",
            location.display()
        ))
    );
}

#[test]
fn the_proof_takes_the_mode_the_runner_started_with_and_flags_a_changed_or_missing_policy_file() {
    let dir = try_dir(rules_of(&declared()), Mode::Enforce, false, &[]);
    let stream = dir.path().join("stream.jsonl");
    std::fs::write(&stream, "").unwrap();
    assert_eq!(prove(&dir.start, dir.path(), &stream).file_problem, None);

    // The agent rewrote `policy.json` to audit mode: the proof keeps the runner's enforce mode
    // and names the change.
    let location = PolicyFiles::location(dir.path());
    let mut file: PolicyFile =
        serde_json::from_str(&std::fs::read_to_string(&location).unwrap()).unwrap();
    file.mode = Mode::Audit;
    std::fs::write(&location, serde_json::to_string(&file).unwrap()).unwrap();
    let proof = prove(&dir.start, dir.path(), &stream);
    assert_eq!(proof.mode, Mode::Enforce);
    assert_eq!(
        proof.unenforced_detail(),
        Some(format!(
            "the try's policy file {} was changed to audit mode",
            location.display()
        ))
    );

    // Unreadable, then missing.
    std::fs::write(&location, "not json").unwrap();
    let detail = prove(&dir.start, dir.path(), &stream)
        .unenforced_detail()
        .unwrap();
    assert!(detail.contains("cannot be read"), "{detail}");
    std::fs::remove_file(&location).unwrap();
    let detail = prove(&dir.start, dir.path(), &stream)
        .unenforced_detail()
        .unwrap();
    assert!(detail.contains("cannot be read"), "{detail}");
}

#[test]
fn a_task_child_call_goes_through_the_hook_and_pairs_with_its_line() {
    // Hooks reach Task-tool children: no `task-unhooked` rule, and the child's call (marked by
    // its agent id) is decided and logged like any other.
    let builtins = Builtins {
        runner_command: Some("claude".to_string()),
        hooks_reach_task_children: true,
        ..Builtins::default()
    };
    let rules = effective(&declared(), &[], &[], &builtins);
    assert!(rules.iter().all(|rule| rule.id != TASK_UNHOOKED));
    let dir = try_dir(rules, Mode::Enforce, false, &[]);
    let task = run_hook(
        dir.path(),
        &hook_input("Task", json!({ "prompt": "look" }), "toolu_1", None),
    );
    assert_eq!(task.code, 0);
    let child = run_hook(
        dir.path(),
        &hook_input(
            "Bash",
            json!({ "command": "rg pat" }),
            "toolu_2",
            Some("agent-7"),
        ),
    );
    assert_eq!(child.code, 2);
    assert!(child.stderr.contains("no-tree-search"), "{}", child.stderr);
    let stream = dir.path().join("stream.jsonl");
    std::fs::write(
        &stream,
        [
            assistant(&[("toolu_1", "Task")], None),
            assistant(&[("toolu_2", "Bash")], Some("toolu_1")),
            result("toolu_2", true),
            result("toolu_1", false),
        ]
        .join("\n"),
    )
    .unwrap();
    let proof = prove(&dir.start, dir.path(), &stream);
    assert_eq!(proof.unpaired, Vec::new());
    let logged = hook::read_log(&PolicyFiles::log(dir.path()));
    assert_eq!(logged[1].agent_id.as_deref(), Some("agent-7"));
    assert_eq!(proof.tally.refused, 1);
}

#[test]
fn the_task_tool_is_refused_under_task_unhooked_where_hooks_do_not_reach_children() {
    // The merged default: hooks are not known to reach Task-tool children.
    let dir = try_dir(rules_of(&declared()), Mode::Enforce, false, &[]);
    for tool in ["Task", "Agent"] {
        let output = run_hook(
            dir.path(),
            &hook_input(tool, json!({ "prompt": "look" }), "toolu_1", None),
        );
        assert_eq!(output.code, 2, "{tool}");
        assert!(
            output
                .stderr
                .starts_with(&format!("Refused by workflow policy `{TASK_UNHOOKED}`")),
            "{}",
            output.stderr
        );
    }
}

#[test]
fn ask_once_refuses_attended_until_consent_and_acts_as_refuse_unattended() {
    let deploy = json!({ "command": "deploy prod" });
    let attended = try_dir(rules_of(&declared()), Mode::Enforce, false, &[]);
    let output = run_hook(
        attended.path(),
        &hook_input("Bash", deploy.clone(), "toolu_1", None),
    );
    assert_eq!(output.code, 2);
    assert_eq!(
        output.stderr,
        "Refused by workflow policy `ask-deploy`: needs consent for this run (`ask-deploy`): end your turn with `bongos_question`"
    );
    let tally = Tally::of(&hook::read_log(&PolicyFiles::log(attended.path())));
    assert_eq!(tally.asked, vec!["ask-deploy".to_string()]);
    assert_eq!(tally.refused, 1);

    // The next try of the run carries the consent row: the call goes through.
    let consented = try_dir(rules_of(&declared()), Mode::Enforce, false, &["ask-deploy"]);
    let output = run_hook(
        consented.path(),
        &hook_input("Bash", deploy.clone(), "toolu_1", None),
    );
    assert_eq!(output.code, 0);

    // Unattended, it is a plain refusal, and nothing is asked.
    let unattended = try_dir(rules_of(&declared()), Mode::Enforce, true, &[]);
    let output = run_hook(
        unattended.path(),
        &hook_input("Bash", deploy, "toolu_1", None),
    );
    assert_eq!(output.code, 2);
    assert_eq!(
        output.stderr,
        "Refused by workflow policy `ask-deploy`: deploying needs a person"
    );
    let tally = Tally::of(&hook::read_log(&PolicyFiles::log(unattended.path())));
    assert_eq!(tally.asked, Vec::<String>::new());
}

#[test]
fn the_tally_sums_each_rule_and_counts_what_audit_would_do() {
    let mut audit = line("Bash", None, "allow", Some("no-tree-search"));
    audit.would = Some("refuse".to_string());
    audit.mode = Some("audit".to_string());
    let lines = vec![
        line("Bash", None, "refuse", Some("no-tree-search")),
        line("mcp__search__find", None, "count", Some("search-tool")),
        line("mcp__search__find", None, "count", Some("search-tool")),
        line("Bash", None, "stop", Some("secret-pattern")),
        line("Read", None, "allow", None),
        audit,
    ];
    let tally = Tally::of(&lines);
    assert_eq!((tally.refused, tally.counted, tally.stopped), (2, 2, 1));
    assert_eq!(tally.by_rule["no-tree-search"].refused, 2);
    assert_eq!(tally.by_rule["search-tool"].counted, 2);
    assert_eq!(tally.by_rule["secret-pattern"].stopped, 1);
    assert!(!tally.by_rule.contains_key(""));
}

#[test]
fn a_call_that_ran_without_the_hook_waits_for_a_person() {
    use bongos_workflow_model::{FailureReason, WaitAction};
    let action = crate::env::action_for(
        FailureReason::PolicyUnenforced,
        None,
        &crate::env::EnvSettings::default(),
    );
    assert_eq!(action, WaitAction::Ask);
}

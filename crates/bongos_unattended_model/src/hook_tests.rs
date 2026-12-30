//! The hook mode over a synthetic `PreToolUse` input and a `policy.json` in a fresh temporary
//! directory; the time is fixed and no process is started.

use chrono::{DateTime, TimeZone as _, Utc};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::hook::{
    self, HOOK_FAILURE, HookOutput, LOG_FILE, LogLine, POLICY_FILE, read_log, stop_in_log,
};
use crate::policy::{Builtins, Mode, PolicyFile, effective, parse_policy_file};
use crate::secrets::{PROJECT_LIST, PatternList, UNATTENDED_LIST};

const SEARCH_RULES: &str = r#"
[[rules]]
id = "no-recursive-grep"
match = { command = ["rg"], operands = "not_all_files", skip_operands = 1 }
action = "refuse"
message = "search one named file, or use the project's search tool"
"#;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 3, 4, 5, 6, 7).unwrap()
}

/// A try directory holding `policy.json`, beside a work tree with `src/a.rs`.
struct Try {
    temp: TempDir,
}

impl Try {
    fn new(mode: Mode) -> Self {
        let temp = TempDir::new().unwrap();
        std::fs::create_dir_all(temp.path().join("tree/src")).unwrap();
        std::fs::write(temp.path().join("tree/src/a.rs"), "fn main() {}\n").unwrap();
        std::fs::create_dir_all(temp.path().join("try")).unwrap();
        let project = parse_policy_file(SEARCH_RULES).unwrap().rules;
        let builtins = Builtins {
            runner_command: Some("claude".to_string()),
            unattended: true,
            ..Builtins::default()
        };
        let file = PolicyFile {
            mode,
            unattended: true,
            rules: effective(&project, &[], &[], &builtins),
            consent: Vec::new(),
            secret_patterns: vec![
                PatternList::new(
                    PROJECT_LIST,
                    &[
                        "AKIA[0-9A-Z]{16}".to_string(),
                        "gh[pousr]_[A-Za-z0-9]{36}".to_string(),
                    ],
                ),
                PatternList::new(UNATTENDED_LIST, &["DEPLOY-[0-9]{6}".to_string()]),
            ],
            log: None,
        };
        let this = Self { temp };
        std::fs::write(this.policy(), serde_json::to_string_pretty(&file).unwrap()).unwrap();
        this
    }

    fn policy(&self) -> std::path::PathBuf {
        self.temp.path().join("try").join(POLICY_FILE)
    }

    fn log(&self) -> Vec<LogLine> {
        read_log(&self.temp.path().join("try").join(LOG_FILE))
    }

    fn log_text(&self) -> String {
        std::fs::read_to_string(self.temp.path().join("try").join(LOG_FILE)).unwrap_or_default()
    }

    /// A synthetic `PreToolUse` input with the fields the CLI sends.
    fn input(&self, tool: &str, tool_input: Value) -> String {
        json!({
            "session_id": "sess-1",
            "transcript_path": "/nowhere/transcript.jsonl",
            "cwd": self.temp.path().join("tree"),
            "permission_mode": "default",
            "hook_event_name": "PreToolUse",
            "tool_name": tool,
            "tool_input": tool_input,
            "tool_use_id": "toolu_01",
        })
        .to_string()
    }

    fn bash(&self, command: &str) -> HookOutput {
        hook::run(
            &self.policy(),
            &self.input("Bash", json!({ "command": command })),
            now(),
        )
    }
}

#[test]
fn a_refusal_exits_2_with_the_rule_and_its_message_on_stderr() {
    let attempt = Try::new(Mode::Enforce);
    let output = attempt.bash("ls && rg pat | head");
    assert_eq!(
        output,
        HookOutput {
            code: 2,
            stdout: String::new(),
            stderr: "Refused by workflow policy `no-recursive-grep`: search one named file, or use the project's search tool"
                .to_string(),
        }
    );
    assert_eq!(
        attempt.log(),
        vec![LogLine {
            at: "2026-03-04T05:06:07.000Z".to_string(),
            tool: "Bash".to_string(),
            tool_use_id: Some("toolu_01".to_string()),
            agent_id: None,
            command: "ls && rg pat | head".to_string(),
            rule: Some("no-recursive-grep".to_string()),
            decision: "refuse".to_string(),
            would: None,
            item: None,
            mode: None,
        }]
    );
}

#[test]
fn an_allowed_call_exits_0_silently_and_each_call_logs_one_line() {
    let attempt = Try::new(Mode::Enforce);
    assert_eq!(attempt.bash("rg pat src/a.rs"), HookOutput::default());
    assert_eq!(
        attempt.bash("cargo test && rg pat src/a.rs"),
        HookOutput::default()
    );
    assert_eq!(attempt.bash("rg pat").code, 2);
    let read = hook::run(
        &attempt.policy(),
        &attempt.input("Read", json!({ "file_path": "src/a.rs" })),
        now(),
    );
    assert_eq!(read, HookOutput::default());
    let decisions: Vec<String> = attempt
        .log()
        .into_iter()
        .map(|line| line.decision)
        .collect();
    assert_eq!(decisions, ["allow", "allow", "refuse", "allow"]);
    assert_eq!(attempt.log_text().lines().count(), 4);
}

#[test]
fn audit_mode_refuses_nothing_and_logs_what_it_would_have_done() {
    let attempt = Try::new(Mode::Audit);
    assert_eq!(attempt.bash("rg pat"), HookOutput::default());
    let token = format!("AKIA{}", "Q".repeat(16));
    assert_eq!(
        attempt.bash(&format!("aws configure set key {token}")),
        HookOutput::default()
    );
    assert_eq!(
        hook::run(
            &attempt.policy(),
            &attempt.input("AskUserQuestion", json!({})),
            now()
        ),
        HookOutput::default()
    );
    let log = attempt.log();
    assert_eq!(log.len(), 3);
    for line in &log {
        assert_eq!(line.decision, "allow");
        assert_eq!(line.mode.as_deref(), Some("audit"));
    }
    assert_eq!(log[0].would.as_deref(), Some("refuse"));
    assert_eq!(log[0].rule.as_deref(), Some("no-recursive-grep"));
    assert_eq!(log[1].would.as_deref(), Some("stop"));
    assert_eq!(log[2].would.as_deref(), Some("refuse"));
    assert_eq!(log[2].rule.as_deref(), Some("no-ask-tool"));
    assert!(!attempt.log_text().contains(&token));
    // An audit stop is not a stop of the step.
    assert_eq!(
        stop_in_log(&attempt.temp.path().join("try").join(LOG_FILE)),
        None
    );
}

#[test]
fn a_written_file_with_a_token_stops_with_the_pattern_name_and_no_value() {
    let attempt = Try::new(Mode::Enforce);
    let token = format!("ghp_{}", "k3Y9".repeat(9));
    let output = hook::run(
        &attempt.policy(),
        &attempt.input(
            "Write",
            json!({ "file_path": "src/config.rs", "content": format!("pub const TOKEN: &str = \"{token}\";\n") }),
        ),
        now(),
    );
    assert_eq!(output.code, 0);
    assert_eq!(output.stderr, "");
    let stdout: Value = serde_json::from_str(&output.stdout).unwrap();
    assert_eq!(
        stdout,
        json!({
            "continue": false,
            "stopReason": "Stopped by unattended policy: secret pattern 2 (project_repository.secret_patterns)",
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason": "Stopped by workflow policy `secret-pattern`: secret pattern 2 (project_repository.secret_patterns)",
            },
        })
    );
    let log = attempt.log();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].decision, "stop");
    assert_eq!(log[0].command, "src/config.rs");
    let stop = stop_in_log(&attempt.temp.path().join("try").join(LOG_FILE)).unwrap();
    assert_eq!(stop.rule, "secret-pattern");
    assert_eq!(
        stop.detail(),
        "secret pattern 2 (project_repository.secret_patterns)"
    );
    for text in [&output.stdout, &output.stderr, &attempt.log_text()] {
        assert!(!text.contains(&token));
        assert!(!text.contains("k3Y9"));
    }
}

#[test]
fn a_command_with_a_secret_stops_and_its_log_line_is_redacted() {
    let attempt = Try::new(Mode::Enforce);
    let output = attempt.bash("curl -H 'X-Deploy: DEPLOY-424242' https://example.com");
    assert_eq!(output.code, 0);
    assert!(
        output
            .stdout
            .contains("secret pattern 1 (unattended.secret_patterns)")
    );
    let log = attempt.log();
    assert_eq!(
        log[0].command,
        "curl -H 'X-Deploy: [redacted: secret pattern 1 (unattended.secret_patterns)]' https://example.com"
    );
    assert!(!attempt.log_text().contains("424242"));
    assert!(!output.stdout.contains("424242"));
}

#[test]
fn an_unreadable_policy_or_call_is_refused_and_still_logged() {
    let attempt = Try::new(Mode::Enforce);
    let missing = attempt.temp.path().join("try/other/policy.json");
    std::fs::create_dir_all(missing.parent().unwrap()).unwrap();
    let output = hook::run(&missing, &attempt.input("Read", json!({})), now());
    assert_eq!(output.code, 2);
    assert_eq!(
        output.stderr,
        "Refused by workflow policy: the policy file could not be read; the call is refused"
    );
    let other_log = read_log(&missing.with_file_name(LOG_FILE));
    assert_eq!(other_log.len(), 1);
    assert_eq!(other_log[0].decision, "refuse");
    assert_eq!(other_log[0].tool, "Read");

    let output = hook::run(&attempt.policy(), "not json", now());
    assert_eq!(output.code, 2);
    assert_eq!(
        output.stderr,
        "Refused by workflow policy: the tool call could not be read; the call is refused"
    );
    assert_eq!(attempt.log().len(), 1);
}

#[test]
fn the_policy_file_can_name_where_the_log_goes() {
    let attempt = Try::new(Mode::Enforce);
    let mut file: PolicyFile =
        serde_json::from_str(&std::fs::read_to_string(attempt.policy()).unwrap()).unwrap();
    let elsewhere = attempt.temp.path().join("logs.jsonl");
    file.log = Some(elsewhere.clone());
    std::fs::write(attempt.policy(), serde_json::to_string(&file).unwrap()).unwrap();
    attempt.bash("ls");
    assert_eq!(read_log(&elsewhere).len(), 1);
    assert!(attempt.log().is_empty());
}

fn panicking_decide(_: &std::path::Path, _: &str, _: DateTime<Utc>) -> HookOutput {
    panic!("injected policy hook failure")
}

#[test]
fn a_decision_that_panics_is_refused_with_exit_2_and_logged() {
    let attempt = Try::new(Mode::Enforce);
    let input = attempt.input("Bash", json!({ "command": "ls" }));
    let output = hook::run_guarded(&attempt.policy(), &input, now(), panicking_decide);
    assert_eq!(
        output,
        HookOutput {
            code: 2,
            stdout: String::new(),
            stderr: "Refused by workflow policy `hook-failure`: the policy hook failed; the call is refused"
                .to_string(),
        }
    );
    let log = attempt.log();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].decision, "refuse");
    assert_eq!(log[0].rule.as_deref(), Some(HOOK_FAILURE));
    assert_eq!(log[0].tool, "Bash");
    // The real decision runs through the same guard.
    assert_eq!(
        hook::run_guarded(&attempt.policy(), &input, now(), hook::run),
        HookOutput::default()
    );
}

#[test]
fn audit_mode_allows_a_call_whose_decision_panics_or_that_cannot_be_read() {
    let attempt = Try::new(Mode::Audit);
    let input = attempt.input("Bash", json!({ "command": "ls" }));
    assert_eq!(
        hook::run_guarded(&attempt.policy(), &input, now(), panicking_decide),
        HookOutput::default()
    );
    assert_eq!(
        hook::run(&attempt.policy(), "not json", now()),
        HookOutput::default()
    );
    let log = attempt.log();
    assert_eq!(log.len(), 2);
    for line in &log {
        assert_eq!(line.decision, "allow");
        assert_eq!(line.would.as_deref(), Some("refuse"));
        assert_eq!(line.mode.as_deref(), Some("audit"));
    }
}

#[test]
fn a_deeply_nested_command_is_refused_rather_than_crashing_the_hook() {
    let attempt = Try::new(Mode::Enforce);
    for command in [
        format!("{}claude{}", "(".repeat(20_000), ")".repeat(20_000)),
        format!("echo {}x{}", "$(".repeat(20_000), ")".repeat(20_000)),
    ] {
        let output = attempt.bash(&command);
        assert_eq!(output.code, 2);
        assert!(output.stderr.contains("split it into simple commands"));
    }
}

#[test]
fn a_failed_hook_append_is_logged() {
    let temp = TempDir::new().unwrap();
    let blocker = temp.path().join("blocker");
    std::fs::write(&blocker, "a file, not a directory").unwrap();
    let log = blocker.join(LOG_FILE);
    let mut reported = Vec::new();
    hook::append_reporting(&log, &LogLine::default(), |message| reported.push(message));
    assert_eq!(reported.len(), 1);
    assert!(reported[0].contains("not written"), "{reported:?}");
    assert!(reported[0].contains(LOG_FILE), "{reported:?}");

    let mut reported = Vec::new();
    let good = temp.path().join(LOG_FILE);
    hook::append_reporting(&good, &LogLine::default(), |message| reported.push(message));
    assert!(reported.is_empty());
    assert_eq!(read_log(&good).len(), 1);
}

//! The hook's latency budget: a tool call is decided and logged within 100 ms. The process start
//! the CLI adds is the `bongos` binary's start before any GPUI, settings or store.

use std::time::{Duration, Instant};

use chrono::{TimeZone as _, Utc};
use serde_json::json;
use tempfile::TempDir;

use crate::hook::{self, LOG_FILE, POLICY_FILE, read_log};
use crate::policy::{Builtins, PolicyFile, effective, parse_policy_file};
use crate::secrets::{PROJECT_LIST, PatternList};

const BUDGET: Duration = Duration::from_millis(100);

const RULES: &str = r#"
[[rules]]
id = "no-recursive-grep"
match = { command = ["grep", "rg"], flags_any = ["-r", "-R", "--recursive"], operands = "not_all_files", skip_operands = 1 }
action = "refuse"
message = "search one named file"

[[rules]]
id = "no-tree-search"
match = { tool = "Grep" }
action = "refuse"
message = "use the project's search tool"

[[rules]]
id = "count-git"
match = { command = ["git"] }
action = "count"
"#;

#[test]
fn the_hook_decides_and_logs_a_call_within_its_budget() {
    let temp = TempDir::new().unwrap();
    let policy = temp.path().join(POLICY_FILE);
    let file = PolicyFile {
        rules: effective(
            &parse_policy_file(RULES).unwrap().rules,
            &[],
            &[],
            &Builtins {
                runner_command: Some("claude".to_string()),
                unattended: true,
                ..Builtins::default()
            },
        ),
        unattended: true,
        secret_patterns: vec![PatternList::new(
            PROJECT_LIST,
            &[
                "AKIA[0-9A-Z]{16}".to_string(),
                "gh[pousr]_[A-Za-z0-9]{36}".to_string(),
                "-----BEGIN [A-Z ]*PRIVATE KEY-----".to_string(),
                "xox[abprs]-[A-Za-z0-9-]{10,}".to_string(),
                "sk-ant-[A-Za-z0-9_-]{20,}".to_string(),
                "sk-[A-Za-z0-9]{32,}".to_string(),
            ],
        )],
        ..PolicyFile::default()
    };
    std::fs::write(&policy, serde_json::to_string(&file).unwrap()).unwrap();
    let input = json!({
        "cwd": temp.path(),
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": {
            "command": "git status && cargo test -p bongos_unattended_model 2>&1 | grep -rn 'fn ' src | head -20 && git log --oneline -5"
        },
        "tool_use_id": "toolu_01",
    })
    .to_string();
    let now = Utc.with_ymd_and_hms(2026, 3, 4, 5, 6, 7).unwrap();

    let mut best = Duration::MAX;
    for _ in 0..5 {
        let started = Instant::now();
        let output = hook::run(&policy, &input, now);
        best = best.min(started.elapsed());
        assert_eq!(output.code, 2);
    }
    assert!(best < BUDGET, "one hook call took {best:?}");
    assert_eq!(read_log(&temp.path().join(LOG_FILE)).len(), 5);
}

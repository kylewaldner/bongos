//! The Claude runner's side of usage limits: a limit read from the stream, the tokens of a
//! result, a resumed session (`--resume`, never `--fork-session`) and one that is lost. Streams
//! are synthetic lines written for these tests, with made-up ids and times; no process starts.

use std::path::Path;

use bongos_chat::model::Capabilities;
use bongos_workflow_model::{FailureReason, NodeKey, Tokens, parse};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::dispatch_agent::session_for;
use crate::runner_claude::{
    AgentDefaults, ClaudeCli, ClaudeNode, Exit, NodeCaps, RUNNER_NAME, STREAM_FILE, Session,
    classify, read_stream,
};
use crate::runtime::LimitStop;

const NODE: &str = r#"
schema = 1
name = "work"
start = "work"

[nodes.work]
kind = "agent"
prompt = "work.md"
output = { done = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

const SESSION: &str = "00000000-0000-4000-8000-00000053a001";

fn patterns() -> Vec<String> {
    ["usage limit", "rate limit", "limit reached", "resets at"]
        .iter()
        .map(|pattern| pattern.to_string())
        .collect()
}

fn node(session: Session, root: &Path) -> ClaudeNode {
    let definition = parse(NODE).unwrap();
    let declared = definition.node("work").unwrap();
    ClaudeNode {
        git_credential: None,
        caps: NodeCaps::resolve(&definition, declared, &AgentDefaults::default()),
        output: declared.output.clone(),
        schema: declared.schema.clone(),
        schema_text: declared.schema.document().to_string(),
        mcp_exclude: Vec::new(),
        mcp_installed: Default::default(),
        prompt: "Do the work.\n".to_string(),
        system: String::new(),
        worktree: root.join("worktree"),
        try_dir: root.join("try"),
        workflow: definition.name.clone(),
        project: None,
        outcome_channel: false,
        task_id: "task-53".to_string(),
        task_dir: root.join("task"),
        mcp_scope: definition.mcp_scope,
        own_subtree_edits: false,
        node_result: root.join("try/node-result.json"),
        session,
        usage_limit_patterns: patterns(),
        confinement: None,
        env: Vec::new(),
        fenced: false,
        policy: None,
        work_ahead: None,
    }
}

fn cli(flags: &[&str]) -> ClaudeCli {
    let mut all = vec![
        "--print",
        "--output-format",
        "--verbose",
        "--model",
        "--permission-mode",
        "--allowedTools",
        "--max-turns",
        "--json-schema",
        "--append-system-prompt-file",
        "--session-id",
    ];
    all.extend_from_slice(flags);
    ClaudeCli {
        command: "claude".to_string(),
        program: "/nonexistent/claude".into(),
        extra_args: Vec::new(),
        caps: Capabilities::from_names("2.1.331", &all, &[]),
    }
}

fn lines(events: &[Value]) -> String {
    events
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

fn init() -> Value {
    json!({"type": "system", "subtype": "init", "session_id": SESSION, "mcp_servers": []})
}

fn limit_event(status: &str, resets_at: i64) -> Value {
    json!({
        "type": "rate_limit_event",
        "rate_limit_info": {"status": status, "resetsAt": resets_at, "rateLimitType": "five_hour"},
        "uuid": "00000000-0000-4000-8000-00000053e001",
        "session_id": SESSION,
    })
}

fn key() -> NodeKey {
    NodeKey::new("work", 1)
}

#[test]
fn a_limit_stream_fails_with_usage_limit_its_reset_and_its_session() {
    let root = TempDir::new().unwrap();
    let node = node(Session::New(SESSION.to_string()), root.path());
    let stream = lines(&[
        init(),
        limit_event("rejected", 2_000_003_600),
        json!({"type": "result", "subtype": "error_during_execution", "is_error": true,
               "num_turns": 0, "session_id": SESSION, "result": "Claude usage limit reached."}),
    ]);
    let outcome = classify(&key(), &node, "claude", true, &stream, "", Exit::Code(1));
    let failure = outcome.outcome.unwrap_err();
    assert_eq!(failure.reason, FailureReason::UsageLimit);
    assert_eq!(failure.detail, "resets at 2033-05-18T04:33:20Z");
    assert_eq!(
        outcome.limit,
        Some(LimitStop {
            runner: RUNNER_NAME.to_string(),
            resets_at: Some("2033-05-18T04:33:20Z".to_string()),
        })
    );
    assert_eq!(outcome.session_id.as_deref(), Some(SESSION));
}

#[test]
fn a_warning_before_a_clean_success_is_not_a_limit_and_its_tokens_are_kept() {
    let root = TempDir::new().unwrap();
    let node = node(Session::New(SESSION.to_string()), root.path());
    let stream = lines(&[
        init(),
        limit_event("allowed_warning", 2_000_003_600),
        json!({"type": "result", "subtype": "success", "is_error": false, "num_turns": 2,
               "total_cost_usd": 0.03, "session_id": SESSION, "permission_denials": [],
               "usage": {"input_tokens": 120, "output_tokens": 45,
                         "cache_read_input_tokens": 300, "cache_creation_input_tokens": 60},
               "result": "done", "structured_output": {"done": "yes"}}),
    ]);
    let outcome = classify(&key(), &node, "claude", true, &stream, "", Exit::Code(0));
    assert_eq!(outcome.outcome, Ok(json!({"done": "yes"})));
    assert_eq!(outcome.limit, None);
    assert_eq!(
        outcome.tokens,
        Some(Tokens {
            input: 120,
            output: 45,
            cache_read: 300,
            cache_write: 60,
        })
    );
}

#[test]
fn the_stream_file_keeps_the_limit_event_among_many_lines() {
    let root = TempDir::new().unwrap();
    let node = node(Session::New(SESSION.to_string()), root.path());
    let mut events = vec![init()];
    for turn in 0..50 {
        events.push(json!({"type": "assistant", "message": {"content": [{"type": "text", "text": format!("turn {turn}")}]}}));
    }
    events.push(limit_event("rejected", 2_000_007_200));
    events.push(limit_event("allowed", 2_000_007_200));
    events.push(
        json!({"type": "result", "subtype": "error_during_execution", "is_error": true,
                       "session_id": SESSION, "result": "stopped"}),
    );
    let path = root.path().join(STREAM_FILE);
    std::fs::write(&path, lines(&events)).unwrap();
    let outcome = classify(
        &key(),
        &node,
        "claude",
        true,
        &read_stream(&path),
        "",
        Exit::Code(1),
    );
    assert_eq!(
        outcome.outcome.unwrap_err().reason,
        FailureReason::UsageLimit
    );
}

#[test]
fn a_resumed_try_passes_resume_and_never_fork_session() {
    let root = TempDir::new().unwrap();
    let cli = cli(&["--resume"]);
    let system = Path::new("/record/system.md");
    let resumed = cli.args(
        &node(Session::Resume(SESSION.to_string()), root.path()),
        system,
    );
    let at = resumed.iter().position(|arg| arg == "--resume").unwrap();
    assert_eq!(resumed[at + 1], SESSION);
    assert!(!resumed.iter().any(|arg| arg == "--session-id"));
    assert!(!resumed.iter().any(|arg| arg == "--fork-session"));
    let fresh = cli.args(
        &node(Session::New(SESSION.to_string()), root.path()),
        system,
    );
    assert!(!fresh.iter().any(|arg| arg == "--resume"));
    assert!(fresh.iter().any(|arg| arg == "--session-id"));

    // A CLI without `--resume` gets a new session: the node reruns from its start.
    assert_eq!(
        session_for(Some(SESSION), &cli),
        Session::Resume(SESSION.to_string())
    );
    assert!(
        matches!(session_for(Some(SESSION), &self::cli(&[])), Session::New(id) if id != SESSION)
    );
    assert!(matches!(session_for(None, &cli), Session::New(_)));
}

#[test]
fn a_resumed_session_that_cannot_be_found_is_lost() {
    let root = TempDir::new().unwrap();
    let node = node(Session::Resume(SESSION.to_string()), root.path());
    let stderr = format!("No conversation found with session ID: {SESSION}\n");
    let outcome = classify(&key(), &node, "claude", true, "", &stderr, Exit::Code(1));
    let failure = outcome.outcome.unwrap_err();
    assert_eq!(failure.reason, FailureReason::AgentExitedNonzero);
    assert!(failure.detail.contains(SESSION), "{}", failure.detail);
    assert_eq!(
        outcome.session_lost.as_deref(),
        Some(format!("No conversation found with session ID: {SESSION}").as_str())
    );
    // The same words from a try that started a new session are a plain failure.
    let fresh = self::node(Session::New(SESSION.to_string()), root.path());
    let outcome = classify(&key(), &fresh, "claude", true, "", &stderr, Exit::Code(1));
    assert_eq!(outcome.session_lost, None);
}

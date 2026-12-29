//! The Codex lines are the design's `unverified` assumptions (Codex was not installed for the
//! spike); these tests pin the table's current values, so a later check changes data and tests
//! together.

use crate::adapter_tests::{ARTIFACT, RUNTIME, SESSION, SOURCE, codex_caps, plan, strings};
use crate::*;

const KEY: &str = "model_instructions_file";

fn adapter() -> CodexAdapter {
    CodexAdapter::new("codex")
}

fn launch(kind: LaunchKind, session: Option<&str>, drop: &[&str]) -> LaunchSpec {
    adapter().launch(&plan(Agent::Codex, kind, session), &codex_caps(drop))
}

fn instructions() -> String {
    format!("{KEY}=\"{RUNTIME}/system.md\"")
}

fn line(head: &[&str]) -> Vec<String> {
    let mut args = strings(head);
    args.extend(strings(&[
        "-c",
        &instructions(),
        "-m",
        "haiku",
        "--verbose",
    ]));
    args
}

fn fork(native: bool) -> LaunchKind {
    LaunchKind::Fork {
        source_session: SOURCE.to_string(),
        native,
    }
}

#[test]
fn new_line_unverified() {
    let spec = launch(LaunchKind::New, None, &[]);
    assert_eq!(spec.program, "codex");
    assert_eq!(spec.args, line(&[]));
    // Capture is the only way to learn a Codex id, so it is no fallback label.
    assert!(spec.fallbacks.is_empty());
    assert!(spec.capture_session_id);
}

#[test]
fn resume_line_unverified() {
    let spec = launch(LaunchKind::Resume, Some(SESSION), &[]);
    assert_eq!(spec.args, line(&["resume", SESSION]));
    assert!(spec.fallbacks.is_empty() && !spec.capture_session_id);
}

#[test]
fn fork_line_unverified() {
    let spec = launch(fork(true), None, &[]);
    assert_eq!(spec.args, line(&["fork", SOURCE]));
    assert!(spec.capture_session_id);
}

#[test]
fn handoff_line_unverified_is_a_new_conversation() {
    let spec = launch(fork(false), None, &[]);
    assert_eq!(spec.args, line(&[]));
    assert!(spec.fallbacks.is_empty() && spec.capture_session_id);
}

#[test]
fn no_fork_subcommand_starts_a_handoff_unverified() {
    let spec = launch(fork(true), None, &["fork"]);
    assert_eq!(spec.args, line(&[]));
    assert_eq!(spec.fallbacks, vec![Fallback::ForkUnsupported]);
    assert!(!adapter().shape(&codex_caps(&["fork"])).native_fork);
    assert!(adapter().shape(&codex_caps(&[])).native_fork);
}

#[test]
fn resume_without_an_id_takes_the_latest_unverified() {
    let spec = launch(LaunchKind::Resume, None, &[]);
    assert_eq!(spec.args, line(&["resume", "--last"]));
    assert_eq!(spec.fallbacks, vec![Fallback::ResumedLatest]);
    assert!(!spec.capture_session_id);
}

#[test]
fn resume_without_an_id_or_last_restarts_unverified() {
    let spec = launch(LaunchKind::Resume, None, &["--last"]);
    assert_eq!(spec.args, line(&[]));
    assert!(spec.fallbacks.contains(&Fallback::RestartNoSession));
    assert!(spec.capture_session_id);
}

#[test]
fn no_instructions_key_sends_the_path_as_the_first_message_unverified() {
    let table = CodexTable {
        instructions_key: None,
        ..CODEX_TABLE
    };
    let adapter = CodexAdapter::with_table("codex", table);
    let spec = adapter.launch(
        &plan(Agent::Codex, LaunchKind::Resume, Some(SESSION)),
        &codex_caps(&[]),
    );
    let prompt = format!("Read {RUNTIME}/system.md before anything else");
    assert_eq!(
        spec.args,
        strings(&["resume", SESSION, "-m", "haiku", "--verbose", &prompt])
    );
    assert_eq!(spec.fallbacks, vec![Fallback::ContextAsFirstMessage]);
    // No config flag at all is the same case.
    let spec = launch(LaunchKind::Resume, Some(SESSION), &["-c", "--config"]);
    assert_eq!(spec.args.last().map(String::as_str), Some(prompt.as_str()));
    assert_eq!(spec.fallbacks, vec![Fallback::ContextAsFirstMessage]);
}

#[test]
fn model_flag_falls_back_to_the_long_name_then_omits() {
    let spec = launch(LaunchKind::Resume, Some(SESSION), &["-m"]);
    assert!(spec.args.windows(2).any(|w| w == ["--model", "haiku"]));
    let spec = launch(LaunchKind::Resume, Some(SESSION), &["-m", "--model"]);
    assert!(!spec.args.contains(&"haiku".to_string()));
    assert_eq!(spec.fallbacks, vec![Fallback::ModelOmitted]);
}

#[test]
fn the_instructions_value_is_a_quoted_toml_string_unverified() {
    let mut p = plan(Agent::Codex, LaunchKind::New, None);
    p.files.system_path = "/rt/a \"b\"\\c/codex-instructions.md".into();
    let spec = adapter().launch(&p, &codex_caps(&[]));
    assert!(spec.args.contains(&format!(
        "{KEY}=\"/rt/a \\\"b\\\"\\\\c/codex-instructions.md\""
    )));
}

#[test]
fn no_argv_carries_an_artifact_path() {
    for kind in [LaunchKind::New, LaunchKind::Resume, fork(true), fork(false)] {
        let spec = launch(kind, Some(SESSION), &[]);
        for arg in &spec.args {
            assert!(
                !arg.contains(ARTIFACT) && !arg.contains("SYSTEM-TEXT"),
                "{arg}"
            );
        }
        assert!(
            spec.args
                .iter()
                .any(|a| a.contains(&format!("{RUNTIME}/system.md")))
        );
    }
}

#[test]
fn login_probe_and_parse_unverified() {
    let adapter = adapter();
    assert_eq!(
        adapter.login_probe(&codex_caps(&[])),
        Some(strings(&["login", "status"]))
    );
    assert_eq!(adapter.login_probe(&codex_caps(&["login"])), None);
    assert_eq!(adapter.parse_login("Logged in", 0), Login::LoggedIn);
    assert_eq!(adapter.parse_login("", 0), Login::LoggedIn);
    assert_eq!(adapter.parse_login("Not logged in", 0), Login::LoggedOut);
    assert_eq!(adapter.parse_login("Logged in", 1), Login::LoggedOut);
}

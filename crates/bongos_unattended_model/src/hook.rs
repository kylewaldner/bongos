//! The policy hook mode: `bongos --policy-hook <try dir>/policy.json`, which the Claude CLI runs
//! before every tool call (`PreToolUse`) with the call's JSON on standard input.
//!
//! [`run_if_invoked`] is called at the top of `main`, before any GPUI, settings or store: the
//! mode reads only its `policy.json` and standard input, decides with [`policy::decide`],
//! appends one line to `policy.jsonl` (the command redacted with the secret patterns) and exits:
//!
//! - 0 to allow (and in audit mode, always, stops included);
//! - 2 with "Refused by workflow policy `<id>`: <message>" on standard error to refuse, which the
//!   CLI hands to the model as the call's error;
//! - 0 with `{"continue": false, "stopReason": ..}` and a `deny` decision on standard output
//!   for a stop, so the call is refused and the session ends. The step then ends blocked on the
//!   stop list's `secret` item, read back from the log ([`stop_in_log`]).
//!
//! A policy file or a call that cannot be read is refused (fail closed; an unreadable call is
//! allowed in audit mode), and so is a call whose decision panics ([`run_guarded`]).

use std::ffi::OsStr;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use bongos_core::jsonl::{self, AppendOptions, Invalid, ReadOptions, TornLast};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::policy::{self, Decision, Mode, PolicyFile, ToolCall};
use crate::secrets;

/// The argument that starts the hook mode, followed by the path of `policy.json`.
pub const HOOK_FLAG: &str = "--policy-hook";
/// The policy file of a try.
pub const POLICY_FILE: &str = "policy.json";
/// The hook's log of a try, one line per call.
pub const LOG_FILE: &str = "policy.jsonl";

/// What the hook prints and its exit code.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookOutput {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// One line of `policy.jsonl`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogLine {
    pub at: String,
    pub tool: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    /// Set for a call of a Task-tool child agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// The command (or written path, or tool input), secrets redacted, at most 200 characters.
    #[serde(default)]
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// `allow`, `count`, `refuse`, `ask_once` or `stop`: what was done.
    pub decision: String,
    /// In audit mode, what enforce would have done when it is not `allow`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub would: Option<String>,
    /// The stop-list item of a stop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

#[derive(Deserialize)]
struct HookInput {
    #[serde(default)]
    tool_name: String,
    #[serde(default)]
    tool_input: Value,
    #[serde(default)]
    cwd: Option<PathBuf>,
    #[serde(default)]
    tool_use_id: Option<String>,
    #[serde(default)]
    agent_id: Option<String>,
}

/// Runs the hook mode and exits when this process was started as `bongos --policy-hook <file>`;
/// returns at once otherwise.
pub fn run_if_invoked() {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(OsStr::new(HOOK_FLAG)) {
        return;
    }
    // A panic is turned into a refusal below; its default report would only add noise to the
    // refusal the agent reads. The process exits right after, so the global hook is harmless.
    std::panic::set_hook(Box::new(|_| {}));
    let output = match args.next() {
        Some(path) => {
            let mut input = String::new();
            // An unreadable input stays empty, and an empty call is refused.
            let _ = std::io::stdin().read_to_string(&mut input);
            run_guarded(Path::new(&path), &input, Utc::now(), run)
        }
        None => refusal_without_rule("no policy file was named"),
    };
    let mut stdout = std::io::stdout();
    let _ = stdout.write_all(output.stdout.as_bytes());
    let _ = stdout.flush();
    let mut stderr = std::io::stderr();
    let _ = stderr.write_all(output.stderr.as_bytes());
    let _ = stderr.flush();
    std::process::exit(output.code);
}

/// The stack of the thread that decides a call: far more than any command line within
/// [`policy::MAX_COMMAND_NESTING`] needs, so the recursive shell parser never overflows it.
pub const DECIDE_STACK_BYTES: usize = 64 * 1024 * 1024;
/// The rule a refusal names when the hook itself failed.
pub const HOOK_FAILURE: &str = "hook-failure";

/// The signature of [`run`], which [`run_guarded`] calls; a test passes one that panics.
pub type Decide = fn(&Path, &str, DateTime<Utc>) -> HookOutput;

/// Runs `decide` on a thread with a [`DECIDE_STACK_BYTES`] stack and turns a panic or a thread
/// that cannot start into a refusal: the CLI treats any exit code other than 0 and 2 as
/// non-blocking, so a crash must never reach it. In audit mode (when the policy file says so)
/// the failure is only logged and the call allowed. A stack overflow still aborts the process;
/// the command length and nesting caps of [`policy::simple_commands`] keep the parser far from
/// that.
pub fn run_guarded(
    policy_path: &Path,
    input: &str,
    now: DateTime<Utc>,
    decide: Decide,
) -> HookOutput {
    let (owned_path, owned_input) = (policy_path.to_path_buf(), input.to_string());
    let joined = std::thread::Builder::new()
        .name("policy-hook".to_string())
        .stack_size(DECIDE_STACK_BYTES)
        .spawn(move || decide(&owned_path, &owned_input, now))
        .map(|handle| handle.join());
    match joined {
        Ok(Ok(output)) => output,
        _ => std::panic::catch_unwind(|| hook_failure(policy_path, input, now))
            .unwrap_or_else(|_| failure_refusal()),
    }
}

fn failure_refusal() -> HookOutput {
    HookOutput {
        code: 2,
        stdout: String::new(),
        stderr: refusal_text(HOOK_FAILURE, "the policy hook failed; the call is refused"),
    }
}

/// Logs a failed decision and refuses the call, or allows it in audit mode.
fn hook_failure(policy_path: &Path, input: &str, now: DateTime<Utc>) -> HookOutput {
    let file: Option<PolicyFile> = std::fs::read_to_string(policy_path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok());
    let audit = file.as_ref().is_some_and(|file| file.mode == Mode::Audit);
    let tool = serde_json::from_str::<HookInput>(input)
        .map(|input| input.tool_name)
        .unwrap_or_default();
    let refuse = Decision::Refuse {
        rule: HOOK_FAILURE.to_string(),
        message: String::new(),
    };
    let mut line = LogLine {
        at: now.to_rfc3339_opts(SecondsFormat::Millis, true),
        tool,
        rule: Some(HOOK_FAILURE.to_string()),
        decision: refuse.word().to_string(),
        ..LogLine::default()
    };
    if audit {
        line.mode = Some(Mode::Audit.word().to_string());
        line.would = Some(refuse.word().to_string());
        line.decision = Decision::Allow.word().to_string();
    }
    append(&log_path(policy_path, file.as_ref()), &line);
    if audit {
        HookOutput::default()
    } else {
        failure_refusal()
    }
}

/// The refusal text the agent reads.
pub fn refusal_text(rule: &str, message: &str) -> String {
    format!("Refused by workflow policy `{rule}`: {message}")
}

fn refusal_without_rule(why: &str) -> HookOutput {
    HookOutput {
        code: 2,
        stdout: String::new(),
        stderr: format!("Refused by workflow policy: {why}; the call is refused"),
    }
}

/// Where the hook of `policy_path` logs: the file's `log`, else `policy.jsonl` beside it.
fn log_path(policy_path: &Path, file: Option<&PolicyFile>) -> PathBuf {
    file.and_then(|file| file.log.clone())
        .unwrap_or_else(|| policy_path.with_file_name(LOG_FILE))
}

/// Appends `line` to `log` in one write, so lines of hooks running at once never mix.
/// A failure is written to standard error (the hook runs before any logger is installed, so
/// `log` would be silent); a call with no line is caught at node end (the policy was not enforced).
fn append(log: &Path, line: &LogLine) {
    append_reporting(log, line, |message| {
        eprintln!("{message}");
        log::error!("{message}");
    });
}

/// [`append`] with the failure message handed to `report`.
pub(crate) fn append_reporting(log: &Path, line: &LogLine, report: impl FnOnce(String)) {
    if let Err(error) = jsonl::append(log, line, AppendOptions::default()) {
        report(format!("hook log {} not written: {error}", log.display()));
    }
}

/// The hook's work for one call: `policy_path` is the try's `policy.json`, `input` the call's
/// JSON, `now` the time its log line records.
pub fn run(policy_path: &Path, input: &str, now: DateTime<Utc>) -> HookOutput {
    let at = now.to_rfc3339_opts(SecondsFormat::Millis, true);
    let file: Option<PolicyFile> = std::fs::read_to_string(policy_path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok());
    let log = log_path(policy_path, file.as_ref());
    let parsed: Option<HookInput> = serde_json::from_str(input).ok();
    let Some(file) = file else {
        append(
            &log,
            &LogLine {
                at,
                tool: parsed.map(|input| input.tool_name).unwrap_or_default(),
                decision: "refuse".to_string(),
                ..LogLine::default()
            },
        );
        return refusal_without_rule("the policy file could not be read");
    };
    let Some(input) = parsed else {
        // Fail closed, except in audit mode, which allows everything.
        if file.mode == Mode::Audit {
            append(
                &log,
                &LogLine {
                    at,
                    decision: Decision::Allow.word().to_string(),
                    would: Some("refuse".to_string()),
                    mode: Some(Mode::Audit.word().to_string()),
                    ..LogLine::default()
                },
            );
            return HookOutput::default();
        }
        append(
            &log,
            &LogLine {
                at,
                decision: "refuse".to_string(),
                ..LogLine::default()
            },
        );
        return refusal_without_rule("the tool call could not be read");
    };
    let call = ToolCall {
        tool_name: input.tool_name,
        tool_input: input.tool_input,
        cwd: input.cwd,
    };
    let rules = file.rules();
    let decision = policy::decide(&rules, &call);
    let mut line = LogLine {
        at,
        tool: call.tool_name.clone(),
        tool_use_id: input.tool_use_id,
        agent_id: input.agent_id,
        command: secrets::redact_short(&call.shown(), rules.secrets()),
        rule: decision.rule().map(str::to_string),
        decision: decision.word().to_string(),
        item: match &decision {
            Decision::Stop { item, .. } => Some(item.clone()),
            _ => None,
        },
        ..LogLine::default()
    };
    if file.mode == Mode::Audit {
        line.mode = Some(Mode::Audit.word().to_string());
        if decision != Decision::Allow {
            line.would = Some(decision.word().to_string());
        }
        line.decision = Decision::Allow.word().to_string();
        append(&log, &line);
        return HookOutput::default();
    }
    append(&log, &line);
    match decision {
        Decision::Allow | Decision::Count { .. } => HookOutput::default(),
        Decision::Refuse { rule, message } | Decision::AskOnce { rule, message } => HookOutput {
            code: 2,
            stdout: String::new(),
            stderr: refusal_text(&rule, &message),
        },
        Decision::Stop { rule, item } => HookOutput {
            code: 0,
            stdout: json!({
                "continue": false,
                "stopReason": format!("Stopped by unattended policy: {item}"),
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "deny",
                    "permissionDecisionReason": format!("Stopped by workflow policy `{rule}`: {item}"),
                },
            })
            .to_string(),
            stderr: String::new(),
        },
    }
}

/// The lines of a `policy.jsonl`; a line that does not parse is left out.
pub fn read_log(log: &Path) -> Vec<LogLine> {
    let options = ReadOptions {
        invalid: Invalid::Skip,
        torn_last: TornLast::Skip,
    };
    jsonl::read_all(log, options)
        .map(|read| read.items)
        .unwrap_or_default()
}

/// A stop the hook made in enforce mode, as its log recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoggedStop {
    pub rule: String,
    pub item: String,
}

impl LoggedStop {
    /// The stop's detail on the stop list's `secret` item ("a secret or a purchase"):
    /// "secret pattern 2 (<list>)" for a secret, or the stop rule and its message.
    pub fn detail(&self) -> String {
        self.item.clone()
    }
}

/// The first stop recorded in `log` (audit lines record none).
pub fn stop_in_log(log: &Path) -> Option<LoggedStop> {
    read_log(log)
        .into_iter()
        .find(|line| line.decision == "stop")
        .map(|line| LoggedStop {
            rule: line.rule.unwrap_or_default(),
            item: line.item.unwrap_or_default(),
        })
}

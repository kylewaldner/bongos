//! The Claude Code process behind diagram suggestions: how it is launched, the stream-json lines
//! written to it and read from it, and the [`ProcessHost`] seam that tests replace.
//!
//! One process serves many turns. Each turn is one `user` line carrying a turn id (`uuid`); the
//! CLI answers with events and ends the turn with a `result` event that names the same id
//! (`user_message_uuid`). Lines that are not JSON, or are JSON but not a `result`, are skipped.

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{Context as _, Result};
use futures::future::LocalBoxFuture;
use futures::{AsyncWriteExt as _, StreamExt as _};
use serde_json::{Value, json};
use smol::io::AsyncBufReadExt as _;

/// How to start one Claude process.
#[derive(Clone, Debug, PartialEq)]
pub struct LaunchSpec {
    /// The program, as `find_program` resolved it.
    pub program: PathBuf,
    /// The arguments after the program.
    pub args: Vec<String>,
    /// Variables added to the environment (the terminal environment the program was found in).
    pub env: BTreeMap<String, String>,
    /// The working directory; `None` keeps bongos's own.
    pub cwd: Option<PathBuf>,
}

/// The arguments of the suggestion process, checked against `claude --help`: print mode with
/// stream-json in and out (`--verbose` is required for stream-json output), the given model, no
/// built-in tools (`--tools ""`), no MCP servers (`--strict-mcp-config` and no `--mcp-config`),
/// no slash commands, nothing saved to disk (`--no-session-persistence`) and `system_prompt` in
/// place of the default system prompt.
pub fn claude_args(model: &str, system_prompt: &str) -> Vec<String> {
    [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--model",
        model,
        "--tools",
        "",
        "--strict-mcp-config",
        "--disable-slash-commands",
        "--no-session-persistence",
        "--system-prompt",
        system_prompt,
    ]
    .iter()
    .map(|arg| arg.to_string())
    .collect()
}

/// The id of turn `n` of a session, in the UUID form the CLI expects of a message `uuid`.
pub fn turn_id(n: u64) -> String {
    format!("00000000-0000-4000-8000-{:012x}", n & 0xffff_ffff_ffff)
}

/// The stream-json line that sends one user turn, without the trailing newline.
pub fn user_turn_line(turn_id: &str, prompt: &str) -> String {
    json!({
        "type": "user",
        "uuid": turn_id,
        "session_id": "",
        "parent_tool_use_id": null,
        "message": { "role": "user", "content": prompt },
    })
    .to_string()
}

/// The end of a turn, read from a `result` event.
#[derive(Clone, Debug, PartialEq)]
pub struct TurnResult {
    /// The ids of the user messages the result answers; empty when the CLI named none.
    pub turn_ids: Vec<String>,
    /// Whether the CLI reports the turn as failed.
    pub is_error: bool,
    /// The reply text.
    pub text: Option<String>,
    /// `total_cost_usd`: the running total of the process so far, not the cost of this turn.
    pub total_cost_usd: Option<f64>,
}

impl TurnResult {
    /// Whether this result answers `turn_id`. A result that names no id at all (an older CLI)
    /// can only answer the one turn in flight; one that names other ids does not answer it.
    pub fn answers(&self, turn_id: &str) -> bool {
        self.turn_ids.is_empty() || self.turn_ids.iter().any(|id| id == turn_id)
    }
}

/// The `result` event in `line`, or `None` for anything else: a line that is not JSON, not an
/// object, or another event.
pub fn parse_result_line(line: &str) -> Option<TurnResult> {
    let event: Value = serde_json::from_str(line.trim()).ok()?;
    if event.get("type").and_then(Value::as_str) != Some("result") {
        return None;
    }
    let mut turn_ids: Vec<String> = event
        .get("user_message_uuids")
        .and_then(Value::as_array)
        .map(|ids| {
            ids.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if let Some(id) = event.get("user_message_uuid").and_then(Value::as_str)
        && !turn_ids.iter().any(|known| known == id)
    {
        turn_ids.push(id.to_string());
    }
    Some(TurnResult {
        turn_ids,
        is_error: event
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        text: event
            .get("result")
            .and_then(Value::as_str)
            .map(str::to_string),
        total_cost_usd: event.get("total_cost_usd").and_then(Value::as_f64),
    })
}

/// A running Claude process, seen as lines. Dropping it kills the process.
pub trait ClaudeProcess {
    /// Writes one line (a newline is added) and flushes it.
    fn send_line(&mut self, line: String) -> LocalBoxFuture<'_, Result<()>>;
    /// The next line of output, or `None` once the process has closed its output (it exited or
    /// died). Dropping the future loses no line.
    fn next_line(&mut self) -> LocalBoxFuture<'_, Option<String>>;
}

/// Starts Claude processes.
pub trait ProcessHost: 'static {
    /// Starts a process; an error when the program cannot be started.
    fn spawn(&self, spec: &LaunchSpec) -> Result<Box<dyn ClaudeProcess>>;
}

/// Starts real processes with `smol::process`, killed when dropped.
#[derive(Clone, Copy, Debug, Default)]
pub struct SmolProcessHost;

impl ProcessHost for SmolProcessHost {
    fn spawn(&self, spec: &LaunchSpec) -> Result<Box<dyn ClaudeProcess>> {
        use smol::process::{Command, Stdio};
        let mut command = Command::new(&spec.program);
        command
            .args(&spec.args)
            .envs(&spec.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if let Some(cwd) = &spec.cwd {
            command.current_dir(cwd);
        }
        let mut child = command
            .spawn()
            .with_context(|| format!("could not start {}", spec.program.display()))?;
        let stdin = child.stdin.take().context("the process has no stdin")?;
        let stdout = child.stdout.take().context("the process has no stdout")?;
        Ok(Box::new(SmolProcess {
            stdin,
            lines: Box::pin(smol::io::BufReader::new(stdout).lines()),
            _child: child,
        }))
    }
}

type LineStream = std::pin::Pin<Box<dyn futures::Stream<Item = std::io::Result<String>>>>;

/// A child started by [`SmolProcessHost`]. The child is built with `kill_on_drop`, so dropping
/// this kills it.
struct SmolProcess {
    stdin: smol::process::ChildStdin,
    lines: LineStream,
    _child: smol::process::Child,
}

impl ClaudeProcess for SmolProcess {
    fn send_line(&mut self, line: String) -> LocalBoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let mut bytes = line.into_bytes();
            bytes.push(b'\n');
            self.stdin.write_all(&bytes).await?;
            self.stdin.flush().await?;
            Ok(())
        })
    }

    fn next_line(&mut self) -> LocalBoxFuture<'_, Option<String>> {
        // `Lines` keeps its partial line inside the stream, so a dropped `next` loses nothing.
        Box::pin(async move {
            match self.lines.next().await {
                Some(Ok(line)) => Some(line),
                // Output that is not UTF-8 is a garbage line, not the end of the process.
                Some(Err(error)) if error.kind() == std::io::ErrorKind::InvalidData => {
                    Some(String::new())
                }
                Some(Err(_)) | None => None,
            }
        })
    }
}

#[cfg(test)]
#[path = "process_fake.rs"]
pub(crate) mod fake;

#[cfg(test)]
#[path = "process_tests.rs"]
mod tests;

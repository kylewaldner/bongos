//! `slack: dump state`: what the Slack integration shows, as text, written to `slack-state.txt`
//! in bongos's logs directory. For tests and the smoke scenario, which cannot read the status bar
//! or a toast.
//!
//! The dump says whether Slack is connected and to which workspace, never anything about the
//! token: it is built from the connection file's facts, the status item, the pending posts and
//! the open read buffers, and the whole text passes through [`redact`].

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use bongos_integration_core::LinkState;
use bongos_slack_model::token::redact;
use gpui::{App, Context, Global, Window};
use workspace::Workspace;

use crate::bridge_handler::{pending_posts, waiting_reason};
use crate::read_buffer::ReadSession;
use crate::service::SlackService;
use crate::status_item::Shown;
use crate::token_prompt::show_toast;

/// The file the dump is written to, in the logs directory.
pub const DUMP_FILE: &str = "slack-state.txt";

struct InstalledLogsDir(PathBuf);

impl Global for InstalledLogsDir {}

/// Replaces the directory the dump is written to, for tests.
pub fn install_logs_dir(dir: PathBuf, cx: &mut App) {
    cx.set_global(InstalledLogsDir(dir));
}

fn logs_dir(cx: &App) -> PathBuf {
    match cx.try_global::<InstalledLogsDir>() {
        Some(installed) => installed.0.clone(),
        None => paths::logs_dir().clone(),
    }
}

/// The dump text now.
pub fn render(cx: &App) -> String {
    let mut text = String::from("slack state\n");
    let _ = writeln!(text, "enabled: {}", SlackService::is_enabled(cx));
    let service = SlackService::global(cx);
    let status = service.as_ref().map(|service| service.read(cx).status(cx));
    match status
        .as_ref()
        .map(|status| (status.state, status.detail.as_deref()))
    {
        None | Some((LinkState::NoToken, _)) => text.push_str("state: not connected\n"),
        Some((LinkState::Ready | LinkState::RateLimited { .. }, workspace)) => {
            let _ = writeln!(
                text,
                "state: connected to {}",
                workspace.unwrap_or_default()
            );
        }
        Some((LinkState::Rejected, workspace)) => {
            let _ = writeln!(text, "state: reconnect {}", workspace.unwrap_or_default());
        }
    }
    let shown = Shown::of(cx);
    let _ = writeln!(
        text,
        "status item: {}",
        shown.text().unwrap_or_else(|| "none".to_string())
    );
    let wait = service
        .as_ref()
        .and_then(|service| service.read(cx).wait_left());
    match wait {
        Some(left) => {
            let _ = writeln!(text, "wait: {} s", left.as_secs_f64().ceil() as u64);
        }
        None => text.push_str("wait: none\n"),
    }
    let waiting = pending_posts(cx)
        .map(|pending| pending.waiting().into_iter().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    let _ = writeln!(text, "pending posts: {}", waiting.len());
    for post in &waiting {
        let _ = writeln!(
            text,
            "  {} task={} reason={}",
            post.id,
            post.task_id.as_deref().unwrap_or("none"),
            waiting_reason(post)
        );
    }
    let mut sessions: Vec<(String, bool, String)> = ReadSession::open_sessions(cx)
        .into_iter()
        .map(|session| {
            let session = session.read(cx);
            (
                session.title(),
                session.view().older_exist(),
                session.transcript().text.clone(),
            )
        })
        .collect();
    sessions.sort();
    let _ = writeln!(text, "read buffers: {}", sessions.len());
    for (title, older, transcript) in &sessions {
        let _ = writeln!(
            text,
            "  {title} older={} lines={}",
            if *older { "yes" } else { "no" },
            transcript.lines().count()
        );
        for line in transcript.lines() {
            let _ = writeln!(text, "  | {line}");
        }
    }
    redact(&text)
}

/// Writes `text` to [`DUMP_FILE`] in `dir` and returns the path.
pub fn write_into(dir: &Path, text: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(DUMP_FILE);
    std::fs::write(&path, text)?;
    Ok(path)
}

/// Whether `slack: dump state` exists in this build: dev builds (debug assertions) only.
pub fn available() -> bool {
    cfg!(debug_assertions)
}

/// Deletes the dump file, if there is one. Best effort.
pub(crate) fn remove_dump(cx: &App) {
    std::fs::remove_file(logs_dir(cx).join(DUMP_FILE)).ok();
}

/// `slack: dump state`.
pub(crate) fn dump_state(workspace: &mut Workspace, _: &mut Window, cx: &mut Context<Workspace>) {
    let message = match write_into(&logs_dir(cx), &render(cx)) {
        Ok(path) => format!("Slack state written to {}", path.display()),
        Err(error) => format!("Could not write the Slack state: {error}"),
    };
    show_toast(workspace, message, cx);
}

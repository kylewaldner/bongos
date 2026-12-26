use std::sync::Arc;

use crate::notification::Notification;
use crate::sink::{NotificationSink, Undelivered};

/// Why running a command failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandError {
    /// The program is not installed.
    NotFound,
    /// It could not start, or exited with a failure.
    Other(String),
}

/// Runs an external program. The real implementation lives with the app.
pub trait CommandRunner: Send + Sync {
    fn run(&self, program: &str, args: &[String]) -> Result<(), CommandError>;

    /// Starts a program that may outlive this call (the app itself, an opener) with no stdio and
    /// without waiting for it. Fakes that only record calls can keep this default.
    fn spawn_detached(&self, program: &str, args: &[String]) -> Result<(), CommandError> {
        self.run(program, args)
    }
}

impl From<CommandError> for Undelivered {
    fn from(error: CommandError) -> Self {
        match error {
            CommandError::NotFound => Undelivered::CommandMissing,
            CommandError::Other(message) => Undelivered::Failed(message),
        }
    }
}

/// Arguments for `notify-send`. Text comes after `--` so a leading `-` is
/// never read as an option.
pub fn notify_send_args(n: &Notification) -> Vec<String> {
    let hint = if n.sound() {
        "--hint=string:sound-name:message-new-instant"
    } else {
        "--hint=boolean:suppress-sound:true"
    };
    vec![
        "--app-name=bongos".to_string(),
        "--icon=bongos".to_string(),
        hint.to_string(),
        "--".to_string(),
        n.title().to_string(),
        n.body().to_string(),
    ]
}

fn escape_applescript(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\r' | '\n' => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// Arguments for `osascript` showing the notification.
pub fn osascript_args(n: &Notification) -> Vec<String> {
    let mut script = format!(
        "display notification \"{}\" with title \"{}\"",
        escape_applescript(n.body()),
        escape_applescript(n.title())
    );
    if n.sound() {
        script.push_str(" sound name \"default\"");
    }
    vec!["-e".to_string(), script]
}

/// Delivers through `notify-send`.
pub struct NotifySendSink<R: CommandRunner = Arc<dyn CommandRunner>> {
    runner: R,
}

impl<R: CommandRunner> NotifySendSink<R> {
    pub fn new(runner: R) -> Self {
        Self { runner }
    }
}

impl<R: CommandRunner> NotificationSink for NotifySendSink<R> {
    fn deliver(&self, n: &Notification) -> Result<(), Undelivered> {
        self.runner
            .run("notify-send", &notify_send_args(n))
            .map_err(Undelivered::from)
    }
}

/// Delivers through `osascript`.
pub struct OsascriptSink<R: CommandRunner = Arc<dyn CommandRunner>> {
    runner: R,
}

impl<R: CommandRunner> OsascriptSink<R> {
    pub fn new(runner: R) -> Self {
        Self { runner }
    }
}

impl<R: CommandRunner> NotificationSink for OsascriptSink<R> {
    fn deliver(&self, n: &Notification) -> Result<(), Undelivered> {
        self.runner
            .run("osascript", &osascript_args(n))
            .map_err(Undelivered::from)
    }
}

impl<T: CommandRunner + ?Sized> CommandRunner for Arc<T> {
    fn run(&self, program: &str, args: &[String]) -> Result<(), CommandError> {
        (**self).run(program, args)
    }

    fn spawn_detached(&self, program: &str, args: &[String]) -> Result<(), CommandError> {
        (**self).spawn_detached(program, args)
    }
}

#[cfg(test)]
#[path = "commands_tests.rs"]
mod tests;

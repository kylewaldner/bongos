//! The exit classes of an engine command and the output a command leaves behind.

use std::fmt;

/// How a command ended, as the process exit code a client reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExitClass {
    /// The command did what was asked.
    Done = 0,
    /// The command understood the request and refused it.
    Refused = 1,
    /// The request was malformed: unknown word, missing or bad argument.
    Usage = 2,
    /// The host could not start, was not ready or recorded nothing.
    HostStart = 3,
    /// The host and the client disagreed on the protocol.
    Protocol = 4,
    /// The work was accepted and is still pending.
    Pending = 5,
}

impl ExitClass {
    /// The process exit code of this class.
    pub const fn code(self) -> i32 {
        self as i32
    }

    /// The class of an exit code, or `None` when no class has that code.
    pub fn from_code(code: i32) -> Option<ExitClass> {
        match code {
            0 => Some(ExitClass::Done),
            1 => Some(ExitClass::Refused),
            2 => Some(ExitClass::Usage),
            3 => Some(ExitClass::HostStart),
            4 => Some(ExitClass::Protocol),
            5 => Some(ExitClass::Pending),
            _ => None,
        }
    }
}

/// What a command printed and how it ended.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandOutput {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CommandOutput {
    /// A successful command that printed `text` on standard output.
    pub fn done(text: impl Into<String>) -> Self {
        Self {
            code: ExitClass::Done.code(),
            stdout: line(text.into()),
            stderr: String::new(),
        }
    }

    /// A command that ended in `class` and printed `text` on standard error.
    pub fn fail(class: ExitClass, text: impl Into<String>) -> Self {
        Self {
            code: class.code(),
            stdout: String::new(),
            stderr: line(text.into()),
        }
    }

    /// A command that ended with `code`, its `text` kept exactly as given: on standard output
    /// for code 0, otherwise on standard error.
    pub fn message(code: i32, text: impl Into<String>) -> Self {
        let text = text.into();
        if code == 0 {
            Self {
                code,
                stdout: text,
                stderr: String::new(),
            }
        } else {
            Self {
                code,
                stdout: String::new(),
                stderr: text,
            }
        }
    }

    /// The exit class of the code, when it has one.
    pub fn class(&self) -> Option<ExitClass> {
        ExitClass::from_code(self.code)
    }
}

impl fmt::Display for CommandOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.stderr)
    }
}

impl std::error::Error for CommandOutput {}

fn line(mut text: String) -> String {
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text
}

#[cfg(test)]
#[path = "exit_tests.rs"]
mod exit_tests;

use std::fmt;
use std::path::PathBuf;

/// Which stream a chunk of output came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Stream {
    Stdout,
    Stderr,
}

/// A shell integration mark, in the order a shell sends them: prompt start,
/// command start, output start, command end.
#[derive(Clone, PartialEq, Eq)]
pub enum Mark {
    PromptStart,
    CommandStart {
        /// The directory the command runs in.
        cwd: PathBuf,
        /// The command line as the user ran it.
        command: String,
    },
    OutputStart,
    /// The running command's standard error goes to the terminal's standard
    /// error stream, where it sits between a [`StderrPiece::Start`] and a
    /// [`StderrPiece::End`] marker (see [`crate::CaptureStore`]).
    ///
    /// [`StderrPiece::Start`]: crate::StderrPiece::Start
    /// [`StderrPiece::End`]: crate::StderrPiece::End
    StderrApart,
    CommandEnd {
        /// The exit status, or `None` when the shell did not report one.
        exit: Option<i32>,
    },
}

/// Prints the variant and text lengths only, never the command or directory.
impl fmt::Debug for Mark {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Mark::PromptStart => f.write_str("PromptStart"),
            Mark::CommandStart { cwd, command } => f
                .debug_struct("CommandStart")
                .field("cwd_len", &cwd.as_os_str().len())
                .field("command_len", &command.len())
                .finish(),
            Mark::OutputStart => f.write_str("OutputStart"),
            Mark::StderrApart => f.write_str("StderrApart"),
            Mark::CommandEnd { exit } => f.debug_struct("CommandEnd").field("exit", exit).finish(),
        }
    }
}

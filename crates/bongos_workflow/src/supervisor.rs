//! What the two runners share when they supervise a child process.

use bongos_workflow_model::NodeKey;

/// One try of a node in a run: the run's id and the node's key. The runtime names the tries it
/// stops with [`crate::runtime::Runner::stop`] this way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TryRef {
    /// The id of the run the try belongs to.
    pub run: String,
    /// The node key the try runs.
    pub key: NodeKey,
}

/// How the process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// The process exited with this code.
    Code(i32),
    /// Killed by a signal (the output cap stops it this way), or its status could not be read.
    Abnormal,
    /// The runner's timer stopped it.
    TimedOut,
}

/// The exit status and the last non-empty stderr line, for a failure message.
pub fn exit_detail(exit: Exit, stderr: &str) -> String {
    let status = match exit {
        Exit::Code(code) => format!("exit code {code}"),
        Exit::Abnormal | Exit::TimedOut => "killed".to_string(),
    };
    match stderr.lines().rev().find(|line| !line.trim().is_empty()) {
        Some(line) => format!("{status}: {}", line.trim()),
        None => status,
    }
}

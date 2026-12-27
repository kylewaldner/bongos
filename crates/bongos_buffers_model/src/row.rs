//! Facts about a buffer the buffer list shows in a row: where it lives and what it is doing.

use std::{path::PathBuf, sync::Arc};

/// Where a buffer lives.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Location {
    /// A file: its path relative to its project root, and its absolute path when it has one.
    File {
        relative: Arc<str>,
        absolute: Option<PathBuf>,
    },
    /// A directory, such as a terminal's working directory.
    Directory(PathBuf),
    /// A named session, such as a chat's.
    Session(String),
    /// Nowhere in particular.
    #[default]
    None,
}

/// What the process in a buffer is doing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Activity {
    /// No process, or one that reports nothing.
    #[default]
    None,
    Running,
    Waiting,
    Idle,
    Exited,
}

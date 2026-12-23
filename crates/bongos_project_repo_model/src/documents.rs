//! Documents a run writes into the project repository: which paths are writable and which
//! group folder a run's task shares documents in. Pure; no I/O.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::definitions::parent_task_folder;
use crate::layout::{DEFINITIONS_DIR, DOCUMENTS_DIR};
use crate::moves::is_task_folder;

/// Commit trailer key naming a document path a landing writes.
pub const DOCUMENT_WRITE_TRAILER: &str = "Bongos-Document-Write";
/// Commit trailer key naming the base revision a document write was made against.
pub const DOCUMENT_BASE_TRAILER: &str = "Bongos-Document-Base";

/// Most segments a document path may have.
pub const MAX_DOCUMENT_SEGMENTS: usize = 8;
/// Most bytes one segment of a document path may have.
pub const MAX_SEGMENT_BYTES: usize = 255;

/// A task folder relative to `definitions/`, such as `tasks/a/tasks/b`. The top group (`""`) is
/// not a task folder.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct TaskFolder(String);

impl TryFrom<String> for TaskFolder {
    type Error = String;

    fn try_from(folder: String) -> Result<Self, Self::Error> {
        Self::new(&folder).ok_or_else(|| format!("not a task folder: {folder:?}"))
    }
}

impl TaskFolder {
    pub fn new(folder: &str) -> Option<Self> {
        (!folder.is_empty() && is_task_folder(folder)).then(|| Self(folder.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TaskFolder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Which folder a document lives in, relative to the run's task.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DocumentFolder {
    Task,
    Group,
}

/// Why a document path was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RefusalReason {
    Empty,
    Absolute,
    DriveOrBackslash,
    ControlCharacter,
    DotSegment,
    EmptySegment,
    GitSegment,
    TooManySegments,
    SegmentTooLong,
}

impl RefusalReason {
    fn describe(self) -> &'static str {
        match self {
            Self::Empty => "the path is empty",
            Self::Absolute => "the path is absolute",
            Self::DriveOrBackslash => "the path has a drive, colon or backslash",
            Self::ControlCharacter => "the path has a control character",
            Self::DotSegment => "the path has a . or .. segment",
            Self::EmptySegment => "the path has an empty segment",
            Self::GitSegment => "the path has a segment starting with .git",
            Self::TooManySegments => "the path has too many segments",
            Self::SegmentTooLong => "the path has a segment that is too long",
        }
    }
}

/// A refused document path: the offending path as given, the folder that is writable and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathRefusal {
    pub path: String,
    pub folder: String,
    pub reason: RefusalReason,
}

impl fmt::Display for PathRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: only this task's documents folder ({}) is writable ({})",
            self.path,
            self.folder,
            self.reason.describe()
        )
    }
}

impl std::error::Error for PathRefusal {}

/// A validated path inside a task folder's `documents/` folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentPath {
    folder: TaskFolder,
    rel: String,
    rel_path: String,
}

impl DocumentPath {
    /// Checks `rel` as a path under `<folder>/documents/`. The folder need not hold a
    /// `documents/` folder yet.
    pub fn parse(folder: &TaskFolder, rel: &str) -> Result<Self, PathRefusal> {
        let refuse = |reason| PathRefusal {
            path: rel.to_string(),
            folder: format!("{folder}/{DOCUMENTS_DIR}"),
            reason,
        };
        if rel.is_empty() {
            return Err(refuse(RefusalReason::Empty));
        }
        if rel.starts_with('/') {
            return Err(refuse(RefusalReason::Absolute));
        }
        if rel.contains('\\') || rel.contains(':') {
            return Err(refuse(RefusalReason::DriveOrBackslash));
        }
        if rel.chars().any(|c| c.is_control()) {
            return Err(refuse(RefusalReason::ControlCharacter));
        }
        let segments: Vec<&str> = rel.split('/').collect();
        if segments.len() > MAX_DOCUMENT_SEGMENTS {
            return Err(refuse(RefusalReason::TooManySegments));
        }
        for segment in segments {
            if segment.is_empty() {
                return Err(refuse(RefusalReason::EmptySegment));
            }
            if segment == "." || segment == ".." {
                return Err(refuse(RefusalReason::DotSegment));
            }
            if segment.len() > MAX_SEGMENT_BYTES {
                return Err(refuse(RefusalReason::SegmentTooLong));
            }
            // Git's own protectHFS and protectNTFS checks are the backstop for Unicode-ignorable
            // and short-name variants of `.git` that this ASCII check does not catch.
            if segment
                .get(..4)
                .is_some_and(|head| head.eq_ignore_ascii_case(".git"))
            {
                return Err(refuse(RefusalReason::GitSegment));
            }
        }
        Ok(Self {
            rel_path: format!("{folder}/{DOCUMENTS_DIR}/{rel}"),
            folder: folder.clone(),
            rel: rel.to_string(),
        })
    }

    /// The path relative to `definitions/`.
    pub fn as_rel_path(&self) -> &str {
        &self.rel_path
    }

    /// The path relative to `definitions/`.
    pub fn as_str(&self) -> &str {
        &self.rel_path
    }

    /// The path in the repository, prefixed with `definitions/`.
    pub fn repo_path(&self) -> String {
        format!("{DEFINITIONS_DIR}/{}", self.rel_path)
    }

    /// The path relative to the `documents/` folder.
    pub fn rel(&self) -> &str {
        &self.rel
    }

    pub fn folder(&self) -> &TaskFolder {
        &self.folder
    }
}

/// The group folder a run's task shares documents in: the task's own folder when it has
/// children, else its parent task folder when that is itself a task. A top-level task with no
/// children has none: its parent is the top group (`""`), which is not a group folder, so the
/// caller refuses with "this run's task is not in a group".
pub fn group_folder_of(task_folder: &TaskFolder, has_children: bool) -> Option<TaskFolder> {
    if has_children {
        return Some(task_folder.clone());
    }
    parent_task_folder(task_folder.as_str()).and_then(TaskFolder::new)
}

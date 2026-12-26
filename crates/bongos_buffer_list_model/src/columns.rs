//! The text of each buffer list column, computed from plain row facts.

use std::time::Duration;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use bongos_buffers_model::{Activity, BufferId, Location, ModeName};

/// A mark on a row, shown in the first column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    /// Marked to kill.
    Kill,
    /// Marked to save.
    Save,
}

/// The project a buffer belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectInput {
    pub name: String,
    pub root: PathBuf,
}

/// A task as shown in the task column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskLabel {
    pub id: Arc<str>,
    pub project: String,
    pub name: String,
}

impl TaskLabel {
    /// `project / task name`.
    pub fn text(&self) -> String {
        format!("{} / {}", self.project, self.name)
    }
}

/// A task's worktree directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskWorktree {
    pub path: PathBuf,
    pub label: TaskLabel,
}

/// Everything the columns need to know about one buffer.
#[derive(Clone, Debug)]
pub struct RowInput {
    pub id: BufferId,
    pub name: Arc<str>,
    pub mode: ModeName,
    pub kind: &'static str,
    pub dirty: bool,
    pub mark: Option<Mark>,
    /// Numbers (1-based) of the windows showing the buffer.
    pub shown_in: Vec<u32>,
    pub location: Location,
    pub activity: Activity,
    pub project: Option<ProjectInput>,
    pub visited_ago: Duration,
    pub task: Option<TaskLabel>,
}

/// How many windows are open and which one the list is shown in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Windows {
    pub count: u32,
    pub here: Option<u32>,
}

impl Windows {
    /// The visibility text for a buffer shown in the given windows.
    pub fn label(&self, shown_in: &[u32]) -> String {
        if shown_in.is_empty() {
            return "hidden".to_string();
        }
        if self.count <= 1 {
            return "shown".to_string();
        }
        let here = self.here.is_some_and(|h| shown_in.contains(&h));
        let others: Vec<String> = shown_in
            .iter()
            .filter(|n| Some(**n) != self.here)
            .map(|n| n.to_string())
            .collect();
        let elsewhere = match others.len() {
            0 => String::new(),
            1 => format!("in window {}", others[0]),
            _ => format!("in windows {}", others.join(", ")),
        };
        match (here, elsewhere.is_empty()) {
            (true, true) => "shown here".to_string(),
            (true, false) => format!("shown here and {elsewhere}"),
            (false, _) => format!("shown {elsewhere}"),
        }
    }
}

/// The text of one row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Columns {
    pub mark: String,
    pub modified: String,
    pub name: String,
    pub mode: String,
    pub project: String,
    pub task: String,
    pub file: String,
    pub state: String,
    pub last_visited: String,
}

/// The path used to find a row's task: the file's absolute path, else the
/// directory, else the project root.
pub fn row_path(row: &RowInput) -> Option<&Path> {
    match &row.location {
        Location::File {
            absolute: Some(path),
            ..
        } => Some(path.as_path()),
        Location::Directory(path) => Some(path.as_path()),
        _ => row.project.as_ref().map(|p| p.root.as_path()),
    }
}

/// The task whose worktree is the deepest ancestor of `path`.
pub fn task_for<'a>(path: &Path, worktrees: &'a [TaskWorktree]) -> Option<&'a TaskLabel> {
    worktrees
        .iter()
        .filter(|w| path.starts_with(&w.path))
        .max_by_key(|w| w.path.components().count())
        .map(|w| &w.label)
}

/// `now`, `3m`, `2h` or `4d`.
pub fn last_visited_text(ago: Duration) -> String {
    let secs = ago.as_secs();
    if secs < 60 {
        "now".to_string()
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}d", secs / 86_400)
    }
}

fn activity_word(activity: Activity) -> Option<&'static str> {
    match activity {
        Activity::None => None,
        Activity::Running => Some("running"),
        Activity::Waiting => Some("waiting"),
        Activity::Idle => Some("idle"),
        Activity::Exited => Some("exited"),
    }
}

fn file_text(row: &RowInput) -> String {
    let text = match &row.location {
        Location::File { relative, .. } => relative.to_string(),
        Location::Directory(path) => path.display().to_string(),
        Location::Session(session) => session.clone(),
        Location::None => row
            .project
            .as_ref()
            .map(|p| p.root.display().to_string())
            .unwrap_or_default(),
    };
    if text.is_empty() {
        "-".to_string()
    } else {
        text
    }
}

/// Computes the text of every column of a row.
pub fn columns(row: &RowInput, windows: &Windows) -> Columns {
    let visibility = windows.label(&row.shown_in);
    let state = match activity_word(row.activity) {
        Some(word) => format!("{word} {visibility}"),
        None => visibility,
    };
    Columns {
        mark: match row.mark {
            Some(Mark::Kill) => "D",
            Some(Mark::Save) => "S",
            None => " ",
        }
        .to_string(),
        modified: if row.dirty { "●" } else { " " }.to_string(),
        name: row.name.to_string(),
        mode: row.mode.as_str().to_string(),
        project: row
            .project
            .as_ref()
            .map_or_else(|| "-".to_string(), |p| p.name.clone()),
        task: row
            .task
            .as_ref()
            .map_or_else(|| "-".to_string(), TaskLabel::text),
        file: file_text(row),
        state,
        last_visited: last_visited_text(row.visited_ago),
    }
}

#[cfg(test)]
#[path = "columns_tests.rs"]
mod tests;

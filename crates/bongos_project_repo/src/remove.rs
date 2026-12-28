//! Removing a registered project from this machine: what a remove asks for, the plan it shows
//! before it acts (what is deleted, what is kept, what refuses it), the report of what it did,
//! and the one text of each that the window and the command line both show.

use std::fmt::Write as _;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;

pub use bongos_project_repo_model::removal::RemovalInProgress;

use crate::locations::{LOCATIONS_FILE, Location};

/// What the person asked a remove to do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemoveRequest {
    pub project_id: String,
    /// Delete the project's repository as well as its state and working copies.
    pub delete_repository: bool,
    /// Delete the project's files folder.
    pub delete_files: bool,
    /// Go ahead although work that is not landed, pushed or saved is lost.
    pub discard: bool,
}

/// Which part of a project a [`Part`] is.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PartKind {
    State,
    WorkingCopies,
    Repository,
    Files,
    Folder,
    /// A per-machine record another feature keeps, by the name of its source.
    Record(String),
}

/// Whether a remove deletes a part or leaves it in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PartAction {
    Delete,
    Keep,
}

/// One part of the project on disk.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Part {
    pub kind: PartKind,
    pub path: PathBuf,
    /// Its size in bytes, when it was measured.
    pub size: Option<u64>,
    pub present: bool,
    pub action: PartAction,
}

/// A reason the remove does not go ahead.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Refusal {
    /// Runs or lanes working in the project, one line each.
    Running(Vec<String>),
    /// A process holding the project open; `window` when it is a bongos window.
    LiveHost { pid: u32, window: bool },
    /// A working copy with changes that are not landed.
    UnlandedCopy {
        name: String,
        task: Option<String>,
        path: PathBuf,
    },
    /// A branch with commits that are not pushed.
    Unpushed { branch: String, count: usize },
    /// A buffer with unsaved changes to a file of the project.
    UnsavedBuffer(PathBuf),
    /// A path the remove will not delete, such as one outside the project's parts.
    Unsafe { path: PathBuf, reason: String },
    /// A check that could not tell whether the remove is safe, such as one whose git failed.
    CheckFailed { check: String, error: String },
}

impl Refusal {
    /// Whether a remove with `discard` goes ahead anyway, losing the work.
    pub fn overridable(&self) -> bool {
        matches!(
            self,
            Self::UnlandedCopy { .. } | Self::Unpushed { .. } | Self::UnsavedBuffer(_)
        )
    }

    /// What is in the way, as one sentence.
    pub fn describe(&self) -> String {
        match self {
            Self::Running(lines) => {
                format!("Work is running in the project: {}.", lines.join(", "))
            }
            Self::LiveHost { pid, window: true } => {
                format!("The project is open in a window (process {pid}).")
            }
            Self::LiveHost { pid, window: false } => {
                format!("Process {pid} holds the project.")
            }
            Self::UnlandedCopy { name, task, path } => match task {
                Some(task) => format!(
                    "The working copy {name} of task {task} at {} is not landed.",
                    path.display()
                ),
                None => format!(
                    "The working copy {name} at {} is not landed.",
                    path.display()
                ),
            },
            Self::Unpushed { branch, count } => {
                format!("The branch {branch} has {} not pushed.", commits(*count))
            }
            Self::UnsavedBuffer(path) => {
                format!("{} has unsaved changes in a buffer.", path.display())
            }
            Self::Unsafe { path, reason } => {
                format!("{} cannot be deleted safely: {reason}.", path.display())
            }
            Self::CheckFailed { check, error } => {
                format!("The check of {check} failed: {error}.")
            }
        }
    }

    /// What the person does to clear the refusal.
    pub fn how_to_clear(&self) -> String {
        match self {
            Self::Running(_) => "Stop the run first.".to_string(),
            Self::LiveHost { .. } => {
                "Close the host (the window or process holding the project) first.".to_string()
            }
            Self::UnlandedCopy { .. } => "Land or discard the working copy.".to_string(),
            Self::Unpushed { .. } => "Push the branch.".to_string(),
            Self::UnsavedBuffer(_) => "Save or close the buffer.".to_string(),
            Self::Unsafe { .. } => "Fix the record entry for the project.".to_string(),
            Self::CheckFailed { .. } => "Fix the error and plan the remove again.".to_string(),
        }
    }
}

/// What a discarding remove loses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LostKind {
    WorkingCopy,
    Branch,
}

/// A working copy or branch lost by a discarding remove, with its commits not kept elsewhere.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LostItem {
    pub kind: LostKind,
    pub name: String,
    pub commits: usize,
}

/// What a remove will do, shown before it acts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemovePlan {
    pub location: Location,
    pub title: String,
    pub parts: Vec<Part>,
    pub refusals: Vec<Refusal>,
    pub lost: Vec<LostItem>,
    /// Checks that could not run, one line each.
    pub skipped_checks: Vec<String>,
    /// Per-machine records of the project, as `(what, how many)`.
    pub counts: Vec<(String, usize)>,
    /// The GitHub repository the project's authority names (`owner/repo`).
    pub authority_note: Option<String>,
    pub hosted_lanes: bool,
    /// The project is the one-offs project.
    pub oneoffs: bool,
    /// [`fingerprint`] of the plan's parts, refusals and lost items, so a remove can tell the
    /// plan it acts on is the one that was shown.
    pub fingerprint: String,
}

/// What a remove did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemoveReport {
    /// The registration was forgotten.
    pub removed: bool,
    pub deleted: Vec<PathBuf>,
    pub missing: Vec<PathBuf>,
    /// Paths that could not be deleted, with the reason.
    pub not_deleted: Vec<(PathBuf, String)>,
    pub kept: Vec<PathBuf>,
    pub error: Option<String>,
}

/// A stable string of the parts, refusals and lost items: equal inputs give equal strings. The
/// sizes of the parts are left out: they change as the project is used (the remove itself writes
/// its pid into the state folder's lock file) and say nothing about what a remove deletes.
pub fn fingerprint(parts: &[Part], refusals: &[Refusal], lost: &[LostItem]) -> String {
    let parts: Vec<(&PartKind, &PathBuf, bool, PartAction)> = parts
        .iter()
        .map(|part| (&part.kind, &part.path, part.present, part.action))
        .collect();
    let mut hasher = DefaultHasher::new();
    (parts, refusals, lost).hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// A size in bytes as people read it (`512 B`, `1.5 KB`, `20.0 MB`).
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

fn commits(count: usize) -> String {
    if count == 1 {
        "1 commit".to_string()
    } else {
        format!("{count} commits")
    }
}

/// The text of a plan, the same in the window and on the command line.
pub fn render_listing(plan: &RemovePlan) -> String {
    let id = &plan.location.id;
    let mut out = String::new();
    let mut line = |text: &str| {
        out.push_str(text);
        out.push('\n');
    };
    line(&format!("Remove {} (id {id})", plan.title));

    let deleted: Vec<&Part> = plan
        .parts
        .iter()
        .filter(|part| part.action == PartAction::Delete)
        .collect();
    if !deleted.is_empty() {
        line("Delete:");
        for part in deleted {
            let note = match (part.present, part.size) {
                (false, _) => " (already missing)".to_string(),
                (true, Some(size)) => format!(" ({})", human_size(size)),
                (true, None) => String::new(),
            };
            line(&format!("  {}{note}", part.path.display()));
        }
    }
    let kept: Vec<&Part> = plan
        .parts
        .iter()
        .filter(|part| part.action == PartAction::Keep)
        .collect();
    if !kept.is_empty() {
        line("Keep:");
        for part in kept {
            line(&format!("  {}", part.path.display()));
        }
    }
    line(&format!(
        "Forget: the registration of {id} in {LOCATIONS_FILE}"
    ));

    let counts: Vec<String> = plan
        .counts
        .iter()
        .filter(|(_, count)| *count > 0)
        .map(|(name, count)| format!("{count} {name}"))
        .collect();
    if !counts.is_empty() {
        line(&counts.join(", "));
    }
    if let Some(repo) = &plan.authority_note {
        line(&format!(
            "The project on GitHub (`{repo}`) and its state refs are not touched; this \
             machine's copy and registration are."
        ));
        if plan.hosted_lanes {
            line("Hosted jobs keep running on GitHub.");
        }
    }
    if plan.oneoffs {
        line("This is the one-offs project; the next one-off makes a new, empty one-offs project.");
    }
    line("To hide the project and keep everything, use project: archive.");

    for refusal in &plan.refusals {
        let overridable = if refusal.overridable() {
            " (discard goes ahead anyway)"
        } else {
            ""
        };
        line(&format!(
            "Refused: {} {}{overridable}",
            refusal.describe(),
            refusal.how_to_clear()
        ));
    }
    if !plan.lost.is_empty() {
        line("Lost:");
        for item in &plan.lost {
            let kind = match item.kind {
                LostKind::WorkingCopy => "working copy",
                LostKind::Branch => "branch",
            };
            line(&format!(
                "  {kind} {} ({})",
                item.name,
                commits(item.commits)
            ));
        }
    }
    for check in &plan.skipped_checks {
        line(&format!("Skipped check: {check}"));
    }
    line(
        "This cannot be undone. Deleted files are gone; the registration can be made again by \
         adding the project.",
    );
    out
}

/// The text of what a remove did: a short success, or a partial failure that says what is left
/// and that running remove again finishes it.
pub fn render_report(title: &str, report: &RemoveReport) -> String {
    let mut out = String::new();
    let finished = report.removed && report.not_deleted.is_empty() && report.error.is_none();
    if finished {
        let _ = writeln!(out, "Removed project {title}");
    } else {
        out.push_str("Remove did not finish.\n");
    }
    for path in &report.deleted {
        let _ = writeln!(out, "Deleted: {}", path.display());
    }
    for path in &report.missing {
        let _ = writeln!(out, "Already missing: {}", path.display());
    }
    for (path, reason) in &report.not_deleted {
        let _ = writeln!(out, "Not deleted: {}: {reason}", path.display());
    }
    for path in &report.kept {
        let _ = writeln!(out, "Kept: {}", path.display());
    }
    if !finished {
        if let Some(error) = &report.error {
            let _ = writeln!(out, "Error: {error}");
        }
        if report.removed {
            out.push_str("The registration was forgotten.\n");
        } else {
            out.push_str("The registration was kept.\n");
        }
        out.push_str("Run remove again to finish.\n");
    }
    out
}

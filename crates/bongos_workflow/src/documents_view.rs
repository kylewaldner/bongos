//! The documents view of a run: a read-only copy of the task's and the group's documents folders
//! at the project repository's main commit, kept under the run's own state directory.
//!
//! - Layout: `<run dir>/documents/{task,group}`; the commit and the repository paths are recorded
//!   in `<run dir>/documents.json`. The view is never inside a code worktree.
//! - Built at run start into a partial directory that is renamed into place, so a failed read
//!   leaves no half view. Files are read-only.
//! - The scope variables `documents.task`, `documents.group` (absolute read paths; empty with no
//!   group) and `documents.task_path`, `documents.group_path` (repository paths) are set from it.
//! - It is a read root of agent and program steps: declared on the job, never writable.
//! - After each of the run's own writes the view file and the recorded commit are updated.
//!
//! Inert while no [`DocumentsSource`] is set (`workflows.project_writes` off).

use std::fs;
use std::path::{Component, Path, PathBuf};

use bongos_project_repo_model::documents::{
    DocumentFolder, DocumentPath, TaskFolder, group_folder_of,
};
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, DOCUMENTS_DIR};
use bongos_workflow_model::template::Scope;
use bongos_workflow_model::{Failure, FailureReason};
use serde::{Deserialize, Serialize};

use crate::project_writes::{DocumentReceipt, DocumentsSource, DocumentsView, documents_source};

/// The view's directory in the run's directory.
pub const VIEW_DIR: &str = "documents";
/// The record of the view in the run's directory.
pub const VIEW_RECORD: &str = "documents.json";
const PARTIAL_DIR: &str = "documents.partial";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ViewRecord {
    view: DocumentsView,
    task_path: String,
    #[serde(default)]
    group_path: Option<String>,
}

/// A run's documents view on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaterializedView {
    run_dir: PathBuf,
    record: ViewRecord,
}

fn repo_path(folder: &TaskFolder) -> String {
    format!("{DEFINITIONS_DIR}/{folder}/{DOCUMENTS_DIR}")
}

fn failure(detail: String) -> Failure {
    Failure::new(FailureReason::WorktreeUnavailable, None, detail)
}

#[cfg(unix)]
fn set_dir_mode(dir: &Path, writable: bool) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = if writable { 0o755 } else { 0o555 };
    fs::set_permissions(dir, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_dir_mode(dir: &Path, writable: bool) -> std::io::Result<()> {
    let mut permissions = fs::metadata(dir)?.permissions();
    permissions.set_readonly(!writable);
    fs::set_permissions(dir, permissions)
}

fn set_file_readonly(file: &Path, readonly: bool) -> std::io::Result<()> {
    let mut permissions = fs::metadata(file)?.permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(readonly);
    fs::set_permissions(file, permissions)
}

/// Every directory and file under `root` (itself included), directories first.
fn walk(root: &Path, dirs: &mut Vec<PathBuf>, files: &mut Vec<PathBuf>) -> std::io::Result<()> {
    dirs.push(root.to_path_buf());
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            walk(&path, dirs, files)?;
        } else {
            files.push(path);
        }
    }
    Ok(())
}

fn lock_tree(root: &Path) -> std::io::Result<()> {
    let (mut dirs, mut files) = (Vec::new(), Vec::new());
    walk(root, &mut dirs, &mut files)?;
    for file in &files {
        set_file_readonly(file, true)?;
    }
    for dir in dirs.iter().rev() {
        set_dir_mode(dir, false)?;
    }
    Ok(())
}

fn unlock_tree(root: &Path) -> std::io::Result<()> {
    let (mut dirs, mut files) = (Vec::new(), Vec::new());
    // Directories must be writable before their children can be listed or changed.
    fn unlock_dirs(dir: &Path) -> std::io::Result<()> {
        set_dir_mode(dir, true)?;
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                unlock_dirs(&entry.path())?;
            }
        }
        Ok(())
    }
    unlock_dirs(root)?;
    walk(root, &mut dirs, &mut files)?;
    for file in &files {
        set_file_readonly(file, false)?;
    }
    Ok(())
}

/// Removes `dir` whatever its permissions; a missing one is fine.
fn remove_tree(dir: &Path) {
    if dir.exists() {
        let _ = unlock_tree(dir);
        let _ = fs::remove_dir_all(dir);
    }
}

fn write_files(
    root: &Path,
    folder: &TaskFolder,
    files: Vec<crate::project_writes::FolderFile>,
) -> Result<(), String> {
    fs::create_dir_all(root).map_err(|error| format!("{}: {error}", root.display()))?;
    for file in files {
        let rel = DocumentPath::parse(folder, &file.rel)
            .map_err(|refusal| refusal.to_string())?
            .rel()
            .to_string();
        let target = root.join(&rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
        }
        fs::write(&target, &file.content)
            .map_err(|error| format!("{}: {error}", target.display()))?;
    }
    Ok(())
}

/// Builds the view of `task_folder` (and its group folder) in `run_dir` from `source`, at the
/// source's current main commit. `trees` are the run's code worktrees: the view is refused
/// inside any of them. A failed read fails the start with its message and leaves nothing.
pub fn materialize(
    run_dir: &Path,
    trees: &[PathBuf],
    source: &dyn DocumentsSource,
    task_folder: &TaskFolder,
    has_children: bool,
) -> Result<MaterializedView, Failure> {
    if let Some(tree) = trees.iter().find(|tree| run_dir.starts_with(tree)) {
        return Err(failure(format!(
            "the documents view of {} would be inside the worktree {}",
            run_dir.display(),
            tree.display()
        )));
    }
    let group_folder = group_folder_of(task_folder, has_children);
    let partial = run_dir.join(PARTIAL_DIR);
    remove_tree(&partial);
    let built = (|| -> Result<ViewRecord, String> {
        let commit = source.main_commit()?;
        let task_files = source.read_folder(&commit, task_folder)?;
        let group_files = match &group_folder {
            Some(folder) => Some(source.read_folder(&commit, folder)?),
            None => None,
        };
        fs::create_dir_all(&partial).map_err(|error| format!("{}: {error}", partial.display()))?;
        write_files(&partial.join("task"), task_folder, task_files)?;
        if let (Some(folder), Some(files)) = (&group_folder, group_files) {
            write_files(&partial.join("group"), folder, files)?;
        }
        lock_tree(&partial).map_err(|error| format!("{}: {error}", partial.display()))?;
        Ok(ViewRecord {
            view: DocumentsView { commit },
            task_path: repo_path(task_folder),
            group_path: group_folder.as_ref().map(repo_path),
        })
    })();
    let record = match built {
        Ok(record) => record,
        Err(message) => {
            remove_tree(&partial);
            return Err(failure(format!(
                "the documents view could not be read: {message}"
            )));
        }
    };
    let dir = run_dir.join(VIEW_DIR);
    remove_tree(&dir);
    let finish = || -> Result<(), String> {
        fs::rename(&partial, &dir).map_err(|error| format!("{}: {error}", dir.display()))?;
        let text = serde_json::to_string_pretty(&record).map_err(|error| error.to_string())?;
        let file = run_dir.join(VIEW_RECORD);
        fs::write(&file, text).map_err(|error| format!("{}: {error}", file.display()))
    };
    if let Err(message) = finish() {
        remove_tree(&partial);
        remove_tree(&dir);
        return Err(failure(format!(
            "the documents view could not be placed: {message}"
        )));
    }
    Ok(MaterializedView {
        run_dir: run_dir.to_path_buf(),
        record,
    })
}

/// The view at run start through the source that is set; `None` while none is (project writes
/// off), when nothing is built and nothing changes.
pub fn start_view(
    run_dir: &Path,
    trees: &[PathBuf],
    task_folder: &TaskFolder,
    has_children: bool,
    cx: &gpui::App,
) -> Result<Option<MaterializedView>, Failure> {
    match documents_source(cx) {
        Some(source) => {
            materialize(run_dir, trees, source.as_ref(), task_folder, has_children).map(Some)
        }
        None => Ok(None),
    }
}

impl MaterializedView {
    /// The view recorded in `run_dir`; `None` for a run that has none.
    pub fn load(run_dir: &Path) -> Option<Self> {
        let text = fs::read_to_string(run_dir.join(VIEW_RECORD)).ok()?;
        let record = serde_json::from_str(&text).ok()?;
        Some(Self {
            run_dir: run_dir.to_path_buf(),
            record,
        })
    }

    /// The commit the view is at.
    pub fn view(&self) -> &DocumentsView {
        &self.record.view
    }

    pub fn task_dir(&self) -> PathBuf {
        self.run_dir.join(VIEW_DIR).join("task")
    }

    /// The group's directory; `None` for a run whose task is in no group.
    pub fn group_dir(&self) -> Option<PathBuf> {
        self.record
            .group_path
            .as_ref()
            .map(|_| self.run_dir.join(VIEW_DIR).join("group"))
    }

    /// The directories steps may read: both folders, never writable.
    pub fn read_roots(&self) -> Vec<PathBuf> {
        std::iter::once(self.task_dir())
            .chain(self.group_dir())
            .collect()
    }

    /// Sets `documents.task`, `documents.group`, `documents.task_path` and
    /// `documents.group_path`; the group ones are empty with no group.
    pub fn add_to_scope(&self, scope: &mut Scope) {
        let text = |path: Option<PathBuf>| {
            path.map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        scope.set("documents.task", text(Some(self.task_dir())));
        scope.set("documents.group", text(self.group_dir()));
        scope.set("documents.task_path", self.record.task_path.clone());
        scope.set(
            "documents.group_path",
            self.record.group_path.clone().unwrap_or_default(),
        );
    }

    /// Brings the view up to the run's own write that landed as `receipt`: the file now holds
    /// `content` and the recorded commit is the receipt's.
    pub fn apply_write(
        &mut self,
        folder: DocumentFolder,
        path: &DocumentPath,
        receipt: &DocumentReceipt,
        content: &str,
    ) -> Result<(), String> {
        let root = match folder {
            DocumentFolder::Task => self.task_dir(),
            DocumentFolder::Group => self
                .group_dir()
                .ok_or_else(|| "the run's task is not in a group".to_string())?,
        };
        let rel = Path::new(path.rel());
        if rel
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
        {
            return Err(format!("not a document path: {}", path.rel()));
        }
        let target = root.join(rel);
        let io = |error: std::io::Error| format!("{}: {error}", target.display());
        unlock_tree(&root).map_err(io)?;
        let written = (|| {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&target, content)
        })();
        let locked = lock_tree(&root);
        written.map_err(io)?;
        locked.map_err(io)?;
        self.record.view.commit = receipt.commit.clone();
        let text = serde_json::to_string_pretty(&self.record).map_err(|error| error.to_string())?;
        let file = self.run_dir.join(VIEW_RECORD);
        fs::write(&file, text).map_err(|error| format!("{}: {error}", file.display()))
    }
}

/// Adds the view's variables to `scope` when `run_dir` has one; a run with none adds nothing.
pub fn add_run_view_to_scope(scope: &mut Scope, run_dir: &Path) {
    if let Some(view) = MaterializedView::load(run_dir) {
        view.add_to_scope(scope);
    }
}

/// The read roots of the view in `run_dir`; none for a run with no view.
pub fn run_read_roots(run_dir: &Path) -> Vec<PathBuf> {
    MaterializedView::load(run_dir)
        .map(|view| view.read_roots())
        .unwrap_or_default()
}

/// Refuses a read root that is, or is inside or contains, a writable root: the view is read-only.
pub fn check_read_roots(read_roots: &[PathBuf], writable: &[PathBuf]) -> Result<(), String> {
    for root in read_roots {
        let canonical = root.canonicalize().unwrap_or_else(|_| root.clone());
        if let Some(clash) = writable
            .iter()
            .find(|path| canonical.starts_with(path) || path.starts_with(&canonical))
        {
            return Err(format!(
                "the documents view {} overlaps the writable directory {}",
                root.display(),
                clash.display()
            ));
        }
    }
    Ok(())
}

/// The log line naming the read roots; `None` with none.
pub fn readable_line(read_roots: &[PathBuf]) -> Option<String> {
    (!read_roots.is_empty()).then(|| {
        format!(
            "readable: {}",
            read_roots
                .iter()
                .map(|root| root.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )
    })
}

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
//! - After each of the run's own writes the view file and the recorded commit are updated; the
//!   record is replaced whole (a temporary file renamed over it), never left half written.
//! - The documents the run wrote are also kept in `<run dir>/documents.written.json`, which no
//!   rebuild or removal of the view touches: a restarted attempt's view starts with them, and the
//!   snapshot guard holds every document any attempt of the run wrote.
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
const RECORD_TEMP: &str = "documents.json.tmp";
/// The documents every attempt of the run wrote, kept across rebuilds of the view.
pub const WRITTEN_RECORD: &str = "documents.written.json";
const WRITTEN_TEMP: &str = "documents.written.json.tmp";

/// The documents every attempt of the run in `run_dir` wrote, as [`WRITTEN_RECORD`] holds them;
/// empty when there is none or it cannot be read.
fn written_of_run(run_dir: &Path) -> Vec<String> {
    fs::read_to_string(run_dir.join(WRITTEN_RECORD))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Writes `text` to `run_dir/name` whole: into `temp` first, then renamed over it.
fn replace_file(run_dir: &Path, temp: &str, name: &str, text: &str) -> Result<(), String> {
    let temp = run_dir.join(temp);
    fs::write(&temp, text).map_err(|error| format!("{}: {error}", temp.display()))?;
    let file = run_dir.join(name);
    fs::rename(&temp, &file).map_err(|error| {
        let _ = fs::remove_file(&temp);
        format!("{}: {error}", file.display())
    })
}

/// `written` with every path of `more` not in it yet added, in order.
fn merged(mut written: Vec<String>, more: impl IntoIterator<Item = String>) -> Vec<String> {
    for path in more {
        if !written.contains(&path) {
            written.push(path);
        }
    }
    written
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ViewRecord {
    view: DocumentsView,
    task_path: String,
    #[serde(default)]
    group_path: Option<String>,
    /// The repository paths of the documents the run wrote, in the order first written.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    written: Vec<String>,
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

fn folder_of_repo_path(path: &str) -> Option<TaskFolder> {
    let inner = path
        .strip_prefix(DEFINITIONS_DIR)?
        .strip_prefix('/')?
        .strip_suffix(DOCUMENTS_DIR)?
        .strip_suffix('/')?;
    TaskFolder::new(inner)
}

fn failure(detail: String) -> Failure {
    Failure::new(FailureReason::WorktreeUnavailable, None, detail)
}

#[cfg(unix)]
fn set_dir_mode(dir: &Path, writable: bool) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if fs::symlink_metadata(dir)?.file_type().is_symlink() {
        return Ok(());
    }
    let mode = if writable { 0o755 } else { 0o555 };
    fs::set_permissions(dir, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_dir_mode(dir: &Path, writable: bool) -> std::io::Result<()> {
    if fs::symlink_metadata(dir)?.file_type().is_symlink() {
        return Ok(());
    }
    let mut permissions = fs::metadata(dir)?.permissions();
    permissions.set_readonly(!writable);
    fs::set_permissions(dir, permissions)
}

fn set_file_readonly(file: &Path, readonly: bool) -> std::io::Result<()> {
    let metadata = fs::symlink_metadata(file)?;
    if metadata.file_type().is_symlink() {
        // Never change what a link points at.
        return Ok(());
    }
    let mut permissions = metadata.permissions();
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
        let kind = entry.file_type()?;
        if kind.is_dir() {
            walk(&path, dirs, files)?;
        } else if !kind.is_symlink() {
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
    match fs::symlink_metadata(dir) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            let _ = fs::remove_file(dir);
        }
        Ok(_) => {
            let _ = unlock_tree(dir);
            let _ = fs::remove_dir_all(dir);
        }
        Err(_) => {}
    }
}

/// Removes everything the view keeps in `run_dir`: the view, a partial one and the record. What
/// is not there is fine; a symlink is removed, never followed.
pub fn remove_view(run_dir: &Path) {
    remove_tree(&run_dir.join(VIEW_DIR));
    remove_tree(&run_dir.join(PARTIAL_DIR));
    for name in [VIEW_RECORD, RECORD_TEMP] {
        let _ = fs::remove_file(run_dir.join(name));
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
/// inside any of them. A tree not made yet (a run whose start waits for its preflight has an
/// empty path, which every path starts with) is not one: it is made later in the worktrees' own
/// folder. A failed read fails the start with its message and leaves nothing.
pub fn materialize(
    run_dir: &Path,
    trees: &[PathBuf],
    source: &dyn DocumentsSource,
    task_folder: &TaskFolder,
    has_children: bool,
) -> Result<MaterializedView, Failure> {
    if let Some(tree) = trees
        .iter()
        .filter(|tree| !tree.as_os_str().is_empty())
        .find(|tree| run_dir.starts_with(tree))
    {
        return Err(failure(format!(
            "the documents view of {} would be inside the worktree {}",
            run_dir.display(),
            tree.display()
        )));
    }
    let group_folder = group_folder_of(task_folder, has_children);
    // What earlier attempts wrote stays guarded after the view is built again.
    let earlier = merged(
        written_of_run(run_dir),
        MaterializedView::load(run_dir)
            .map(|view| view.record.written)
            .unwrap_or_default(),
    );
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
            written: earlier.clone(),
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
    // An older record never outlives its view, so `load` never names paths that are gone.
    remove_tree(&dir);
    for name in [VIEW_RECORD, RECORD_TEMP] {
        let _ = fs::remove_file(run_dir.join(name));
    }
    let finish = || -> Result<(), String> {
        let text = serde_json::to_string_pretty(&record).map_err(|error| error.to_string())?;
        let temp = run_dir.join(RECORD_TEMP);
        fs::write(&temp, text).map_err(|error| format!("{}: {error}", temp.display()))?;
        fs::rename(&partial, &dir).map_err(|error| format!("{}: {error}", dir.display()))?;
        let file = run_dir.join(VIEW_RECORD);
        fs::rename(&temp, &file).map_err(|error| format!("{}: {error}", file.display()))
    };
    if let Err(message) = finish() {
        remove_view(run_dir);
        return Err(failure(format!(
            "the documents view could not be placed: {message}"
        )));
    }
    Ok(MaterializedView {
        run_dir: run_dir.to_path_buf(),
        record,
    })
}

/// What a hosted job shows of a view that could not be built ([`materialize`]): the failure's
/// reason and what went wrong, never a document, a task folder, a run directory or a worktree.
pub fn hosted_failure_text(failure: &Failure) -> String {
    const SAID: [&str; 2] = [
        "the documents view could not be read",
        "the documents view could not be placed",
    ];
    let said = SAID
        .into_iter()
        .find(|said| failure.detail.starts_with(said))
        .unwrap_or("the documents view would be inside a worktree of the run");
    format!("{}: {said}", failure.reason)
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

    /// The repository paths of the documents the run wrote, in the order first written.
    pub fn written(&self) -> &[String] {
        &self.record.written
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

    /// The run's task folder, as the view was built for it.
    pub fn task_folder(&self) -> Option<TaskFolder> {
        folder_of_repo_path(&self.record.task_path)
    }

    /// The group folder; `None` for a run whose task is in no group.
    pub fn group_folder(&self) -> Option<TaskFolder> {
        self.record
            .group_path
            .as_deref()
            .and_then(folder_of_repo_path)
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
        content: &[u8],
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
        if let Err(error) = unlock_tree(&root) {
            let _ = lock_tree(&root);
            return Err(io(error));
        }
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
        let repo_path = path.repo_path();
        if !self.record.written.contains(&repo_path) {
            self.record.written.push(repo_path.clone());
        }
        // The run-wide list first: a crash between the two leaves the guard holding more, never
        // less.
        let all = merged(written_of_run(&self.run_dir), [repo_path]);
        let all = serde_json::to_string_pretty(&all).map_err(|error| error.to_string())?;
        replace_file(&self.run_dir, WRITTEN_TEMP, WRITTEN_RECORD, &all)?;
        let text = serde_json::to_string_pretty(&self.record).map_err(|error| error.to_string())?;
        replace_file(&self.run_dir, RECORD_TEMP, VIEW_RECORD, &text)
    }
}

/// What a snapshot of the work of the run in `run_dir` must not hold: its documents view
/// directory and the documents any attempt of it wrote ([`MaterializedView::apply_write`]
/// records them, in the view record and in [`WRITTEN_RECORD`]). A run with no view record still
/// guards its view directory and what its earlier attempts wrote.
pub fn snapshot_guard(run_dir: &Path) -> bongos_work::branch_sync::SnapshotGuard {
    let written = merged(
        written_of_run(run_dir),
        MaterializedView::load(run_dir)
            .map(|view| view.record.written)
            .unwrap_or_default(),
    );
    bongos_work::branch_sync::SnapshotGuard::new(Some(run_dir.join(VIEW_DIR)), written)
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

/// Where a run's documents view is: the task folder and the group folder, when it has one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewPaths {
    pub task: PathBuf,
    pub group: Option<PathBuf>,
}

impl ViewPaths {
    /// The view in `run_dir`; `None` for a run that has none.
    pub fn load(run_dir: &Path) -> Option<Self> {
        MaterializedView::load(run_dir).map(|view| view.paths())
    }

    /// The lines of an agent's system notes that name the view: the two folders, that they are
    /// read-only, and that other project documents are not on this machine.
    pub fn notes(&self) -> String {
        let mut out = format!("Task documents: {}\n", self.task.display());
        if let Some(group) = &self.group {
            out.push_str(&format!("Group documents: {}\n", group.display()));
        }
        out.push_str(
            "These documents folders are read-only. Other project documents are not \
             available on this machine.\n",
        );
        out
    }
}

impl MaterializedView {
    pub fn paths(&self) -> ViewPaths {
        ViewPaths {
            task: self.task_dir(),
            group: self.group_dir(),
        }
    }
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

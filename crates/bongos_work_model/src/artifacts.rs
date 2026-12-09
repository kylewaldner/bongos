//! Artifacts and the shared set (D22).
//!
//! The artifact list of a task is every file in its directory, recursively, except the model's
//! own (the reserved names of [`layout::is_reserved`] at the top, temporary files, journals and
//! `.git` anywhere), merged with `artifacts.toml`: a manifest entry gives a file its description
//! and visibility; a file not yet in the manifest gets the task's `default_visibility` and an empty
//! description (`prompts.txt` is shared whatever the default); an entry whose file is gone is
//! dropped.
//!
//! [`shared_artifacts`] and [`session_context`] are the only way chat sessions learn about a task.
//! They read the files fresh on every call, never from a cache, and leave out every human-only
//! artifact: its path and description never appear in what they return. When the manifest cannot
//! be read they fail closed and list nothing.

use std::io::Read;
use std::path::{Component, Path, PathBuf};

use serde::Serialize;

use crate::error::{Error, Result};
use crate::io::{read_artifacts, read_task};
use crate::layout::{
    self, DOCUMENTS_DIR, NOTES_DIR, NOTES_MANIFEST, OP_FILE, TASKS_DIR, is_temp_file,
};
use crate::notes::{NotesManifest, default_note, is_notes_private, note_title};
use crate::store::{Project, Task, WorkTree, collect_files};
use crate::types::{Artifact, ArtifactsFile, Extra, TaskFile, Visibility};

/// The line the UI shows above a task's artifacts.
pub const GUARANTEE: &str = "Locked artifacts are left out of what bongos tells chat sessions. \
The files are not otherwise protected.";

/// An artifact a chat session may be told about.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SharedArtifact {
    /// The absolute path of the file.
    pub path: PathBuf,
    pub description: String,
}

/// What a new chat session (or a resume) is told about its task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SessionContext {
    pub goal: String,
    /// The path of the task's `task.toml`.
    pub task_toml: PathBuf,
    pub task_dir: PathBuf,
    /// The task's worktree as `task.toml` records it.
    pub worktree: Option<PathBuf>,
    /// The goal of the group the task is in, when it is in one.
    pub parent_goal: Option<String>,
    /// The shared artifacts, by path.
    pub artifacts: Vec<SharedArtifact>,
    /// The absolute path of the task's default note, only when it is a shared artifact.
    pub default_note: Option<PathBuf>,
}

/// What an agent working on a whole project (a run with no task) is told: the project's name and
/// goal, where its documents, files and definitions are, and its shared files. It names no task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ProjectSessionContext {
    /// The project's title, or its folder name when `project.toml` never parsed.
    pub name: String,
    /// The goal of the project's top group.
    pub goal: String,
    /// The project-level documents: `documents/` in `definitions`.
    pub documents: PathBuf,
    /// The project's own files folder.
    pub files_dir: PathBuf,
    /// The definitions tree the agent is pointed at.
    pub definitions: PathBuf,
    /// The shared files of the project's files folder, by path.
    pub artifacts: Vec<SharedArtifact>,
    /// The absolute path of the project's default note, only when it is a shared artifact.
    pub default_note: Option<PathBuf>,
}

/// The manifest key of `relative`, a path under the task directory, when the file is an
/// artifact: its components joined with `/`.
pub fn artifact_key(relative: &Path) -> Option<String> {
    let mut names = Vec::new();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return None;
        };
        let name = name.to_str()?;
        if is_temp_file(name) || name == OP_FILE || name == ".git" {
            return None;
        }
        names.push(name);
    }
    let first = names.first()?;
    if layout::is_reserved(first) || is_notes_private(relative) {
        return None;
    }
    Some(names.join("/"))
}

/// The manifest keys of the artifacts among `files` (paths relative to the task directory, such
/// as the keys of [`Task::files`]), sorted and without duplicates.
pub fn artifact_keys<'a>(files: impl IntoIterator<Item = &'a PathBuf>) -> Vec<String> {
    let mut keys: Vec<String> = files
        .into_iter()
        .filter_map(|path| artifact_key(path))
        .collect();
    keys.sort();
    keys.dedup();
    keys
}

/// A manifest path as written by hand, normalized to a key: `./notes//a.md` is `notes/a.md`.
/// Only `/` separates names, as in [`artifact_key`]: on disk `a\b.md` is one file name.
pub fn normalize(path: &str) -> String {
    path.split('/')
        .filter(|name| !name.is_empty() && *name != ".")
        .collect::<Vec<_>>()
        .join("/")
}

/// The visibility `manifest` gives the file `path`, as [`merge`] resolves it: every entry whose
/// path normalizes to the same key counts, an entry without a visibility takes `default`, and the
/// file is human-only if any entry is. A file no entry lists gets the visibility of a new file.
/// Whether the file exists is not looked at, so a note about to be written is judged too.
pub fn manifest_visibility(
    manifest: Option<&ArtifactsFile>,
    path: &str,
    default: Visibility,
) -> Visibility {
    let key = normalize(path);
    let mut found = None;
    for entry in manifest
        .iter()
        .flat_map(|manifest| manifest.artifacts.iter())
        .filter(|entry| normalize(&entry.path) == key)
    {
        let visibility = entry
            .visibility
            .unwrap_or_else(|| visibility_of_new(&key, default));
        if visibility == Visibility::HumanOnly {
            return Visibility::HumanOnly;
        }
        found = Some(visibility);
    }
    found.unwrap_or_else(|| visibility_of_new(&key, default))
}

/// The visibility of a file that is not in the manifest yet.
fn visibility_of_new(key: &str, default: Visibility) -> Visibility {
    if key == layout::PROMPTS_FILE {
        Visibility::Shared
    } else {
        default
    }
}

/// The artifact list: one entry per key in `keys`, in that order, from `manifest` when it lists
/// the file and otherwise with `default` visibility and no description. An entry without a
/// visibility takes `default` too. Entries whose file is not in `keys` are dropped. When the
/// manifest lists a file twice, the first entry gives the description, and the file is human-only
/// if any entry is. Every entry of the result has its visibility set. The manifest's other keys
/// are kept.
pub fn merge(
    keys: &[String],
    manifest: Option<&ArtifactsFile>,
    default: Visibility,
) -> ArtifactsFile {
    let mut merged = manifest.cloned().unwrap_or_default();
    let listed = std::mem::take(&mut merged.artifacts);
    merged.artifacts = keys
        .iter()
        .map(|key| {
            let mut entries = listed.iter().filter(|entry| normalize(&entry.path) == *key);
            let resolve = |entry: &Artifact| {
                entry
                    .visibility
                    .unwrap_or_else(|| visibility_of_new(key, default))
            };
            match entries.next() {
                Some(first) => {
                    let mut artifact = first.clone();
                    artifact.path = key.clone();
                    let mut visibility = resolve(first);
                    if entries.any(|entry| resolve(entry) == Visibility::HumanOnly) {
                        visibility = Visibility::HumanOnly;
                    }
                    artifact.visibility = Some(visibility);
                    artifact
                }
                None => Artifact {
                    path: key.clone(),
                    description: String::new(),
                    visibility: Some(visibility_of_new(key, default)),
                    extra: Extra::new(),
                },
            }
        })
        .collect();
    merged
}

/// The artifact list of `task` as the snapshot has it: its files merged with its last good parse
/// of `artifacts.toml`. A task with no `task.toml` gives new files the human-only visibility.
pub fn task_artifacts(task: &Task) -> ArtifactsFile {
    let default = task
        .file
        .as_ref()
        .map_or(Visibility::HumanOnly, |file| file.default_visibility);
    merge(
        &artifact_keys(task.files.keys()),
        task.artifacts.as_ref(),
        default,
    )
}

/// The manifest keys of the artifacts in `task_dir`, read from disk now.
fn keys_on_disk(task_dir: &Path) -> Vec<String> {
    let mut files = std::collections::BTreeMap::new();
    collect_files(task_dir, Path::new(""), &mut files, &mut Vec::new());
    artifact_keys(files.keys())
}

/// The artifact list of the task in `task_dir`, read from disk now. An `artifacts.toml` that does
/// not parse is an error; a missing one is an empty manifest. Without a readable `task.toml`, new
/// files are human-only.
pub fn read_task_artifacts(task_dir: &Path) -> Result<ArtifactsFile> {
    let default = read_task(&layout::task_file(task_dir))
        .map_or(Visibility::HumanOnly, |file| file.default_visibility);
    read_task_artifacts_with(task_dir, default)
}

/// [`read_task_artifacts`] with the default visibility of new files given, for a task whose
/// `task.toml` is not in `task_dir`.
fn read_task_artifacts_with(task_dir: &Path, default: Visibility) -> Result<ArtifactsFile> {
    let manifest_path = layout::artifacts_file(task_dir);
    let manifest = match read_artifacts(&manifest_path) {
        Ok(manifest) => Some(manifest),
        Err(Error {
            kind: crate::ErrorKind::Io(error),
            ..
        }) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    Ok(merge(&keys_on_disk(task_dir), manifest.as_ref(), default))
}

/// The title of the note at `path`, or its file stem: the description a shared note without one
/// gets. Empty when the file cannot be read.
pub(crate) fn note_description(path: &Path) -> String {
    let mut bytes = Vec::new();
    let read =
        std::fs::File::open(path).and_then(|file| file.take(64 * 1024).read_to_end(&mut bytes));
    if read.is_err() {
        return String::new();
    }
    note_title(&String::from_utf8_lossy(&bytes))
        .or_else(|| {
            path.file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
        })
        .unwrap_or_default()
}

/// Whether `key` names a markdown note under `notes/`.
fn is_note_key(key: &str) -> bool {
    key.strip_prefix(NOTES_DIR)
        .and_then(|rest| rest.strip_prefix('/'))
        .is_some_and(|rest| rest.ends_with(".md") && rest.len() > ".md".len())
}

/// The shared artifacts of the task in `task_dir`, read from disk now: absolute paths and
/// descriptions. A human-only artifact is never in the list. A shared note under `notes/` without
/// a description gets its title (computed now, never written). When `artifacts.toml` does not
/// parse, the list is empty.
pub fn shared_artifacts(task_dir: &Path) -> Vec<SharedArtifact> {
    shared_from(task_dir, read_task_artifacts(task_dir))
}

fn shared_from(task_dir: &Path, list: Result<ArtifactsFile>) -> Vec<SharedArtifact> {
    let Ok(list) = list else {
        return Vec::new();
    };
    list.artifacts
        .into_iter()
        .filter(|artifact| artifact.visibility == Some(Visibility::Shared))
        .map(|artifact| {
            let path = task_dir.join(&artifact.path);
            let description = if artifact.description.is_empty() && is_note_key(&artifact.path) {
                note_description(&path)
            } else {
                artifact.description
            };
            SharedArtifact { path, description }
        })
        .collect()
}

/// The default note of `dir` when it is among `shared`, else `None`: a human-only default note is
/// never named. A notes manifest that exists but does not parse gives no default note.
fn shared_default_note(dir: &Path, shared: &[SharedArtifact]) -> Option<PathBuf> {
    let manifest = dir.join(NOTES_DIR).join(NOTES_MANIFEST);
    if manifest.exists() && NotesManifest::read(dir).is_none() {
        return None;
    }
    default_note(dir).filter(|path| shared.iter().any(|artifact| artifact.path == *path))
}

/// The context of a chat session on the task in `task_dir`, read from disk now: its goal, the
/// paths of its `task.toml`, directory and worktree, its group's goal, and its
/// [`shared_artifacts`]. Fails when `task.toml` cannot be read.
pub fn session_context(task_dir: &Path) -> Result<SessionContext> {
    let task_toml = layout::task_file(task_dir);
    let file = read_task(&task_toml)?;
    // A nested task lives in `<parent>/tasks/<slug>/`.
    let parent_goal = task_dir
        .parent()
        .filter(|parent| parent.file_name().is_some_and(|name| name == TASKS_DIR))
        .and_then(Path::parent)
        .and_then(|parent| read_task(&layout::task_file(parent)).ok())
        .map(|parent| parent.goal);
    Ok(session_context_of(task_dir, task_toml, &file, parent_goal))
}

/// [`session_context`] for a task whose file the caller already has: a task of a new-format
/// project, whose `task.toml` (`task_toml`, in its definition folder) holds only its definition
/// and whose state is in the project's state store, so only the loaded tree has the two joined.
/// `task_dir` is its files folder; the [`shared_artifacts`] are read from it now.
pub fn session_context_of(
    task_dir: &Path,
    task_toml: PathBuf,
    file: &TaskFile,
    parent_goal: Option<String>,
) -> SessionContext {
    let artifacts = shared_artifacts(task_dir);
    SessionContext {
        goal: file.goal.clone(),
        task_toml,
        task_dir: task_dir.to_path_buf(),
        worktree: file.worktree.as_ref().map(PathBuf::from),
        parent_goal,
        default_note: shared_default_note(task_dir, &artifacts),
        artifacts,
    }
}

/// The context of a chat session on the task `id` of a new-format project, built from `tree`
/// (whose goal and group come from the definitions) and the shared artifacts read from the task's
/// files folder now. Such a task has no `task.toml` there, so [`session_context`] cannot read it;
/// `task_toml` names where that file would be. `None` for an unknown or old-format task, or one
/// whose definition never parsed.
pub fn session_context_in_tree(tree: &WorkTree, id: &str) -> Option<SessionContext> {
    let task = tree.task_by_id(id)?;
    task.definition.as_ref()?;
    let file = task.file.as_ref()?;
    let parent_goal = tree.parent_of(id).map(|parent| parent.goal().to_string());
    let artifacts = shared_from(
        &task.dir,
        read_task_artifacts_with(&task.dir, file.default_visibility),
    );
    Some(SessionContext {
        goal: file.goal.clone(),
        task_toml: layout::task_file(&task.dir),
        task_dir: task.dir.clone(),
        worktree: file.worktree.clone().map(PathBuf::from),
        parent_goal,
        default_note: shared_default_note(&task.dir, &artifacts),
        artifacts,
    })
}

/// The context of an agent working on `project` as a whole: its name and goal (its top group's
/// `task.toml`), the paths of its project-level documents (`documents/` in `definitions`), of
/// `files_dir` (the project's files folder) and of `definitions`, and the [`shared_artifacts`] of
/// `files_dir`, read from disk now. No task path is in it. Fails when the top group's `task.toml`
/// never parsed.
pub fn project_session_context(
    project: &Project,
    files_dir: &Path,
    definitions: &Path,
) -> Result<ProjectSessionContext> {
    let file = project.task.file.as_ref().ok_or_else(|| {
        Error::new(crate::ErrorKind::Syntax(
            "the project's task.toml has never been read".to_string(),
        ))
        .with_path(Some(&layout::task_file(&project.task.dir)))
    })?;
    let name = project
        .file
        .as_ref()
        .map(|file| file.title.clone())
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| project.slug.clone());
    let artifacts = shared_artifacts(files_dir);
    Ok(ProjectSessionContext {
        name,
        goal: file.goal.clone(),
        documents: definitions.join(DOCUMENTS_DIR),
        files_dir: files_dir.to_path_buf(),
        definitions: definitions.to_path_buf(),
        default_note: shared_default_note(files_dir, &artifacts),
        artifacts,
    })
}

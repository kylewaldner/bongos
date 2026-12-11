//! Writing a review's snapshots into the task's directory: `pr.md` and `threads.md` beside the
//! review's `notes.md`, each written atomically, and their descriptions in `artifacts.toml`.
//!
//! A description is written only when the manifest has none for the file, through the work
//! store's serial writer, and an edited description is never overwritten. The visibility is never
//! written, so the snapshots follow the task's default visibility until someone hides or shares
//! them.

use std::path::Path;
use std::sync::Arc;

use bongos_review_model::PrKey;
use bongos_review_model::snapshot::{
    PR_SNAPSHOT_FILE, THREADS_SNAPSHOT_FILE, artifact_key, pr_description, threads_description,
};
use bongos_work_model::commands::{Change, Context, Outcome, Write};
use bongos_work_model::store::WorkTree;
use bongos_work_model::{Artifact, ArtifactsFile, Extra, HistoryEntry};

/// Who the description writes are recorded as.
pub const SNAPSHOT_AUTHOR: &str = "review";

/// The refusal of [`describe_snapshots`] when every snapshot already has a description.
pub const ALREADY_DESCRIBED: &str = "the review snapshots already have descriptions";

/// Writes one file atomically; a seam so tests can make a write fail.
pub type SnapshotWriter = Arc<dyn Fn(&Path, &[u8]) -> std::io::Result<()> + Send + Sync>;

/// The writer the app uses: [`bongos_work_model::files::write_atomic`], whose temporary files are
/// never artifacts.
pub fn atomic_writer() -> SnapshotWriter {
    Arc::new(|path, bytes| bongos_work_model::files::write_atomic(path, bytes))
}

/// Writes `pr.md`, then `threads.md`, in `dir`. Each is written atomically, so a failure (or a
/// crash) leaves each file as it was or wholly new.
pub fn write_snapshot_files(
    writer: &SnapshotWriter,
    dir: &Path,
    pr: &str,
    threads: &str,
) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    writer(&dir.join(PR_SNAPSHOT_FILE), pr.as_bytes())?;
    writer(&dir.join(THREADS_SNAPSHOT_FILE), threads.as_bytes())
}

/// The manifest keys of the snapshots of `key`, each with the description it gets.
pub fn snapshot_descriptions(key: &PrKey) -> [(String, String); 2] {
    [
        (artifact_key(key, PR_SNAPSHOT_FILE), pr_description(key)),
        (
            artifact_key(key, THREADS_SNAPSHOT_FILE),
            threads_description(key),
        ),
    ]
}

/// A manifest path as written by hand, as a key: `./review//a.md` is `review/a.md`.
fn normalize(path: &str) -> String {
    path.split('/')
        .filter(|name| !name.is_empty() && *name != ".")
        .collect::<Vec<_>>()
        .join("/")
}

/// Gives each snapshot of `key` a description in `manifest` when it has none: an entry is added
/// (without a visibility) when the file has none, and an entry with an empty description gets
/// one. Entries with a description are left alone. Returns whether anything changed.
pub fn describe_in(manifest: &mut ArtifactsFile, key: &PrKey) -> bool {
    let mut changed = false;
    for (path, description) in snapshot_descriptions(key) {
        let entry = manifest
            .artifacts
            .iter_mut()
            .find(|entry| normalize(&entry.path) == path);
        match entry {
            Some(entry) if entry.description.is_empty() => {
                entry.description = description;
                changed = true;
            }
            Some(_) => {}
            None => {
                manifest.artifacts.push(Artifact {
                    path,
                    description,
                    visibility: None,
                    extra: Extra::new(),
                });
                changed = true;
            }
        }
    }
    changed
}

/// Whether [`describe_in`] would change `manifest` (a missing manifest is an empty one).
pub fn needs_descriptions(manifest: Option<&ArtifactsFile>, key: &PrKey) -> bool {
    let mut manifest = manifest.cloned().unwrap_or_default();
    describe_in(&mut manifest, key)
}

/// The command that writes the descriptions of the snapshots of `key` into the `artifacts.toml`
/// of the task `task_id`, as [`describe_in`] says. Refused with [`ALREADY_DESCRIBED`] when there
/// is nothing to write, and like every command when the task cannot be written.
pub fn describe_snapshots(tree: &WorkTree, ctx: &Context, task_id: &str, key: &PrKey) -> Outcome {
    let task = tree
        .task_by_id(task_id)
        .ok_or_else(|| format!("no task {task_id} is loaded"))?;
    task.check_writable()
        .map_err(|refused| refused.to_string())?;
    let mut manifest = task.artifacts.clone().unwrap_or_default();
    if !describe_in(&mut manifest, key) {
        return Err(ALREADY_DESCRIBED.to_string());
    }
    let dir = task.dir.clone();
    Ok(Change {
        dir: dir.clone(),
        writes: vec![Write::Artifacts {
            dir,
            file: manifest,
        }],
        entry: HistoryEntry {
            at: ctx.at,
            by: ctx.by.clone(),
            event: "artifacts described".to_string(),
            detail: Some(key.to_string()),
            extra: Extra::new(),
        },
        moves: Vec::new(),
    })
}

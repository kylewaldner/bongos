//! A diagram as artifacts of its task: the canvas and the notes of its boxes. Their descriptions
//! and visibility are written into the task's `artifacts.toml` through the work store's writer,
//! never directly. A description write leaves visibility alone; [`toggle_human_only`] hides or
//! shares the canvas and every note of the diagram in one write, and a new note of a human-only
//! diagram gets its human-only entry before its file appears.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use bongos_diagram_model::Diagram;
use bongos_diagram_model::notes::note_path;
use bongos_review::strip::describe_artifacts;
use bongos_work::{WorkStore, WriteError};
use bongos_work_model::artifacts::artifact_key;
use bongos_work_model::commands::{Change, Context as WorkContext, Outcome, Write};
use bongos_work_model::files::write_atomic;
use bongos_work_model::layout::NOTES_DIR;
use bongos_work_model::store::{Task as WorkTask, WorkTree};
use bongos_work_model::{Artifact, Extra, HistoryEntry, Visibility};
use gpui::{App, AppContext as _, Entity, Task};

use super::disk::canvas_key;

/// Who the store's own description writes are recorded as.
pub const DIAGRAM_AUTHOR: &str = "bongos diagrams";

/// The description of the diagram `slug` with `boxes` boxes.
pub fn description(slug: &str, boxes: usize) -> String {
    let noun = if boxes == 1 { "box" } else { "boxes" };
    format!("Diagram {slug}: {boxes} {noun}; notes in {NOTES_DIR}/{slug}/")
}

/// The manifest key of the folder of the notes of the diagram `slug`, with a trailing `/`.
fn notes_prefix(slug: &str) -> String {
    format!("{NOTES_DIR}/{slug}/")
}

/// The note paths the boxes of `diagram` name, as written.
pub fn box_notes(diagram: &Diagram) -> Vec<String> {
    diagram
        .nodes
        .iter()
        .filter_map(|node| node.bongos.as_ref()?.note.clone())
        .collect()
}

/// The visibility the diagram `slug` of `task` has: its canvas's manifest entry, else the task's
/// default for new files.
pub fn diagram_visibility(task: &WorkTask, slug: &str) -> Visibility {
    let key = canvas_key(slug);
    task.artifacts
        .as_ref()
        .and_then(|manifest| {
            manifest
                .artifacts
                .iter()
                .filter(|entry| entry.path == key)
                .find_map(|entry| entry.visibility)
        })
        .or_else(|| task.file.as_ref().map(|file| file.default_visibility))
        .unwrap_or(Visibility::HumanOnly)
}

/// The manifest keys of the diagram `slug` of `task`: its canvas, the files under its notes
/// folder and the notes `box_notes` its boxes name, each once. Paths that can never be artifacts
/// are left out.
pub fn diagram_keys(task: &WorkTask, slug: &str, box_notes: &[String]) -> Vec<String> {
    let prefix = notes_prefix(slug);
    let mut keys = vec![canvas_key(slug)];
    keys.extend(
        task.files
            .keys()
            .filter_map(|path| artifact_key(path))
            .filter(|key| key.starts_with(&prefix)),
    );
    keys.extend(box_notes.iter().cloned());
    let mut seen = Vec::new();
    keys.retain(|key| {
        let valid = artifact_key(Path::new(key)).as_deref() == Some(key.as_str());
        let fresh = valid && !seen.contains(key);
        if fresh {
            seen.push(key.clone());
        }
        fresh
    });
    keys
}

/// The command that gives every key of `keys` of the task `task_id` the visibility `visibility`
/// in its `artifacts.toml`, in one change, keeping descriptions. An entry is added for a key the
/// manifest does not list, whether or not its file is on disk yet.
pub fn set_visibility(
    tree: &WorkTree,
    ctx: &WorkContext,
    task_id: &str,
    keys: &[String],
    visibility: Visibility,
) -> Outcome {
    let task = tree
        .task_by_id(task_id)
        .ok_or_else(|| format!("no task {task_id} is loaded"))?;
    task.check_writable()
        .map_err(|refused| refused.to_string())?;
    let mut manifest = task.artifacts.clone().unwrap_or_default();
    for key in keys {
        let mut seen = false;
        manifest.artifacts.retain_mut(|entry| {
            if entry.path != *key {
                return true;
            }
            if seen {
                return false;
            }
            seen = true;
            entry.visibility = Some(visibility);
            true
        });
        if !seen {
            manifest.artifacts.push(Artifact {
                path: key.clone(),
                description: String::new(),
                visibility: Some(visibility),
                extra: Extra::new(),
            });
        }
    }
    let dir = task.dir.clone();
    let event = match visibility {
        Visibility::HumanOnly => "diagram hidden",
        Visibility::Shared => "diagram shared",
    };
    Ok(Change {
        dir: dir.clone(),
        writes: vec![Write::Artifacts {
            dir,
            file: manifest,
        }],
        entry: HistoryEntry {
            at: ctx.at,
            by: ctx.by.clone(),
            event: event.to_string(),
            detail: keys.first().cloned(),
            extra: Extra::new(),
        },
        moves: Vec::new(),
    })
}

/// `diagram: toggle human-only`: the diagram `slug` of the task `task_id` and every note of it
/// become human-only, or shared again when the diagram is human-only now, in one write.
/// `box_notes` are the notes its boxes name (see [`box_notes`]). The direction is decided on the
/// writer's turn, from the tree as it is then, so toggles queued one after another alternate.
/// Resolves with the visibility written.
pub fn toggle_human_only(
    work: &Entity<WorkStore>,
    ctx: WorkContext,
    task_id: &str,
    slug: &str,
    box_notes: Vec<String>,
    cx: &mut App,
) -> Task<Result<Visibility, WriteError>> {
    let (id, slug) = (task_id.to_string(), slug.to_string());
    // The visibility of the command's last run, the one that was applied.
    let chosen = Arc::new(Mutex::new(None));
    let write = work.update(cx, |work, cx| {
        let chosen = chosen.clone();
        work.write(
            ctx,
            move |tree, ctx| {
                let task = tree
                    .task_by_id(&id)
                    .ok_or_else(|| format!("no task {id} is loaded"))?;
                let visibility = match diagram_visibility(task, &slug) {
                    Visibility::HumanOnly => Visibility::Shared,
                    Visibility::Shared => Visibility::HumanOnly,
                };
                *chosen.lock().unwrap_or_else(PoisonError::into_inner) = Some(visibility);
                let keys = diagram_keys(task, &slug, &box_notes);
                set_visibility(tree, ctx, &id, &keys, visibility)
            },
            cx,
        )
    });
    cx.background_spawn(async move {
        write.await?;
        let visibility = *chosen.lock().unwrap_or_else(PoisonError::into_inner);
        visibility.ok_or_else(|| WriteError::Failed("the visibility was not chosen".to_string()))
    })
}

/// Writes `text` as the note of the box `box_id` of the diagram `slug` of the task `task_id`
/// (in `task_dir`), unless the note is there already. Whether the diagram is human-only is decided
/// on the work store writer's turn, from the tree as it is then; when it is, the note's manifest
/// entry is written human-only first, on that same turn, so the file is never shared for a
/// moment. Resolves with the note's key, the path its box names.
pub fn write_box_note(
    work: &Entity<WorkStore>,
    ctx: WorkContext,
    task_id: &str,
    task_dir: &Path,
    slug: &str,
    box_id: &str,
    text: String,
    cx: &mut App,
) -> Task<Result<String, WriteError>> {
    let key = note_path(slug, box_id);
    let path = task_dir.join(&key);
    let op = move || write_note_file(&path, &text);
    let (id, slug, entry) = (task_id.to_string(), slug.to_string(), key.clone());
    let write = work.update(cx, |work, cx| {
        work.write_with_files(
            ctx,
            move |tree, ctx| {
                let task = tree
                    .task_by_id(&id)
                    .ok_or_else(|| format!("no task {id} is loaded"))?;
                match diagram_visibility(task, &slug) {
                    Visibility::HumanOnly => set_visibility(
                        tree,
                        ctx,
                        &id,
                        std::slice::from_ref(&entry),
                        Visibility::HumanOnly,
                    ),
                    Visibility::Shared => note_only(task, ctx, &entry),
                }
            },
            op,
            cx,
        )
    });
    cx.background_spawn(async move {
        let (_, written) = write.await?;
        written.ok_or_else(|| WriteError::Failed("the note was not written".to_string()))?;
        Ok(key)
    })
}

/// The change of a note of a shared diagram: no manifest write, only the note file, which the
/// files step writes. Refused as any command on `task` would be.
fn note_only(task: &WorkTask, ctx: &WorkContext, key: &str) -> Outcome {
    task.check_writable()
        .map_err(|refused| refused.to_string())?;
    Ok(Change {
        dir: task.dir.clone(),
        writes: Vec::new(),
        entry: HistoryEntry {
            at: ctx.at,
            by: ctx.by.clone(),
            event: "diagram note written".to_string(),
            detail: Some(key.to_string()),
            extra: Extra::new(),
        },
        moves: Vec::new(),
    })
}

fn write_note_file(path: &PathBuf, text: &str) -> Result<(), WriteError> {
    if path.exists() {
        return Ok(());
    }
    let failed = |error: std::io::Error| {
        WriteError::Failed(format!("could not write {}: {error}", path.display()))
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(failed)?;
    }
    write_atomic(path, text.as_bytes()).map_err(failed)
}

/// Writes the description of the diagram `slug` (with `boxes` boxes) of the task in `task_dir`
/// into its manifest through the work store's writer, leaving its visibility alone. Does nothing
/// without a work store or a loaded task there; a failure is logged.
pub fn describe(task_dir: &Path, slug: &str, boxes: usize, cx: &mut App) {
    let Some(work) = WorkStore::global(cx) else {
        return;
    };
    let Some(task_id) = work.read(cx).snapshot().and_then(|tree| {
        tree.task_by_dir(task_dir)
            .and_then(|task| task.id())
            .map(str::to_string)
    }) else {
        return;
    };
    let write = describe_with(
        &work,
        WorkContext::new(DIAGRAM_AUTHOR, bongos_work_model::now()),
        &task_id,
        slug,
        boxes,
        cx,
    );
    cx.background_spawn(async move {
        if let Err(error) = write.await {
            log::debug!("the diagram description was not written: {error}");
        }
    })
    .detach();
}

/// [`describe`] on `work` for the task `task_id`, with the context given.
pub fn describe_with(
    work: &Entity<WorkStore>,
    ctx: WorkContext,
    task_id: &str,
    slug: &str,
    boxes: usize,
    cx: &mut App,
) -> Task<Result<(), WriteError>> {
    let entries = vec![(canvas_key(slug), description(slug, boxes))];
    let id = task_id.to_string();
    let write = work.update(cx, |work, cx| {
        work.write(
            ctx,
            move |tree, ctx| describe_artifacts(tree, ctx, &id, &entries),
            cx,
        )
    });
    cx.background_spawn(async move { write.await.map(|_| ()) })
}

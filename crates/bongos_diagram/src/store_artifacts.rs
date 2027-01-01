//! A diagram as artifacts of its task: the canvas and the notes of its boxes. Their descriptions
//! and visibility are written into the task's `artifacts.toml` through the work store's writer,
//! never directly. A description write leaves visibility alone; [`toggle_human_only`] hides or
//! shares the canvas, its outline, its drafts, its exports and publish job files and every note of
//! the diagram in one write, and a new note of a human-only
//! diagram gets its human-only entry before its file appears.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use bongos_diagram_model::Diagram;
use bongos_diagram_model::notes::note_path;
use bongos_review_ui::strip::describe_artifacts;
use bongos_work::{WorkStore, WriteError, WriteOutcome};
use bongos_work_model::artifacts::{artifact_key, manifest_visibility, normalize};
use bongos_work_model::commands::{Change, Context as WorkContext, Outcome, Write};
use bongos_work_model::files::write_atomic;
use bongos_work_model::layout::NOTES_DIR;
use bongos_work_model::store::{Task as WorkTask, WorkTree};
use bongos_work_model::{Artifact, ArtifactsFile, Extra, HistoryEntry, Visibility};
use gpui::{App, AppContext as _, Entity, Task};

use super::disk::{canvas_key, outline_key};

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

/// The visibility the diagram `slug` of `task` has: its canvas's manifest entries, resolved as the
/// artifact list resolves them ([`manifest_visibility`]: any spelling of the path counts and one
/// human-only entry hides it), else the task's default for new files.
pub fn diagram_visibility(task: &WorkTask, slug: &str) -> Visibility {
    manifest_visibility(
        task.artifacts.as_ref(),
        &canvas_key(slug),
        task_default(task),
    )
}

/// Whether the note `note` of the diagram `slug` is shared outside the machine (with an agent, on a
/// published page): a Markdown file under `notes/<slug>/` written as its manifest key
/// ([`crate::notes::agent_note_path`]) that `manifest` resolves as shared the way the artifact list
/// does ([`manifest_visibility`]: every spelling of the path counts and one human-only entry hides
/// the note; a note it does not list takes `default`). Whether the diagram itself is shared is the
/// caller's to check.
pub(crate) fn shared_note(
    slug: &str,
    manifest: Option<&ArtifactsFile>,
    default: Visibility,
    note: &str,
) -> bool {
    crate::notes::agent_note_path(slug, note)
        && manifest_visibility(manifest, note, default) == Visibility::Shared
}

/// The visibility a new file of `task` gets: human-only when its `task.toml` never parsed.
pub fn task_default(task: &WorkTask) -> Visibility {
    task.file
        .as_ref()
        .map_or(Visibility::HumanOnly, |file| file.default_visibility)
}

/// Whether the manifest key `key` is a draft the diagram workflow wrote for the diagram `slug`
/// (`diagram-draft-<slug>.json` or `diagram-draft-<slug>-<n>.json` in the task's directory). A
/// name that is also the draft of another diagram of the task (`flow-2` for `flow`) is not.
fn is_draft_of(task: &WorkTask, key: &str, slug: &str) -> bool {
    let Some(stem) = key.strip_suffix(".json") else {
        return false;
    };
    if crate::generate::draft_number(stem, &format!("diagram-draft-{slug}")).is_none() {
        return false;
    }
    let owner = stem.strip_prefix("diagram-draft-").unwrap_or(slug);
    owner == slug || !task.files.contains_key(Path::new(&canvas_key(owner)))
}

/// The manifest key of the default export of the diagram `slug` in the format with `extension`.
pub fn export_key(slug: &str, extension: &str) -> String {
    format!("exports/{slug}.{extension}")
}

/// The manifest key of the folder that holds the files of a publish job of the diagram `slug`
/// (`exports/.publish/<slug>`), without a trailing `/`.
pub fn publish_dir_key(slug: &str) -> String {
    format!("exports/.publish/{slug}")
}

/// The manifest keys of the diagram `slug` of `task`: its canvas, its outline, its default exports
/// (SVG, PNG and HTML), its publish job folder and the files in it, the files under its notes
/// folder, its drafts and the notes `box_notes` its boxes name, each once. Paths that can never be
/// artifacts are left out.
pub fn diagram_keys(task: &WorkTask, slug: &str, box_notes: &[String]) -> Vec<String> {
    let prefix = notes_prefix(slug);
    let publish_dir = publish_dir_key(slug);
    let publish_prefix = format!("{publish_dir}/");
    let mut keys = vec![
        canvas_key(slug),
        outline_key(slug),
        export_key(slug, "svg"),
        export_key(slug, "png"),
        export_key(slug, "html"),
        publish_dir,
    ];
    keys.extend(
        task.files
            .keys()
            .filter_map(|path| artifact_key(path))
            .filter(|key| {
                key.starts_with(&prefix)
                    || key.starts_with(&publish_prefix)
                    || is_draft_of(task, key, slug)
            }),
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
/// in its `artifacts.toml`, in one change, keeping descriptions. Entries are matched by their
/// normalized path, so `./diagrams/x.canvas` is the entry of `diagrams/x.canvas`: the first is kept
/// under the key and the other spellings are dropped. An entry is added for a key the manifest does
/// not list, whether or not its file is on disk yet.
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
        let normalized = normalize(key);
        manifest.artifacts.retain_mut(|entry| {
            if normalize(&entry.path) != normalized {
                return true;
            }
            if seen {
                return false;
            }
            seen = true;
            entry.path = key.clone();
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
/// Resolves with the visibility the toggle chose once its change is written or, in a new-format
/// project, waits to land (see [`WorkStore::write`]); a change that waits to land is not written
/// yet and may still be turned down when it lands.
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

/// The command that keeps a copy of a diagram as private as its original: the copy `to` of the
/// diagram `from` of the task `task_id` is human-only when `from` is, and each note of the copy
/// whose original (one of `source_notes`, the notes the boxes of `from` name) is human-only is
/// human-only too, in one write. `None` when the task is not loaded or nothing is to be hidden: a
/// shared original gives a copy the task's default, as any new file gets.
pub fn inherit_human_only(
    work: &Entity<WorkStore>,
    ctx: WorkContext,
    task_id: &str,
    from: &str,
    to: &str,
    source_notes: &[String],
    cx: &mut App,
) -> Option<Task<Result<(), WriteError>>> {
    let tree = work.read(cx).snapshot()?;
    let task = tree.task_by_id(task_id)?;
    let keys = copied_hidden_keys(task, from, to, source_notes);
    if keys.is_empty() {
        return None;
    }
    let id = task_id.to_string();
    let write = work.update(cx, |work, cx| {
        work.write(
            ctx,
            move |tree, ctx| set_visibility(tree, ctx, &id, &keys, Visibility::HumanOnly),
            cx,
        )
    });
    Some(cx.background_spawn(async move { write.await.map(|_| ()) }))
}

/// The manifest keys of the copy `to` of the diagram `from` that must be human-only.
fn copied_hidden_keys(
    task: &WorkTask,
    from: &str,
    to: &str,
    source_notes: &[String],
) -> Vec<String> {
    let mut keys = Vec::new();
    if diagram_visibility(task, from) == Visibility::HumanOnly {
        keys.push(canvas_key(to));
        keys.push(outline_key(to));
    }
    let (old_prefix, new_prefix) = (notes_prefix(from), notes_prefix(to));
    let default = task_default(task);
    for note in source_notes {
        let Some(rest) = note.strip_prefix(&old_prefix) else {
            continue;
        };
        if manifest_visibility(task.artifacts.as_ref(), note, default) == Visibility::HumanOnly {
            keys.push(format!("{new_prefix}{rest}"));
        }
    }
    keys
}

/// Gives the draft file `name` (`diagram-draft-<slug>[-<n>].json`) of the diagram `slug` of the
/// task `task_id` a human-only entry when the diagram is human-only, so a regenerated diagram's
/// draft is never shared; the entry may be written before the file exists. `None` when the diagram
/// is shared or the task is not loaded: nothing is written. The diagram's visibility is checked
/// again on the writer's turn, so a toggle queued before this write is not undone: when the diagram
/// is shared by then, nothing is written and the task resolves `Ok`. An entry that only waits to
/// land resolves with an error, as the entry is not applied yet. The diagram's visibility is the
/// one a published page follows ([`crate::publish::snapshot::ShareRules`]), so a diagram whose
/// manifest cannot be read counts as human-only; its task refuses writes, so the task resolves
/// with that refusal and the caller writes nothing.
pub fn hide_draft(
    work: &Entity<WorkStore>,
    ctx: WorkContext,
    task_id: &str,
    slug: &str,
    name: &str,
    cx: &mut App,
) -> Option<Task<Result<(), WriteError>>> {
    let tree = work.read(cx).snapshot()?;
    let task = tree.task_by_id(task_id)?;
    if shared_visibility(task, slug) != Visibility::HumanOnly {
        return None;
    }
    let (id, slug, key) = (task_id.to_string(), slug.to_string(), name.to_string());
    let write = work.update(cx, |work, cx| {
        work.write_outcome(
            ctx,
            move |tree, ctx| {
                let task = tree
                    .task_by_id(&id)
                    .ok_or_else(|| format!("no task {id} is loaded"))?;
                if shared_visibility(task, &slug) != Visibility::HumanOnly {
                    return Err(DIAGRAM_SHARED.to_string());
                }
                set_visibility(
                    tree,
                    ctx,
                    &id,
                    std::slice::from_ref(&key),
                    Visibility::HumanOnly,
                )
            },
            cx,
        )
    });
    Some(cx.background_spawn(async move {
        match write.await {
            Err(WriteError::Refused(reason)) if reason == DIAGRAM_SHARED => Ok(()),
            // The entry only waits to land: the file would be written before it applies.
            Ok(WriteOutcome::Landing { .. }) => Err(WriteError::Failed(
                "the human-only entry is not applied yet".to_string(),
            )),
            other => other.map(|_| ()),
        }
    }))
}

/// The visibility of the diagram `slug` of `task` under the rules a published page and the
/// writers of its files follow: human-only when its `artifacts.toml` has an error badge or never
/// parsed, or when its `task.toml` has an error badge and the manifest does not list the canvas.
fn shared_visibility(task: &WorkTask, slug: &str) -> Visibility {
    crate::publish::snapshot::ShareRules::of_task(task, slug).diagram_visibility()
}

/// The refusal the first request of [`write_box_note`] answers when the diagram is shared: there
/// is no entry to write, and the files request queued right behind it writes the note.
const DIAGRAM_SHARED: &str = "the diagram is shared";

/// Writes `text` as the note of the box `box_id` of the diagram `slug` of the task `task_id`
/// (in `task_dir`), unless the note is there already. Resolves with the note's key, the path its
/// box names. The note is written as [`write_new_note`] writes one.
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
    let write = write_new_note(
        work,
        ctx,
        task_id,
        slug,
        &key,
        move || write_note_file(&path, &text),
        cx,
    );
    cx.background_spawn(async move {
        write.await?;
        Ok(key)
    })
}

/// Runs `op`, the write of the new note `key` of the diagram `slug` of the task `task_id`, on the
/// work store's writer, after the note's human-only manifest entry when the diagram is human-only.
/// Resolves with what `op` returned.
///
/// Two requests are queued on the work store's writer back to back, in one update, so no other
/// request (a queued toggle, say) runs between them. The first decides from the tree as it is on
/// the writer's turn: for a human-only diagram it writes the note's human-only manifest entry and
/// then runs `op`, so the file is never shared for a moment, and `op` does not run when that
/// entry is refused or waits to land. For a shared diagram it writes nothing and the second, a
/// files-only request ([`WorkStore::write_files`]), runs `op`: no command runs, so no
/// definition writer is needed and no history entry is recorded, and it is refused only as any
/// file write to the task is. `op` runs once at most. The only window left is an edit of
/// `artifacts.toml` by another process between the two requests.
pub fn write_new_note<T: Send + 'static>(
    work: &Entity<WorkStore>,
    ctx: WorkContext,
    task_id: &str,
    slug: &str,
    key: &str,
    op: impl Fn() -> Result<T, WriteError> + Send + Sync + 'static,
    cx: &mut App,
) -> Task<Result<T, WriteError>> {
    // Set by the first request's last run when the diagram is shared; the second reads it.
    let shared = Arc::new(AtomicBool::new(false));
    let files_ctx = WorkContext::new(ctx.by.clone(), ctx.at);
    let op = Arc::new(op);
    let hidden_op = {
        let op = op.clone();
        move || op()
    };
    let shared_op = {
        let shared = shared.clone();
        move || {
            if shared.load(Ordering::SeqCst) {
                op().map(Some)
            } else {
                Ok(None)
            }
        }
    };
    let (id, slug, entry) = (task_id.to_string(), slug.to_string(), key.to_string());
    let (hidden, files) = work.update(cx, |work, cx| {
        let hidden = work.write_with_files(
            ctx,
            move |tree, ctx| {
                let task = tree
                    .task_by_id(&id)
                    .ok_or_else(|| format!("no task {id} is loaded"))?;
                let visibility = diagram_visibility(task, &slug);
                shared.store(visibility == Visibility::Shared, Ordering::SeqCst);
                match visibility {
                    Visibility::HumanOnly => set_visibility(
                        tree,
                        ctx,
                        &id,
                        std::slice::from_ref(&entry),
                        Visibility::HumanOnly,
                    ),
                    Visibility::Shared => Err(DIAGRAM_SHARED.to_string()),
                }
            },
            hidden_op,
            cx,
        );
        let files = work.write_files(files_ctx, task_id, shared_op, cx);
        (hidden, files)
    });
    cx.background_spawn(async move {
        let hidden = hidden.await;
        let files = files.await;
        let written = match hidden {
            Err(WriteError::Refused(reason)) if reason == DIAGRAM_SHARED => files?,
            Err(error) => return Err(error),
            Ok((_, written)) => written,
        };
        written.ok_or_else(|| WriteError::Failed("the note was not written".to_string()))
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

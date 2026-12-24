//! `notes: copy to other project` and `notes: move to other project` with a scratch note as the
//! source: the note of the active tab, or of the current row of `scratch: list` when the list is
//! the active item. The project and the name are asked by the same sessions as for a project
//! note (the note's name is the hint, a taken name is refused).
//!
//! Once the name is answered, every editor of the note is made read-only and its pending edits
//! are written, then its file is read: that text is written as a new project note with the
//! note's modified date as its modified time, read back and checked against the text's digest.
//! A copy ends there and the scratch note stays in `scratch: list`. A move then deletes the
//! scratch note, only if its file still has the text copied and nothing typed waits to be
//! saved; the copy is made first and the note removed last, so a crash leaves two notes, never
//! none. After a move, the project note takes the tabs the scratch note had in this window, at
//! the same index with the same cursor.
//!
//! A note that was never written, or holds only whitespace, is refused with
//! [`EMPTY_NOTE_MESSAGE`]. A failed write or check removes the copy and keeps the scratch note.
//! An edit that lands after the copy, or a failed deletion, keeps both notes and the echo area
//! says so; a failed deletion opens the note's tabs again where they were.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::SystemTime;

use anyhow::Result;
use bongos_save_flow_model::{Destination, Flow, Purpose, Setup};
use bongos_scratch::{NoteId, NoteView, SavedNote, ScratchListView, ScratchNotes, note_tab};
use editor::{Editor, MultiBufferOffset};
use gpui::{
    App, AppContext as _, AsyncApp, AsyncWindowContext, Context, Entity, WeakEntity, Window,
};
use language::Buffer;
use workspace::{MinibufferMessageKind, Workspace};

use crate::project_note_move::{
    COPYING_MESSAGE, MOVING_MESSAGE, NO_NOTE_MESSAGE, NoteOps, TargetProject, copied_message,
    make_target, moved_message, not_done_message, project_kept_message, project_label,
    refuse_taken, target_of,
};
use crate::{
    ALREADY_SAVING_MESSAGE, Chain, EditorLock, Hooks, MoveSource, Place, SaveGuard, Written,
    ask_where, echo, lock_editors, not_opened_message, open_written, project_entry, project_names,
    project_scopes, put_in_place, take_hooks,
};

/// What the echo area says when the scratch note has no text to copy or move.
pub const EMPTY_NOTE_MESSAGE: &str = "Note is empty";

/// What the echo area says when the scratch note was copied for a move, but changed after the
/// copy (an edit landed), so it was not removed.
pub fn kept_after_edit_message(note: &str, project: &str, name: &str) -> String {
    format!(
        "Copied {note} to {project} as {name}, but the scratch note changed after the copy, so \
         both were kept"
    )
}

/// What the echo area says when the scratch note was copied for a move, but could not be
/// deleted.
pub fn not_deleted_message(note: &str, project: &str, name: &str) -> String {
    format!(
        "Copied {note} to {project} as {name}, but the scratch note could not be deleted, so \
         both were kept"
    )
}

/// A view of the note held from the scratch registry for the copy or move, so its buffer stays
/// the one every tab of it shows; given back when dropped.
struct HeldView {
    notes: Entity<ScratchNotes>,
    id: NoteId,
    cx: AsyncApp,
}

impl Drop for HeldView {
    fn drop(&mut self) {
        let (notes, id, cx) = (self.notes.clone(), self.id.clone(), self.cx.clone());
        self.cx
            .foreground_executor()
            .spawn(
                async move { cx.update(|cx| notes.update(cx, |notes, cx| notes.release(&id, cx))) },
            )
            .detach();
    }
}

/// The scratch note a copy or move starts from.
pub(crate) struct ScratchSource {
    pub(crate) purpose: Purpose,
    pub(crate) id: NoteId,
    /// The note's name, the hint of the name session.
    pub(crate) name: String,
    notes: Entity<ScratchNotes>,
    _held: HeldView,
}

/// A scratch note the active item shows: its id, and its editor when it is a note's tab.
pub(crate) struct ScratchFound {
    id: NoteId,
    editor: Option<Entity<Editor>>,
}

/// The scratch note of the active item: a note's tab, or the current row of `scratch: list`.
/// `None` when the active item is neither, so a project note is looked for; an error to show
/// when the list has no row.
pub(crate) fn find_source(
    workspace: &Workspace,
    cx: &App,
) -> Option<Result<ScratchFound, &'static str>> {
    ScratchNotes::global(cx)?;
    let item = workspace.active_item(cx)?;
    if let Some(view) = item.downcast::<NoteView>() {
        let view = view.read(cx);
        return Some(Ok(ScratchFound {
            id: view.id().clone(),
            editor: Some(view.editor().clone()),
        }));
    }
    let list = item.downcast::<ScratchListView>()?;
    let id = list.read(cx).current_id();
    Some(
        id.map(|id| ScratchFound { id, editor: None })
            .ok_or(NO_NOTE_MESSAGE),
    )
}

fn is_blank(buffer: &Entity<Buffer>, cx: &App) -> bool {
    buffer.read(cx).text().trim().is_empty()
}

/// `notes: copy to other project` and `notes: move to other project` on a scratch note.
pub(crate) fn run(
    purpose: Purpose,
    found: Result<ScratchFound, &'static str>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let found = match found {
        Ok(found) => found,
        Err(message) => {
            echo(window, cx, message, MinibufferMessageKind::Error);
            return;
        }
    };
    let Some(notes) = ScratchNotes::global(cx) else {
        return;
    };
    let shown = found
        .editor
        .as_ref()
        .and_then(|editor| editor.read(cx).buffer().read(cx).as_singleton());
    if shown.as_ref().is_some_and(|buffer| is_blank(buffer, cx)) {
        echo(window, cx, EMPTY_NOTE_MESSAGE, MinibufferMessageKind::Error);
        return;
    }
    let id = notes.read(cx).current_id(&found.id);
    let held = notes.read(cx).buffer(&id).or(shown);
    if held.is_some_and(|buffer| SaveGuard::in_progress(buffer.entity_id(), cx)) {
        echo(
            window,
            cx,
            ALREADY_SAVING_MESSAGE,
            MinibufferMessageKind::Error,
        );
        return;
    }
    let name = notes
        .read(cx)
        .note_name(&id)
        .map(|name| name.to_string())
        .unwrap_or_else(|| id.as_str().to_string());
    let opening = notes.update(cx, |notes, cx| notes.open_buffer(id.clone(), cx));
    let workspace = cx.entity().downgrade();
    window
        .spawn(cx, async move |cx| {
            let buffer = match opening.await {
                Ok(buffer) => buffer,
                Err(error) => {
                    cx.update(|window, cx| {
                        let message = not_done_message(purpose, &format!("{error:#}"));
                        echo(window, cx, &message, MinibufferMessageKind::Error);
                    })
                    .ok();
                    return;
                }
            };
            cx.update(|window, cx| {
                let held = HeldView {
                    notes: notes.clone(),
                    id: id.clone(),
                    cx: cx.to_async(),
                };
                if is_blank(&buffer, cx) {
                    echo(window, cx, EMPTY_NOTE_MESSAGE, MinibufferMessageKind::Error);
                    return;
                }
                if SaveGuard::in_progress(buffer.entity_id(), cx) {
                    echo(
                        window,
                        cx,
                        ALREADY_SAVING_MESSAGE,
                        MinibufferMessageKind::Error,
                    );
                    return;
                }
                // A row of the list has no tab: an editor of the note's buffer, shown nowhere,
                // stands for it in the chain.
                let editor = found.editor.unwrap_or_else(|| {
                    cx.new(|cx| Editor::for_buffer(buffer.clone(), None, window, cx))
                });
                let source = Rc::new(ScratchSource {
                    purpose,
                    id,
                    name,
                    notes,
                    _held: held,
                });
                start(workspace, editor, buffer, source, window, cx);
            })
            .ok();
        })
        .detach();
}

/// Reads the projects and the names their notes take (in the background), then opens the first
/// session, for `source`.
pub(crate) fn start(
    workspace: WeakEntity<Workspace>,
    editor: Entity<Editor>,
    buffer: Entity<Buffer>,
    source: Rc<ScratchSource>,
    window: &mut Window,
    cx: &mut App,
) {
    let projects = project_scopes(cx);
    let (used_project_names, project_slugs) = project_names(cx);
    window
        .spawn(cx, async move |cx| {
            let scopes = projects.clone();
            let entries = cx
                .background_spawn(async move { scopes.iter().map(project_entry).collect() })
                .await;
            let setup = Setup {
                purpose: source.purpose,
                projects: entries,
                scratch_notes: Vec::new(),
                used_project_names,
                source_project: None,
                source_name: Some(source.name.clone()),
                buffer_name: None,
            };
            let chain = Chain {
                flow: Flow::new(setup),
                workspace,
                editor,
                buffer,
                buffer_name: source.name.clone(),
                reply: None,
                projects: Arc::new(projects),
                project_slugs: Arc::new(project_slugs),
                source: Some(MoveSource::Scratch(source)),
            };
            cx.update(|window, cx| ask_where(chain, window, cx)).ok();
        })
        .detach();
}

/// The tabs of the note in the panes of `workspace`, one per pane, with their cursors.
fn note_places(workspace: &Entity<Workspace>, source: &ScratchSource, cx: &mut App) -> Vec<Place> {
    let id = source.notes.read(cx).current_id(&source.id);
    let panes = workspace.read(cx).panes().to_vec();
    panes
        .into_iter()
        .filter_map(|pane| {
            let view = note_tab(&pane, &id, cx)?;
            let index = pane.read(cx).index_for_item(&view);
            let editor = view.read(cx).editor().clone();
            let cursor = editor.update(cx, |editor, cx| {
                let snapshot = editor.display_snapshot(cx);
                editor
                    .selections
                    .newest::<MultiBufferOffset>(&snapshot)
                    .head()
            });
            Some(Place {
                pane,
                index,
                cursor,
            })
        })
        .collect()
}

/// The copy or move once the chain answered `destination`.
pub(crate) fn confirmed(
    chain: Chain,
    source: Rc<ScratchSource>,
    destination: Destination,
    window: &mut Window,
    cx: &mut App,
) {
    let purpose = source.purpose;
    let Some((target, name)) = target_of(&chain, purpose, destination, window, cx) else {
        return;
    };
    let Some(workspace) = chain.workspace.upgrade() else {
        return;
    };
    let buffer = chain.buffer.clone();
    let Some(guard) = SaveGuard::begin(buffer.entity_id(), cx) else {
        echo(
            window,
            cx,
            ALREADY_SAVING_MESSAGE,
            MinibufferMessageKind::Error,
        );
        return;
    };
    // Nothing typed from here on could reach the copy, so the note takes none until it is done.
    let locked = EditorLock::new(lock_editors(&buffer, &chain.editor, &workspace, cx), cx);
    let progress = match purpose {
        Purpose::Move => MOVING_MESSAGE,
        _ => COPYING_MESSAGE,
    };
    echo(window, cx, progress, MinibufferMessageKind::Message);
    let hooks = take_hooks(cx);
    let places = note_places(&workspace, &source, cx);
    window
        .spawn(cx, async move |cx| {
            let _guard = guard;
            let done = run_copy(
                &workspace, &source, target, &name, places, hooks, locked, cx,
            )
            .await;
            if let Err((locked, message)) = done {
                cx.update(|window, cx| {
                    locked.unlock(cx);
                    echo(window, cx, &message, MinibufferMessageKind::Error);
                })
                .ok();
            }
        })
        .detach();
}

/// Writes `saved`'s text as the new project note `<dst_dir>/notes/<name>.md` through `ops`, with
/// the note's modified date as its modified time, reads it back and checks it against the
/// note's digest; a copy that differs is removed. A taken name is refused with `AlreadyExists`
/// before anything is written. Runs on a background task.
pub(crate) fn copy_text(
    ops: &NoteOps,
    dst_dir: &Path,
    name: &str,
    saved: &SavedNote,
) -> io::Result<PathBuf> {
    refuse_taken(dst_dir, name)?;
    let mtime = SystemTime::from(saved.modified);
    let path = (ops.create)(dst_dir, name, &saved.text, Some(mtime))?;
    let verified = (ops.readback)(&path).and_then(|bytes| {
        let digest = bongos_scratch_model::Fingerprint::of(&bytes, saved.modified).digest;
        if digest == saved.fingerprint.digest {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("the copy {} differs from its source", path.display()),
            ))
        }
    });
    if let Err(error) = verified {
        if let Err(removing) = fs::remove_file(&path) {
            log::warn!(
                "save flow: removing the copy {} that differs failed: {removing}",
                path.display()
            );
        }
        return Err(error);
    }
    Ok(path)
}

/// Writes the note's pending edits and reads it, makes the quick project when one was asked,
/// writes and checks the copy, then for a move removes the scratch note and lets its tabs
/// follow. A failure before the copy is done gives the lock back with the message to show.
#[allow(clippy::too_many_arguments)]
async fn run_copy(
    workspace: &Entity<Workspace>,
    source: &ScratchSource,
    target: TargetProject,
    name: &str,
    places: Vec<Place>,
    hooks: Hooks,
    locked: EditorLock,
    cx: &mut AsyncWindowContext,
) -> Result<(), (EditorLock, String)> {
    let purpose = source.purpose;
    let fail = |reason: String| not_done_message(purpose, &reason);
    let reading = cx.update(|_, cx| {
        source
            .notes
            .update(cx, |notes, cx| notes.flush_and_read(&source.id, cx))
    });
    let saved = match reading {
        Ok(reading) => reading.await,
        Err(error) => return Err((locked, fail(format!("{error:#}")))),
    };
    let saved = match saved {
        Ok(Some(saved)) if !saved.text.trim().is_empty() => saved,
        Ok(_) => return Err((locked, EMPTY_NOTE_MESSAGE.to_string())),
        Err(reason) => return Err((locked, fail(reason.to_string()))),
    };

    let (target, made_project) = match make_target(workspace, target, &hooks, cx).await {
        Ok(made) => made,
        Err(message) => return Err((locked, message)),
    };
    let ops = hooks.note_ops.clone();
    let dst_dir = target
        .directory
        .parent()
        .unwrap_or(&target.directory)
        .to_path_buf();
    let (copied, target_name) = (saved.clone(), name.to_string());
    let written = cx
        .background_spawn(async move { copy_text(&ops, &dst_dir, &target_name, &copied) })
        .await;
    let path = match written {
        Ok(path) => path,
        Err(error) => {
            let reason = error.to_string();
            let message = match &made_project {
                Some(title) => project_kept_message(purpose, title, &reason),
                None => fail(reason),
            };
            return Err((locked, message));
        }
    };
    let label = project_label(&target);
    if let Some(gate) = hooks.gate {
        gate.await.ok();
    }
    if purpose != Purpose::Move {
        cx.update(|window, cx| {
            locked.unlock(cx);
            let message = copied_message(&source.name, &label, name);
            echo(window, cx, &message, MinibufferMessageKind::Message);
        })
        .ok();
        return Ok(());
    }

    // The copy is on disk and checked: only now is the scratch note removed, and only when it
    // still holds the text that was copied.
    let deleting = cx.update(|_, cx| {
        source.notes.update(cx, |notes, cx| {
            notes.delete_if_unchanged(source.id.clone(), saved.fingerprint.clone(), cx)
        })
    });
    let started = match deleting {
        Ok(deleting) => deleting.await,
        Err(_) => false,
    };
    if !started {
        cx.update(|window, cx| {
            locked.unlock(cx);
            let message = kept_after_edit_message(&source.name, &label, name);
            echo(window, cx, &message, MinibufferMessageKind::Error);
        })
        .ok();
        return Ok(());
    }
    let checking = cx.update(|_, cx| {
        source
            .notes
            .update(cx, |notes, cx| notes.note_fingerprint(&source.id, cx))
    });
    let still_there = match checking {
        Ok(checking) => checking.await.is_some(),
        Err(_) => false,
    };
    if still_there {
        // The deletion failed after it closed the note's tabs (the store cleared its mark, so
        // the note can be opened and edited again): they open again where they were.
        reopen_note(workspace, source, &places, cx).await;
        cx.update(|window, cx| {
            locked.unlock(cx);
            let message = not_deleted_message(&source.name, &label, name);
            echo(window, cx, &message, MinibufferMessageKind::Error);
        })
        .ok();
        return Ok(());
    }

    // The deletion closed the note's tabs: the project note takes their places.
    let opened = open_in_places(workspace, &path, &places, cx).await;
    locked.keep();
    cx.update(|window, cx| {
        let (message, kind) = match opened {
            Ok(()) => (
                moved_message(&source.name, &label, name),
                MinibufferMessageKind::Message,
            ),
            Err(error) => (
                not_opened_message(name, &format!("{error:#}")),
                MinibufferMessageKind::Error,
            ),
        };
        echo(window, cx, &message, kind);
    })
    .ok();
    Ok(())
}

/// Opens the project note at `path` in each of `places`, at its index with its cursor. Every
/// place is tried; the first failure is returned.
async fn open_in_places(
    workspace: &Entity<Workspace>,
    path: &Path,
    places: &[Place],
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let weak = workspace.downgrade();
    let mut failed = None;
    for place in places {
        let written = Written::Project(path.to_path_buf());
        match open_written(&weak, &place.pane, written, cx).await {
            Ok(item) => {
                cx.update(|window, cx| put_in_place(&*item, place, window, cx))
                    .ok();
            }
            Err(error) => {
                failed.get_or_insert(error);
            }
        }
    }
    failed.map_or(Ok(()), Err)
}

/// Opens the scratch note again in each of `places`, at its index with its cursor.
async fn reopen_note(
    workspace: &Entity<Workspace>,
    source: &ScratchSource,
    places: &[Place],
    cx: &mut AsyncWindowContext,
) {
    for place in places {
        let id = source.id.clone();
        let opening = workspace.update_in(cx, |workspace, window, cx| {
            bongos_scratch::open_note(workspace, place.pane.clone(), id, window, cx)
        });
        let opened = match opening {
            Ok(opening) => opening.await,
            Err(error) => Err(error),
        };
        match opened {
            Ok(view) => {
                cx.update(|window, cx| put_in_place(&view, place, window, cx))
                    .ok();
            }
            Err(error) => log::warn!("save flow: reopening the scratch note failed: {error:#}"),
        }
    }
}

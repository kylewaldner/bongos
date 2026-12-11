//! New freeform, duplicate diagram and convert to review.
//!
//! `diagram: new freeform` asks for a title, makes a slug from it and writes an empty freeform
//! canvas under the current task, then opens it. `diagram: duplicate diagram` copies the open
//! diagram and its box notes to a new slug. `diagram: convert to review` turns the open freeform
//! diagram into a review one, once a box has a code binding.
//!
//! A new file is never written over another: slugs are chosen by listing the `diagrams` directory
//! and every file goes through [`write_new`], which fails with `AlreadyExists` instead of replacing
//! a file. When a file turns up between the listing and the write (an agent made one, or a second
//! `new freeform` ran), the next suffix is tried. Nothing is locked and no marker is left.

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};

use bongos_diagram_model::{Diagram, DiagramKind, Direction, parse, render};
use bongos_work::WorkStore;
use bongos_work_model::commands::Context as WorkContext;
use bongos_work_model::layout::NOTES_DIR;
use gpui::{AnyElement, App, AppContext as _, Context, Div, Window};
use settings::{DiagramDirection, Settings as _};
use workspace::Workspace;

use crate::DiagramSettings;
use crate::actions::{DuplicateDiagram, NO_DIAGRAM_MESSAGE, NewFreeform, show_toast};
use crate::freeform::commit;
use crate::notes::note_file;
use crate::open::{self, Listed, NO_TASK_MESSAGE};
use crate::store::DiagramStore;
use crate::store::artifacts::DIAGRAM_AUTHOR;
use crate::store::disk;
use crate::store::edit::DiagramEdit;
use crate::view::DiagramView;
use crate::write_new::write_new;

/// The toast of `diagram: convert to review` when no box has a code binding.
pub const BIND_A_BOX_FIRST: &str = "Bind a box first";

/// The toast of `diagram: convert to review` on a diagram that is not freeform.
pub const NOT_FREEFORM: &str = "Only a freeform diagram can be converted";

/// The slug of a title with no letters or digits.
const FALLBACK_SLUG: &str = "freeform";

/// The longest slug made from a title, before a suffix.
const SLUG_LIMIT: usize = 60;

/// How many suffixes are tried before giving up: a directory this full is not a race.
const MAX_ATTEMPTS: usize = 100;

/// What every freeform tab keeps for this part.
#[derive(Default)]
pub struct State;

/// Registers this part at start-up.
pub fn register(_cx: &mut App) {}

/// Adds this part's actions and listeners to the root `div` of a freeform tab. The three actions of
/// this part are the workspace's ([`handle`]), so there is nothing to add.
pub fn bind(root: Div, _cx: &Context<DiagramView>) -> Div {
    root
}

/// What this part adds to the paint of a freeform tab.
pub fn overlay(_view: &DiagramView, _cx: &Context<DiagramView>) -> Option<AnyElement> {
    None
}

/// Runs the workspace's action `action` when it is one of this part's. True when it was.
pub fn handle(
    workspace: &mut Workspace,
    action: &dyn Any,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> bool {
    if action.is::<NewFreeform>() {
        new_freeform(workspace, window, cx);
    } else if action.is::<DuplicateDiagram>() {
        duplicate(workspace, window, cx);
    } else if action.is::<crate::actions::ConvertToReview>() {
        convert_to_review(workspace, cx);
    } else {
        return false;
    }
    true
}

/// The slug of `title`: lowercase letters and digits, runs of anything else as one `-`, no `-` at
/// either end. A title with neither letter nor digit gives `freeform`.
pub fn slugify(title: &str) -> String {
    let mut slug = String::new();
    let mut pending_dash = false;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            if std::mem::take(&mut pending_dash) && !slug.is_empty() {
                slug.push('-');
            }
            slug.push(ch.to_ascii_lowercase());
        } else {
            pending_dash = true;
        }
    }
    slug.truncate(SLUG_LIMIT);
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        FALLBACK_SLUG.to_string()
    } else {
        slug
    }
}

/// The slugs of the diagrams in the task `task_dir`, by listing its `diagrams` directory. A task
/// without one has none.
fn taken_slugs(task_dir: &Path) -> io::Result<HashSet<String>> {
    let entries = match std::fs::read_dir(disk::diagrams_dir(task_dir)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(HashSet::new()),
        Err(error) => return Err(error),
    };
    let mut taken = HashSet::new();
    for entry in entries {
        if let Some(slug) = entry?.file_name().to_str().and_then(disk::slug_of) {
            taken.insert(slug.to_string());
        }
    }
    Ok(taken)
}

/// `base`, then `base-2`, `base-3`, ... : the first not in `taken`.
fn first_free(base: &str, taken: &HashSet<String>) -> String {
    (1..)
        .map(|n| {
            if n == 1 {
                base.to_string()
            } else {
                format!("{base}-{n}")
            }
        })
        .find(|candidate| !taken.contains(candidate))
        .expect("the counter is unbounded")
}

/// Writes a new canvas into the task `task_dir` under the first free slug made from `base`, and
/// returns the slug.
///
/// The slug is chosen by listing. `prepare` gets it and returns the bytes of the canvas; it may
/// write what the canvas needs first (the notes of a copy), and fails with `AlreadyExists` when
/// one of those is taken, which also takes the next suffix. `after_listing` runs between the
/// choice and the write, the seam a test uses to make a file appear there. The canvas goes through
/// [`write_new`], so an `AlreadyExists` there (a file that appeared after the listing) also takes
/// the next suffix and the file already there is left as it is. Any other error is returned and
/// nothing is opened by the caller. The `diagrams` directory is made on the first write.
pub fn create_numbered(
    task_dir: &Path,
    base: &str,
    after_listing: &mut dyn FnMut(&str),
    prepare: &mut dyn FnMut(&str) -> io::Result<Vec<u8>>,
) -> io::Result<String> {
    let mut taken = taken_slugs(task_dir)?;
    for _ in 0..MAX_ATTEMPTS {
        let slug = first_free(base, &taken);
        let bytes = match prepare(&slug) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                taken.insert(slug);
                continue;
            }
            Err(error) => return Err(error),
        };
        after_listing(&slug);
        std::fs::create_dir_all(disk::diagrams_dir(task_dir))?;
        // When the canvas loses the race here, the notes `prepare` copied stay as strays in the
        // folder of the lost slug; nothing is deleted.
        match write_new(&disk::canvas_path(task_dir, &slug), &bytes) {
            Ok(()) => return Ok(slug),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                // Whoever made it is not ours to touch; list again so every other new file is seen.
                taken = taken_slugs(task_dir)?;
                taken.insert(slug);
            }
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free name for the diagram",
    ))
}

/// The canvas of a new, empty freeform diagram titled `title`.
pub fn new_canvas(title: &str, direction: DiagramDirection) -> String {
    let direction = match direction {
        DiagramDirection::Right => Direction::Right,
        DiagramDirection::Down => Direction::Down,
    };
    render(&Diagram::new_freeform(title, direction))
}

/// Writes a new empty freeform diagram titled `title` under the free slug of the title.
pub fn write_new_freeform(
    task_dir: &Path,
    title: &str,
    direction: DiagramDirection,
    after_listing: &mut dyn FnMut(&str),
) -> io::Result<String> {
    let canvas = new_canvas(title, direction);
    create_numbered(task_dir, &slugify(title), after_listing, &mut |_| {
        Ok(canvas.clone().into_bytes())
    })
}

/// Copies the diagram `slug` of the task `task_dir` and the notes of its boxes to a new slug and
/// returns the slug.
///
/// The notes under `notes/<slug>/` are copied to `notes/<new>/` first, each through [`write_new`],
/// and the canvas last, naming the copies. A crash in between leaves stray notes at most, never a
/// canvas whose notes are missing. A note that is not under the folder of the diagram is shared,
/// not copied, and the copy keeps naming it. The copy forgets where the diagram was published: its
/// canvas is written once, without the record, so it never names the original's page.
pub fn copy_diagram(task_dir: &Path, slug: &str) -> io::Result<String> {
    copy_diagram_hiding(task_dir, slug, &mut |_| Ok(()))
}

/// The notes a copy of the diagram `slug` copies: those the canvas on disk names under
/// `notes/<slug>/` whose file exists. They are what a copy must hide when their originals are
/// human-only, whatever the open view shows.
pub fn copied_notes(task_dir: &Path, slug: &str) -> io::Result<Vec<String>> {
    let text = std::fs::read_to_string(disk::canvas_path(task_dir, slug))?;
    let source = parse(slug, &text).map_err(io::Error::other)?;
    let prefix = format!("{NOTES_DIR}/{slug}/");
    let mut notes: Vec<String> = Vec::new();
    for note in crate::store::artifacts::box_notes(&source) {
        let exists = note_file(task_dir, &note).is_some_and(|file| file.is_file());
        if note.starts_with(&prefix) && exists && !notes.contains(&note) {
            notes.push(note);
        }
    }
    Ok(notes)
}

/// The slug [`copy_diagram`] would give the copy of `slug` now.
pub fn preview_copy_slug(task_dir: &Path, slug: &str) -> io::Result<String> {
    Ok(first_free(&format!("{slug}-copy"), &taken_slugs(task_dir)?))
}

/// [`copy_diagram`] that calls `hide` with the slug of the copy before anything of that copy is
/// written, so the manifest can hide the copies of what is human-only before any file exists. An
/// error of `hide` stops the copy before it writes. A slug that is then taken is hidden for
/// nothing: `hide` runs again for the next one.
pub fn copy_diagram_hiding(
    task_dir: &Path,
    slug: &str,
    hide: &mut dyn FnMut(&str) -> io::Result<()>,
) -> io::Result<String> {
    let text = std::fs::read_to_string(disk::canvas_path(task_dir, slug))?;
    let source = parse(slug, &text).map_err(io::Error::other)?;
    let old_prefix = format!("{NOTES_DIR}/{slug}/");
    create_numbered(
        task_dir,
        &format!("{slug}-copy"),
        &mut |_| {},
        &mut |new_slug| {
            hide(new_slug)?;
            let new_prefix = format!("{NOTES_DIR}/{new_slug}/");
            let mut copy = source.clone();
            if let Some(meta) = copy.bongos.as_mut() {
                meta.title = meta.title.as_ref().map(|title| format!("{title} copy"));
                meta.published = None;
            }
            // Each source note is copied once per attempt; boxes sharing a note share the copy.
            let mut copied: HashMap<String, String> = HashMap::new();
            for node in &mut copy.nodes {
                let Some(note) = node.bongos.as_mut().and_then(|meta| meta.note.as_mut()) else {
                    continue;
                };
                let Some(rest) = note.strip_prefix(&old_prefix) else {
                    continue;
                };
                if let Some(target) = copied.get(note.as_str()) {
                    *note = target.clone();
                    continue;
                }
                let target = format!("{new_prefix}{rest}");
                copy_note(task_dir, note, &target)?;
                copied.insert(note.clone(), target.clone());
                *note = target;
            }
            Ok(render(&copy).into_bytes())
        },
    )
}

/// Copies the note `from` to `to` (both relative to the task) without replacing a file. A note
/// that does not exist is not copied.
fn copy_note(task_dir: &Path, from: &str, to: &str) -> io::Result<()> {
    let (Some(from), Some(to)) = (note_file(task_dir, from), note_file(task_dir, to)) else {
        return Ok(());
    };
    let bytes = match std::fs::read(&from) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if let Some(folder) = to.parent() {
        std::fs::create_dir_all(folder)?;
    }
    write_new(&to, &bytes)
}

/// `diagram: new freeform`: asks for a title, writes the diagram and opens it.
pub fn new_freeform(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some((task_id, task_dir)) = open::current_task(cx) else {
        show_toast(workspace, NO_TASK_MESSAGE.to_string(), cx);
        return;
    };
    bongos_work::ask(
        workspace,
        "Freeform diagram title",
        "",
        false,
        Box::new(move |title, _workspace, window, cx| {
            create(task_id, task_dir, title, window, cx);
        }),
        window,
        cx,
    );
}

/// Writes the new freeform diagram `title` of the task and opens it; a toast says why not.
pub(crate) fn create(
    task_id: String,
    task_dir: PathBuf,
    title: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let direction = DiagramSettings::get_global(cx).direction;
    let dir = task_dir.clone();
    let write = cx
        .background_spawn(async move { write_new_freeform(&dir, &title, direction, &mut |_| {}) });
    finish(task_id, task_dir, write, "create", window, cx);
}

/// Waits for `write` of a new diagram of the task, then opens its tab or toasts the failure.
fn finish(
    task_id: String,
    task_dir: PathBuf,
    write: gpui::Task<io::Result<String>>,
    what: &'static str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    cx.spawn_in(window, async move |workspace, cx| {
        let written = write.await;
        workspace
            .update_in(cx, |workspace, window, cx| match written {
                Ok(slug) => open_created(workspace, task_id, task_dir, slug, window, cx),
                Err(error) => show_toast(
                    workspace,
                    format!("Could not {what} the diagram: {error}"),
                    cx,
                ),
            })
            .ok();
    })
    .detach();
}

/// Opens the tab of the diagram `slug` just written.
fn open_created(
    workspace: &mut Workspace,
    task_id: String,
    task_dir: PathBuf,
    slug: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let fs = workspace.project().read(cx).fs().clone();
    let store = DiagramStore::install(fs, cx);
    store
        .update(cx, |store, cx| {
            store.open_task(&task_dir, cx);
            store.reload(&task_dir, cx)
        })
        .detach();
    let path = disk::canvas_path(&task_dir, &slug);
    let listed = Listed {
        task_id,
        task_dir,
        summary: disk::summarize(&slug, path, b"{}", None),
    };
    open::open_tab(workspace, &listed, window, cx);
}

/// `diagram: duplicate diagram`: copies the diagram open now and its notes, and opens the copy.
pub fn duplicate(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(view) = workspace.active_item_as::<DiagramView>(cx) else {
        show_toast(workspace, NO_DIAGRAM_MESSAGE.to_string(), cx);
        return;
    };
    let (row, task_dir) = view.read_with(cx, |view, _| (view.row(), view.task_dir().clone()));
    let dir = task_dir.clone();
    let source = row.slug.clone();
    let task_id = view.read(cx).row().task_id;
    // The copy is as private as the original: what the original hides is hidden for the copy's
    // slug, and that write is awaited, before the first file of the copy is written. The slug is
    // chosen here; the copy writes only under it and fails if it was taken meanwhile.
    let write = cx.spawn({
        let task_id = task_id.clone();
        async move |_, cx| {
            let chosen = preview_copy_slug(&dir, &row.slug)?;
            let source_notes = copied_notes(&dir, &row.slug)?;
            let hidden = cx.update(|cx| {
                let work = WorkStore::global(cx)?;
                crate::store::artifacts::inherit_human_only(
                    &work,
                    WorkContext::new(DIAGRAM_AUTHOR, bongos_work_model::now()),
                    &task_id,
                    &source,
                    &chosen,
                    &source_notes,
                    cx,
                )
            });
            if let Some(hidden) = hidden {
                hidden.await.map_err(|error| {
                    io::Error::other(format!("{chosen} is not hidden: {error}"))
                })?;
            }
            let (dir, slug) = (dir.clone(), row.slug.clone());
            cx.background_spawn(async move {
                copy_diagram_hiding(&dir, &slug, &mut |new_slug| {
                    if new_slug == chosen {
                        Ok(())
                    } else {
                        Err(io::Error::from(io::ErrorKind::AlreadyExists))
                    }
                })
            })
            .await
        }
    });
    finish(task_id, task_dir, write, "copy", window, cx);
}

/// `diagram: convert to review`: makes the freeform diagram open now a review diagram.
pub fn convert_to_review(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    let Some(view) = workspace.active_item_as::<DiagramView>(cx) else {
        show_toast(workspace, NO_DIAGRAM_MESSAGE.to_string(), cx);
        return;
    };
    if let Err(message) = view.update(cx, |view, cx| convert(view, cx)) {
        show_toast(workspace, message, cx);
    }
}

/// Whether a box of `diagram` has a code binding.
fn has_bound_box(diagram: &Diagram) -> bool {
    diagram
        .nodes
        .iter()
        .any(|node| node.bongos.as_ref().is_some_and(|meta| meta.code.is_some()))
}

/// Sets the kind of the diagram of `view` to `review` through the commit funnel. The tab follows
/// the file: it shows the diagram in review mode once the write is done. Refused, with the text to
/// show, when no box has a code binding or the diagram is not freeform. Unbound boxes stay.
pub(crate) fn convert(view: &mut DiagramView, cx: &mut Context<DiagramView>) -> Result<(), String> {
    let Some(diagram) = view.shown().cloned() else {
        return Err(NO_DIAGRAM_MESSAGE.to_string());
    };
    if !diagram.is_freeform() {
        return Err(NOT_FREEFORM.to_string());
    }
    if !has_bound_box(&diagram) {
        return Err(BIND_A_BOX_FIRST.to_string());
    }
    commit::commit(
        view,
        "convert to review",
        vec![DiagramEdit::SetDiagramKind {
            kind: Some(DiagramKind::Review),
        }],
        cx,
    )
    .map(|_| ())
    .map_err(|error| format!("Could not convert the diagram: {error}"))
}

#[cfg(test)]
#[path = "lifecycle_tests.rs"]
mod tests;

//! The Markdown outline kept beside a freeform canvas for agents: `diagrams/<slug>.outline.md`.
//!
//! The file starts with a line saying which canvas it was generated from and that the canvas is
//! the one to edit; the rest is [`bongos_diagram_model::outline::render`]. It is written again
//! shortly after each change of the canvas (the writes of a burst of edits are debounced on the
//! executor's timer), when a freeform tab opens, and on demand before a send ([`ensure_current`]).
//!
//! Writes are atomic and one at a time. A change that arrives while a write runs sets a flag, and
//! when the write ends exactly one more run follows, which renders the newest canvas. A failed
//! write is remembered ([`State::failure`]) and tried again by the next change; the on-demand call
//! resolves with the reason, so a send can refuse with it. An outline of a human-only canvas is
//! given its human-only manifest entry before its file is written, so it is hidden from agents
//! the same way. The outline names its canvas, so one left behind by a crash between the canvas
//! write and the outline write is replaced when the canvas is opened again.

use std::path::{Path, PathBuf};
use std::time::Duration;

use bongos_diagram_model::Diagram;
use bongos_diagram_model::outline::{OutlineNote, render};
use bongos_work_model::Visibility;
use bongos_work_model::artifacts::manifest_visibility;
use bongos_work_model::files::write_atomic;
use futures::channel::oneshot;
use gpui::{AnyElement, App, AppContext as _, Context, Div, Task};

use crate::notes::{self, DiagramNotes};
use crate::store::artifacts::{DIAGRAM_AUTHOR, diagram_visibility, hide_draft, task_default};
use crate::store::disk::{canvas_key, outline_key, outline_path};
use crate::view::{CanvasMode, DiagramView};

/// How long the canvas must stay unchanged before its outline is written.
pub const DEBOUNCE: Duration = Duration::from_millis(250);

type Waiter = oneshot::Sender<Result<(), String>>;

/// What every freeform tab keeps for this part.
#[derive(Default)]
pub struct State {
    timer: Option<Task<()>>,
    run: Option<Task<()>>,
    running: bool,
    dirty: bool,
    opened: bool,
    waiters: Vec<Waiter>,
    failure: Option<String>,
    runs: usize,
}

impl State {
    /// Why the last write of the outline failed; `None` when it went through (or none ran).
    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    /// How many times the outline was generated, written or found up to date.
    pub fn runs(&self) -> usize {
        self.runs
    }

    /// Whether a change waits to be written or a write is running.
    pub fn busy(&self) -> bool {
        self.running || self.dirty || self.timer.is_some()
    }
}

/// Registers this part at start-up.
pub fn register(_cx: &mut App) {}

/// Adds this part's actions and listeners to the root `div` of a freeform tab.
pub fn bind(root: Div, _cx: &Context<DiagramView>) -> Div {
    root
}

/// What this part adds to the paint of a freeform tab.
pub fn overlay(_view: &DiagramView, _cx: &Context<DiagramView>) -> Option<AnyElement> {
    None
}

/// The first line of an outline of the diagram `slug`.
pub fn header(slug: &str) -> String {
    format!("generated from {slug}.canvas; edit the canvas, not this file")
}

/// The whole text of the outline file of the diagram `slug`.
pub fn text(slug: &str, diagram: &Diagram, notes: &[OutlineNote]) -> String {
    format!(
        "{}\n\n{}",
        header(slug),
        render(diagram, &canvas_key(slug), notes)
    )
}

/// The canvas of `view` changed (or just opened, or its notes changed): writes its outline soon.
/// The first call of a tab writes at once. Nothing happens for a tab that is not freeform.
pub fn changed(view: &mut DiagramView, cx: &mut Context<DiagramView>) {
    if view.mode() != CanvasMode::Freeform {
        return;
    }
    let now = !view.freeform.outline_file.opened;
    view.freeform.outline_file.opened = true;
    request(view, now, None, cx);
}

/// Writes the outline of the canvas as it is now, without waiting for the debounce, and resolves
/// when it is on disk, or with the reason it is not. A send calls this and refuses on `Err`.
pub fn ensure_current(
    view: &mut DiagramView,
    cx: &mut Context<DiagramView>,
) -> Task<Result<(), String>> {
    if view.mode() != CanvasMode::Freeform {
        return Task::ready(Ok(()));
    }
    view.freeform.outline_file.opened = true;
    let (tx, rx) = oneshot::channel();
    request(view, true, Some(tx), cx);
    cx.background_spawn(async move {
        rx.await
            .unwrap_or_else(|_| Err("the outline was not written: the tab closed".to_string()))
    })
}

fn request(
    view: &mut DiagramView,
    now: bool,
    waiter: Option<Waiter>,
    cx: &mut Context<DiagramView>,
) {
    let state = &mut view.freeform.outline_file;
    state.dirty = true;
    state.waiters.extend(waiter);
    if state.running {
        return;
    }
    if now {
        state.timer = None;
        start(view, cx);
    } else if state.timer.is_none() {
        state.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE).await;
            this.update(cx, |view, cx| {
                view.freeform.outline_file.timer = None;
                start(view, cx);
            })
            .ok();
        }));
    }
}

/// Whether the outline of `slug` of the task `task_id` must be given a human-only entry before it
/// is written: its diagram is human-only and the outline's own entry does not say so yet.
fn needs_hiding(
    work: &gpui::Entity<bongos_work::WorkStore>,
    task_id: &str,
    slug: &str,
    cx: &App,
) -> bool {
    let Some(tree) = work.read(cx).snapshot() else {
        return false;
    };
    let Some(task) = tree.task_by_id(task_id) else {
        return false;
    };
    diagram_visibility(task, slug) == Visibility::HumanOnly
        && manifest_visibility(
            task.artifacts.as_ref(),
            &outline_key(slug),
            task_default(task),
        ) != Visibility::HumanOnly
}

fn start(view: &mut DiagramView, cx: &mut Context<DiagramView>) {
    let state = &mut view.freeform.outline_file;
    if state.running {
        return;
    }
    state.dirty = false;
    state.timer = None;
    let batch = std::mem::take(&mut state.waiters);
    let Some(diagram) = view.diagram().cloned() else {
        finish(
            view,
            batch,
            Err("the diagram is not loaded".to_string()),
            cx,
        );
        return;
    };
    view.freeform.outline_file.running = true;
    let (task_dir, slug, task_id) = (view.task_dir().clone(), view.row().slug, view.row().task_id);
    let notes = view.notes().clone();
    let hide = view
        .work_store(cx)
        .filter(|work| needs_hiding(work, &task_id, &slug, cx))
        .and_then(|work| {
            let ctx =
                bongos_work_model::commands::Context::new(DIAGRAM_AUTHOR, bongos_work_model::now());
            hide_draft(&work, ctx, &task_id, &slug, &outline_key(&slug), cx)
        });
    let path = outline_path(&task_dir, &slug);
    view.freeform.outline_file.run = Some(cx.spawn(async move |this, cx| {
        let result = async {
            if let Some(hide) = hide {
                hide.await
                    .map_err(|error| format!("could not hide the outline from agents: {error}"))?;
            }
            cx.background_spawn(async move {
                let notes = outline_notes(&task_dir, &notes);
                write_outline(&path, &text(&slug, &diagram, &notes))
            })
            .await
        }
        .await;
        this.update(cx, |view, cx| finish(view, batch, result, cx))
            .ok();
    }));
}

fn finish(
    view: &mut DiagramView,
    batch: Vec<Waiter>,
    result: Result<(), String>,
    cx: &mut Context<DiagramView>,
) {
    let state = &mut view.freeform.outline_file;
    state.running = false;
    state.run = None;
    state.runs += 1;
    state.failure = result.as_ref().err().cloned();
    for waiter in batch {
        waiter.send(result.clone()).ok();
    }
    if state.dirty {
        start(view, cx);
    }
}

/// The notes of the boxes as the outline lists them: the text of each note file.
fn outline_notes(task_dir: &Path, notes: &DiagramNotes) -> Vec<OutlineNote> {
    notes
        .boxes
        .iter()
        .flat_map(|group| {
            group.notes.iter().filter_map(|note| {
                let file = notes::note_file(task_dir, &note.path)?;
                let text = std::fs::read_to_string(file).ok()?;
                Some(OutlineNote {
                    anchor: group.box_id.clone(),
                    text,
                })
            })
        })
        .collect()
}

/// Writes `text` to `path` atomically, unless the file says that already.
fn write_outline(path: &PathBuf, text: &str) -> Result<(), String> {
    if std::fs::read_to_string(path).is_ok_and(|now| now == text) {
        return Ok(());
    }
    let failed = |error: std::io::Error| format!("could not write {}: {error}", path.display());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(failed)?;
    }
    write_atomic(path, text.as_bytes()).map_err(failed)
}

#[cfg(test)]
#[path = "outline_file_tests.rs"]
mod tests;

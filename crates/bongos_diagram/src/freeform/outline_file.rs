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
//! the same way. When the canvas's visibility cannot be told (no work store, the store not loaded
//! yet, the task not in it) nothing is written: the run fails with the reason, and the work store's
//! next change tries again. The outline names its canvas, so one left behind by a crash between the canvas
//! write and the outline write is replaced when the canvas is opened again.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use bongos_diagram_model::Diagram;
use bongos_diagram_model::outline::{OutlineNote, render};
use bongos_work::WorkStore;
use bongos_work_model::Visibility;
use bongos_work_model::artifacts::manifest_visibility;
use bongos_work_model::files::write_atomic;
use futures::channel::oneshot;
use gpui::{AnyElement, App, AppContext as _, Context, Div, Entity, Subscription, Task};

use crate::notes::{self, DiagramNotes};
use crate::publish::snapshot::ShareRules;
use crate::store::artifacts::{DIAGRAM_AUTHOR, hide_draft, task_default};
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
    /// Watches the work store after a run that could not tell the canvas's visibility.
    retry: Option<Subscription>,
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

/// What must happen before the file `key` of the diagram `slug` of the task `task_id` is written.
pub(crate) enum VisibilityCheck {
    /// The canvas is shared, or the outline is human-only already: write it.
    Write,
    /// The canvas is human-only and the outline's own entry does not say so yet: hide it first.
    Hide,
    /// Whether the canvas is human-only cannot be told, so the outline is not written; it could
    /// end up shared with agents. The work store is watched when it is there, to try again.
    Refuse(String, Option<Entity<WorkStore>>),
}

pub(crate) fn check_visibility(
    work: Option<Entity<WorkStore>>,
    task_id: &str,
    slug: &str,
    key: &str,
    cx: &App,
) -> VisibilityCheck {
    let Some(work) = work else {
        return VisibilityCheck::Refuse(
            "the work store is not available, so whether the canvas is human-only is unknown"
                .to_string(),
            None,
        );
    };
    let Some(tree) = work.read(cx).snapshot() else {
        return VisibilityCheck::Refuse("the work store is not loaded".to_string(), Some(work));
    };
    let Some(task) = tree.task_by_id(task_id) else {
        return VisibilityCheck::Refuse(format!("the task {task_id} is not loaded"), Some(work));
    };
    let hidden = |visibility| visibility == Visibility::HumanOnly;
    // The rules the snapshot shares by: an unreadable manifest makes the diagram human-only.
    if !hidden(ShareRules::of_task(task, slug).diagram_visibility())
        || hidden(manifest_visibility(
            task.artifacts.as_ref(),
            key,
            task_default(task),
        ))
    {
        VisibilityCheck::Write
    } else if let Err(refused) = task.check_writable() {
        // The task's files have error badges, so no entry can hide the file: never write it.
        VisibilityCheck::Refuse(
            format!("it could not be hidden from agents: {refused}"),
            Some(work),
        )
    } else {
        VisibilityCheck::Hide
    }
}

/// Tries the outline again once `work` changes (its first load, a task that appears), once.
fn retry_on_change(view: &mut DiagramView, work: Entity<WorkStore>, cx: &mut Context<DiagramView>) {
    view.freeform.outline_file.retry = Some(cx.observe(&work, |view, _, cx| {
        view.freeform.outline_file.retry = None;
        request(view, true, None, cx);
    }));
}

/// Tries the outline again once a work store appears, when there was none to watch.
fn retry_on_new_store(view: &mut DiagramView, cx: &mut Context<DiagramView>) {
    let this = cx.weak_entity();
    view.freeform.outline_file.retry = Some(cx.observe_new::<WorkStore>(move |_, _, store_cx| {
        let this = this.clone();
        // The store is made before it is installed; look once the installing code is done.
        store_cx.defer(move |cx| {
            this.update(cx, |view, cx| {
                view.freeform.outline_file.retry = None;
                request(view, true, None, cx);
            })
            .ok();
        });
    }));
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
    view.freeform.outline_file.retry = None;
    let (task_dir, slug, task_id) = (view.task_dir().clone(), view.row().slug, view.row().task_id);
    let work = view.work_store(cx);
    let hide = match check_visibility(work.clone(), &task_id, &slug, &outline_key(&slug), cx) {
        VisibilityCheck::Write => None,
        VisibilityCheck::Hide => {
            let ctx =
                bongos_work_model::commands::Context::new(DIAGRAM_AUTHOR, bongos_work_model::now());
            let hide = work
                .as_ref()
                .and_then(|work| hide_draft(work, ctx, &task_id, &slug, &outline_key(&slug), cx));
            if hide.is_none() {
                // No hide could be queued: never write the outline unhidden.
                finish(
                    view,
                    batch,
                    Err(
                        "the outline was not written: it could not be hidden from agents"
                            .to_string(),
                    ),
                    cx,
                );
                match work {
                    Some(work) => retry_on_change(view, work, cx),
                    None => retry_on_new_store(view, cx),
                }
                return;
            }
            hide
        }
        VisibilityCheck::Refuse(reason, watch) => {
            finish(
                view,
                batch,
                Err(format!("the outline was not written: {reason}")),
                cx,
            );
            match watch {
                Some(work) => retry_on_change(view, work, cx),
                None => retry_on_new_store(view, cx),
            }
            return;
        }
    };
    view.freeform.outline_file.running = true;
    let notes = view.notes().clone();
    let hidden = hidden_notes(work.as_ref(), &task_id, &notes, cx);
    let path = outline_path(&task_dir, &slug);
    view.freeform.outline_file.run = Some(cx.spawn(async move |this, cx| {
        let mut hide_failed = false;
        let result = async {
            if let Some(hide) = hide {
                hide.await.map_err(|error| {
                    hide_failed = true;
                    format!("could not hide the outline from agents: {error}")
                })?;
            }
            cx.background_spawn(async move {
                let notes = outline_notes(&task_dir, &notes, &hidden);
                write_outline(&path, &text(&slug, &diagram, &notes))
            })
            .await
        }
        .await;
        this.update(cx, |view, cx| {
            finish(view, batch, result, cx);
            // A hide that failed (the work store was still landing it) is tried again when the
            // store changes; the outline stays unwritten until then.
            if hide_failed && let Some(work) = work {
                retry_on_change(view, work, cx);
            }
        })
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

/// The paths of the notes of `notes` that are human-only, or whose visibility cannot be told: the
/// outline is shared with agents, so these notes stay out of it.
pub(crate) fn hidden_notes(
    work: Option<&Entity<WorkStore>>,
    task_id: &str,
    notes: &DiagramNotes,
    cx: &App,
) -> HashSet<String> {
    let paths = notes
        .boxes
        .iter()
        .flat_map(|group| group.notes.iter().map(|note| note.path.clone()));
    let tree = work.and_then(|work| work.read(cx).snapshot());
    match tree.as_ref().and_then(|tree| tree.task_by_id(task_id)) {
        Some(task) => paths
            .filter(|path| {
                manifest_visibility(task.artifacts.as_ref(), path, task_default(task))
                    == Visibility::HumanOnly
            })
            .collect(),
        None => paths.collect(),
    }
}

/// The notes of the boxes as the outline lists them: the text of each note file, except the notes
/// of `hidden`.
pub(crate) fn outline_notes(
    task_dir: &Path,
    notes: &DiagramNotes,
    hidden: &HashSet<String>,
) -> Vec<OutlineNote> {
    notes
        .boxes
        .iter()
        .flat_map(|group| {
            group.notes.iter().filter_map(|note| {
                if hidden.contains(&note.path) {
                    return None;
                }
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

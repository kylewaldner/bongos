//! Undo, redo and the pick list of the history of a freeform diagram.
//!
//! The history is the tree the commit funnel records ([`commit::history`]), one per diagram, shared
//! by every tab on it. `undo` goes to the parent of the current step, `redo` to the child last made
//! or visited, and `undo tree` lists every state of the tree (newest first, indented by depth,
//! labelled with its step) in the pick the diagram uses elsewhere; choosing one walks there, up to
//! the common ancestor and down the other branch.
//!
//! A move is one batch of edits and one write ([`DiagramStore::edit_once`]), applied by the store to
//! the file as it is now. The history moves, and the tabs show the change, only once the write went
//! through. A write that fails leaves the history and the diagram shown as they were and shows the
//! error banner of the tab, whose retry button tries the move again ([`retry`]). A move whose edits
//! no longer apply (a box it needs was deleted outside this tab) is refused with the reason.
//!
//! Moves and changes of one diagram do not overlap, in any tab: a move is refused while a change
//! is being written ([`DiagramStore::is_writing`]), and a change while a move is ([`is_moving`]).
//! A refused change says so in the banner of its tab ([`refuse_change`]) until the move is written.
//!
//! [`DiagramStore::edit_once`]: crate::store::DiagramStore::edit_once
//! [`DiagramStore::is_writing`]: crate::store::DiagramStore::is_writing

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_diagram_model::Diagram;
use gpui::{AnyElement, App, Context, Div, Global, WeakEntity, Window};
use workspace::Workspace;

use super::{commit, pointer};
use crate::actions::{RedoEdit, UndoEdit, UndoTree, show_toast};
use crate::history::{History, HistoryError, StepId};
use crate::select::EdgeChoice;
use crate::store::disk::WriteFailure;
use crate::store::edit::DiagramEdit;
use crate::view::DiagramView;

/// What `undo` says when the history is at its start.
pub const NOTHING_TO_UNDO: &str = "Nothing to undo";

/// What `redo` says when there is no step after the current one.
pub const NOTHING_TO_REDO: &str = "Nothing to redo";

/// What a move says while a change of the diagram failed to save and waits for its retry.
pub const UNSAVED_FIRST: &str = "A change of this diagram is not saved yet: retry it first";

/// What a move says while another one of the same diagram is being written.
pub const STILL_SAVING: &str = "The last undo or redo is still being saved";

/// What a move says while a change of the same diagram is being written, from any tab.
pub const CHANGE_SAVING: &str = "A change of this diagram is still being saved: try again";

/// What a move says when the history changed while its write was in flight, so the history and
/// the file may not match.
pub const HISTORY_CHANGED: &str =
    "The history of this diagram changed while the change was saved; it may not match the file";

/// The label of the start of the history in the pick list.
pub const START_LABEL: &str = "start";

/// What every freeform tab keeps for this part.
#[derive(Default)]
pub struct State {
    /// The move whose write failed, for the retry button.
    failed: Option<Failed>,
    /// The last thing said to the person.
    notice: Option<String>,
}

/// A move from `from` to `to` that could not be written, while the history had `steps` steps.
#[derive(Clone, Copy, Debug)]
struct Failed {
    from: StepId,
    to: StepId,
    steps: usize,
}

/// Where a move goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Goal {
    Undo,
    Redo,
    To(StepId),
}

impl Goal {
    fn verb(self) -> &'static str {
        match self {
            Goal::Undo => "undo",
            Goal::Redo => "redo",
            Goal::To(_) => "go to that state",
        }
    }
}

/// The diagrams with a move being written, so a second one waits for the first, each with the tabs
/// whose change it refused, whose banner it clears once written.
#[derive(Default)]
struct Moving(HashMap<(PathBuf, String), Vec<WeakEntity<DiagramView>>>);

impl Global for Moving {}

/// Whether an undo, redo or pick of the diagram `slug` of the task in `task_dir` is being written,
/// from any tab. A commit waits for it: its step would be computed against the diagram before it.
pub fn is_moving(task_dir: &Path, slug: &str, cx: &mut App) -> bool {
    cx.default_global::<Moving>()
        .0
        .contains_key(&(task_dir.to_path_buf(), slug.to_string()))
}

/// Refuses a change of the tab's diagram while a move of it is being written: says so in the
/// tab's banner, which the move clears once it is written.
pub fn refuse_change(view: &mut DiagramView, cx: &mut Context<DiagramView>) {
    let key = (view.task_dir().clone(), view.row().slug);
    let this = cx.weak_entity();
    if let Some(refused) = cx.default_global::<Moving>().0.get_mut(&key) {
        refused.push(this);
    }
    view.error = Some(STILL_SAVING.to_string());
    cx.notify();
}

/// Registers this part at start-up.
pub fn register(cx: &mut App) {
    cx.default_global::<Moving>();
}

/// Adds this part's actions and listeners to the root `div` of a freeform tab.
pub fn bind(root: Div, cx: &Context<DiagramView>) -> Div {
    use gpui::InteractiveElement as _;
    root.on_action(cx.listener(|this, _: &UndoEdit, window, cx| {
        undo(this, Some(window), cx);
    }))
    .on_action(cx.listener(|this, _: &RedoEdit, window, cx| {
        redo(this, Some(window), cx);
    }))
    .on_action(cx.listener(|this, _: &UndoTree, window, cx| pick(this, window, cx)))
}

/// What this part adds to the paint of a freeform tab: nothing, the banner is the tab's.
pub fn overlay(_view: &DiagramView, _cx: &Context<DiagramView>) -> Option<AnyElement> {
    None
}

/// The last message this part said to the person, if any.
pub fn notice(view: &DiagramView) -> Option<&str> {
    view.freeform.undo.notice.as_deref()
}

/// Whether an undo or redo of this tab failed to write and its retry would try it again.
pub fn has_failed(view: &DiagramView, cx: &mut App) -> bool {
    view.freeform
        .undo
        .failed
        .is_some_and(|failed| still_applies(view, failed, cx))
}

/// Whether the history is where it was when `failed` was tried.
fn still_applies(view: &DiagramView, failed: Failed, cx: &mut App) -> bool {
    let history = commit::history(view.task_dir(), &view.row().slug, cx);
    let history = history.borrow();
    history.current() == failed.from && history.len() == failed.steps
}

/// Says `message` to the person: a toast when there is a window, and kept for [`notice`].
fn say(
    view: &mut DiagramView,
    message: String,
    window: Option<&mut Window>,
    cx: &mut Context<DiagramView>,
) {
    view.freeform.undo.notice = Some(message.clone());
    if let Some(window) = window
        && let Some(workspace) = Workspace::for_window(window, cx)
    {
        workspace.update(cx, |workspace, cx| show_toast(workspace, message, cx));
    }
    cx.notify();
}

/// `undo`: takes back the current step of the history, as one write.
pub fn undo(view: &mut DiagramView, window: Option<&mut Window>, cx: &mut Context<DiagramView>) {
    go(view, Goal::Undo, window, cx);
}

/// `redo`: does again the step after the current one (the one last made or visited), as one write.
pub fn redo(view: &mut DiagramView, window: Option<&mut Window>, cx: &mut Context<DiagramView>) {
    go(view, Goal::Redo, window, cx);
}

/// Walks the history to `step`, as one write: up to the step both share, then down to it.
pub fn go_to(
    view: &mut DiagramView,
    step: StepId,
    window: Option<&mut Window>,
    cx: &mut Context<DiagramView>,
) {
    go(view, Goal::To(step), window, cx);
}

/// The retry button of the banner: tries the failed undo or redo again. False when there is none,
/// or the history moved on since (a new change was made), which drops it.
pub fn retry(view: &mut DiagramView, cx: &mut Context<DiagramView>) -> bool {
    let Some(failed) = view.freeform.undo.failed else {
        return false;
    };
    if !still_applies(view, failed, cx) {
        view.freeform.undo.failed = None;
        return false;
    }
    go(view, Goal::To(failed.to), None, cx);
    true
}

/// One entry of the pick list of the history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub step: StepId,
    /// The label, indented two spaces per level of depth, marked when it is the current state.
    pub label: String,
}

/// Every state of `history`, newest first, indented by depth and labelled with its step.
pub fn entries(history: &History) -> Vec<Entry> {
    (0..=history.len())
        .rev()
        .map(|step| {
            let name = if step == History::ROOT {
                START_LABEL.to_string()
            } else {
                describe(history, step)
            };
            let mark = if step == history.current() {
                " (now)"
            } else {
                ""
            };
            Entry {
                step,
                label: format!("{}{name}{mark}", "  ".repeat(history.depth(step))),
            }
        })
        .collect()
}

/// The label of `step` with what it changed: "move 3 boxes", "edit title Auth service".
pub fn describe(history: &History, step: StepId) -> String {
    let label = history.label(step);
    let forward = history.forward(step);
    if matches!(label, "edit title" | "edit label") {
        let text = forward.iter().find_map(|edit| match edit {
            DiagramEdit::SetText { text, .. } => text.as_deref(),
            DiagramEdit::SetLabel { label, .. } => label.as_deref(),
            _ => None,
        });
        let title = text
            .and_then(|text| text.lines().map(str::trim).find(|line| !line.is_empty()))
            .map(|line| line.trim_start_matches('#').trim());
        return match title {
            Some(title) if !title.is_empty() => format!("{label} {title}"),
            _ => label.to_string(),
        };
    }
    let counted = matches!(
        label,
        "move" | "resize" | "delete" | "set kind" | "auto-layout"
    ) || label.starts_with("align ")
        || label.starts_with("distribute ");
    if !counted {
        return label.to_string();
    }
    let mut ids: Vec<&str> = forward
        .iter()
        .filter_map(|edit| match edit {
            DiagramEdit::MoveTo { id, .. }
            | DiagramEdit::Place { id, .. }
            | DiagramEdit::Nudge { id, .. }
            | DiagramEdit::RemoveNode { id }
            | DiagramEdit::RemoveNodeChecked { id, .. }
            | DiagramEdit::SetKind { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    ids.sort_unstable();
    ids.dedup();
    match ids.len() {
        0 => label.to_string(),
        1 => format!("{label} 1 box"),
        count => format!("{label} {count} boxes"),
    }
}

/// `undo tree`: asks which state of the history to go to, and walks there.
pub fn pick(view: &mut DiagramView, window: &mut Window, cx: &mut Context<DiagramView>) {
    let history = commit::history(view.task_dir(), &view.row().slug, cx);
    if history.borrow().is_empty() {
        say(view, NOTHING_TO_UNDO.to_string(), Some(window), cx);
        return;
    }
    let choices = entries(&history.borrow())
        .into_iter()
        .map(|entry| EdgeChoice {
            edge: String::new(),
            target: entry.step.to_string(),
            label: entry.label,
        })
        .collect();
    view.pick_with(
        choices,
        "Go to: ",
        |this, step, window, cx| {
            if let Ok(step) = step.parse() {
                go_to(this, step, Some(window), cx);
            }
        },
        window,
        cx,
    );
}

/// The walk from the current state of `history` to `to` applied to `diagram`: the history after
/// it, the edits as one batch, and the label of the last step taken back or done again.
fn plan(
    history: &History,
    to: StepId,
    diagram: &Diagram,
) -> Result<(History, Vec<DiagramEdit>, String), HistoryError> {
    let mut walked = history.clone();
    let mut scratch = diagram.clone();
    let mut edits = Vec::new();
    let mut label = String::new();
    let mut down = vec![to];
    while let Some(parent) = walked.parent(*down.last().unwrap_or(&to)) {
        down.push(parent);
    }
    // Up to the nearest state that is on the way to `to`.
    while !down.contains(&walked.current()) {
        let step = walked.current();
        edits.extend(walked.inverse(step).iter().cloned());
        label = walked.undo(&mut scratch)?.label;
    }
    let at = down
        .iter()
        .position(|step| *step == walked.current())
        .unwrap_or(0);
    for &step in down[..at].iter().rev() {
        walked.choose_branch(step);
        edits.extend(walked.forward(step).iter().cloned());
        label = walked.redo(&mut scratch)?.label;
    }
    Ok((walked, edits, label))
}

/// Moves the history of the tab's diagram to `goal` and writes the change as one batch.
fn go(
    view: &mut DiagramView,
    goal: Goal,
    window: Option<&mut Window>,
    cx: &mut Context<DiagramView>,
) {
    if pointer::is_active(view) {
        return;
    }
    let (task_dir, slug) = (view.task_dir().clone(), view.row().slug);
    let key = (task_dir.clone(), slug.clone());
    if cx.default_global::<Moving>().0.contains_key(&key) {
        say(view, STILL_SAVING.to_string(), window, cx);
        return;
    }
    // A change still being written may fail and come back as pending, to be replayed on top of
    // the state this move goes to.
    if view.store.read(cx).is_writing(&task_dir, &slug) {
        say(view, CHANGE_SAVING.to_string(), window, cx);
        return;
    }
    let unsaved = view
        .store
        .read(cx)
        .pending(&task_dir)
        .iter()
        .any(|pending| pending.slug == slug);
    if unsaved {
        say(view, UNSAVED_FIRST.to_string(), window, cx);
        return;
    }
    let history = commit::history(&task_dir, &slug, cx);
    let tree = history.borrow().clone();
    let from = tree.current();
    let to = match goal {
        Goal::Undo => tree.parent(from),
        Goal::Redo => tree.redo_target(from),
        Goal::To(step) => (step <= tree.len()).then_some(step),
    };
    let Some(to) = to else {
        let message = if goal == Goal::Redo {
            NOTHING_TO_REDO
        } else {
            NOTHING_TO_UNDO
        };
        say(view, message.to_string(), window, cx);
        return;
    };
    if to == from {
        return;
    }
    let Some(shown) = view.shown().cloned() else {
        return;
    };
    let (walked, edits, label) = match plan(&tree, to, &shown) {
        Ok(planned) => planned,
        Err(error) => {
            refuse(view, goal, error, cx);
            return;
        }
    };
    view.freeform.undo.failed = None;
    let failed = Failed {
        from,
        to,
        steps: tree.len(),
    };
    cx.default_global::<Moving>()
        .0
        .insert(key.clone(), Vec::new());
    let write = view
        .store
        .update(cx, |store, cx| store.edit_once(&task_dir, &slug, edits, cx));
    cx.spawn(async move |this, cx| {
        let written = write.await;
        cx.update(|cx| {
            let refused = cx.default_global::<Moving>().0.remove(&key);
            for tab in refused.into_iter().flatten() {
                tab.update(cx, |tab, cx| {
                    if tab.error.as_deref() == Some(STILL_SAVING) {
                        tab.error = None;
                        cx.notify();
                    }
                })
                .ok();
            }
        });
        this.update(cx, |view, cx| {
            finish(view, goal, failed, walked, label, written, cx)
        })
        .ok();
    })
    .detach();
}

/// The write of a move is over: on success the history moves; on a failure it stays, with the
/// banner and its retry; edits that no longer apply are refused with the reason.
fn finish(
    view: &mut DiagramView,
    goal: Goal,
    attempt: Failed,
    walked: History,
    label: String,
    written: Result<Arc<Diagram>, WriteFailure>,
    cx: &mut Context<DiagramView>,
) {
    match written {
        Ok(_) => {
            let history = commit::history(view.task_dir(), &view.row().slug, cx);
            let moved = {
                let mut history = history.borrow_mut();
                let unchanged = history.current() == attempt.from && history.len() == attempt.steps;
                if unchanged {
                    *history = walked;
                }
                unchanged
            };
            view.freeform.undo.failed = None;
            if !moved {
                log::warn!(
                    "the history of the diagram {} changed while a {} was written",
                    view.row().slug,
                    goal.verb()
                );
                view.freeform.undo.notice = Some(HISTORY_CHANGED.to_string());
                view.error = Some(HISTORY_CHANGED.to_string());
                view.rebuild(cx);
                return;
            }
            view.error = None;
            let done = match goal {
                Goal::Undo => "Undid",
                Goal::Redo => "Redid",
                Goal::To(_) => "Went to",
            };
            view.freeform.undo.notice = Some(format!("{done} {label}"));
            view.rebuild(cx);
        }
        Err(WriteFailure::Edit(reason)) => {
            refuse(view, goal, HistoryError::Refused { label, reason }, cx)
        }
        Err(error) => {
            view.freeform.undo.failed = Some(attempt);
            view.error = Some(format!(
                "Could not save the {}: {error}. Nothing changed; retry to try again",
                goal.verb()
            ));
            cx.notify();
        }
    }
}

/// A move whose edits do not apply to the diagram any more: says why, and changes nothing.
fn refuse(view: &mut DiagramView, goal: Goal, error: HistoryError, cx: &mut Context<DiagramView>) {
    view.freeform.undo.failed = None;
    let message = match error {
        HistoryError::Refused { label, reason } => format!(
            "Cannot {} \"{label}\": {reason}. The diagram was changed since",
            goal.verb(),
        ),
        other => other.to_string(),
    };
    view.freeform.undo.notice = Some(message.clone());
    view.error = Some(message);
    cx.notify();
}

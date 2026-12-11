//! Accepting a suggestion: Tab, `diagram: accept suggestion`, and cycling the proposals.
//!
//! Tab is overloaded by [`tab_decision`]: a title ghost (the gray rest of a title being typed on a
//! freeform canvas) is accepted first, then a canvas ghost; with neither, Tab does what it did
//! before (a connected box on a freeform canvas, the next box on a review canvas). On a freeform
//! canvas the decision runs as the [`TabHook`](crate::freeform::keyflow::TabHook) before Tab
//! creates a box (set by [`crate::view::set_tab_hook`]); on a review canvas Tab is
//! `diagram: accept suggestion` while a ghost shows. The key binding itself is added in a later
//! step; until then the three actions are unbound.
//!
//! Accepting the title ghost inserts its text at the caret and writes nothing. Accepting a canvas
//! ghost first checks the proposal again against the diagram as it is now (it may have changed
//! since the ghost was made) with the model's validation; a proposal that no longer resolves is
//! dropped and nothing is written. Every accept dismisses the ghosts. On a freeform canvas the
//! edits are one step of the commit funnel (one history step, so the accepted box undoes in one
//! step) and a new box gets its title in edit mode. On a review canvas the box, its arrow and its
//! code binding are one batch of one store write, never two; the new box is selected, and a write
//! that fails is not kept for a retry: nothing of it shows and the tab's banner says why.

use std::sync::Arc;

use bongos_diagram_model::Diagram;
use bongos_suggest_model::tab::{TabDecision, tab_decision};
use bongos_suggest_model::types::{CandidateOrigin, Candidates, Proposal, SuggestOp};
use bongos_suggest_model::validate::{SuggestEdit, to_edits, validate};
use gpui::{Context, Window};

use crate::freeform::{commit, select, title_edit};
use crate::store::edit::{DiagramEdit, EditError};
use crate::view::{CanvasMode, DiagramView};

/// What the tab's banner says before the reason when an accept cannot be written.
pub const ACCEPT_FAILED: &str = "Could not accept the suggestion";

/// The name of the history step of an accept on a freeform canvas.
pub const STEP_LABEL: &str = "accept suggestion";

/// The title ghost Tab would accept: one with text, on the box whose title is being edited on a
/// freeform canvas.
fn live_title(view: &DiagramView) -> Option<String> {
    let title = view.ghosts().title()?;
    (view.mode() == CanvasMode::Freeform
        && !title.text.is_empty()
        && title_edit::editing(view) == Some(title.box_id.as_str()))
    .then(|| title.text.clone())
}

/// What Tab does in `view` now.
pub fn decision(view: &DiagramView) -> TabDecision {
    tab_decision(live_title(view).is_some(), view.ghosts().is_showing())
}

/// Tab: accepts the title ghost or the canvas ghost, as [`decision`] says. False when there is
/// nothing to accept, so Tab keeps its normal behavior.
pub fn on_tab(view: &mut DiagramView, window: &mut Window, cx: &mut Context<DiagramView>) -> bool {
    match decision(view) {
        TabDecision::AcceptTitle => {
            accept_title(view, window, cx);
            true
        }
        TabDecision::AcceptGhost => {
            accept_ghost(view, window, cx);
            true
        }
        TabDecision::Fallthrough => false,
    }
}

/// Inserts the title ghost's text at the caret of the title being edited. Nothing is written; the
/// title is committed as any typed title is.
fn accept_title(view: &mut DiagramView, window: &mut Window, cx: &mut Context<DiagramView>) {
    let text = live_title(view);
    view.set_title_ghost(None, cx);
    if let (Some(text), Some(editor)) = (text, title_edit::editor(view)) {
        editor.update(cx, |editor, cx| editor.insert(&text, window, cx));
    }
}

/// The edits that carry out `proposal` on `diagram` as it is now, after validating it again; empty
/// when it no longer resolves. A review box keeps the code candidate it was made from.
pub fn edits_for(proposal: Proposal, diagram: &Diagram) -> Vec<DiagramEdit> {
    let candidates = match &proposal.op {
        SuggestOp::AddBox {
            binding: Some(binding),
            ..
        } => Some(Candidates {
            origin: CandidateOrigin::References,
            items: vec![binding.clone()],
        }),
        _ => None,
    };
    let Some(valid) = validate(vec![proposal], diagram, candidates.as_ref())
        .into_iter()
        .next()
    else {
        return Vec::new();
    };
    to_edits(&valid.op, diagram)
        .into_iter()
        .map(|edit| match edit {
            SuggestEdit::AddNode(node) => DiagramEdit::AddNode(node),
            SuggestEdit::AddEdge(edge) => DiagramEdit::AddEdge(edge),
            SuggestEdit::SetKind { id, kind } => DiagramEdit::SetKind { id, kind },
        })
        .collect()
}

/// Accepts the canvas ghost shown; see the module documentation. The ghosts are dismissed whatever
/// happens.
pub fn accept_ghost(view: &mut DiagramView, window: &mut Window, cx: &mut Context<DiagramView>) {
    let Some(proposal) = view.ghosts().current().cloned() else {
        return;
    };
    crate::suggest::schedule::accepted(view, cx);
    let freeform = view.mode() == CanvasMode::Freeform;
    if freeform {
        // As Tab's create does: the title being typed is its own step first.
        title_edit::commit_edit(view, cx);
    }
    view.clear_ghosts(cx);
    let diagram: Option<Arc<Diagram>> = if freeform {
        view.shown().cloned()
    } else {
        let (task_dir, slug) = (view.task_dir().clone(), view.row().slug);
        view.store
            .read(cx)
            .diagram(&task_dir, &slug)
            .or_else(|| view.shown().cloned())
    };
    let Some(diagram) = diagram else {
        return;
    };
    let edits = edits_for(proposal, &diagram);
    if edits.is_empty() {
        // Stale: the diagram changed since the ghost was made.
        cx.notify();
        return;
    }
    let new_box = edits.iter().find_map(|edit| match edit {
        DiagramEdit::AddNode(node) => Some(node.id.clone()),
        _ => None,
    });
    if freeform {
        accept_freeform(view, edits, new_box, window, cx);
    } else {
        accept_review(view, edits, new_box, cx);
    }
}

fn accept_freeform(
    view: &mut DiagramView,
    edits: Vec<DiagramEdit>,
    new_box: Option<String>,
    window: &mut Window,
    cx: &mut Context<DiagramView>,
) {
    match commit::commit(view, STEP_LABEL, edits, cx) {
        Ok(_) => {
            if let Some(id) = new_box {
                select::select(view, &id, cx);
                title_edit::begin(view, &id, window, cx);
            }
        }
        // An undo being written: the funnel said so already.
        Err(EditError::Saving) => {}
        Err(error) => {
            view.error = Some(format!("{ACCEPT_FAILED}: {error}"));
            cx.notify();
        }
    }
}

fn accept_review(
    view: &mut DiagramView,
    edits: Vec<DiagramEdit>,
    new_box: Option<String>,
    cx: &mut Context<DiagramView>,
) {
    let (task_dir, slug) = (view.task_dir().clone(), view.row().slug);
    // Not kept on a failure: a retry would make the box appear later, out of nowhere.
    let write = view
        .store
        .update(cx, |store, cx| store.edit_once(&task_dir, &slug, edits, cx));
    cx.spawn(async move |this, cx| {
        let written = write.await;
        this.update(cx, |view, cx| {
            match written {
                Ok(_) => {
                    if let Some(id) = new_box {
                        view.select_box(Some(id), true, cx);
                    }
                }
                Err(error) => view.error = Some(format!("{ACCEPT_FAILED}: {error}")),
            }
            cx.notify();
        })
        .ok();
    })
    .detach();
}

/// `next suggestion` and `previous suggestion`: shows the next (or previous) proposal, wrapping
/// around. False, and nothing changes, with fewer than two proposals.
pub fn cycle(view: &mut DiagramView, forward: bool, cx: &mut Context<DiagramView>) -> bool {
    let proposals = view.ghosts().proposals().to_vec();
    let count = proposals.len();
    if count < 2 {
        return false;
    }
    let index = view.ghosts().index();
    let next = if forward {
        (index + 1) % count
    } else {
        (index + count - 1) % count
    };
    view.show_ghosts(proposals, next, cx);
    true
}

#[cfg(test)]
#[path = "accept_tests.rs"]
mod tests;

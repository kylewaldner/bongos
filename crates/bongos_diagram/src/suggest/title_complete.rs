//! Title completion: while a title is typed in the title editor of a freeform diagram, the word
//! before the caret is sent to the app's [`TitleSource`](super::TitleSource), and the best
//! completion is shown as gray text after it (the title ghost, painted by the ghost overlay).
//!
//! A query starts after each edit that leaves the caret at the end of the text after a word, only
//! while `diagram.suggestions.enabled` is on. The running query lives in the tab's
//! [`GhostState`](super::ghost::GhostState), so the next edit, a commit and every clear drop it,
//! which cancels it. A result is shown only when the word before the caret is still the prefix
//! asked for.

use bongos_suggest_model::titles::{TitleKind, best_completion};
use bongos_suggest_model::types::TitleCandidate;
use editor::{Editor, MultiBufferOffset};
use gpui::{App, Context, Entity};
use settings::Settings as _;

use super::GlobalTitleSource;
use super::ghost::TitleGhost;
use crate::DiagramSettings;
use crate::freeform::title_edit;
use crate::view::DiagramView;

/// The word before the caret of `editor`: the trailing run of letters, digits and `_` of its text.
/// `None` when the caret is not at the end of the text (or a range is selected) or the word is
/// empty.
pub fn word_before_caret(editor: &Entity<Editor>, cx: &mut App) -> Option<String> {
    editor.update(cx, |editor, cx| {
        let text = editor.text(cx);
        let snapshot = editor.display_snapshot(cx);
        let selection = editor.selections.newest::<MultiBufferOffset>(&snapshot);
        if !selection.is_empty() || selection.head().0 != text.len() {
            return None;
        }
        word_at_end(&text)
    })
}

/// The trailing identifier-like run of `text`, if any.
pub fn word_at_end(text: &str) -> Option<String> {
    let start = text
        .char_indices()
        .rev()
        .take_while(|(_, c)| c.is_alphanumeric() || *c == '_')
        .last()
        .map(|(index, _)| index)?;
    Some(text[start..].to_string())
}

/// Drops the running query, if any.
pub fn cancel(view: &mut DiagramView) {
    view.ghosts.set_title_query(None);
}

/// An edit of the title editor happened: starts a query for the word before the caret, replacing
/// (and so cancelling) the one running. No query when the setting is off, there is no source, or
/// there is no word.
pub fn on_edit(view: &mut DiagramView, cx: &mut Context<DiagramView>) {
    cancel(view);
    let Some(editor) = title_edit::editor(view) else {
        return;
    };
    let Some(box_id) = title_edit::editing(view).map(str::to_string) else {
        return;
    };
    if !DiagramSettings::get_global(cx).suggestions.enabled {
        return;
    }
    let Some(source) = cx.try_global::<GlobalTitleSource>().map(|g| g.0.clone()) else {
        return;
    };
    let Some(word) = word_before_caret(&editor, cx) else {
        return;
    };
    let lookup = source.complete(view.project().clone(), word.clone(), cx);
    let query = cx.spawn(async move |this, cx| {
        let candidates = lookup.await;
        this.update(cx, |view, cx| {
            apply(view, &box_id, &word, candidates, cx);
        })
        .ok();
    });
    view.ghosts.set_title_query(Some(query));
}

/// A lookup for `prefix` finished: shows the best completion when `prefix` is still the word
/// before the caret of the title being edited in `box_id`; stale results are ignored.
pub fn apply(
    view: &mut DiagramView,
    box_id: &str,
    prefix: &str,
    candidates: Vec<TitleCandidate>,
    cx: &mut Context<DiagramView>,
) {
    if title_edit::editing(view) != Some(box_id) {
        return;
    }
    let Some(editor) = title_edit::editor(view) else {
        return;
    };
    if word_before_caret(&editor, cx).as_deref() != Some(prefix) {
        return;
    }
    let candidates = candidates
        .into_iter()
        .map(|candidate| (TitleKind::Title, candidate))
        .collect();
    let ghost = best_completion(prefix, candidates).map(|text| TitleGhost {
        box_id: box_id.to_string(),
        text,
    });
    view.set_title_ghost(ghost, cx);
}

#[cfg(test)]
#[path = "title_complete_tests.rs"]
mod tests;

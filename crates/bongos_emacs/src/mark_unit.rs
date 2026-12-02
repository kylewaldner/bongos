//! mark-paragraph, mark-word and mark-sexp: set the mark and select the unit at the cursor. Run
//! again right after itself with the region active, each extends the region by one more unit.

use bongos_emacs_model::{Caret, Plan, forward_word_target, paragraph::paragraph_range};
use editor::Editor;
use gpui::{Action as _, App, Entity, Window};
use multi_buffer::{MultiBufferOffset, MultiBufferSnapshot};

use crate::actions::{MarkParagraph, MarkSexp, MarkWord};
use crate::apply::{self, Command};
use crate::sexp::SexpScan;
use crate::snapshot_text::SnapshotText;
use crate::{last_command, mark};

#[derive(Clone, Copy)]
enum Unit {
    Paragraph,
    Word,
    Sexp,
}

/// The span of the unit at `offset`: the paragraph around it, nothing for a word (the word
/// starts where the cursor is) and the expression after it.
fn first_range(
    snapshot: &MultiBufferSnapshot,
    unit: Unit,
    offset: usize,
) -> Option<(usize, usize)> {
    match unit {
        Unit::Paragraph => {
            let range = paragraph_at(snapshot, offset);
            Some((range.start, range.end))
        }
        Unit::Word => {
            let end = forward_word_target(&SnapshotText::new(snapshot), offset, Some(1));
            Some((offset, end))
        }
        Unit::Sexp => SexpScan::new(snapshot, offset)
            .range(offset)
            .map(|range| (range.start, range.end)),
    }
}

/// The end of the unit that follows `offset`, when there is one.
fn next_end(snapshot: &MultiBufferSnapshot, unit: Unit, offset: usize) -> Option<usize> {
    match unit {
        Unit::Paragraph => Some(paragraph_at(snapshot, offset).end),
        _ => first_range(snapshot, unit, offset).map(|(_, end)| end),
    }
}

fn paragraph_at(snapshot: &MultiBufferSnapshot, offset: usize) -> std::ops::Range<usize> {
    let window = crate::sentence::window_around(snapshot, offset);
    let text: String = snapshot
        .text_for_range(MultiBufferOffset(window.start)..MultiBufferOffset(window.end))
        .collect();
    let range = paragraph_range(&text, offset.saturating_sub(window.start));
    range.start + window.start..range.end + window.start
}

fn mark_unit(
    name: &'static str,
    unit: Unit,
    count: Option<i32>,
    editor: &Entity<Editor>,
    window: &mut Window,
    cx: &mut App,
) {
    let extend = last_command::last_command(window, cx) == Some(name);
    let units = count.unwrap_or(1).max(1);
    let extended = std::cell::Cell::new(false);
    let tail = std::cell::Cell::new(None);
    let applied = apply::run(editor, window, cx, Command::motion(name), |text, carets| {
        let snapshot = text.snapshot();
        let mut out = Vec::new();
        for (ix, caret) in carets.iter().enumerate() {
            let (new_tail, mut head) = if extend && caret.is_active() && caret.has_region() {
                if ix == 0 {
                    extended.set(true);
                }
                let Some(end) = next_end(snapshot, unit, caret.head) else {
                    out.push(*caret);
                    continue;
                };
                (caret.tail, end)
            } else {
                match first_range(snapshot, unit, caret.head) {
                    Some(range) => range,
                    None => {
                        out.push(*caret);
                        continue;
                    }
                }
            };
            for _ in 1..units {
                match next_end(snapshot, unit, head) {
                    Some(end) if end != head => head = end,
                    _ => break,
                }
            }
            if ix == 0 {
                tail.set(Some(new_tail));
            }
            out.push(Caret::new(head, new_tail));
        }
        Plan {
            carets: out,
            ..Plan::default()
        }
    });
    if !applied {
        return;
    }
    if !extended.get()
        && let Some(tail) = tail.get()
    {
        let at = editor
            .read(cx)
            .buffer()
            .read(cx)
            .snapshot(cx)
            .anchor_before(MultiBufferOffset(tail));
        mark::push_mark(editor, Some(at), true, window, cx);
    }
    editor.update(cx, |editor, cx| editor.set_selection_mark_mode(true, cx));
}

pub(crate) fn mark_paragraph(
    action: &MarkParagraph,
    editor: &Entity<Editor>,
    window: &mut Window,
    cx: &mut App,
) {
    mark_unit(
        action.name(),
        Unit::Paragraph,
        action.count,
        editor,
        window,
        cx,
    );
}

pub(crate) fn mark_word(
    action: &MarkWord,
    editor: &Entity<Editor>,
    window: &mut Window,
    cx: &mut App,
) {
    mark_unit(action.name(), Unit::Word, action.count, editor, window, cx);
}

pub(crate) fn mark_sexp(
    action: &MarkSexp,
    editor: &Entity<Editor>,
    window: &mut Window,
    cx: &mut App,
) {
    mark_unit(action.name(), Unit::Sexp, action.count, editor, window, cx);
}

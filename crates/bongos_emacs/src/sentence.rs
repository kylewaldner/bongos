//! Sentence commands: forward-sentence, backward-sentence and kill-sentence. The sentence
//! boundaries come from `bongos_emacs_model::sentence`; this module reads the text kind and the
//! comment and string regions from the buffer's language and hands the model a bounded window.

use std::ops::Range;

use bongos_emacs_model::sentence::{
    RegionKind, SentenceContext, TextKind, sentence_end, sentence_start,
};
use bongos_emacs_model::{Caret, Place, Plan, Target, build_plan};
use editor::Editor;
use gpui::{Action as _, App, Entity, Window};
use multi_buffer::{MultiBufferOffset, MultiBufferRow, MultiBufferSnapshot};
use text::Point;

use crate::actions::{BackwardSentence, ForwardSentence, KillSentence};
use crate::apply::{self, Command};

/// Lines past the enclosing paragraph that the window still covers, in each direction.
const EXTRA_LINES: u32 = 200;
/// How far the search for the paragraph's blank-line boundary goes, in each direction.
const MAX_PARAGRAPH_LINES: u32 = 1000;

/// The byte range of the text handed to the model for a command at `offset`: the enclosing
/// blank-line paragraph (at most `MAX_PARAGRAPH_LINES` lines each way) plus `EXTRA_LINES` more
/// lines on each side, always whole lines.
pub(crate) fn window_around(snapshot: &MultiBufferSnapshot, offset: usize) -> Range<usize> {
    let len = snapshot.len().0;
    let offset = offset.min(len);
    let last_row = snapshot.max_point().row;
    let row = snapshot.offset_to_point(MultiBufferOffset(offset)).row;
    let blank = |row: u32| snapshot.is_line_blank(MultiBufferRow(row));

    let mut first = row;
    let mut steps = 0;
    while first > 0 && steps < MAX_PARAGRAPH_LINES && !blank(first - 1) {
        first -= 1;
        steps += 1;
    }
    let mut last = row;
    steps = 0;
    while last < last_row && steps < MAX_PARAGRAPH_LINES && !blank(last + 1) {
        last += 1;
        steps += 1;
    }
    let first = first.saturating_sub(EXTRA_LINES);
    let last = (last + EXTRA_LINES).min(last_row);
    let start = snapshot.point_to_offset(Point::new(first, 0)).0;
    let end = snapshot
        .point_to_offset(Point::new(last, snapshot.line_len(MultiBufferRow(last))))
        .0;
    start..end
}

/// The comment and string regions of the buffer's language inside `window`, as sorted,
/// disjoint byte ranges of the buffer. A region runs from the first to the last non-blank
/// character whose scope override is `comment` or `string`; a buffer with no syntax has none.
///
/// The scope lookup excludes an override's first byte (an offset counts only strictly inside
/// the captured node), so the first character of a region reads as outside it. The character
/// after it reads as inside, and since the character before that one read as outside, the
/// region must start exactly there: a region that opens right after a non-blank character
/// that read as outside takes that character in.
pub(crate) fn collect_regions(
    snapshot: &MultiBufferSnapshot,
    window: Range<usize>,
) -> Vec<(Range<usize>, RegionKind)> {
    let mut regions = Vec::new();
    let mut open: Option<(Range<usize>, RegionKind)> = None;
    // The start of the previous character when it was non-blank and outside every region.
    let mut previous_outside: Option<usize> = None;
    let mut offset = window.start;
    for chunk in
        snapshot.text_for_range(MultiBufferOffset(window.start)..MultiBufferOffset(window.end))
    {
        for c in chunk.chars() {
            let width = c.len_utf8();
            if c.is_whitespace() {
                previous_outside = None;
            } else {
                let kind = snapshot
                    .language_scope_at(MultiBufferOffset(offset))
                    .and_then(|scope| match scope.override_name() {
                        Some("comment") => Some(RegionKind::Comment),
                        Some("string") => Some(RegionKind::String),
                        _ => None,
                    });
                match (&mut open, kind) {
                    (Some((range, open_kind)), Some(kind)) if *open_kind == kind => {
                        range.end = offset + width;
                    }
                    (_, kind) => {
                        regions.extend(open.take());
                        let start = previous_outside.unwrap_or(offset);
                        open = kind.map(|kind| (start..offset + width, kind));
                    }
                }
                previous_outside = kind.is_none().then_some(offset);
            }
            offset += width;
        }
    }
    regions.extend(open);
    regions
}

/// The kind of text at `offset`: markdown, plain text (or no language) as prose, and any
/// language with a grammar as code. A language without a grammar has no syntax to read, so it
/// falls back to prose.
fn text_kind(snapshot: &MultiBufferSnapshot, offset: usize) -> TextKind {
    match snapshot.language_at(MultiBufferOffset(offset)) {
        None => TextKind::Prose,
        Some(language) => match language.name().as_ref() {
            "Markdown" => TextKind::Markdown,
            "Plain Text" => TextKind::Prose,
            _ if language.grammar().is_some() => TextKind::Code,
            _ => TextKind::Prose,
        },
    }
}

/// The bodies of the `{ }` blocks that enclose `offset` in `text`, innermost first, as the
/// ranges between their braces. Braces inside `regions` do not count; a block whose `}` is
/// missing runs to the end of `text`.
fn enclosing_bodies(
    text: &str,
    offset: usize,
    regions: &[(Range<usize>, RegionKind)],
) -> Vec<Range<usize>> {
    let in_region = |ix: usize| {
        let next = regions.partition_point(|(range, _)| range.end <= ix);
        regions
            .get(next)
            .is_some_and(|(range, _)| range.start <= ix)
    };
    let mut opens = Vec::new();
    let mut depth = 0usize;
    for (ix, c) in text[..offset].char_indices().rev() {
        match c {
            '}' if !in_region(ix) => depth += 1,
            '{' if !in_region(ix) => {
                if depth == 0 {
                    opens.push(ix);
                } else {
                    depth -= 1;
                }
            }
            _ => {}
        }
    }
    let mut closes = Vec::new();
    depth = 0;
    for (ix, c) in text[offset..].char_indices() {
        if closes.len() == opens.len() {
            break;
        }
        let ix = offset + ix;
        match c {
            '{' if !in_region(ix) => depth += 1,
            '}' if !in_region(ix) => {
                if depth == 0 {
                    closes.push(ix);
                } else {
                    depth -= 1;
                }
            }
            _ => {}
        }
    }
    opens
        .iter()
        .enumerate()
        .map(|(level, open)| open + 1..closes.get(level).copied().unwrap_or(text.len()))
        .collect()
}

/// One step from `offset`: the end of the sentence at or after it, or the start of the one
/// before it.
///
/// In code the model treats a block as one sentence, so the step first looks inside the
/// innermost `{ }` body around the caret, where the statements are, and widens to the next
/// enclosing body (and at last the whole window) while there is no sentence left that way.
fn step(snapshot: &MultiBufferSnapshot, offset: usize, forward: bool) -> usize {
    let window = window_around(snapshot, offset);
    let text: String = snapshot
        .text_for_range(MultiBufferOffset(window.start)..MultiBufferOffset(window.end))
        .collect();
    let regions: Vec<(Range<usize>, RegionKind)> = collect_regions(snapshot, window.clone())
        .into_iter()
        .map(|(range, kind)| (range.start - window.start..range.end - window.start, kind))
        .collect();
    let kind = text_kind(snapshot, offset);
    let local = offset.clamp(window.start, window.end) - window.start;
    let mut scopes = if kind == TextKind::Code {
        enclosing_bodies(&text, local, &regions)
    } else {
        Vec::new()
    };
    scopes.push(0..text.len());

    let last = scopes.len() - 1;
    for (level, scope) in scopes.into_iter().enumerate() {
        let scope_text = &text[scope.clone()];
        let scope_regions: Vec<(Range<usize>, RegionKind)> = regions
            .iter()
            .filter(|(range, _)| scope.start <= range.start && range.end <= scope.end)
            .map(|(range, kind)| (range.start - scope.start..range.end - scope.start, *kind))
            .collect();
        let ctx = SentenceContext {
            kind,
            regions: &scope_regions,
        };
        let at = local - scope.start;
        let found = if forward {
            sentence_end(scope_text, at, &ctx)
        } else {
            sentence_start(scope_text, at, &ctx)
        };
        // A move over blanks only means the scope has no sentence left in that direction.
        let passed = &scope_text[at.min(found)..at.max(found)];
        if level == last || passed.chars().any(|c| !c.is_whitespace()) {
            return window.start + scope.start + found;
        }
    }
    offset
}

/// The offset after moving `count` sentences from `offset`; negative counts move the other way
/// and the buffer ends stop large counts.
fn target(
    snapshot: &MultiBufferSnapshot,
    offset: usize,
    count: Option<i32>,
    backward: bool,
) -> usize {
    let n = count.unwrap_or(1);
    let n = if backward { n.saturating_neg() } else { n };
    let forward = n >= 0;
    let mut pos = offset;
    for _ in 0..n.unsigned_abs() {
        let next = step(snapshot, pos, forward);
        if next == pos {
            break;
        }
        pos = next;
    }
    pos
}

fn move_carets(
    snapshot: &MultiBufferSnapshot,
    carets: &[Caret],
    count: Option<i32>,
    select: bool,
    backward: bool,
) -> Vec<Caret> {
    let mut moved: Vec<Caret> = carets
        .iter()
        .map(|caret| {
            let head = target(snapshot, caret.head, count, backward);
            Caret::new(head, if select { caret.tail } else { head })
        })
        .collect();
    moved.sort_by_key(|c| (c.head, c.tail));
    moved.dedup();
    moved
}

pub(crate) fn forward_sentence(
    action: &ForwardSentence,
    editor: &Entity<Editor>,
    window: &mut Window,
    cx: &mut App,
) {
    let (count, select) = (action.count, action.select);
    apply::run(
        editor,
        window,
        cx,
        Command::motion(action.name()),
        |text, carets| Plan {
            carets: move_carets(text.snapshot(), carets, count, select, false),
            ..Plan::default()
        },
    );
}

pub(crate) fn backward_sentence(
    action: &BackwardSentence,
    editor: &Entity<Editor>,
    window: &mut Window,
    cx: &mut App,
) {
    let (count, select) = (action.count, action.select);
    apply::run(
        editor,
        window,
        cx,
        Command::motion(action.name()),
        |text, carets| Plan {
            carets: move_carets(text.snapshot(), carets, count, select, true),
            ..Plan::default()
        },
    );
}

/// Kills from the caret to the end of the Nth sentence after it (negative N kills back to the
/// start of the Nth sentence before it). A caret with a region kills the region. The kill goes
/// through `apply::run` like kill-word, so the text reaches the kill ring before it is deleted.
pub(crate) fn kill_sentence_command(
    action: &KillSentence,
    editor: &Entity<Editor>,
    window: &mut Window,
    cx: &mut App,
) {
    let count = action.count;
    apply::run(
        editor,
        window,
        cx,
        Command::edit(action.name()),
        |text, carets| {
            let targets = carets
                .iter()
                .map(|caret| {
                    if caret.has_region() {
                        return Target {
                            range: caret.region(),
                            backward: false,
                            place: Place::Start,
                        };
                    }
                    let end = target(text.snapshot(), caret.head, count, false);
                    Target {
                        range: caret.head.min(end)..caret.head.max(end),
                        backward: end < caret.head,
                        place: Place::Start,
                    }
                })
                .collect();
            build_plan(text, targets, true, &|_, _| String::new())
        },
    );
}

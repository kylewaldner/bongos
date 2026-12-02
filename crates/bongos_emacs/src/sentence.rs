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

/// The comment or string override that the scope lookup reports at `offset`, if any.
fn region_at(snapshot: &MultiBufferSnapshot, offset: usize) -> Option<RegionKind> {
    snapshot
        .language_scope_at(MultiBufferOffset(offset))
        .and_then(|scope| match scope.override_name() {
            Some("comment") => Some(RegionKind::Comment),
            Some("string") => Some(RegionKind::String),
            _ => None,
        })
}

/// Whether the language at `offset` captures its `kind` regions with an inclusive override
/// (`@comment.inclusive`). A language that mixes inclusive and plain captures under one name
/// counts as plain.
fn override_is_inclusive(snapshot: &MultiBufferSnapshot, offset: usize, kind: RegionKind) -> bool {
    let name = match kind {
        RegionKind::Comment => "comment",
        RegionKind::String => "string",
    };
    let Some(language) = snapshot.language_at(MultiBufferOffset(offset)) else {
        return false;
    };
    let Some(config) = language
        .grammar()
        .and_then(|grammar| grammar.override_config.as_ref())
    else {
        return false;
    };
    let mut entries = config
        .values
        .values()
        .filter(|entry| entry.name == name)
        .peekable();
    entries.peek().is_some() && entries.all(|entry| entry.range_is_inclusive)
}

/// The comment and string regions of the buffer's language in `text`, the buffer text of
/// `window`, as sorted, disjoint byte ranges of `text`. Each region is trimmed to its first and
/// last non-blank character; a buffer with no syntax has none.
///
/// The scope lookup at an offset between characters tells whether that offset lies in an
/// override's captured node `start..end`, so every character boundary of the window is probed
/// and each run of boundaries reading the same kind becomes one region. A plain override counts
/// only offsets strictly inside the node, so its run is `start + first char ..= end - last char`
/// and the region widens it by one character at each end. An inclusive override counts
/// `start..=end`, so the region is the run itself: the character starting at `end` is not part
/// of the node even though its offset reads as inside.
pub(crate) fn collect_regions(
    snapshot: &MultiBufferSnapshot,
    window: Range<usize>,
    text: &str,
) -> Vec<(Range<usize>, RegionKind)> {
    // Character boundaries of `text`, local to it, ending with its length.
    let boundaries: Vec<usize> = text
        .char_indices()
        .map(|(ix, _)| ix)
        .chain([text.len()])
        .collect();
    let mut regions: Vec<(Range<usize>, RegionKind)> = Vec::new();
    let mut push = |range: Range<usize>, kind: RegionKind| {
        let start = range
            .start
            .max(regions.last().map_or(0, |(last, _)| last.end));
        let slice = text.get(start..range.end).unwrap_or("");
        let trimmed = slice.trim_start();
        let start = start + slice.len() - trimmed.len();
        let end = start + trimmed.trim_end().len();
        if start < end {
            regions.push((start..end, kind));
        }
    };

    // The open run: its kind and the indices into `boundaries` of its first and last offset.
    let mut run: Option<(RegionKind, usize, usize)> = None;
    let mut close = |run: (RegionKind, usize, usize)| {
        let (kind, first, last) = run;
        let range = if override_is_inclusive(snapshot, window.start + boundaries[first], kind) {
            boundaries[first]..boundaries[last]
        } else {
            boundaries[first.saturating_sub(1)]..boundaries[(last + 1).min(boundaries.len() - 1)]
        };
        push(range, kind);
    };
    for (ix, &offset) in boundaries.iter().enumerate() {
        let kind = region_at(snapshot, window.start + offset);
        match (&mut run, kind) {
            (Some((open_kind, _, last)), Some(kind)) if *open_kind == kind => *last = ix,
            (_, kind) => {
                if let Some(open) = run.take() {
                    close(open);
                }
                run = kind.map(|kind| (kind, ix, ix));
            }
        }
    }
    if let Some(open) = run {
        close(open);
    }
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
/// ranges between their braces. Braces inside `regions` or in a character literal (`'{'`) do
/// not count; a block whose `}` is missing runs to the end of `text`.
fn enclosing_bodies(
    text: &str,
    offset: usize,
    regions: &[(Range<usize>, RegionKind)],
) -> Vec<Range<usize>> {
    let in_region = |ix: usize| {
        let next = regions.partition_point(|(range, _)| range.end <= ix);
        let in_region = regions
            .get(next)
            .is_some_and(|(range, _)| range.start <= ix);
        // A brace is one byte, so the quotes of a character literal sit right around it.
        let in_char_literal = text[..ix].ends_with('\'')
            && text
                .get(ix + 1..)
                .is_some_and(|rest| rest.starts_with('\''));
        in_region || in_char_literal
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

/// The text of a window and its comment and string regions (local to the text), read once and
/// reused by every step of a count whose window stays the same.
struct Scan {
    window: Range<usize>,
    text: String,
    regions: Vec<(Range<usize>, RegionKind)>,
}

impl Scan {
    fn new(snapshot: &MultiBufferSnapshot, window: Range<usize>) -> Self {
        let text: String = snapshot
            .text_for_range(MultiBufferOffset(window.start)..MultiBufferOffset(window.end))
            .collect();
        let regions = collect_regions(snapshot, window.clone(), &text);
        Self {
            window,
            text,
            regions,
        }
    }
}

/// One step from `offset`: the end of the sentence at or after it, or the start of the one
/// before it.
///
/// In code the model treats a block as one sentence, so the step first looks inside the
/// innermost `{ }` body around the caret, where the statements are, and widens to the next
/// enclosing body (and at last the whole window) while there is no sentence left that way.
fn step(snapshot: &MultiBufferSnapshot, scan: &Scan, offset: usize, forward: bool) -> usize {
    let Scan {
        window,
        text,
        regions,
    } = scan;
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
    let mut scan: Option<Scan> = None;
    for _ in 0..n.unsigned_abs() {
        let window = window_around(snapshot, pos);
        if scan.as_ref().is_none_or(|scan| scan.window != window) {
            scan = Some(Scan::new(snapshot, window));
        }
        let Some(current) = &scan else {
            break;
        };
        let next = step(snapshot, current, pos, forward);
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

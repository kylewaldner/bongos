//! Sentence motion (`forward-sentence` / `backward-sentence`) over plain text.
//!
//! The model never reads a buffer: the caller passes the text, a byte offset
//! and a [`SentenceContext`] describing the kind of text and the comment and
//! string regions (byte ranges in `text`, assumed sorted and non-overlapping;
//! invalid, out-of-range or overlapping ranges are ignored).
//!
//! The text is split into sentences (non-empty spans that start and end on
//! non-whitespace). Offsets are byte offsets on char boundaries; inputs are
//! clamped to the text length and floored to a char boundary.
//!
//! Edge cases:
//! - [`sentence_end`] returns the end of the sentence containing `offset` (or
//!   the next one when `offset` is in whitespace or exactly at a sentence
//!   end), so repeated calls advance. The end is just after the terminating
//!   punctuation (and closing char), or the last character of a statement;
//!   trailing whitespace is not included. With no sentence left it returns
//!   `text.len()`.
//! - [`sentence_start`] returns the start of the sentence that begins before
//!   `offset`, so repeated calls move back. With none it returns `0`.
//! - Empty text, or text with only whitespace, gives `0` / `len`.
//! - A blank line is never a sentence of its own, it only ends one.
//! - The text is scanned in full on every call (linear time).
//!
//! Rules by kind:
//! - Prose: a sentence ends after `.`, `?` or `!`, optionally followed by one
//!   closing char from `"')]}`, when followed by whitespace or the end of the
//!   text, or at a blank line. There is no abbreviation list.
//!   Comment regions inside prose use the comment rule below.
//! - Comment regions (any kind): prose, where line markers (`//`, `///`,
//!   `//!`, `/*`, `/**`, `*/`, `*`, `#` at a line start after optional
//!   whitespace) count as whitespace and a trailing `*/` is dropped.
//! - Code: a sentence is one statement. It ends at `;` or at a `}` that closes
//!   the statement's own bracket depth (both at depth zero or lower), at a
//!   blank line, or at a line end where the depth is back to zero, the line
//!   does not end with an operator, `,`, `(`, `[`, `{`, `=` or `->`, and the
//!   next non-blank line does not start with `.`, `?.`, `?:`, `&&`, `||` or an
//!   operator. A block such as a function body is therefore one sentence.
//!   String regions are opaque tokens of the statement (their brackets are
//!   ignored), trailing comment regions are ignored, and a comment region on
//!   its own line between statements is segmented as prose.
//! - Markdown: paragraphs and list items use the prose rule; a heading line,
//!   a fence line, a table row (`|`) each are a sentence of their own (the
//!   whole line, trimmed); lines inside a fenced block use the code rule. An
//!   unclosed fence runs to the end of the text. Regions are ignored.

use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextKind {
    Prose,
    Code,
    Markdown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionKind {
    Comment,
    String,
}

#[derive(Clone, Copy, Debug)]
pub struct SentenceContext<'a> {
    pub kind: TextKind,
    pub regions: &'a [(Range<usize>, RegionKind)],
}

/// Offset just after the end of the sentence at or after `offset`.
pub fn sentence_end(text: &str, offset: usize, ctx: &SentenceContext) -> usize {
    let offset = clamp(text, offset);
    segments(text, ctx)
        .iter()
        .find(|s| s.end > offset)
        .map_or(text.len(), |s| s.end)
}

/// Offset of the start of the sentence before `offset`.
pub fn sentence_start(text: &str, offset: usize, ctx: &SentenceContext) -> usize {
    let offset = clamp(text, offset);
    segments(text, ctx)
        .iter()
        .rev()
        .find(|s| s.start < offset)
        .map_or(0, |s| s.start)
}

fn clamp(text: &str, offset: usize) -> usize {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

type Region = (usize, usize, RegionKind);

fn clean_regions(text: &str, regions: &[(Range<usize>, RegionKind)]) -> Vec<Region> {
    let mut list: Vec<Region> = regions
        .iter()
        .filter(|(r, _)| {
            r.start < r.end
                && r.end <= text.len()
                && text.is_char_boundary(r.start)
                && text.is_char_boundary(r.end)
        })
        .map(|(r, k)| (r.start, r.end, *k))
        .collect();
    list.sort_by_key(|r| r.0);
    let mut out: Vec<Region> = Vec::new();
    for r in list {
        if out.last().is_none_or(|l| r.0 >= l.1) {
            out.push(r);
        }
    }
    out
}

fn segments(text: &str, ctx: &SentenceContext) -> Vec<Range<usize>> {
    let regions = clean_regions(text, ctx.regions);
    let mut out = Vec::new();
    match ctx.kind {
        TextKind::Prose => {
            let mut pos = 0;
            for &(s, e, k) in &regions {
                if k == RegionKind::Comment {
                    prose(text, pos, s, false, &mut out);
                    prose(text, s, e, true, &mut out);
                    pos = e;
                }
            }
            prose(text, pos, text.len(), false, &mut out);
        }
        TextKind::Code => code(text, 0, text.len(), &regions, &mut out),
        TextKind::Markdown => markdown(text, &regions, &mut out),
    }
    out.sort_by_key(|r| r.start);
    out.retain(|r| r.start < r.end);
    out
}

fn char_at(text: &str, i: usize) -> Option<char> {
    text.get(i..).and_then(|t| t.chars().next())
}

fn is_closing(c: char) -> bool {
    matches!(c, '"' | '\'' | ')' | ']' | '}')
}

const MARKERS: [&str; 8] = ["///", "//!", "//", "/**", "/*", "*/", "*", "#"];

/// Skips spaces, tabs and comment line markers starting at `i`.
fn skip_line_prefix(text: &str, mut i: usize, end: usize) -> usize {
    loop {
        while i < end && matches!(text.as_bytes()[i], b' ' | b'\t') {
            i += 1;
        }
        match MARKERS.iter().find(|m| text[i..end].starts_with(**m)) {
            Some(m) => i += m.len(),
            None => return i,
        }
    }
}

fn prose(text: &str, start: usize, mut end: usize, comment: bool, out: &mut Vec<Range<usize>>) {
    if comment {
        let trimmed = text[start..end].trim_end();
        if trimmed.ends_with("*/") {
            end = start + trimmed.len() - 2;
        }
    }
    let mut i = start;
    let mut at_line_start = true;
    let mut sentence: Option<usize> = None;
    let mut last_end = start;
    let mut newlines = 0;
    while i < end {
        if comment && at_line_start {
            at_line_start = false;
            i = skip_line_prefix(text, i, end);
            continue;
        }
        let Some(c) = char_at(text, i) else { break };
        if c == '\n' {
            newlines += 1;
            at_line_start = true;
            i += 1;
            continue;
        }
        if c.is_whitespace() {
            i += c.len_utf8();
            continue;
        }
        if newlines >= 2 {
            if let Some(s) = sentence.take() {
                out.push(s..last_end);
            }
        }
        newlines = 0;
        let begin = *sentence.get_or_insert(i);
        i += c.len_utf8();
        last_end = i;
        if matches!(c, '.' | '?' | '!') {
            let mut j = i;
            if let Some(n) = char_at(text, j).filter(|n| j < end && is_closing(*n)) {
                let k = j + n.len_utf8();
                if k >= end || char_at(text, k).is_some_and(char::is_whitespace) {
                    j = k;
                }
            }
            if j >= end || char_at(text, j).is_some_and(char::is_whitespace) {
                out.push(begin..j);
                sentence = None;
                last_end = j;
                i = j;
            }
        }
    }
    if let Some(s) = sentence {
        out.push(s..last_end);
    }
}

fn continues(text: &str, last_end: usize) -> bool {
    let s = &text[..last_end];
    if s.ends_with("++") || s.ends_with("--") {
        return false;
    }
    [
        "&&", "||", "->", "?:", "+", "-", "*", "/", "%", "=", ",", "(", "[", "{", ".",
    ]
    .iter()
    .any(|op| s.ends_with(op))
}

/// True when the next non-blank line (after `pos`) continues the statement.
fn next_continues(text: &str, pos: usize, end: usize) -> bool {
    let mut p = pos;
    let mut newlines = 0;
    while p < end {
        match char_at(text, p) {
            Some('\n') => newlines += 1,
            Some(c) if c.is_whitespace() => {}
            _ => break,
        }
        p += char_at(text, p).map_or(1, char::len_utf8);
    }
    if p >= end || newlines > 0 {
        return false;
    }
    let rest = &text[p..end];
    if rest.starts_with("//") || rest.starts_with("/*") {
        return false;
    }
    [
        "?.", "?:", "&&", "||", ".", "+", "-", "*", "/", "%", "=", "<", ">", "|", "&", "^",
    ]
    .iter()
    .any(|op| rest.starts_with(op))
}

fn code(text: &str, start: usize, end: usize, regions: &[Region], out: &mut Vec<Range<usize>>) {
    let regions: Vec<&Region> = regions
        .iter()
        .filter(|r| r.0 >= start && r.1 <= end)
        .collect();
    let mut next_region = 0;
    let mut stmt: Option<usize> = None;
    let mut depth = 0i32;
    let mut last_end = start;
    let mut line_nonblank = false;
    let mut line_start = start;
    let mut i = start;
    while i < end {
        if let Some(&&(rs, re, kind)) = regions.get(next_region) {
            if rs == i {
                next_region += 1;
                line_nonblank = true;
                match kind {
                    RegionKind::String => {
                        stmt.get_or_insert(i);
                        last_end = re;
                    }
                    RegionKind::Comment => {
                        let standalone = text[line_start..i].trim().is_empty();
                        if standalone && stmt.is_none() {
                            prose(text, rs, re, true, out);
                        }
                    }
                }
                i = re;
                continue;
            }
        }
        let Some(c) = char_at(text, i) else { break };
        let len = c.len_utf8();
        if c == '\n' {
            if let Some(s) = stmt {
                if !line_nonblank {
                    out.push(s..last_end);
                    stmt = None;
                    depth = 0;
                } else if depth == 0
                    && !continues(text, last_end)
                    && !next_continues(text, i + 1, end)
                {
                    out.push(s..last_end);
                    stmt = None;
                }
            }
            line_nonblank = false;
            line_start = i + 1;
            i += 1;
            continue;
        }
        if c.is_whitespace() {
            i += len;
            continue;
        }
        line_nonblank = true;
        let begin = *stmt.get_or_insert(i);
        i += len;
        last_end = i;
        match c {
            ';' if depth == 0 => {
                out.push(begin..i);
                stmt = None;
            }
            '(' | '[' | '{' => depth += 1,
            ')' | ']' => depth = (depth - 1).max(0),
            '}' => {
                depth -= 1;
                if depth <= 0 {
                    depth = 0;
                    out.push(begin..i);
                    stmt = None;
                }
            }
            _ => {}
        }
    }
    if let Some(s) = stmt {
        out.push(s..last_end);
    }
}

fn markdown(text: &str, regions: &[Region], out: &mut Vec<Range<usize>>) {
    let mut para: Option<(usize, usize)> = None;
    let mut fenced: Option<usize> = None;
    let mut ls = 0;
    while ls < text.len() {
        let le = text[ls..].find('\n').map_or(text.len(), |n| ls + n);
        let next = (le + 1).min(text.len());
        let line = &text[ls..le];
        let lead = line.len() - line.trim_start().len();
        let body = line.trim();
        let whole = ls + lead..ls + lead + body.len();
        let is_fence = body.starts_with("```") || body.starts_with("~~~");
        let flush = |para: &mut Option<(usize, usize)>, out: &mut Vec<Range<usize>>| {
            if let Some((s, e)) = para.take() {
                prose(text, s, e, false, out);
            }
        };
        if is_fence {
            flush(&mut para, out);
            match fenced.take() {
                Some(code_start) => code(text, code_start, ls, regions, out),
                None => fenced = Some(next),
            }
            out.push(whole);
        } else if fenced.is_some() {
        } else if body.is_empty() {
            flush(&mut para, out);
        } else if body.starts_with('#') || body.starts_with('|') {
            flush(&mut para, out);
            out.push(whole);
        } else {
            para = Some((para.map_or(ls, |p| p.0), le));
        }
        ls = next;
    }
    if let Some((s, e)) = para {
        prose(text, s, e, false, out);
    }
    if let Some(code_start) = fenced {
        code(text, code_start, text.len(), regions, out);
    }
}

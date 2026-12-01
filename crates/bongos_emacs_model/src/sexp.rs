//! Balanced-expression motion (`forward-sexp` / `backward-sexp`) over plain text.
//!
//! The model never reads a buffer: the caller passes the text, a byte offset
//! and two lists of byte ranges in `text`, the string regions and the comment
//! regions (assumed sorted and non-overlapping; ranges that are empty, out of
//! range, not on char boundaries or overlapping the previous one are ignored).
//! Offsets are byte offsets on char boundaries; the offset is clamped to the
//! text length and floored to a char boundary.
//!
//! An expression is one of:
//! - a bracketed group: `(`, `[` or `{` up to and including its matching
//!   closer (`<` is not a bracket). Brackets inside string or comment regions
//!   are ignored. A closer of the wrong kind is an error.
//! - a string region (the whole region, one expression).
//! - a symbol: a run of word chars (letters, digits, `_`, `$`), or, when the
//!   first char is another non-whitespace non-bracket char, a run of such
//!   punctuation chars. A symbol never extends into a string or comment
//!   region.
//!
//! Edge cases:
//! - Whitespace and comment regions are skipped before the expression.
//! - An error leaves the offset where it was (the caller keeps the cursor).
//!   [`SexpError`] is reported when the next expression would start with a
//!   closing bracket (forward) or an opening bracket (backward), when a group
//!   is unbalanced or mismatched, and when there is no expression left before
//!   the end (forward) or start (backward) of the text.
//! - A string region is only one expression when the scan meets its start
//!   (forward) or its end (backward); an offset strictly inside a string
//!   treats the text there as plain text.
//! - Empty text always reports the error.
//! - The text is scanned linearly from the offset.

use std::fmt;
use std::ops::Range;

/// The scan could not move over a complete expression.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SexpError;

impl fmt::Display for SexpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Containing expression ends prematurely")
    }
}

impl std::error::Error for SexpError {}

/// Returns the offset just after the next expression at or after `offset`.
pub fn forward_sexp(
    text: &str,
    strings: &[Range<usize>],
    comments: &[Range<usize>],
    offset: usize,
) -> Result<usize, SexpError> {
    forward_span(text, strings, comments, offset).map(|span| span.end)
}

/// Returns the offset of the start of the expression just before `offset`.
pub fn backward_sexp(
    text: &str,
    strings: &[Range<usize>],
    comments: &[Range<usize>],
    offset: usize,
) -> Result<usize, SexpError> {
    let scan = Scan::new(text, strings, comments);
    scan.backward(scan.clamp(offset))
}

/// Returns the span of the expression after `offset` (what [`forward_sexp`]
/// would jump over): it starts at the first expression char after skipping
/// whitespace and comments, and ends where [`forward_sexp`] returns. `None`
/// when [`forward_sexp`] reports an error.
pub fn sexp_range(
    text: &str,
    strings: &[Range<usize>],
    comments: &[Range<usize>],
    offset: usize,
) -> Option<Range<usize>> {
    forward_span(text, strings, comments, offset).ok()
}

fn forward_span(
    text: &str,
    strings: &[Range<usize>],
    comments: &[Range<usize>],
    offset: usize,
) -> Result<Range<usize>, SexpError> {
    let scan = Scan::new(text, strings, comments);
    scan.forward(scan.clamp(offset))
}

struct Scan<'a> {
    text: &'a str,
    strings: Vec<Range<usize>>,
    comments: Vec<Range<usize>>,
}

fn clean(text: &str, ranges: &[Range<usize>]) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    for range in ranges {
        let valid = range.start < range.end
            && range.end <= text.len()
            && text.is_char_boundary(range.start)
            && text.is_char_boundary(range.end)
            && out.last().is_none_or(|last| last.end <= range.start);
        if valid {
            out.push(range.clone());
        }
    }
    out
}

fn containing(ranges: &[Range<usize>], at: usize) -> Option<&Range<usize>> {
    ranges.iter().find(|range| range.contains(&at))
}

fn matching_close(open: char) -> Option<char> {
    match open {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        _ => None,
    }
}

fn matching_open(close: char) -> Option<char> {
    match close {
        ')' => Some('('),
        ']' => Some('['),
        '}' => Some('{'),
        _ => None,
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

impl<'a> Scan<'a> {
    fn new(text: &'a str, strings: &[Range<usize>], comments: &[Range<usize>]) -> Self {
        Self {
            text,
            strings: clean(text, strings),
            comments: clean(text, comments),
        }
    }

    fn clamp(&self, offset: usize) -> usize {
        let mut offset = offset.min(self.text.len());
        while !self.text.is_char_boundary(offset) {
            offset -= 1;
        }
        offset
    }

    fn in_region(&self, at: usize) -> bool {
        containing(&self.strings, at).is_some() || containing(&self.comments, at).is_some()
    }

    fn char_at(&self, at: usize) -> Option<char> {
        self.text[at..].chars().next()
    }

    fn char_before(&self, at: usize) -> Option<char> {
        self.text[..at].chars().next_back()
    }

    fn forward(&self, mut pos: usize) -> Result<Range<usize>, SexpError> {
        loop {
            if let Some(comment) = containing(&self.comments, pos) {
                pos = comment.end;
                continue;
            }
            match self.char_at(pos) {
                Some(c) if c.is_whitespace() => pos += c.len_utf8(),
                _ => break,
            }
        }
        let start = pos;
        let first = self.char_at(pos).ok_or(SexpError)?;
        if let Some(string) = self.strings.iter().find(|range| range.start == pos) {
            return Ok(start..string.end);
        }
        if matching_close(first).is_some() {
            return self.group_forward(pos).map(|end| start..end);
        }
        if matching_open(first).is_some() {
            return Err(SexpError);
        }
        let word = is_word(first);
        pos += first.len_utf8();
        while let Some(c) = self.char_at(pos) {
            let same = !c.is_whitespace()
                && matching_close(c).is_none()
                && matching_open(c).is_none()
                && is_word(c) == word
                && !self.in_region(pos);
            if !same {
                break;
            }
            pos += c.len_utf8();
        }
        Ok(start..pos)
    }

    fn group_forward(&self, mut pos: usize) -> Result<usize, SexpError> {
        let mut expected: Vec<char> = Vec::new();
        while let Some(c) = self.char_at(pos) {
            if let Some(region) = containing(&self.strings, pos)
                .or_else(|| containing(&self.comments, pos))
            {
                pos = region.end;
                continue;
            }
            pos += c.len_utf8();
            if let Some(close) = matching_close(c) {
                expected.push(close);
            } else if matching_open(c).is_some() {
                if expected.pop() != Some(c) {
                    return Err(SexpError);
                }
                if expected.is_empty() {
                    return Ok(pos);
                }
            }
        }
        Err(SexpError)
    }

    fn backward(&self, mut pos: usize) -> Result<usize, SexpError> {
        loop {
            let Some(c) = self.char_before(pos) else {
                return Err(SexpError);
            };
            let last = pos - c.len_utf8();
            if let Some(comment) = containing(&self.comments, last) {
                pos = comment.start;
            } else if c.is_whitespace() {
                pos = last;
            } else {
                break;
            }
        }
        let c = self.char_before(pos).ok_or(SexpError)?;
        let last = pos - c.len_utf8();
        if let Some(string) = self.strings.iter().find(|range| range.end == pos) {
            return Ok(string.start);
        }
        if matching_open(c).is_some() {
            return self.group_backward(pos);
        }
        if matching_close(c).is_some() {
            return Err(SexpError);
        }
        let word = is_word(c);
        let mut start = last;
        while let Some(p) = self.char_before(start) {
            let before = start - p.len_utf8();
            let same = !p.is_whitespace()
                && matching_close(p).is_none()
                && matching_open(p).is_none()
                && is_word(p) == word
                && !self.in_region(before);
            if !same {
                break;
            }
            start = before;
        }
        Ok(start)
    }

    fn group_backward(&self, mut pos: usize) -> Result<usize, SexpError> {
        let mut expected: Vec<char> = Vec::new();
        while let Some(c) = self.char_before(pos) {
            pos -= c.len_utf8();
            if let Some(region) =
                containing(&self.strings, pos).or_else(|| containing(&self.comments, pos))
            {
                pos = region.start;
                continue;
            }
            if let Some(open) = matching_open(c) {
                expected.push(open);
            } else if matching_close(c).is_some() {
                if expected.pop() != Some(c) {
                    return Err(SexpError);
                }
                if expected.is_empty() {
                    return Ok(pos);
                }
            }
        }
        Err(SexpError)
    }
}

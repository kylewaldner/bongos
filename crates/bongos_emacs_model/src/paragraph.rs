//! Paragraph range (`mark-paragraph` / `forward-paragraph` support) over plain
//! text.
//!
//! Paragraphs are separated by blank lines; a blank line is a line holding
//! only whitespace (or nothing). Offsets are byte offsets on char boundaries;
//! the offset is clamped to the text length and floored to a char boundary.
//!
//! Edge cases:
//! - [`paragraph_range`] starts at the first char of the paragraph's first
//!   line and ends after its last line's text, including that line's newline
//!   when there is one. Blank lines around the paragraph are not included.
//! - An offset inside a paragraph (including at the start of its first line
//!   or at the very end of its last line) gives that paragraph. An offset at
//!   the start of the empty line after the last line's newline counts as
//!   being on a blank line.
//! - An offset on a blank line gives the following paragraph, or the empty
//!   range `len..len` when no paragraph follows.
//! - Empty text, or text with only blank lines, gives `len..len`.
//! - A `\r\n` line end is handled like `\n`; the `\r` is part of the line.

use std::ops::Range;

/// Returns the byte range of the paragraph containing `offset` (or the next
/// one when `offset` is on a blank line), see the module docs.
pub fn paragraph_range(text: &str, offset: usize) -> Range<usize> {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    // Lines as (start, end_with_newline, is_blank).
    let mut lines: Vec<(usize, usize, bool)> = Vec::new();
    let mut start = 0;
    for piece in text.split_inclusive('\n') {
        let end = start + piece.len();
        lines.push((start, end, piece.trim().is_empty()));
        start = end;
    }
    // The line holding the offset: the last line starting at or before it.
    let Some(mut index) = lines.iter().rposition(|line| line.0 <= offset) else {
        return text.len()..text.len();
    };
    // An offset past the final newline sits on an imaginary empty line.
    if offset == text.len() && text.ends_with('\n') {
        return text.len()..text.len();
    }
    while index < lines.len() && lines[index].2 {
        index += 1;
    }
    if index == lines.len() {
        return text.len()..text.len();
    }
    let mut first = index;
    while first > 0 && !lines[first - 1].2 {
        first -= 1;
    }
    let mut last = index;
    while last + 1 < lines.len() && !lines[last + 1].2 {
        last += 1;
    }
    lines[first].0..lines[last].1
}

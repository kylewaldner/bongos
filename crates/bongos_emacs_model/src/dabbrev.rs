//! Dynamic abbreviation candidates (`dabbrev-expand`) over plain text.
//!
//! The model reads no buffers: the caller passes the prefix, the current
//! buffer's text with the cursor byte offset, and the texts of other buffers.
//! The cursor is clamped to the text length and floored to a char boundary.
//!
//! Edge cases:
//! - A word is a maximal run of letters, digits and `_`.
//! - A candidate is a word strictly longer than the prefix that starts with
//!   it (case-sensitive); the case of the found word is kept.
//! - Order: words before the cursor, nearest first; then words after the
//!   cursor, nearest first; then the other texts in the order given, each
//!   scanned front to back.
//! - The word being typed at the cursor (the word touching the cursor on
//!   either side, starting at or before the cursor and reaching it) is never a
//!   candidate; a word that merely starts at the cursor is a forward word.
//! - Duplicates are dropped, keeping the first occurrence in the order above;
//!   a word equal to the prefix is never a candidate.
//! - An empty prefix gives an empty list.

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Word spans (start, end) of `text` front to back.
fn words(text: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    for (i, c) in text.char_indices() {
        match (is_word(c), start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                out.push((s, i));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        out.push((s, text.len()));
    }
    out
}

/// Returns the expansion candidates for `prefix`, see the module docs.
pub fn candidates(prefix: &str, text: &str, cursor: usize, others: &[&str]) -> Vec<String> {
    if prefix.is_empty() {
        return Vec::new();
    }
    let mut cursor = cursor.min(text.len());
    while !text.is_char_boundary(cursor) {
        cursor -= 1;
    }
    let mut out: Vec<String> = Vec::new();
    let mut take = |word: &str| {
        if word.len() > prefix.len()
            && word.starts_with(prefix)
            && !out.iter().any(|seen| seen == word)
        {
            out.push(word.to_string());
        }
    };
    let spans = words(text);
    // The word touching the cursor (start < cursor <= end) is being typed.
    let typing = |span: &(usize, usize)| span.0 < cursor && cursor <= span.1;
    for span in spans.iter().rev().filter(|s| s.1 <= cursor || s.0 < cursor) {
        if !typing(span) {
            take(&text[span.0..span.1]);
        }
    }
    for span in spans.iter().filter(|s| s.0 >= cursor) {
        take(&text[span.0..span.1]);
    }
    for other in others {
        for span in words(other) {
            take(&other[span.0..span.1]);
        }
    }
    out
}

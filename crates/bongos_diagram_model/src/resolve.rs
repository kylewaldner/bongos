//! Resolving code bindings against the files they name.
//!
//! [`resolve`] reads a file's text and says whether a [`CodeBinding`] still points at its code
//! ([`Resolution::Ok`]), points at code that is now at other lines ([`Resolution::Moved`]) or can no
//! longer be found ([`Resolution::Stale`]). [`resolve_hunks`] does the same for a [`HunkBinding`],
//! which is never moved. Resolution never edits anything: the caller decides what to do with the
//! answer.
//!
//! Lines are compared exactly, except that a carriage return at the end of a line is ignored, in
//! the file and in the snippet, so a file saved with CRLF line endings resolves like the same file
//! with LF endings. Any other difference, trailing spaces included, is a difference.
//!
//! The rules, in order:
//!
//! 1. With a snippet: when the lines at the bound range equal the snippet, the binding is
//!    [`Resolution::Ok`].
//! 2. With a snippet: when the snippet's lines appear, together and in order, exactly once in the
//!    file, the binding is [`Resolution::Moved`] to them. Found more than once, or not at all, the
//!    symbol rule decides.
//! 3. The symbol rule: a *declaration line* of the symbol is a line holding the symbol as a whole
//!    word (its neighbors are not letters, digits or `_`) and one of the declaration words `fun`,
//!    `fn`, `class`, `def`, `interface`, `object`, `val`, `var`, `struct`, `enum`, `trait` or
//!    `func`, also as a whole word. A snippet that did not match is never `Ok`. When the symbol
//!    has exactly one declaration line and it lies inside the bound range (taken as written, even
//!    when it runs past the end of the file; an annotation line may come before the declaration),
//!    the code there changed in place and the binding is [`Resolution::Stale`] ("code at the bound
//!    lines changed"). When that one declaration line lies outside the bound range, the binding is
//!    moved to a range with the bound range's length (cut at the end of the file), placed so that
//!    the declaration line keeps its offset in the range: the offset is the index of the first
//!    snippet line that is a declaration line of the symbol, or 0 without one, and the range never
//!    starts before line 1. No declaration line, or several, is stale.
//! 4. Without a snippet (none or empty) the range and the symbol decide. With no symbol, a range
//!    inside the file is `Ok` and any other range is stale. With a symbol: one declaration line
//!    inside a range that is inside the file is `Ok` (several declaration lines elsewhere do not
//!    matter, the range picks one); otherwise exactly one declaration line in the whole file moves
//!    the binding there; otherwise (none, or several and none in range) it is stale.
//! 5. Anything else is stale, with a short reason.
//!
//! Known limits: a call site with the symbol and a declaration word on one line counts as a
//! declaration, and a move through the symbol after a changed snippet does not report that the
//! body changed.

use crate::format::{BindingState, CodeBinding, HunkBinding};

/// Whether a binding still points at its code, and where the code is now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// The code is where the binding says.
    Ok,
    /// The code was found at other lines.
    Moved {
        /// The new first line, 1-based.
        start_line: u32,
        /// The new last line, 1-based and inclusive.
        end_line: u32,
    },
    /// The code could not be found.
    Stale {
        /// Why, in a few words.
        reason: String,
    },
}

impl Resolution {
    /// The binding state this resolution is written as.
    pub fn state(&self) -> BindingState {
        match self {
            Resolution::Ok => BindingState::Ok,
            Resolution::Moved { .. } => BindingState::Moved,
            Resolution::Stale { .. } => BindingState::Stale,
        }
    }

    fn stale(reason: impl Into<String>) -> Self {
        Resolution::Stale {
            reason: reason.into(),
        }
    }
}

/// The words that make a line holding a symbol a declaration of it.
const DECLARATION_WORDS: &[&str] = &[
    "fun",
    "fn",
    "class",
    "def",
    "interface",
    "object",
    "val",
    "var",
    "struct",
    "enum",
    "trait",
    "func",
];

/// Resolves a code binding against the text of its file; see the module documentation for the
/// rules. Never panics, whatever the binding's numbers and the text.
pub fn resolve(binding: &CodeBinding, text: &str) -> Resolution {
    let lines: Vec<&str> = text.lines().map(strip_cr).collect();
    let snippet: Vec<&str> = binding
        .snippet()
        .iter()
        .map(|line| strip_cr(line))
        .collect();
    let symbol = binding
        .symbol
        .as_deref()
        .map(str::trim)
        .filter(|symbol| !symbol.is_empty());
    let bound = bound_range(binding.start_line, binding.end_line, lines.len());

    if snippet.is_empty() {
        return resolve_without_snippet(binding, &lines, bound, symbol);
    }

    if let Some((start, end)) = bound
        && lines[start..=end] == snippet[..]
    {
        return Resolution::Ok;
    }

    let found: Vec<usize> = if snippet.len() <= lines.len() {
        lines
            .windows(snippet.len())
            .enumerate()
            .filter(|(_, window)| *window == &snippet[..])
            .map(|(index, _)| index)
            .collect()
    } else {
        Vec::new()
    };
    if let [index] = found[..] {
        return moved(index, snippet.len(), lines.len());
    }

    let Some(symbol) = symbol else {
        return Resolution::stale(if found.is_empty() {
            "code not found"
        } else {
            "code found more than once"
        });
    };
    match declaration_lines(&lines, symbol)[..] {
        [index] => {
            if nominal_range(binding.start_line, binding.end_line)
                .is_some_and(|(start, end)| (start..=end).contains(&index))
            {
                Resolution::stale("code at the bound lines changed")
            } else {
                let length = range_length(binding).unwrap_or(snippet.len());
                let offset = snippet
                    .iter()
                    .position(|line| is_declaration_line(line, symbol))
                    .unwrap_or(0);
                moved(index.saturating_sub(offset), length, lines.len())
            }
        }
        [] => Resolution::stale(format!("code and symbol `{symbol}` not found")),
        _ => Resolution::stale(format!("symbol `{symbol}` declared more than once")),
    }
}

/// Resolves a code binding against its file's text, or `None` when the file does not exist: a
/// missing file is stale.
pub fn resolve_file(binding: &CodeBinding, text: Option<&str>) -> Resolution {
    match text {
        Some(text) => resolve(binding, text),
        None => Resolution::stale("file not found"),
    }
}

/// Resolves a code binding against the result of reading its file: a read error is stale, with the
/// error as the reason.
pub fn resolve_read(binding: &CodeBinding, read: Result<&str, &str>) -> Resolution {
    match read {
        Ok(text) => resolve(binding, text),
        Err(error) => Resolution::stale(format!("file could not be read: {error}")),
    }
}

/// Resolves a hunk binding against the pull request's current head commit: `Ok` when the head is
/// the one the hunks were read at, stale otherwise. Hunks are never moved.
pub fn resolve_hunks(binding: &HunkBinding, head: &str) -> Resolution {
    if binding.head == head {
        Resolution::Ok
    } else {
        Resolution::stale(format!(
            "head moved from {} to {}",
            short_head(&binding.head),
            short_head(head)
        ))
    }
}

fn resolve_without_snippet(
    binding: &CodeBinding,
    lines: &[&str],
    bound: Option<(usize, usize)>,
    symbol: Option<&str>,
) -> Resolution {
    let Some(symbol) = symbol else {
        return match bound {
            Some(_) => Resolution::Ok,
            None => Resolution::stale("lines outside the file"),
        };
    };
    let declarations = declaration_lines(lines, symbol);
    if let Some((start, end)) = bound {
        let inside = declarations
            .iter()
            .filter(|index| (start..=end).contains(*index))
            .count();
        if inside == 1 {
            return Resolution::Ok;
        }
    }
    match declarations[..] {
        [index] => {
            let length = range_length(binding).unwrap_or(1);
            moved(index, length, lines.len())
        }
        [] => Resolution::stale(format!("symbol `{symbol}` not found")),
        _ => Resolution::stale(format!("symbol `{symbol}` declared more than once")),
    }
}

/// The bound range as 0-based inclusive indexes into `line_count` lines, or `None` when it is not
/// a valid range inside them.
fn bound_range(start_line: u32, end_line: u32, line_count: usize) -> Option<(usize, usize)> {
    let (start, end) = nominal_range(start_line, end_line)?;
    (end < line_count).then_some((start, end))
}

/// The bound range as 0-based inclusive indexes, whatever the file's length, or `None` when the
/// start is 0 or after the end.
fn nominal_range(start_line: u32, end_line: u32) -> Option<(usize, usize)> {
    let start = usize::try_from(start_line).ok()?.checked_sub(1)?;
    let end = usize::try_from(end_line).ok()?.checked_sub(1)?;
    (start <= end).then_some((start, end))
}

/// The number of lines of the bound range, or `None` when the range is not valid.
fn range_length(binding: &CodeBinding) -> Option<usize> {
    if binding.start_line == 0 || binding.start_line > binding.end_line {
        return None;
    }
    usize::try_from(binding.end_line - binding.start_line)
        .ok()?
        .checked_add(1)
}

/// A move to `length` lines starting at the 0-based `index`, cut at the end of the file.
fn moved(index: usize, length: usize, line_count: usize) -> Resolution {
    let last = index
        .saturating_add(length.max(1) - 1)
        .min(line_count.saturating_sub(1))
        .max(index);
    Resolution::Moved {
        start_line: line_number(index),
        end_line: line_number(last),
    }
}

/// The 1-based line number of a 0-based index.
fn line_number(index: usize) -> u32 {
    u32::try_from(index.saturating_add(1)).unwrap_or(u32::MAX)
}

/// The 0-based indexes of the declaration lines of `symbol`.
fn declaration_lines(lines: &[&str], symbol: &str) -> Vec<usize> {
    lines
        .iter()
        .enumerate()
        .filter(|(_, line)| is_declaration_line(line, symbol))
        .map(|(index, _)| index)
        .collect()
}

fn is_declaration_line(line: &str, symbol: &str) -> bool {
    has_whole_word(line, symbol) && has_declaration_word(line)
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Whether `word` appears in `line` with no letter, digit or `_` right before or after it.
fn has_whole_word(line: &str, word: &str) -> bool {
    line.match_indices(word).any(|(at, _)| {
        let before = line[..at].chars().next_back();
        let after = line[at + word.len()..].chars().next();
        !before.is_some_and(is_word_char) && !after.is_some_and(is_word_char)
    })
}

/// Whether `line` holds one of [`DECLARATION_WORDS`] as a whole word.
fn has_declaration_word(line: &str) -> bool {
    line.split(|c: char| !is_word_char(c))
        .any(|word| DECLARATION_WORDS.contains(&word))
}

fn strip_cr(line: &str) -> &str {
    line.strip_suffix('\r').unwrap_or(line)
}

/// The first seven characters of a commit id.
fn short_head(head: &str) -> &str {
    match head.char_indices().nth(7) {
        Some((at, _)) => &head[..at],
        None => head,
    }
}

#[cfg(test)]
#[path = "resolve_tests.rs"]
mod tests;

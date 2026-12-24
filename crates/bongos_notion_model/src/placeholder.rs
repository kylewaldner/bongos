//! The markdown stand-in for a Notion block bongos cannot render: one link whose target names the
//! block. It reads as a link in a rich view and as plain text to anything else.

use crate::id::BlockId;

/// The start of every placeholder link target; the block id follows it.
pub const PLACEHOLDER_SCHEME: &str = "notion-block:";

const LABEL_OPEN: &str = "[Notion ";
const LABEL_CLOSE: &str = " (kept as is)](";

/// `[Notion <type words>: <label> (kept as is)](notion-block:<id>)`. Brackets and backslashes in
/// the label are escaped and line breaks become spaces, so the result is always one link.
pub fn placeholder_link(type_words: &str, label: &str, id: &BlockId) -> String {
    let mut escaped = String::with_capacity(label.len());
    for c in label.chars() {
        match c {
            '[' | ']' | '\\' => {
                escaped.push('\\');
                escaped.push(c);
            }
            '\n' | '\r' => escaped.push(' '),
            _ => escaped.push(c),
        }
    }
    format!("{LABEL_OPEN}{type_words}: {escaped}{LABEL_CLOSE}{PLACEHOLDER_SCHEME}{id})")
}

/// The block a line stands for, when the line is exactly one placeholder link.
pub fn parse_placeholder(line: &str) -> Option<BlockId> {
    let line = line.trim();
    let inner = line.strip_prefix(LABEL_OPEN)?.strip_suffix(')')?;
    let (label, id) = inner.rsplit_once(&format!("{LABEL_CLOSE}{PLACEHOLDER_SCHEME}"))?;
    if !has_balanced_label(label) {
        return None;
    }
    id.parse().ok()
}

/// The text between `[Notion ` and ` (kept as is)](` has no unescaped bracket, so the link ends
/// where the line says it does.
fn has_balanced_label(label: &str) -> bool {
    let mut escaped = false;
    for c in label.chars() {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '[' || c == ']' {
            return false;
        }
    }
    !escaped
}

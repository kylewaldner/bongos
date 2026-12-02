//! dabbrev-expand: completes the word before the cursor from words in the buffer, then in the
//! other open buffers, most recently used first. Repeating it cycles through the candidates.

use bongos_emacs_model::dabbrev::candidates;
use bongos_emacs_model::{Caret, Plan};
use collections::HashMap;
use editor::Editor;
use gpui::{Action as _, App, Entity, EntityId, Global, Window};
use multi_buffer::{MultiBufferOffset, ToOffset as _};
use workspace::item::ItemHandle as _;

use crate::actions::DabbrevExpand;
use crate::apply::{self, Command};
use crate::last_command;

const NONE: &str = "No dynamic expansion";
const EXHAUSTED: &str = "No further dynamic expansion";

/// One expansion in progress in an editor.
struct DabbrevState {
    /// Where the prefix starts.
    start: usize,
    /// The prefix that was expanded.
    prefix: String,
    /// The length of the text inserted after the prefix.
    inserted: usize,
    /// The full words to offer, in order.
    candidates: Vec<String>,
    /// The candidate now inserted; `candidates.len()` once the list ran out.
    index: usize,
}

impl DabbrevState {
    /// Where the expansion ends.
    fn end(&self) -> usize {
        self.start + self.prefix.len() + self.inserted
    }
}

#[derive(Default)]
struct DabbrevStates(HashMap<EntityId, DabbrevState>);

impl Global for DabbrevStates {}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The texts of the other editors open in the workspace, most recently used first.
fn other_texts(editor: &Entity<Editor>, cx: &App) -> Vec<String> {
    let Some(workspace) = editor.read(cx).workspace() else {
        return Vec::new();
    };
    let mut found: Vec<(usize, Entity<Editor>)> = Vec::new();
    for pane in workspace.read(cx).item_panes(cx) {
        let pane = pane.read(cx);
        for item in pane.items() {
            let Some(other) = item.act_as::<Editor>(cx) else {
                continue;
            };
            if other == *editor || found.iter().any(|(_, seen)| *seen == other) {
                continue;
            }
            let stamp = pane
                .activation_history()
                .iter()
                .filter(|entry| entry.entity_id == item.item_id())
                .map(|entry| entry.timestamp)
                .max()
                .unwrap_or(0);
            found.push((stamp, other));
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found
        .into_iter()
        .map(|(_, other)| other.read(cx).buffer().read(cx).snapshot(cx).text())
        .collect()
}

/// Replaces `range` with `text` as one transaction and puts the cursor after it.
fn replace(
    editor: &Entity<Editor>,
    window: &mut Window,
    cx: &mut App,
    name: &'static str,
    range: std::ops::Range<usize>,
    text: String,
) {
    let cursor = range.start + text.len();
    apply::run(editor, window, cx, Command::edit(name), |_, _| Plan {
        edits: vec![(range, text)],
        carets: vec![Caret::point(cursor)],
        ..Plan::default()
    });
}

pub(crate) fn dabbrev_expand_command(
    action: &DabbrevExpand,
    editor: &Entity<Editor>,
    window: &mut Window,
    cx: &mut App,
) {
    let name = action.name();
    let continuing = last_command::last_command(window, cx) == Some(name);
    let (text, cursor) = {
        let editor = editor.read(cx);
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let cursor = editor
            .selections
            .newest_anchor()
            .head()
            .to_offset(&snapshot)
            .0;
        (snapshot.text(), cursor)
    };
    let id = editor.entity_id();

    // The next step of an expansion in progress: the range to replace and the next remainder
    // (`None` once the candidates ran out), or `None` outright when it already ran out.
    let step = cx
        .default_global::<DabbrevStates>()
        .0
        .get_mut(&id)
        .filter(|state| continuing && state.end() == cursor)
        .map(|state| {
            if state.index >= state.candidates.len() {
                return None;
            }
            state.index += 1;
            let range = state.start + state.prefix.len()..state.end();
            let replacement = state
                .candidates
                .get(state.index)
                .map(|word| word[state.prefix.len()..].to_string());
            state.inserted = replacement.as_ref().map_or(0, String::len);
            Some((range, replacement))
        });
    if let Some(step) = step {
        match step {
            Some((range, Some(text))) => replace(editor, window, cx, name, range, text),
            Some((range, None)) => {
                replace(editor, window, cx, name, range, String::new());
                bongos_minibuffer::message(window, cx, EXHAUSTED);
            }
            None => bongos_minibuffer::message(window, cx, EXHAUSTED),
        }
        return;
    }

    let before = &text[..cursor.min(text.len())];
    let start = before
        .char_indices()
        .rev()
        .take_while(|(_, c)| is_word(*c))
        .last()
        .map_or(before.len(), |(ix, _)| ix);
    let prefix = before[start..].to_string();
    let others = other_texts(editor, cx);
    let other_refs: Vec<&str> = others.iter().map(String::as_str).collect();
    let found = candidates(&prefix, &text, cursor, &other_refs);
    let Some(first) = found.first() else {
        cx.default_global::<DabbrevStates>().0.remove(&id);
        bongos_minibuffer::message(window, cx, NONE);
        return;
    };
    let remainder = first[prefix.len()..].to_string();
    cx.default_global::<DabbrevStates>().0.insert(
        id,
        DabbrevState {
            start,
            inserted: remainder.len(),
            prefix,
            candidates: found,
            index: 0,
        },
    );
    replace(editor, window, cx, name, cursor..cursor, remainder);
}

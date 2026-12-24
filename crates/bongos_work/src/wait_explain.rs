//! The handler of the action `wait: explain`: asks which waiting item (in the minibuffer) and
//! opens why it waits in a read-only buffer. It says so in a toast while `wait_graph.enabled` is off.

use std::sync::Arc;

use bongos_wait_graph::{
    Explain, GraphSnapshot, OFF_TEXT, WaitGraph, explain, system_clock, take_explain_request,
    waiting_items,
};
use editor::Editor;
use gpui::{App, Context, Window};
use language::Point;
use workspace::Workspace;

use crate::BLOCKERS_TITLE;
use crate::OpenProjectRepos;
use crate::commands::show_toast;
use crate::modals::pick;
use crate::text_views::open_following_text;

/// The title of the buffer.
const TITLE: &str = "*Wait explain*";

/// Registers `wait: explain` on a workspace.
pub fn register(workspace: &mut Workspace) {
    workspace.register_action(explain_action);
}

/// The snapshot of the first open project that has one.
fn open_snapshot(cx: &App) -> Option<Arc<GraphSnapshot>> {
    OpenProjectRepos::listed(cx)
        .into_iter()
        .find_map(|loaded| WaitGraph::snapshot(&loaded.repo().location().id, cx))
}

/// Opens the read-only buffer that says why the item `item` (a key, label or id) waits.
pub fn open_explanation(
    workspace: &mut Workspace,
    item: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let snapshot = open_snapshot(cx);
    let now = system_clock()();
    let text = explain(snapshot.as_deref(), item, now).text;
    open_following_text(
        workspace,
        TITLE.to_string(),
        text.clone(),
        move |_| (text.clone(), true),
        window,
        cx,
    );
}

/// The blocker the point is in when the active item is the blockers buffer: the nearest
/// unindented line at or above the point, below the heading. It is the blocker's wait graph key
/// from its `item:` line when it has one (the display path above it is not a name the graph
/// knows), else the display path.
pub(crate) fn blocker_in(text: &str, row: usize) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let row = row.min(lines.len().checked_sub(1)?);
    let (at, name) = lines[..=row]
        .iter()
        .enumerate()
        .rev()
        .find(|(_, line)| !line.is_empty() && !line.starts_with(' '))
        .filter(|(at, line)| *at > 0 && !line.starts_with("Blockers of "))?;
    let key = lines[at + 1..]
        .iter()
        .take_while(|line| line.starts_with(' '))
        .find_map(|line| line.strip_prefix("  item: "));
    Some(key.unwrap_or(name).trim().to_string())
}

fn blocker_at_point(workspace: &Workspace, cx: &mut Context<Workspace>) -> Option<String> {
    let editor = workspace.active_item_as::<Editor>(cx)?;
    if editor.read(cx).buffer().read(cx).title(cx) != BLOCKERS_TITLE {
        return None;
    }
    let row = editor.update(cx, |editor, cx| {
        let snapshot = editor.display_snapshot(cx);
        editor.selections.newest::<Point>(&snapshot).head().row
    });
    blocker_in(&editor.read(cx).text(cx), row as usize)
}

fn explain_action(
    workspace: &mut Workspace,
    _: &Explain,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let item = take_explain_request(cx).or_else(|| blocker_at_point(workspace, cx));
    let Some(snapshot) = open_snapshot(cx) else {
        show_toast(workspace, OFF_TEXT.to_string(), cx);
        return;
    };
    if let Some(item) = item {
        open_explanation(workspace, &item, window, cx);
        return;
    }
    let (keys, labels): (Vec<String>, Vec<String>) = waiting_items(&snapshot).into_iter().unzip();
    if keys.is_empty() {
        show_toast(workspace, "Nothing is waiting".to_string(), cx);
        return;
    }
    pick(
        workspace,
        "Explain the wait of",
        labels,
        0,
        Box::new(move |index, workspace, window, cx| {
            open_explanation(workspace, &keys[index], window, cx);
        }),
        window,
        cx,
    );
}

#[cfg(test)]
mod tests {
    use super::blocker_in;

    const TEXT: &str = "Blockers of Ship\n\nUsage events\n  waits for: merged\n  state: open\n\nSearch index\n  state: open\n";

    #[test]
    fn explain_in_the_blockers_buffer_names_the_blocker_the_point_is_in() {
        assert_eq!(blocker_in(TEXT, 2).as_deref(), Some("Usage events"));
        assert_eq!(blocker_in(TEXT, 4).as_deref(), Some("Usage events"));
        assert_eq!(blocker_in(TEXT, 7).as_deref(), Some("Search index"));
        assert_eq!(blocker_in(TEXT, 0), None, "the heading names no blocker");
        assert_eq!(blocker_in(TEXT, 1), None);
        assert_eq!(blocker_in("", 0), None);
    }

    #[test]
    fn explain_in_the_blockers_buffer_prefers_the_graph_key_of_the_blocker() {
        let text = "Blockers of Ship\n\nStrip picker / step 1\n  state: open\n  arrival: needs you: an answer (as of 4 s ago)\n  item: task:t1a\n\nSearch index\n  state: open\n";
        assert_eq!(blocker_in(text, 3).as_deref(), Some("task:t1a"));
        assert_eq!(blocker_in(text, 5).as_deref(), Some("task:t1a"));
        // A blocker the graph knows nothing of keeps its display path.
        assert_eq!(blocker_in(text, 8).as_deref(), Some("Search index"));
    }
}

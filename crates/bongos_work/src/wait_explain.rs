//! The handler of the action `wait: explain`: asks which waiting item (in the minibuffer) and
//! opens why it waits in a read-only buffer. It says so in a toast while `wait_graph.enabled` is off.

use std::sync::Arc;

use bongos_wait_graph::{
    Explain, GraphSnapshot, OFF_TEXT, WaitGraph, explain, system_clock, waiting_items,
};
use gpui::{App, Context, Window};
use workspace::Workspace;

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

fn explain_action(
    workspace: &mut Workspace,
    _: &Explain,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(snapshot) = open_snapshot(cx) else {
        show_toast(workspace, OFF_TEXT.to_string(), cx);
        return;
    };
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
            let snapshot = open_snapshot(cx);
            let now = system_clock()();
            let text = explain(snapshot.as_deref(), &keys[index], now).text;
            open_following_text(
                workspace,
                TITLE.to_string(),
                text.clone(),
                move |_| (text.clone(), true),
                window,
                cx,
            );
        }),
        window,
        cx,
    );
}

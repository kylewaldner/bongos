//! The action `wait: explain`: asks which waiting item (in the minibuffer) and opens why it
//! waits in a read-only buffer. Unbound; it says so in a toast while `wait_graph.enabled` is off.

use std::sync::Arc;

use bongos_wait_graph_model::GraphSnapshot;
use bongos_work::OpenProjectRepos;
use gpui::{App, Context, Window, actions};
use workspace::Workspace;

use crate::{OFF_TEXT, WaitGraph, explain, system_clock, waiting_items};

actions!(
    wait,
    [
        /// Opens a buffer that says why a waiting item waits: its chain to where it ends.
        Explain,
    ]
);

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
        bongos_work::show_toast(workspace, OFF_TEXT.to_string(), cx);
        return;
    };
    let (keys, labels): (Vec<String>, Vec<String>) = waiting_items(&snapshot).into_iter().unzip();
    if keys.is_empty() {
        bongos_work::show_toast(workspace, "Nothing is waiting".to_string(), cx);
        return;
    }
    bongos_work::pick(
        workspace,
        "Explain the wait of",
        labels,
        0,
        Box::new(move |index, workspace, window, cx| {
            let snapshot = open_snapshot(cx);
            let now = system_clock()();
            let text = explain(snapshot.as_deref(), &keys[index], now).text;
            bongos_work::open_following_text(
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

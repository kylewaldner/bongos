//! `task: clear rebase` and the recheck of every stacked task when a window gains focus. The
//! checks themselves, and the state the store keeps, are in `rebase_engine`.

use bongos_work_model::commands as model;
use gpui::{App, Context};
use workspace::Workspace;

use crate::WorkStore;
use crate::actions::task;
use crate::commands::{show_toast, submit, with_task};
pub use crate::rebase_engine::RebaseState;

pub fn register(workspace: &mut Workspace) {
    workspace.register_action(|w, _: &task::ClearRebase, window, cx| clear_rebase(w, window, cx));
}

/// Rechecks every stacked task whenever a window becomes active.
pub(crate) fn observe_focus(cx: &mut App) {
    cx.observe_new(|_: &mut Workspace, window, cx| {
        let Some(window) = window else {
            return;
        };
        cx.observe_window_activation(window, |_, window, cx| {
            if !window.is_window_active() {
                return;
            }
            if let Some(store) = WorkStore::global(cx) {
                store.update(cx, |store, cx| store.refresh_rebase(cx));
            }
        })
        .detach();
    })
    .detach();
}

fn clear_rebase(workspace: &mut Workspace, window: &mut gpui::Window, cx: &mut Context<Workspace>) {
    let flagged: Vec<String> = WorkStore::global(cx)
        .map(|store| {
            store
                .read(cx)
                .rebase_states()
                .iter()
                .filter(|(_, state)| matches!(state, RebaseState::RebaseNeeded { .. }))
                .map(|(id, _)| id.clone())
                .collect()
        })
        .unwrap_or_default();
    with_task(
        workspace,
        window,
        cx,
        "Clear the rebase flag of which task?",
        "No task needs a rebase",
        move |task, _| task.id().is_some_and(|id| flagged.iter().any(|f| f == id)),
        Box::new(|id, workspace, window, cx| {
            let state =
                WorkStore::global(cx).and_then(|store| store.read(cx).rebase_state(&id).cloned());
            match state {
                Some(RebaseState::RebaseNeeded { parent_head }) => {
                    submit(workspace, window, cx, move |tree, ctx| {
                        model::clear_rebase(tree, ctx, &id, &parent_head)
                    })
                }
                _ => show_toast(workspace, format!("{id} no longer needs a rebase"), cx),
            }
        }),
    );
}

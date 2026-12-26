//! The buffer list: one `*Buffer List*` buffer in `buffer-list-mode` that shows every live
//! buffer. `buffer list: open` shows it in the active pane and `buffer list: bury` puts the
//! buffer the pane showed before back.
//!
//! Keys in the list: RET and o visit, n and p move, TAB folds, g refreshes, `,` cycles the sort,
//! `f m`, `f p` and `f s` filter, `/` narrows by name and F clears the filters. d marks a buffer
//! to kill, s to save, u unmarks it, and x runs the marks.

mod actions;
mod kind;
mod marks;
mod narrow;
mod tasks;
mod view;

#[cfg(test)]
mod actions_tests;
#[cfg(test)]
mod marks_tests;
#[cfg(test)]
mod narrow_tests;
#[cfg(test)]
mod open_tests;
#[cfg(test)]
mod quick_to_full_tests;
#[cfg(test)]
mod view_tests;

use bongos_buffers_core::live;
use gpui::{Action, App, Entity, Window, actions};
use schemars::JsonSchema;
use serde::Deserialize;
use util::ResultExt as _;
use workspace::Workspace;

pub use actions::{
    CHOOSE_HOST, ClearFilters, CycleShown, CycleSort, Execute, FilterMode, FilterProject, MarkKill,
    MarkSave, Narrow, Next, OpenFromSwitcher, Previous, Refresh, ToggleFold, Unmark, Visit,
    VisitOtherWindow,
};
pub use kind::{BUFFER_LIST_KIND, BUFFER_LIST_NAME, BufferListModel, list_buffer_id};
pub use marks::{LIST_KEPT, MARKS_RUNNING, NO_MARKS};
pub use narrow::FILTER_HOST;
pub use view::{BUFFER_LIST_MODE, BufferListView, buffer_list_view_of};

actions!(
    buffer_list,
    [
        /// Puts the buffer the pane showed before the buffer list back in the pane and hides the
        /// buffer list.
        Bury
    ]
);

#[cfg(debug_assertions)]
actions!(
    buffer_list,
    [
        /// Writes the lines of the buffer list to `buffer-list.txt` in the logs directory.
        Dump
    ]
);

/// Shows the buffer list in the active pane, making it first when none is live.
#[derive(PartialEq, Clone, Debug, Default, Deserialize, JsonSchema, Action)]
#[action(namespace = buffer_list)]
#[serde(deny_unknown_fields)]
pub struct Open {
    /// Only list the buffers whose names contain this text. Empty or missing lists them all.
    #[serde(default)]
    pub filter: Option<String>,
}

/// Registers the buffer list's mode and the handlers of its actions in every workspace.
pub fn init(cx: &mut App) {
    view::register_mode(cx);
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        actions::register(workspace);
        workspace.register_action(|_workspace, action: &Open, window, cx| {
            let filter = action.filter.clone();
            let workspace = cx.entity();
            // Showing a buffer updates the workspace, so it waits for this update to end.
            window.defer(cx, move |window, cx| open(&workspace, filter, window, cx));
        });
        workspace.register_action(|_, _: &Bury, window, cx| {
            let workspace = cx.entity();
            window.defer(cx, move |window, cx| bury(&workspace, window, cx));
        });
        #[cfg(debug_assertions)]
        workspace.register_action(|workspace, _: &Dump, _, cx| {
            let view = workspace
                .active_pane()
                .read(cx)
                .active_item()
                .and_then(|item| buffer_list_view_of(item.as_ref(), cx));
            if let Some(view) = view {
                view.read(cx).dump(cx).log_err();
            }
        });
    })
    .detach();
}

/// Runs `buffer list: open`: shows the buffer list in the active pane of `workspace`, after
/// setting its name filter to `filter`.
pub fn open(
    workspace: &Entity<Workspace>,
    filter: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some((id, model)) = kind::ensure_list_buffer(cx) else {
        return;
    };
    model.update(cx, |model, cx| {
        model.set_name_filter(filter.unwrap_or_default(), cx)
    });
    let pane = workspace.read(cx).active_pane().clone();
    let previous = pane
        .read(cx)
        .active_item()
        .and_then(|item| live::id_for_item(item.as_ref(), cx))
        .filter(|previous| *previous != id);
    live::show(id, workspace, &pane, window, cx);
    let Some(previous) = previous else {
        return;
    };
    let view = pane
        .read(cx)
        .active_item()
        .and_then(|item| buffer_list_view_of(item.as_ref(), cx));
    if let Some(view) = view {
        view.update(cx, |view, _| view.set_previous(previous));
    }
}

/// Runs `buffer list: bury`: shows the buffer the active pane showed before its buffer list,
/// when it is still live, then hides the buffer list's view.
pub fn bury(workspace: &Entity<Workspace>, window: &mut Window, cx: &mut App) {
    let pane = workspace.read(cx).active_pane().clone();
    let Some(item) = pane.read(cx).active_item() else {
        return;
    };
    let Some(view) = buffer_list_view_of(item.as_ref(), cx) else {
        return;
    };
    let previous = view.read(cx).previous();
    if let Some(previous) = previous
        && live::row(previous, cx).is_some()
    {
        live::show(previous, workspace, &pane, window, cx);
    }
    live::hide(item.as_ref(), window, cx);
}

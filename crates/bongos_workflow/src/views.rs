//! The views of workflows: the `workflow` actions and their palette filter, the command handlers,
//! the gate toasts, the run picker, the run view, the Runs panel and the status bar item. The
//! engine reaches them only through the paths its own modules re-export ([`crate::actions`],
//! [`crate::commands`], [`crate::gates`], [`crate::picker`], [`crate::run_view`],
//! [`crate::runs_panel`], [`crate::status_item`]) and through [`crate::ViewHooks`], which
//! [`install_views`] installs.

use std::rc::Rc;

use gpui::App;

use crate::engine::WorkflowEngine;
use crate::view_hooks::ViewHooks;

pub mod actions;
pub(crate) mod commands;
pub mod gates;
pub mod picker;
pub mod run_view;
pub mod runs_panel;
pub mod status_item;

/// The view half's init: installs the hooks that refresh the run views and watch the focus. When
/// the engine already exists, the focus is watched at once. Does nothing when hooks are installed.
pub(crate) fn install_views(cx: &mut App) {
    if ViewHooks::is_installed(cx) {
        return;
    }
    ViewHooks::install(
        ViewHooks {
            changed: None,
            refresh_views: Some(Rc::new(run_view::refresh_open_views)),
            observe_focus: Some(Rc::new(run_view::watch_focus)),
        },
        cx,
    );
    if let Some(engine) = cx.try_global::<WorkflowEngine>().cloned() {
        ViewHooks::call_observe_focus(&engine, cx);
    }
}

#[cfg(test)]
pub(crate) mod actions_tests;
#[cfg(test)]
mod commands_tests;

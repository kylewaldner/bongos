//! The views of workflows: the `workflow` actions and their palette filter, the command handlers,
//! the gate toasts, the run picker, the run view, the Runs view and the status bar item. The
//! engine, `bongos_workflow`, reaches them only through the [`ViewHooks`] that [`init`] installs.

use std::rc::Rc;

use bongos_workflow::{ViewHooks, WorkflowEngine};
use gpui::App;

pub mod actions;
mod commands;
pub mod gates;
pub mod picker;
pub mod run_view;
pub mod runs_panel;
pub mod status_item;
mod surface;

pub use actions::{
    WorkflowToast, action_types, init_palette, register, unattended_action_types, workflow,
};
pub use commands::set_run_at_point_provider;
pub use gates::{Announced, GateToast, Notice, run_notices};
pub use run_view::{RunView, active_run, focus_run, show};
pub use runs_panel::{RunsPanel, init_surface};
pub use status_item::WorkflowStatus;

/// The views' init: installs the hooks through which the engine refreshes the run views, watches
/// the focus and shows the gate toasts, and the palette filter of the `workflow` actions. Call
/// after `command_palette_hooks::init` and `bongos_workflow::init`.
pub fn init(cx: &mut App) {
    install_hooks(cx);
    init_palette(cx);
}

/// Installs the views' [`ViewHooks`]. When the engine already exists, the focus is watched at
/// once. Does nothing when hooks are installed.
pub(crate) fn install_hooks(cx: &mut App) {
    if ViewHooks::is_installed(cx) {
        return;
    }
    ViewHooks::install(
        ViewHooks {
            changed: None,
            refresh_views: Some(Rc::new(run_view::refresh_open_views)),
            observe_focus: Some(Rc::new(run_view::watch_focus)),
            on_event: Some(Rc::new(gates::on_event)),
        },
        cx,
    );
    if let Some(engine) = cx.try_global::<WorkflowEngine>().cloned() {
        run_view::watch_focus(&engine, cx);
    }
}

#[cfg(test)]
mod actions_tests;
#[cfg(test)]
mod commands_tests;
#[cfg(test)]
mod palette_gate_tests;
#[cfg(test)]
mod view_tests;

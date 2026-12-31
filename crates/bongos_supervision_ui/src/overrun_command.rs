//! The `overrun` actions: `overrun: explain` shows the focused run's estimate and its source, its
//! limit, its progress, its uncounted waits and which test fires (or why none does);
//! `overrun: status` lists the live runs with their elapsed time and limit, the recent overrun
//! lines and stops, and whether `heal.overrun_cancel` is on; `overrun: dismiss` marks the focused
//! run as legitimately long, as the person at the keyboard (the writer records it).
//!
//! The two that read change nothing. They are hidden from the command palette while
//! `supervision.enabled` is false, like the other supervision actions.

use std::any::TypeId;

use bongos_supervision_model::overrun;
use bongos_unattended_ui::decision_command::keyboard_context;
use gpui::{Context, Window, actions};
use settings::Settings as _;
use workspace::Workspace;

use crate::heal_command::HealCommand;
use crate::supervision_commands::{send_and_say, show_text, show_toast, source_or_toast};
use bongos_supervision::SupervisionSettings;
use bongos_supervision::supervision_source::SupervisionSource as _;
use bongos_supervision::watch::supervision_participant::system_clock;

actions!(
    overrun,
    [
        /// Explains the overrun tests of the run in front: its estimate, limit, progress and
        /// waits, and which test fires or why none does.
        Explain,
        /// Dismisses the run in front as legitimately long: it raises no further deadline line.
        Dismiss,
        /// Lists the live runs with their limits, the recent overrun lines and stops, and
        /// whether overrun stops are on.
        Status,
    ]
);

/// What the actions say when no run view is in front.
pub const NO_RUN_MESSAGE: &str = "Open the run view of a run first";

/// The actions of this module, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    vec![
        TypeId::of::<Explain>(),
        TypeId::of::<Dismiss>(),
        TypeId::of::<Status>(),
    ]
}

/// Registers the actions on a workspace.
pub fn register(workspace: &mut Workspace) {
    workspace.register_action(explain_action);
    workspace.register_action(dismiss_action);
    workspace.register_action(status_action);
}

fn thresholds(cx: &gpui::App) -> bongos_supervision_model::pass::Thresholds {
    let settings = SupervisionSettings::get_global(cx);
    settings
        .watch
        .thresholds(bongos_supervision::WatchContext::default())
}

fn explain_action(
    workspace: &mut Workspace,
    _: &Explain,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(source) = source_or_toast(workspace, cx) else {
        return;
    };
    let Some(run) = bongos_workflow_ui::run_view::active_run(workspace, cx) else {
        show_toast(workspace, NO_RUN_MESSAGE, cx);
        return;
    };
    let text = match source.watch_snapshot() {
        Some(snap) => overrun::explain(&snap, &run, &thresholds(cx), system_clock()()),
        None => "No watch snapshot has been written yet".to_string(),
    };
    show_text(format!("Overrun of {run}"), text, workspace, window, cx);
}

fn status_action(
    workspace: &mut Workspace,
    _: &Status,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(source) = source_or_toast(workspace, cx) else {
        return;
    };
    let now = system_clock()();
    let records: Vec<String> = match source.input(now, cx) {
        Ok(input) => {
            let mut rows: Vec<_> = input
                .rows
                .log
                .iter()
                .filter(|(_, row)| row.is_overrun_record())
                .collect();
            rows.sort_by_key(|(n, _)| std::cmp::Reverse(*n));
            rows.into_iter()
                .map(|(_, row)| format!("run {} ({}): {}", row.run, row.key, row.action))
                .collect()
        }
        Err(error) => {
            show_toast(workspace, &format!("{error:#}"), cx);
            return;
        }
    };
    let cancel_on = bongos_supervision::heal::heal_overrun::effective_overrun_cancel(
        &source.project_heal(),
        SupervisionSettings::get_global(cx).heal.overrun_cancel,
    );
    let snap = source.watch_snapshot();
    let text = overrun::status_text(snap.as_ref(), &thresholds(cx), now, &records, cancel_on);
    show_text("Overrun status".to_string(), text, workspace, window, cx);
}

fn dismiss_action(
    workspace: &mut Workspace,
    _: &Dismiss,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(source) = source_or_toast(workspace, cx) else {
        return;
    };
    let Some(run) = bongos_workflow_ui::run_view::active_run(workspace, cx) else {
        show_toast(workspace, NO_RUN_MESSAGE, cx);
        return;
    };
    let person = keyboard_context(window, cx).author.name;
    send_and_say(
        source.as_ref(),
        HealCommand::OverrunDismiss { run, person },
        |_, _, _, _| {},
        window,
        cx,
    );
}

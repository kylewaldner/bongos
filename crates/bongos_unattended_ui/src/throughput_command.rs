//! The command `ledger: throughput report`: the throughput report of the project's ledger in a
//! read-only buffer. It reads rows and starts no agent. With no prefix argument it covers the
//! time since the last dispatcher start; a prefix argument of `n` covers the last `n` hours. It is
//! hidden from the command palette while `unattended_runs.enabled` is false.

use std::any::TypeId;

use bongos_emacs::prefix_arg::{self, Meaning};
use bongos_unattended::UnattendedRunsSettings;
use bongos_unattended::ledger::throughput_in;
use bongos_unattended_model::throughput::Window;
use bongos_work::OpenProjectRepos;
use chrono::Utc;
use gpui::{Action as _, App, Context, Window as GpuiWindow, actions};
use settings::Settings as _;
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

use crate::wait_command::OFF_MESSAGE;

actions!(
    ledger,
    [
        /// Opens the throughput report of the project's ledger in a read-only buffer: finished
        /// items per hour per lane, idle gaps with their reasons, and routing recommendations.
        /// A prefix argument of n covers the last n hours.
        ThroughputReport,
    ]
);

/// The title of the report's buffer.
pub const TITLE: &str = "Throughput report";

/// What the command says without one project repository open.
pub const ONE_PROJECT_MESSAGE: &str = "Open one project repository to see its throughput";

/// The actions of this file, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    vec![TypeId::of::<ThroughputReport>()]
}

/// Declares what the action does with a prefix argument.
pub fn declare_prefix(cx: &mut App) {
    prefix_arg::declare(cx, ThroughputReport::name_for_type(), Meaning::Reads);
}

/// Registers the action on a workspace.
pub fn register(workspace: &mut Workspace) {
    workspace.register_action(throughput_action);
}

fn show_toast(workspace: &mut Workspace, message: &str, cx: &mut Context<Workspace>) {
    struct ThroughputToast;
    workspace.show_toast(
        Toast::new(
            NotificationId::unique::<ThroughputToast>(),
            message.to_string(),
        ),
        cx,
    );
}

fn throughput_action(
    workspace: &mut Workspace,
    _: &ThroughputReport,
    window: &mut GpuiWindow,
    cx: &mut Context<Workspace>,
) {
    let prefix = prefix_arg::take(window, cx);
    if !bongos_unattended::is_enabled(cx) {
        show_toast(workspace, OFF_MESSAGE, cx);
        return;
    }
    let repos = OpenProjectRepos::listed(cx);
    let [loaded] = repos.as_slice() else {
        show_toast(workspace, ONE_PROJECT_MESSAGE, cx);
        return;
    };
    let Some(state) = loaded.repo().state() else {
        show_toast(workspace, ONE_PROJECT_MESSAGE, cx);
        return;
    };
    let now = Utc::now();
    let window_of = prefix
        .map(|prefix| i64::from(prefix.value()))
        .filter(|hours| *hours > 0)
        .map(|hours| Window::last_hours(hours, now));
    let kinds = UnattendedRunsSettings::get_global(cx)
        .ledger_throughput_kinds
        .clone();
    match state.read(|read| throughput_in(read, window_of, &kinds, now)) {
        Ok(report) => bongos_lanes_ui::open_text_buffer(
            TITLE.to_string(),
            report.render(),
            workspace,
            window,
            cx,
        ),
        Err(error) => show_toast(workspace, &format!("{error:#}"), cx),
    }
}

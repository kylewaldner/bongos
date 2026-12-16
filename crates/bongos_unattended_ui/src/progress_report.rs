//! `supervision: progress report`: a plain summary of the ledger, answered in at most ten lines by
//! the shipped workflow `progress report`, and shown in a read-only buffer.
//!
//! The summary is built from ledger rows only ([`bongos_unattended_model::progress`]); the
//! workflow's one node has no tools and its prompt is the summary and one sentence, so no log
//! path, stream or transcript reaches the agent. The run is a project run of the process that
//! holds the project's writer; a window that is not the writer sends the command to it
//! (`WaitCommand::ProgressReport`) and gets the answer back. The agent's step is a ledger step row
//! of kind `Report` (the ledger builds it from the run).
//!
//! The action is hidden from the command palette while `unattended_runs.enabled` is false.
//!
//! The summary and the run of the report are in [`bongos_unattended::progress_engine`]; they are re-exported
//! here.

use std::any::TypeId;

use bongos_emacs::prefix_arg::{self, Meaning};
use bongos_engine_host::EngineAccesses;
use bongos_unattended::wait_engine::{OFF_MESSAGE, WaitCommand, send};
use gpui::{Action as _, App, Context, Window, actions};
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

use crate::throughput_command::ONE_PROJECT_MESSAGE;

pub use bongos_unattended::progress_engine::{
    ProgressInput, ProgressInputs, build_summary, run_report,
};

actions!(
    supervision,
    [
        /// Says in at most ten lines where the unattended runs stand: jobs, waits, pending
        /// decisions, lane states and failures, from the ledger. A prefix argument of n covers
        /// the last n hours; with none, the time since the last report (12 hours at first).
        ProgressReport,
    ]
);

/// The title of the report's buffer.
pub const TITLE: &str = "Progress report";

/// The file `supervision: progress report` writes in the logs directory of a debug build.
#[cfg(debug_assertions)]
pub const DUMP_FILE: &str = "progress-report.txt";

/// The actions of this file, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    vec![TypeId::of::<ProgressReport>()]
}

/// Declares what the action does with a prefix argument.
pub fn declare_prefix(cx: &mut App) {
    prefix_arg::declare(cx, ProgressReport::name_for_type(), Meaning::Reads);
}

/// Registers the action on a workspace.
pub fn register(workspace: &mut Workspace) {
    workspace.register_action(progress_action);
}

fn show_toast(workspace: &mut Workspace, message: &str, cx: &mut Context<Workspace>) {
    struct ProgressToast;
    workspace.show_toast(
        Toast::new(
            NotificationId::unique::<ProgressToast>(),
            message.to_string(),
        ),
        cx,
    );
}

#[cfg(debug_assertions)]
fn dump(text: &str) {
    let dir = paths::logs_dir();
    if let Err(error) =
        std::fs::create_dir_all(dir).and_then(|()| std::fs::write(dir.join(DUMP_FILE), text))
    {
        log::warn!("progress report: writing {DUMP_FILE}: {error}");
    }
}

fn progress_action(
    workspace: &mut Workspace,
    _: &ProgressReport,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let prefix = prefix_arg::take(window, cx);
    if !bongos_unattended::is_enabled(cx) {
        show_toast(workspace, OFF_MESSAGE, cx);
        return;
    }
    let Some(access) = EngineAccesses::only(cx) else {
        show_toast(workspace, ONE_PROJECT_MESSAGE, cx);
        return;
    };
    let hours = prefix
        .map(|prefix| i64::from(prefix.value()))
        .filter(|hours| *hours > 0);
    let sending = send(&access, &WaitCommand::ProgressReport { hours }, cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let answer = sending.await;
        workspace
            .update_in(cx, |workspace, window, cx| match answer {
                Ok(text) => {
                    #[cfg(debug_assertions)]
                    dump(&text);
                    bongos_lanes_ui::open_text_buffer(
                        TITLE.to_string(),
                        text,
                        workspace,
                        window,
                        cx,
                    );
                }
                Err(error) => show_toast(workspace, &format!("{error:#}"), cx),
            })
            .ok();
    })
    .detach();
}

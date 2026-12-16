//! The `wait` host command and the command `wait: probe now`.
//!
//! The host command namespace `wait` is served in the process that holds a project's writer: its
//! payload `{ "verb": "probe_now", "target": { "run" | "lane" | "trigger": <id> } }` rechecks that
//! wait now through the writer's [`UnattendedParticipant`]. A window that is the writer runs the
//! handler in this process; a client window and `bongos wait probe` send it to the writer
//! through `EngineAccess::extension`, so neither probes nor writes anything itself.
//!
//! `wait: probe now` (`wait::ProbeNow`) acts on the run of the active run view, else on the only
//! run of the project waiting on the environment. It is hidden from the command palette while
//! `unattended_runs.enabled` is false.
//!
//! The commands and their handler are in [`bongos_unattended::wait_engine`]; they are re-exported here.

use std::any::TypeId;

use bongos_engine_host::EngineAccesses;
use bongos_unattended::participant::ProbeTarget;
use bongos_work::OpenProjectRepos;
use command_palette_hooks::CommandPaletteFilter;
use gpui::{App, Context, Window, actions};
use settings::SettingsStore;
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

pub use bongos_unattended::wait_engine::{
    BY_COMMAND_LINE, OFF_MESSAGE, WAIT_NAMESPACE, WaitCommand, answer, attested_name,
    explain_reply, pass_judge, passed_text, register_host_command, send, send_judge_pass, unblock,
};

actions!(
    wait,
    [
        /// Rechecks the environment a run waits on now, instead of at its next recheck.
        ProbeNow,
    ]
);

/// What `wait: probe now` says when it finds no run to probe.
pub const NO_RUN_MESSAGE: &str =
    "Open the run view of a run that waits on the environment to probe it";

/// Every action of unattended runs, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    let mut types = vec![TypeId::of::<ProbeNow>()];
    types.extend(crate::decision_command::action_types());
    types.extend(crate::throughput_command::action_types());
    types.extend(crate::progress_report::action_types());
    types.extend(crate::ledger_view::action_types());
    types.extend(crate::routing_command::action_types());
    types
}

/// Hides the actions from the command palette while `unattended_runs.enabled` is false and shows
/// them while it is true. Call after `command_palette_hooks::init` and `bongos_unattended::init`.
pub fn init_palette(cx: &mut App) {
    sync_palette(cx);
    cx.observe_global::<SettingsStore>(sync_palette).detach();
}

fn sync_palette(cx: &mut App) {
    let enabled = bongos_unattended::is_enabled(cx);
    let types = action_types();
    CommandPaletteFilter::update_global(cx, |filter, _| {
        if enabled {
            filter.show_action_types(&types);
        } else {
            filter.hide_action_types(&types);
        }
    });
}

/// Registers the actions of unattended runs on a workspace: `wait: probe now`, and
/// `decision: accept` and `decision: overturn`.
pub fn register(workspace: &mut Workspace) {
    workspace.register_action(probe_now_action);
    crate::decision_command::register(workspace);
    crate::throughput_command::register(workspace);
    crate::progress_report::register(workspace);
    crate::ledger_view::register(workspace);
    crate::routing_command::register(workspace);
}

fn show_toast(workspace: &mut Workspace, message: &str, cx: &mut Context<Workspace>) {
    struct WaitToast;
    workspace.show_toast(
        Toast::new(NotificationId::unique::<WaitToast>(), message.to_string()),
        cx,
    );
}

/// The run `wait: probe now` acts on, with its project: the active run view's run, else the only
/// run of an open project that waits on the environment.
fn target_run(workspace: &Workspace, cx: &App) -> Option<(String, String)> {
    let index = bongos_workflow::live_run_index()?;
    if let Some(run) = bongos_workflow_ui::run_view::active_run(workspace, cx) {
        let project = index
            .project_of(&run)
            .map(|repo| repo.location().id.clone())?;
        return Some((project, run));
    }
    let engine = cx.try_global::<bongos_workflow::WorkflowEngine>()?;
    let mut waiting = OpenProjectRepos::listed(cx).into_iter().flat_map(|loaded| {
        let repo = loaded.repo().clone();
        engine
            .live_runs_under(&repo.location().files)
            .into_iter()
            .filter(|run| {
                index
                    .live_run(run)
                    .is_some_and(|live| !live.state.env_waits.is_empty())
            })
            .map(move |run| (repo.location().id.clone(), run))
            .collect::<Vec<_>>()
    });
    match (waiting.next(), waiting.next()) {
        (Some(only), None) => Some(only),
        _ => None,
    }
}

fn probe_now_action(
    workspace: &mut Workspace,
    _: &ProbeNow,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !bongos_unattended::is_enabled(cx) {
        show_toast(workspace, OFF_MESSAGE, cx);
        return;
    }
    // In the Ledger view the row at point is the target.
    if let Some(view) = workspace.active_item_as::<crate::LedgerView>(cx) {
        view.update(cx, |view, cx| view.probe_now(cx));
        return;
    }
    let Some((project, run)) = target_run(workspace, cx) else {
        show_toast(workspace, NO_RUN_MESSAGE, cx);
        return;
    };
    let Some(access) = EngineAccesses::get(&project, cx) else {
        show_toast(workspace, "The project has no engine to probe with", cx);
        return;
    };
    let sending = send(
        &access,
        &WaitCommand::ProbeNow {
            target: ProbeTarget::Run(run),
        },
        cx,
    );
    cx.spawn_in(window, async move |workspace, cx| {
        let message = match sending.await {
            Ok(message) => message,
            Err(error) => format!("{error:#}"),
        };
        workspace
            .update(cx, |workspace, cx| show_toast(workspace, &message, cx))
            .ok();
    })
    .detach();
}

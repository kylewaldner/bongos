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

use std::any::TypeId;
use std::rc::Rc;

use anyhow::{Result, anyhow, bail};
use bongos_engine_host::{EngineAccess, EngineAccesses, HostCommands, HostHandler, MOVING_REFUSAL};
use bongos_project_repo::PeerIdentity;
use bongos_work::OpenProjectRepos;
use command_palette_hooks::CommandPaletteFilter;
use gpui::{App, AppContext as _, Context, Task, Window, actions};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use settings::SettingsStore;
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

use crate::participant::ProbeTarget;

actions!(
    wait,
    [
        /// Rechecks the environment a run waits on now, instead of at its next recheck.
        ProbeNow,
    ]
);

/// The namespace of the host command.
pub const WAIT_NAMESPACE: &str = "wait";

/// What the command and the host command say while `unattended_runs.enabled` is false.
pub const OFF_MESSAGE: &str = "unattended runs are off (unattended_runs.enabled)";

/// What `wait: probe now` says when it finds no run to probe.
pub const NO_RUN_MESSAGE: &str =
    "Open the run view of a run that waits on the environment to probe it";

/// The commands of the `wait` namespace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verb", rename_all = "snake_case")]
pub enum WaitCommand {
    /// Recheck the wait of `target` now.
    ProbeNow { target: ProbeTarget },
}

impl WaitCommand {
    /// The command as the payload of `EngineAccess::extension`.
    pub fn payload(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// Every action of unattended runs, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    vec![TypeId::of::<ProbeNow>()]
}

/// Hides the actions from the command palette while `unattended_runs.enabled` is false and shows
/// them while it is true. Call after `command_palette_hooks::init` and [`crate::init`].
pub fn init_palette(cx: &mut App) {
    sync_palette(cx);
    cx.observe_global::<SettingsStore>(sync_palette).detach();
}

fn sync_palette(cx: &mut App) {
    let enabled = crate::is_enabled(cx);
    let types = action_types();
    CommandPaletteFilter::update_global(cx, |filter, _| {
        if enabled {
            filter.show_action_types(&types);
        } else {
            filter.hide_action_types(&types);
        }
    });
}

/// Serves the `wait` commands of the command line and of client windows.
pub fn register_host_command(cx: &mut App) {
    let handler: HostHandler = Rc::new(|payload, peer, cx| handle(payload, peer, cx));
    HostCommands::register(WAIT_NAMESPACE, handler, cx);
}

/// The project the command being served is for: the one the host dispatches it for, else the
/// only project this process holds a writer of.
fn serving_project(cx: &App) -> Result<String> {
    if let Some(project) = HostCommands::dispatching_project(cx) {
        return Ok(project);
    }
    let mut writers = OpenProjectRepos::listed(cx)
        .into_iter()
        .map(|loaded| loaded.repo().clone())
        .filter(|repo| repo.state().and_then(|state| state.writer()).is_some());
    match (writers.next(), writers.next()) {
        (Some(repo), None) => Ok(repo.location().id.clone()),
        _ => bail!("open exactly one project repository to serve this command"),
    }
}

fn handle(payload: Value, _peer: &PeerIdentity, cx: &mut App) -> Task<Result<Value>> {
    let started = (|| {
        if !crate::is_enabled(cx) {
            bail!(OFF_MESSAGE);
        }
        let command: WaitCommand = serde_json::from_value(payload)
            .map_err(|error| anyhow!("reading the wait command: {error}"))?;
        let project = serving_project(cx)?;
        // The participant is set up as the setting turns on: a command that comes first is
        // asked again.
        let participant = crate::participant(cx).ok_or_else(|| anyhow!(MOVING_REFUSAL))?;
        Ok((command, project, participant))
    })();
    let (command, project, participant) = match started {
        Ok(started) => started,
        Err(error) => return Task::ready(Err(error)),
    };
    match command {
        WaitCommand::ProbeNow { target } => {
            let probing = participant.probe_now(&project, target, cx);
            cx.background_spawn(async move { Ok(json!({ "message": probing.await? })) })
        }
    }
}

/// Sends `command` to the writer of `access`'s project (or runs it here, in the writer) and says
/// what it answered.
pub fn send(access: &EngineAccess, command: &WaitCommand, cx: &mut App) -> Task<Result<String>> {
    let sending = access.extension(WAIT_NAMESPACE, command.payload(), cx);
    cx.background_spawn(async move {
        let answer = sending.await?;
        Ok(answer
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Probed")
            .to_string())
    })
}

/// Registers the actions on a workspace.
pub fn register(workspace: &mut Workspace) {
    workspace.register_action(probe_now_action);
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
    if let Some(run) = bongos_workflow::run_view::active_run(workspace, cx) {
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
    if !crate::is_enabled(cx) {
        show_toast(workspace, OFF_MESSAGE, cx);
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

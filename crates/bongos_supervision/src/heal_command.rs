//! The `supervision` host command of healing and the actions `heal: toggle`, `heal: pause` and
//! `heal: resume`.
//!
//! The heal rows of a project live in its writer's state, so the commands change them only in
//! the process that holds the writer. A window that is the writer runs them here; a client window
//! sends the host command `supervision` through `EngineAccess::extension`, and writes nothing
//! itself. The commands write the override and pause rows and never create a person's context
//! (the coordinator records no author), so they need no entry in the person-context allowlist.
//!
//! The actions are hidden from the command palette while `supervision.enabled` is false.

use std::any::TypeId;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::{Result, anyhow, bail};
use bongos_engine_host::{EngineAccess, EngineAccesses, HostCommands, HostHandler};
use command_palette_hooks::CommandPaletteFilter;
use gpui::{App, Context, Task, Window, actions};
use serde_json::{Value, json};
use settings::{Settings as _, SettingsStore};
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

use crate::SupervisionSettings;
use bongos_supervision_model::heal::HealNow;

use crate::heal_hub::{HealHub, HealHubGlobal};

pub use crate::heal_command_engine::{
    HealCommand, MUTE_AUTHOR, NO_RUN_MESSAGE, OFF_MESSAGE, SUPERVISION_COMMAND_NAMESPACE, apply,
    apply_with, now_message, roll_message,
};

actions!(
    heal,
    [
        /// Turns healing on or off for the run of the active run view.
        Toggle,
        /// Stops new heals from starting; a run or a running heal goes on.
        Pause,
        /// Lets heals start again after `heal: pause`.
        Resume,
        /// Starts a heal of the run in front now, as the person at the keyboard.
        Now,
    ]
);

fn enabled(cx: &App) -> bool {
    SupervisionSettings::try_get(cx).is_some_and(|settings| settings.enabled)
}

/// The actions of this module, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    vec![
        TypeId::of::<Toggle>(),
        TypeId::of::<Pause>(),
        TypeId::of::<Resume>(),
        TypeId::of::<Now>(),
    ]
}

/// Serves the `supervision` healing commands of client windows, in the process that holds the
/// writer.
pub fn register_host_command(hub: Arc<HealHub>, cx: &mut App) {
    let handler: HostHandler = Rc::new(move |payload, peer, cx| handle(&hub, payload, peer, cx));
    HostCommands::register(SUPERVISION_COMMAND_NAMESPACE, handler, cx);
}

fn handle(
    hub: &HealHub,
    payload: Value,
    peer: &bongos_project_repo::PeerIdentity,
    cx: &mut App,
) -> Task<Result<Value>> {
    let answer = (|| {
        if !enabled(cx) {
            bail!(OFF_MESSAGE);
        }
        let command: HealCommand = serde_json::from_value(payload)
            .map_err(|error| anyhow!("reading the heal command: {error}"))?;
        let project = HostCommands::dispatching_project(cx)
            .ok_or_else(|| anyhow!("no project to serve the command for"))?;
        match &command {
            HealCommand::RollApply { person } => {
                let roll = hub.roll(&project).ok_or_else(|| {
                    anyhow!("this process does not hold the roll of project {project}")
                })?;
                let applied = roll
                    .apply(crate::Agreement::Client { person, peer })
                    .map_err(|error| anyhow!(error))?;
                return Ok(json!({ "message": roll_message(&applied) }));
            }
            HealCommand::RollMark {
                seq,
                reason,
                person,
            } => {
                if !peer.may_attest_person() || person.trim().is_empty() {
                    bail!("only a person at a window marks a change");
                }
                let roll = hub.roll(&project).ok_or_else(|| {
                    anyhow!("this process does not hold the roll of project {project}")
                })?;
                let author =
                    crate::supervision_source::recorded_author_of(&project, &roll, *seq, cx)?;
                let message = roll
                    .mark_safe(*seq, person, reason, author.as_ref())
                    .map_err(|error| anyhow!(error))?;
                return Ok(json!({ "message": message }));
            }
            HealCommand::HealNow(now) if !peer.may_attest_person() && now.person.is_some() => {
                bail!("only a person at a window heals as a person");
            }
            HealCommand::OverrunDismiss { .. } if !peer.may_attest_person() => {
                bail!("only a person at a window dismisses an overrun");
            }
            HealCommand::HandOff if hub.hand_off().is_none() => {
                let path = crate::supervision_source::write_hand_off_of(&project, cx)?;
                return Ok(json!({
                    "message": format!("Hand-off written to {}", path.display()),
                    "path": path,
                }));
            }
            _ => {}
        }
        let coordinator = hub
            .coordinator(&project)
            .ok_or_else(|| anyhow!("this process does not hold the writer of project {project}"))?;
        let hand_off = hub.hand_off();
        let message = apply_with(&command, &coordinator, hand_off.as_deref())?;
        let path = message.strip_prefix("Hand-off written to ");
        Ok(json!({ "message": message, "path": path }))
    })();
    Task::ready(answer)
}

/// Hides the actions from the command palette while `supervision.enabled` is false and shows
/// them while it is true. Call after `command_palette_hooks::init` and [`crate::init`].
pub fn init_palette(cx: &mut App) {
    sync_palette(cx);
    cx.observe_global::<SettingsStore>(sync_palette).detach();
}

fn sync_palette(cx: &mut App) {
    let on = enabled(cx);
    let mut types = action_types();
    types.extend(crate::supervision_commands::action_types());
    types.extend(crate::overrun_command::action_types());
    types.extend(crate::roll_command::action_types());
    CommandPaletteFilter::update_global(cx, |filter, _| {
        if on {
            filter.show_action_types(&types);
        } else {
            filter.hide_action_types(&types);
        }
    });
}

/// Registers the actions on a workspace.
pub fn register(workspace: &mut Workspace) {
    workspace.register_action(toggle_action);
    workspace.register_action(pause_action);
    workspace.register_action(resume_action);
    workspace.register_action(now_action);
}

fn show_toast(workspace: &mut Workspace, message: &str, cx: &mut Context<Workspace>) {
    struct HealToast;
    workspace.show_toast(
        Toast::new(NotificationId::unique::<HealToast>(), message.to_string()),
        cx,
    );
}

/// Sends `command` to the writer of `access`'s project and toasts what it answered.
fn send(
    access: EngineAccess,
    command: HealCommand,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let sending = access.extension(SUPERVISION_COMMAND_NAMESPACE, command.payload(), cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let message = match sending.await {
            Ok(answer) => answer
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Done")
                .to_string(),
            Err(error) => format!("{error:#}"),
        };
        workspace
            .update(cx, |workspace, cx| show_toast(workspace, &message, cx))
            .ok();
    })
    .detach();
}

/// The engine access of the project of the run in front, and the run; a toast says why not.
fn run_in_front(
    workspace: &mut Workspace,
    cx: &mut Context<Workspace>,
) -> Option<(EngineAccess, String)> {
    if !enabled(cx) {
        show_toast(workspace, OFF_MESSAGE, cx);
        return None;
    }
    let target = bongos_workflow_ui::run_view::active_run(workspace, cx).and_then(|run| {
        let index = bongos_workflow::live_run_index()?;
        let project = index
            .project_of(&run)
            .map(|repo| repo.location().id.clone())?;
        Some((project, run))
    });
    let Some((project, run)) = target else {
        show_toast(workspace, NO_RUN_MESSAGE, cx);
        return None;
    };
    let Some(access) = EngineAccesses::get(&project, cx) else {
        show_toast(
            workspace,
            "The project has no engine to toggle healing with",
            cx,
        );
        return None;
    };
    Some((access, run))
}

fn toggle_action(
    workspace: &mut Workspace,
    _: &Toggle,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some((access, run)) = run_in_front(workspace, cx) {
        send(access, HealCommand::HealToggle { run }, window, cx);
    }
}

fn now_action(
    workspace: &mut Workspace,
    _: &Now,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some((access, run)) = run_in_front(workspace, cx) {
        let person = bongos_unattended_ui::decision_command::keyboard_context(window, cx)
            .author
            .name;
        let now = HealNow {
            run,
            person: Some(person),
            allow_edit: false,
        };
        send(access, HealCommand::HealNow(now), window, cx);
    }
}

fn only_project(workspace: &mut Workspace, cx: &mut Context<Workspace>) -> Option<EngineAccess> {
    if !enabled(cx) {
        show_toast(workspace, OFF_MESSAGE, cx);
        return None;
    }
    let access = EngineAccesses::only(cx);
    if access.is_none() {
        show_toast(
            workspace,
            "Open one project repository to pause or resume healing",
            cx,
        );
    }
    access
}

fn pause_action(
    workspace: &mut Workspace,
    _: &Pause,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(access) = only_project(workspace, cx) {
        send(access, HealCommand::HealPause, window, cx);
    }
}

fn resume_action(
    workspace: &mut Workspace,
    _: &Resume,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(access) = only_project(workspace, cx) {
        send(access, HealCommand::HealResume, window, cx);
    }
}

/// Registers the hub of this process and its host command; what [`crate::init`] calls.
pub(crate) fn install(cx: &mut App) {
    let hub = HealHubGlobal::get(cx);
    register_host_command(hub, cx);
}

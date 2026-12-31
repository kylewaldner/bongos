//! The writer's side of the `supervision` host command of healing: the process that holds a
//! project's writer serves the commands client windows send through `EngineAccess::extension`.
//! Names no UI crate, so an engine host without windows serves them too.

use std::rc::Rc;
use std::sync::Arc;

use anyhow::{Result, anyhow, bail};
use bongos_engine_host::{HostCommands, HostHandler};
use gpui::{App, Task};
use serde_json::{Value, json};
use settings::Settings as _;

use crate::SupervisionSettings;
use crate::core::heal_hub::{HealHub, HealHubGlobal};
use crate::heal::heal_command_engine::{
    HealCommand, OFF_MESSAGE, SUPERVISION_COMMAND_NAMESPACE, apply,
};
use crate::heal::heal_coordinator::Coordinator;

fn enabled(cx: &App) -> bool {
    SupervisionSettings::try_get(cx).is_some_and(|settings| settings.enabled)
}

/// Answers the commands of the roll (`roll: apply`, `roll: mark`) for a project; `None` for a
/// command that is not the roll's.
pub(crate) type RollCommands = Rc<
    dyn Fn(
        &HealCommand,
        &str,
        &bongos_project_repo::PeerIdentity,
        &mut App,
    ) -> Option<Result<Value>>,
>;

/// Serves the `supervision` healing commands of client windows, in the process that holds the
/// writer; the roll's commands go to `roll`.
pub(crate) fn register_host_command(hub: Arc<HealHub>, roll: RollCommands, cx: &mut App) {
    let handler: HostHandler =
        Rc::new(move |payload, peer, cx| handle(&hub, &roll, payload, peer, cx));
    HostCommands::register(SUPERVISION_COMMAND_NAMESPACE, handler, cx);
}

fn handle(
    hub: &HealHub,
    roll: &RollCommands,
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
        if let Some(answer) = roll(&command, &project, peer, cx) {
            return answer;
        }
        match &command {
            HealCommand::HealNow(now) if !peer.may_attest_person() && now.person.is_some() => {
                bail!("only a person at a window heals as a person");
            }
            HealCommand::OverrunDismiss { .. } if !peer.may_attest_person() => {
                bail!("only a person at a window dismisses an overrun");
            }
            // Writing the hand-off reads the app, so it is written here, not by the project
            // port's `write_hand_off`.
            HealCommand::HandOff => {
                let path = crate::supervision_source::write_hand_off_of(&project, cx)?;
                return Ok(json!({
                    "message": format!("Hand-off written to {}", path.display()),
                    "path": path,
                }));
            }
            _ => {}
        }
        let coordinator = hub
            .coordinator_of::<Coordinator>(&project)
            .ok_or_else(|| anyhow!("this process does not hold the writer of project {project}"))?;
        let message = apply(&command, &coordinator)?;
        let path = message.strip_prefix("Hand-off written to ");
        Ok(json!({ "message": message, "path": path }))
    })();
    Task::ready(answer)
}

/// Registers the hub of this process and its host command, with the roll's commands answered by
/// `roll`; what [`crate::init`] calls.
pub(crate) fn install(roll: RollCommands, cx: &mut App) {
    let hub = HealHubGlobal::get(cx);
    register_host_command(hub, roll, cx);
}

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
use crate::heal_command_engine::{
    HealCommand, OFF_MESSAGE, SUPERVISION_COMMAND_NAMESPACE, apply_with, roll_message,
};
use crate::heal_hub::{HealHub, HealHubGlobal};

fn enabled(cx: &App) -> bool {
    SupervisionSettings::try_get(cx).is_some_and(|settings| settings.enabled)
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
    // An answer that waits for the definitions to be read off the main thread.
    let mut later = None;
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
                let writing = crate::supervision_source::write_hand_off_when_read(&project, cx);
                later = Some(cx.spawn(async move |_| {
                    let path = writing.await?;
                    Ok(json!({
                        "message": format!("Hand-off written to {}", path.display()),
                        "path": path,
                    }))
                }));
                return Ok(Value::Null);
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
    later.unwrap_or_else(|| Task::ready(answer))
}

/// Registers the hub of this process and its host command; what [`crate::init`] calls.
pub(crate) fn install(cx: &mut App) {
    let hub = HealHubGlobal::get(cx);
    register_host_command(hub, cx);
}

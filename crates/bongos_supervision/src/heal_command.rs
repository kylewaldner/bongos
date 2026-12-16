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
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use settings::{Settings as _, SettingsStore};
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

use crate::SupervisionSettings;
use bongos_supervision_model::heal::HealNow;
use bongos_supervision_model::router;

use crate::hand_off::HandOffRun;
use crate::heal_store::HealOp;
use crate::sections::wake_label;

use crate::heal_coordinator::{Coordinator, Outcome};
use crate::heal_hub::{HealHub, HealHubGlobal};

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

/// The namespace of the host command.
pub const SUPERVISION_COMMAND_NAMESPACE: &str = "supervision";

/// What the commands say while `supervision.enabled` is false.
pub const OFF_MESSAGE: &str = "supervision is off (supervision.enabled)";

/// What `heal: toggle` says when it finds no run.
pub const NO_RUN_MESSAGE: &str = "Open the run view of a run to toggle healing for it";

/// The commands of the `supervision` namespace that concern healing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verb", rename_all = "snake_case")]
pub enum HealCommand {
    /// `heal: toggle` on `run`.
    HealToggle { run: String },
    /// `heal: pause`.
    HealPause,
    /// `heal: resume`.
    HealResume,
    /// `heal: now` on a run.
    HealNow(HealNow),
    /// `supervision: wake`: who the router wakes from now on.
    WakeMode { mode: router::WakeMode },
    /// `supervision: mute` on a run: its alerts are recorded and wake nobody.
    Mute { run: String },
    /// `supervision: hand off`: writes the hand-off file and answers its path.
    HandOff,
    /// `watch: toggle mute` on a muted run: its alerts wake somebody again.
    Unmute { run: String },
    /// `y` on an ask to stop every lane first, from a client window: the roll coordinator's
    /// `apply` agrees to every pending ask as `person`, trusted only from a window's peer.
    RollApply { person: String },
    /// `roll: mark safe` on the landed change `seq` by `person`, trusted only from a window's
    /// peer, with the `reason` the person gave.
    RollMark {
        seq: u64,
        reason: String,
        person: String,
    },
    /// `overrun: dismiss` on `run` by `person`, trusted only from a window's peer: the run is
    /// legitimately long.
    OverrunDismiss { run: String, person: String },
}

impl HealCommand {
    /// The command as the payload of `EngineAccess::extension`.
    pub fn payload(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// The author a person's mute row names.
pub const MUTE_AUTHOR: &str = "person";

impl Coordinator {
    /// Writes the wake mode the router reads (`supervision/wake`).
    pub fn set_wake_mode(&self, mode: router::WakeMode) -> Result<(), String> {
        self.store.commit(&[HealOp::put_alert(
            router::wake_key().to_string(),
            mode.to_json(),
        )])
    }

    /// Writes a mute row for `run` (`supervision/mute/<run>`).
    pub fn mute_run(&self, run: &str) -> Result<(), String> {
        let row = router::MuteRow {
            by: MUTE_AUTHOR.to_string(),
            at: (self.clock)(),
        };
        self.store
            .commit(&[HealOp::put_alert(router::mute_key(run), row.to_json())])
    }

    /// Deletes the mute row of `run`.
    pub fn unmute_run(&self, run: &str) -> Result<(), String> {
        self.store.commit(&[HealOp::Delete {
            namespace: crate::router_store::SUPERVISION_NAMESPACE,
            key: router::mute_key(run),
        }])
    }
}

/// Does `command` in `coordinator` and says what it did. A hand-off needs [`apply_with`].
pub fn apply(command: &HealCommand, coordinator: &Coordinator) -> Result<String> {
    apply_with(command, coordinator, None)
}

/// [`apply`], with what writes hand-offs.
pub fn apply_with(
    command: &HealCommand,
    coordinator: &Coordinator,
    hand_off: Option<&dyn HandOffRun>,
) -> Result<String> {
    match command {
        HealCommand::WakeMode { mode } => {
            coordinator
                .set_wake_mode(*mode)
                .map_err(|error| anyhow!(error))?;
            Ok(format!("Wake mode is {}", wake_label(*mode)))
        }
        HealCommand::Mute { run } => {
            coordinator.mute_run(run).map_err(|error| anyhow!(error))?;
            Ok(format!("Run {run} is muted"))
        }
        HealCommand::Unmute { run } => {
            coordinator
                .unmute_run(run)
                .map_err(|error| anyhow!(error))?;
            Ok(format!("Run {run} is not muted"))
        }
        HealCommand::RollApply { .. } => bail!("agreeing to a stop needs the roll coordinator"),
        HealCommand::RollMark { .. } => bail!("marking a change needs the roll coordinator"),
        HealCommand::OverrunDismiss { run, person } => {
            coordinator
                .dismiss_overrun(run, person)
                .map_err(|error| anyhow!(error))?;
            Ok(format!(
                "Run {run} is dismissed as legitimately long: no further deadline line"
            ))
        }
        HealCommand::HandOff => {
            let hand_off = hand_off.ok_or_else(|| anyhow!("nothing writes hand-offs here"))?;
            let path = hand_off
                .write(coordinator.project())
                .map_err(|error| anyhow!(error))?;
            Ok(format!("Hand-off written to {}", path.display()))
        }
        HealCommand::HealToggle { run } => {
            let on = coordinator
                .toggle_run(run)
                .map_err(|error| anyhow!(error))?;
            Ok(format!(
                "Healing is {} for run {run}",
                if on { "on" } else { "off" }
            ))
        }
        HealCommand::HealPause => {
            coordinator.pause().map_err(|error| anyhow!(error))?;
            Ok("Healing is paused: no new heal starts".to_string())
        }
        HealCommand::HealResume => {
            coordinator.resume().map_err(|error| anyhow!(error))?;
            Ok("Healing is resumed".to_string())
        }
        HealCommand::HealNow(now) => {
            let outcome = coordinator
                .heal_now_with(now)
                .map_err(|error| anyhow!(error))?;
            Ok(now_message(now, &outcome))
        }
    }
}

/// What a stop-first agreement says of what `apply` did.
pub fn roll_message(applied: &crate::Applied) -> String {
    if let Some(refused) = &applied.refused {
        return refused.clone();
    }
    match applied.agreed.len() {
        0 => "No ask waits for an answer".to_string(),
        1 => format!(
            "Agreed to stop and restart for change {}",
            applied.agreed[0]
        ),
        n => format!("Agreed to stop and restart for {n} changes"),
    }
}

/// What `heal: now` says of `outcome`.
pub fn now_message(now: &HealNow, outcome: &Outcome) -> String {
    match outcome {
        Outcome::Declined { message } => message.clone(),
        Outcome::Started { heal_id } => format!("Started {heal_id} for run {}", now.run),
        Outcome::Queued => format!("Run {} waits for the heal in progress", now.run),
        Outcome::Muted { heal_id } => format!("{heal_id} is already healing run {}", now.run),
        Outcome::Refused { reason } => format!("No heal started: {reason}"),
        Outcome::Person => format!("Run {} goes to a person: healing does not apply", now.run),
        Outcome::Ignored => "Healing is off".to_string(),
        other => format!("{other:?}"),
    }
}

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

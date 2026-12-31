//! The engine half of the `supervision` host command of healing: the commands, what they say,
//! and doing them in the coordinator of the process that holds the writer. Names no UI crate.

use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use bongos_supervision_model::heal::HealNow;
use bongos_supervision_model::router;

use crate::heal::hand_off::HandOffRun;
use crate::heal::heal_coordinator::{Coordinator, Outcome};
use crate::heal::heal_store::HealOp;
use crate::sections::wake_label;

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
        Ok(self.store.commit(&[HealOp::put_alert(
            router::wake_key().to_string(),
            mode.to_json(),
        )])?)
    }

    /// Writes a mute row for `run` (`supervision/mute/<run>`).
    pub fn mute_run(&self, run: &str) -> Result<(), String> {
        let row = router::MuteRow {
            by: MUTE_AUTHOR.to_string(),
            at: (self.clock)(),
        };
        Ok(self
            .store
            .commit(&[HealOp::put_alert(router::mute_key(run), row.to_json())])?)
    }

    /// Deletes the mute row of `run`.
    pub fn unmute_run(&self, run: &str) -> Result<(), String> {
        Ok(self.store.commit(&[HealOp::Delete {
            namespace: crate::router::router_store::SUPERVISION_NAMESPACE,
            key: router::mute_key(run),
        }])?)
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

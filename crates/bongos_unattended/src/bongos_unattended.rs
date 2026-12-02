//! Unattended runs for bongos: runs that wait out usage limits and environment problems and carry
//! on without a person.

#[cfg(test)]
mod lane_waits_tests;
#[cfg(test)]
mod settings_tests;
#[cfg(test)]
mod start_refusal_tests;
#[cfg(test)]
mod wait_command_tests;
#[cfg(test)]
mod wait_participant_tests;

use std::rc::Rc;

use bongos_workflow::{OnRefusal, StartRefusalPolicy};
use bongos_workflow_model::Failure;
use bongos_workflow_model::record::RunToml;

use bongos_engine_host::{WriterParticipant as _, WriterParticipants};
use bongos_work::OpenProjectRepos;
use gpui::{App, Global};
use settings::{Settings as _, SettingsStore};

pub mod engine_waits;
pub mod lane_waits;
pub mod participant;
pub mod unattended_settings;
pub mod wait_command;

pub use engine_waits::EngineWaits;
pub use lane_waits::{LANE_WAIT_PREFIX, LaneWaitRow, UNATTENDED_NAMESPACE, lane_wait_key};
pub use participant::{Asked, ProbeTarget, RECHECK_INTERVAL, UnattendedParticipant, WaitProbes};
pub use unattended_settings::UnattendedRunsSettings;
pub use wait_command::{
    ProbeNow, WAIT_NAMESPACE, WaitCommand, action_types, init_palette, register,
};

/// What this process set up.
#[derive(Default)]
struct Registration {
    /// The writer participant, once `unattended_runs.enabled` turned on.
    participant: Option<UnattendedParticipant>,
}

impl Global for Registration {}

/// Whether `unattended_runs.enabled` is on.
pub fn is_enabled(cx: &App) -> bool {
    UnattendedRunsSettings::try_get(cx).is_some_and(|settings| settings.enabled)
}

/// The writer participant of this process, once `unattended_runs.enabled` turned on.
pub fn participant(cx: &App) -> Option<UnattendedParticipant> {
    cx.try_global::<Registration>()
        .and_then(|registration| registration.participant.clone())
}

/// Registers the unattended runs settings, the choice of what a refused start becomes, the
/// handler of lane waits and the `wait` host command (which refuses while the setting is off), and the writer participant once
/// `unattended_runs.enabled` is on.
pub fn init(cx: &mut App) {
    UnattendedRunsSettings::register(cx);
    StartRefusalPolicy::set(start_refusal, cx);
    lane_waits::register(cx);
    wait_command::register_host_command(cx);
    sync_registration(cx);
    cx.observe_global::<SettingsStore>(sync_registration)
        .detach();
}

fn sync_registration(cx: &mut App) {
    if !is_enabled(cx) || participant(cx).is_some() {
        return;
    }
    register_participant(
        UnattendedParticipant::new(Rc::new(EngineWaits), RECHECK_INTERVAL),
        cx,
    );
}

/// Registers `participant` as this process's writer participant of unattended runs, and starts
/// it for every project this process already holds the writer of.
pub fn register_participant(participant: UnattendedParticipant, cx: &mut App) {
    cx.default_global::<Registration>().participant = Some(participant.clone());
    WriterParticipants::register(Rc::new(participant.clone()), cx);
    let writers: Vec<String> = OpenProjectRepos::listed(cx)
        .into_iter()
        .map(|loaded| loaded.repo().clone())
        .filter(|repo| repo.state().and_then(|state| state.writer()).is_some())
        .map(|repo| repo.location().id.clone())
        .collect();
    for project in writers {
        participant.started(&project, cx);
    }
}

/// A run the start preflight refused waits on the environment while unattended runs are on, so
/// it goes on by itself once the environment is fixed; off, it ends as before.
fn start_refusal(_run: &RunToml, _failure: &Failure, cx: &App) -> OnRefusal {
    if UnattendedRunsSettings::get_global(cx).enabled {
        OnRefusal::Wait
    } else {
        OnRefusal::End
    }
}

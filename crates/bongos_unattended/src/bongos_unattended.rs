//! Unattended runs for bongos: runs that wait out usage limits and environment problems and carry
//! on without a person.

#[cfg(test)]
mod decision_command_tests;
#[cfg(test)]
mod decisions_tests;
#[cfg(test)]
mod env_tests;
#[cfg(test)]
mod lane_waits_tests;
#[cfg(test)]
mod settings_tests;
#[cfg(test)]
mod start_refusal_tests;
#[cfg(test)]
mod summary_choice_tests;
#[cfg(test)]
mod texts_tests;
#[cfg(test)]
mod usage_waits_tests;
#[cfg(test)]
mod wait_command_tests;
#[cfg(test)]
mod wait_participant_tests;

use std::rc::Rc;

use bongos_workflow::{EngineRoots, OnRefusal, StartRefusalPolicy};
use bongos_workflow_model::Failure;
use bongos_workflow_model::record::RunToml;

use bongos_engine_host::{WriterParticipant as _, WriterParticipants};
use bongos_work::OpenProjectRepos;
use gpui::{App, Global};
use settings::{Settings as _, SettingsStore};

pub mod decision_command;
pub mod decisions;
pub mod engine_waits;
pub mod env;
pub mod lane_waits;
pub mod mounts;
pub mod participant;
pub mod project_default;
pub mod summary_choice;
pub mod texts;
pub mod unattended_settings;
pub mod usage_waits;
pub mod wait_command;

pub use decision_command::{DECISION_NAMESPACE, DecisionCommand};
pub use decisions::{
    DecisionStore, DecisionsExporter, OverturnChange, OverturnedDecisionHook, Overturner,
    land_overturn, overturn,
};
pub use engine_waits::EngineWaits;
pub use env::{AlertTarget, EnvAlert, EnvironmentHandler};
pub use lane_waits::{LANE_WAIT_PREFIX, LaneWaitRow, UNATTENDED_NAMESPACE, lane_wait_key};
pub use participant::{Asked, ProbeTarget, RECHECK_INTERVAL, UnattendedParticipant, WaitProbes};
pub use unattended_settings::UnattendedRunsSettings;
pub use usage_waits::{
    CliProber, LimitFiles, ProbeResult, UsageCoordinator, UsageGate, UsageProber, UsageWaits,
};
pub use wait_command::{
    ProbeNow, WAIT_NAMESPACE, WaitCommand, action_types, init_palette, register,
};

/// What this process set up.
#[derive(Default)]
struct Registration {
    /// The writer participant, once `unattended_runs.enabled` turned on.
    participant: Option<UnattendedParticipant>,
    /// Whether the decisions store, its exporter and its approval hook are registered.
    decisions: bool,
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
/// handler of lane waits, the `cleanup` hook point and the `wait` host command (which refuses
/// while the setting is off), and the environment handler and the writer participant once
/// `unattended_runs.enabled` is on.
pub fn init(cx: &mut App) {
    UnattendedRunsSettings::register(cx);
    StartRefusalPolicy::set(start_refusal, cx);
    project_default::register(cx);
    summary_choice::register(cx);
    lane_waits::register(cx);
    bongos_pools::HookPoints::register(env::CLEANUP_POINT, cx);
    wait_command::register_host_command(cx);
    decision_command::register_host_command(cx);
    sync_registration(cx);
    cx.observe_global::<SettingsStore>(sync_registration)
        .detach();
}

fn sync_registration(cx: &mut App) {
    if !is_enabled(cx) {
        return;
    }
    let settings = UnattendedRunsSettings::get_global(cx).clone();
    if !cx.default_global::<Registration>().decisions {
        cx.default_global::<Registration>().decisions = true;
        decisions::register(cx);
    }
    let schedule = settings.usage;
    match usage_waits::coordinator(cx) {
        Some(coordinator) => coordinator.set_schedule(schedule),
        None => {
            let files = LimitFiles::new(unattended_dir(cx));
            let prober = Rc::new(CliProber {
                dir: files.dir().to_path_buf(),
            });
            let coordinator = UsageCoordinator::new(files, prober, usage_waits::system_clock());
            coordinator.set_schedule(schedule);
            usage_waits::install(coordinator, cx);
        }
    }
    match env::handler(cx) {
        Some(handler) => handler.refresh(cx),
        None => env::install(EnvironmentHandler::system(), cx),
    }
    if let Some(participant) = participant(cx) {
        participant.set_interval(settings.recheck);
        return;
    }
    register_participant(
        UnattendedParticipant::new(Rc::new(EngineWaits), settings.recheck),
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

/// `<data dir>/unattended`: the directory of the machine-wide usage-limit records. The data
/// directory is the engine's ([`EngineRoots`] when set, as tests do).
pub fn unattended_dir(cx: &App) -> std::path::PathBuf {
    let data_dir = cx
        .try_global::<EngineRoots>()
        .map(|roots| roots.data_dir.clone())
        .unwrap_or_else(|| paths::data_dir().clone());
    data_dir.join("unattended")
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

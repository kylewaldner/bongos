//! Unattended runs for bongos: runs that wait out usage limits and environment problems and carry
//! on without a person.

#[cfg(test)]
mod lane_waits_tests;
#[cfg(test)]
mod settings_tests;
#[cfg(test)]
mod start_refusal_tests;

use bongos_workflow::{OnRefusal, StartRefusalPolicy};
use bongos_workflow_model::Failure;
use bongos_workflow_model::record::RunToml;
use gpui::App;
use settings::Settings as _;

pub mod lane_waits;
pub mod unattended_settings;

pub use lane_waits::{LANE_WAIT_PREFIX, LaneWaitRow, UNATTENDED_NAMESPACE, lane_wait_key};
pub use unattended_settings::UnattendedRunsSettings;

/// Registers the unattended runs settings, the choice of what a refused start becomes and the
/// handler of lane waits. Nothing else starts while `unattended_runs.enabled` is false.
pub fn init(cx: &mut App) {
    UnattendedRunsSettings::register(cx);
    StartRefusalPolicy::set(start_refusal, cx);
    lane_waits::register(cx);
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

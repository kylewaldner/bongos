//! The app's wiring of the roll: the roll coordinator of every project whose writer this process
//! holds, built over the project's repository and state writer and the workflow engine, installed
//! through [`install_roll`] (so `roll:` commands, the lanes' job commits, the canary and a heal's
//! rerun commit reach it through the hub), and the stop-first rollout over the project's lanes
//! through [`install_rollout`].
//!
//! - Made when this process becomes the writer and supervision is on (and again on every look of
//!   the heal wiring until it is made); dropped when the writer moves away.
//! - The seams are real: master and its landings from the repository, the lanes from the state
//!   writer, run facts and the `Verifying` markers from the engine's records, the canary's alert
//!   through the alert router as a halt alert for the healer, the asks to the inbox, the
//!   hand-started runs from the engine, and reruns through the heal wiring's engine queue.
//! - The rollout drives the lanes this process holds ([`bongos_lanes::ensure_window_lanes`]); a
//!   process with no lanes for the project (workflows off, or more than one project open) has no
//!   rollout, and an agreed ask waits until one runs.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use bongos_project_repo::StateWriter;
use gpui::{App, Global, Task};

use crate::core::project_reads;
use crate::core::roll_starter::RollInputs;
use crate::roll::roll_coordinator::{
    HandStartedRuns, ProjectRepoRoll, RollAlerts, RollCoordinator, RollSeams, VerificationLog,
    WriterLanes, install_roll,
};
use crate::roll::roll_hub::RollHub;
use crate::roll::roll_rollout::{InboxNotices, LanesRollout, install_rollout};
use crate::router::writer_wiring::SupervisionWriter;

/// The rollouts this process runs, by project; dropping one stops it.
#[derive(Default)]
struct Rollouts(BTreeMap<String, Task<()>>);

impl Global for Rollouts {}

/// Builds the roll coordinator of `project` over its repository; `None` when this process does
/// not hold its writer.
pub(crate) fn build_roll(inputs: &RollInputs, project: &str) -> Option<Arc<RollCoordinator>> {
    let repo = (inputs.repo)(project)?;
    let writer = repo.state()?.writer()?.clone();
    let seams = RollSeams {
        enabled: inputs.enabled.clone(),
        settings: inputs.settings.clone(),
        repo: Arc::new(ProjectRepoRoll(repo)),
        lanes: Arc::new(WriterLanes(writer.clone())),
        runs: inputs.runs.clone(),
        verification: Arc::new(EngineVerificationLog(inputs.clone())),
        alerts: Arc::new(RouterRollAlerts(inputs.clone())),
        notices: Arc::new(InboxNotices {
            writer: writer.clone(),
            root: inputs.inbox_root.clone(),
        }),
        hand_started: Arc::new(EngineHandStarted {
            inputs: inputs.clone(),
            writer: writer.clone(),
        }),
        rerun: inputs.rerun.clone(),
    };
    Some(Arc::new(RollCoordinator::new(
        project,
        Arc::new(crate::core::heal_store::StateWriterHealStore(writer)),
        seams,
        crate::watch::supervision_participant::system_clock(),
    )))
}

/// Makes and installs the roll coordinator of `project` when it has none yet, and starts its
/// rollout over this process's lanes when they are the project's. Main thread; supervision on.
pub(crate) fn start_roll(inputs: &RollInputs, project: &str, cx: &mut App) {
    let roll = match RollHub::global(cx).roll(project) {
        Some(roll) => roll,
        None => {
            let Some(repo) = (inputs.repo)(project) else {
                return;
            };
            let Some(roll) = build_roll(inputs, project) else {
                return;
            };
            install_roll(roll.clone(), Some(repo.repo_events()), cx);
            roll
        }
    };
    if cx
        .try_global::<Rollouts>()
        .is_some_and(|rollouts| rollouts.0.contains_key(project))
    {
        return;
    }
    let Some(lanes) = bongos_lanes::ensure_window_lanes(cx) else {
        return;
    };
    if lanes.parts.host.project_id() != project {
        return;
    }
    let task = install_rollout(roll, Rc::new(LanesRollout::new(lanes)), cx);
    cx.default_global::<Rollouts>()
        .0
        .insert(project.to_string(), task);
}

/// Stops the rollout of `project` (the writer moves away).
pub(crate) fn stop_roll(project: &str, cx: &mut App) {
    if cx.has_global::<Rollouts>() {
        cx.global_mut::<Rollouts>().0.remove(project);
    }
}

/// Whether the success-end checks ran for a run: its current attempt's log has a `Verifying`
/// event.
pub(crate) struct EngineVerificationLog(pub RollInputs);

impl VerificationLog for EngineVerificationLog {
    fn ran(&self, _project: &str, run: &str) -> bool {
        project_reads::verification_ran((self.0.engine)().as_ref(), run)
    }
}

/// Raises the canary's alert for the healer as a halt alert of the run through the alert router,
/// on the main thread.
pub(crate) struct RouterRollAlerts(pub RollInputs);

impl RollAlerts for RouterRollAlerts {
    fn healer(&self, project: &str, run: &str, key: &str, text: &str) {
        let (project, run, key, text) = (
            project.to_string(),
            run.to_string(),
            key.to_string(),
            text.to_string(),
        );
        let at = crate::watch::supervision_participant::system_clock()();
        self.0
            .queue
            .run(move |cx| match SupervisionWriter::get(cx) {
                Some(participant) => participant.on_run_failed(&project, &run, &key, &text, at, cx),
                None => log::warn!("supervision: no alert router for the canary alert {key}"),
            });
    }
}

/// The live runs of a project no lane, landing check or healer started, and not the lanes'
/// dispatcher run.
pub(crate) struct EngineHandStarted {
    pub inputs: RollInputs,
    pub writer: Arc<StateWriter>,
}

impl HandStartedRuns for EngineHandStarted {
    fn live(&self, project: &str) -> Vec<String> {
        project_reads::live_hand_started((self.inputs.engine)().as_ref(), &self.writer, project)
    }
}

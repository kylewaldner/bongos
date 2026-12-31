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

use bongos_core::jsonl;
use bongos_project_repo::StateWriter;
use bongos_workflow::runtime::EVENTS_FILE;
use bongos_workflow_model::record::StartedBy;
use gpui::{App, Global, Task};

use crate::core::rerun::QueuedRerun;
use crate::heal::heal_wiring::HealContext;
use crate::roll::roll_coordinator::{
    HandStartedRuns, ProjectRepoRoll, RollAlerts, RollCoordinator, RollSeams, VerificationLog,
    WriterLanes, install_roll,
};
use crate::roll::roll_rollout::{InboxNotices, LanesRollout, install_rollout};
use crate::router::writer_wiring::SupervisionWriter;

/// The rollouts this process runs, by project; dropping one stops it.
#[derive(Default)]
struct Rollouts(BTreeMap<String, Task<()>>);

impl Global for Rollouts {}

/// Builds the roll coordinator of `project` over its repository; `None` when this process does
/// not hold its writer.
pub fn build_roll(context: &Arc<HealContext>, project: &str) -> Option<Arc<RollCoordinator>> {
    let repo = context.repo(project)?;
    let writer = repo.state()?.writer()?.clone();
    let enabled = context.clone();
    let settings = context.clone();
    let root = context.clone();
    let seams = RollSeams {
        enabled: Arc::new(move || enabled.supervision_on()),
        settings: Arc::new(move || settings.roll_settings()),
        repo: Arc::new(ProjectRepoRoll(repo)),
        lanes: Arc::new(WriterLanes(writer.clone())),
        runs: context.runs(),
        verification: Arc::new(EngineVerificationLog(context.clone())),
        alerts: Arc::new(RouterRollAlerts(context.clone())),
        notices: Arc::new(InboxNotices {
            writer: writer.clone(),
            root: Arc::new(move || root.inbox_root()),
        }),
        hand_started: Arc::new(EngineHandStarted {
            context: context.clone(),
            writer: writer.clone(),
        }),
        rerun: Arc::new(QueuedRerun(context.clone())),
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
pub fn start_roll(context: &Arc<HealContext>, project: &str, cx: &mut App) {
    let roll = match context.hub().roll(project) {
        Some(roll) => roll,
        None => {
            let Some(repo) = context.repo(project) else {
                return;
            };
            let Some(roll) = build_roll(context, project) else {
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
pub fn stop_roll(project: &str, cx: &mut App) {
    if cx.has_global::<Rollouts>() {
        cx.global_mut::<Rollouts>().0.remove(project);
    }
}

/// Whether the success-end checks ran for a run: its current attempt's log has a `Verifying`
/// event.
pub struct EngineVerificationLog(pub Arc<HealContext>);

impl VerificationLog for EngineVerificationLog {
    fn ran(&self, _project: &str, run: &str) -> bool {
        let Some(dir) = self
            .0
            .engine()
            .and_then(|engine| engine.lifecycle().current_attempt_dir(run))
        else {
            return false;
        };
        let Ok(text) = std::fs::read_to_string(dir.join(EVENTS_FILE)) else {
            return false;
        };
        log_has_verifying(&text)
    }
}

/// Whether the run log `text` (one JSON event per line) has a `Verifying` event.
/// A line that is not JSON is skipped; a last line without its newline still counts when it
/// parses.
pub fn log_has_verifying(text: &str) -> bool {
    let options = jsonl::ReadOptions {
        invalid: jsonl::Invalid::Skip,
        torn_last: jsonl::TornLast::Skip,
    };
    jsonl::read_from::<serde_json::Value>(text.as_bytes(), 0, options).is_ok_and(|read| {
        read.items
            .iter()
            .any(|event| event.get("event").and_then(|name| name.as_str()) == Some("Verifying"))
    })
}

/// Raises the canary's alert for the healer as a halt alert of the run through the alert router,
/// on the main thread.
pub struct RouterRollAlerts(pub Arc<HealContext>);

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
            .queue()
            .run(move |cx| match SupervisionWriter::get(cx) {
                Some(participant) => participant.on_run_failed(&project, &run, &key, &text, at, cx),
                None => log::warn!("supervision: no alert router for the canary alert {key}"),
            });
    }
}

/// The live runs of a project no lane, landing check or healer started, and not the lanes'
/// dispatcher run.
pub struct EngineHandStarted {
    pub context: Arc<HealContext>,
    pub writer: Arc<StateWriter>,
}

impl HandStartedRuns for EngineHandStarted {
    fn live(&self, project: &str) -> Vec<String> {
        let Some(engine) = self.context.engine() else {
            return Vec::new();
        };
        let dispatcher = self
            .writer
            .transact(bongos_lanes::dispatcher_record)
            .ok()
            .flatten()
            .map(|record| record.run_id);
        let lifecycle = engine.lifecycle();
        lifecycle
            .active_runs()
            .into_iter()
            .filter(|run| engine.run_project_id(run).as_deref() == Some(project))
            .filter(|run| Some(run) != dispatcher.as_ref())
            .filter(|run| {
                lifecycle.record(run).is_some_and(|record| {
                    record.lane.is_none()
                        && !matches!(
                            record.started_by,
                            StartedBy::Lane | StartedBy::Landing | StartedBy::Healer
                        )
                })
            })
            .collect()
    }
}

//! A trigger run that ends failed is filed as a stop, so self-healing queues a fix for it.
//!
//! Filing needs both `[self_healing]` on (the gate holds a sink only then) and
//! `workflows.project_writes` on. An automatic end is never a stop, and a run that holds a lane
//! claim ends through the lane's give-back, which files it, so it is not filed here a second time.
//! Repeat failures of one cause fold into the live item through the sink's signature.

use std::collections::BTreeSet;
use std::rc::Rc;

use bongos_forge::RunInfo;
use bongos_hosted_model::healing::{Filed, StopFacts, StopSink, StopSource};
use bongos_pools_model::RunResult;
use gpui::App;

/// The class a failed trigger run is filed under.
pub const TRIGGER_RUN_CLASS: &str = "trigger_run";

/// What the filing of a failed trigger run goes through: the sink (`None` while self-healing is
/// off) and the setting `workflows.project_writes`.
pub struct StopGate {
    pub sink: Option<Box<dyn StopSink + Send>>,
    pub project_writes: bool,
}

/// Where the gate is read from, asked at every failed run so the settings in force then decide.
pub type StopGateSource = Rc<dyn Fn(&mut App) -> StopGate>;

/// A trigger run that ended failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedRun {
    pub run: String,
    pub workflow: Option<String>,
    pub task: Option<String>,
    /// The failure as the engine words it, `<reason>: <detail>`.
    pub failure: Option<String>,
    /// The trigger that started the run.
    pub trigger: String,
    /// Whether a lane holds a claim on the run: its give-back files the stop.
    pub lane_claimed: bool,
}

/// The reason word of a failure text.
fn reason_of(failure: Option<&str>) -> String {
    let reason = failure
        .and_then(|failure| failure.split(':').next())
        .map(str::trim)
        .unwrap_or("");
    if reason.is_empty() {
        "failed".to_string()
    } else {
        reason.to_string()
    }
}

/// The stop `failed` is, or `None` when it is not one: a lane's claim leaves it to the give-back,
/// and an automatic end is never a stop.
pub fn stop_facts(failed: &FailedRun) -> Option<StopFacts> {
    if failed.lane_claimed {
        return None;
    }
    let reason = reason_of(failed.failure.as_deref());
    if StopFacts::is_automatic(&reason) {
        return None;
    }
    Some(StopFacts {
        run: Some(failed.run.clone()),
        workflow: failed.workflow.clone(),
        task: failed.task.clone(),
        reason,
        class: TRIGGER_RUN_CLASS.to_string(),
        source: StopSource::Trigger {
            trigger: failed.trigger.clone(),
        },
        evidence: None,
    })
}

/// Files `failed` through `sink`: the filed item, or `None` when nothing was filed (the setting
/// off, no sink, not a stop, or a queue that failed, which is logged and changes nothing about the
/// run).
pub fn file_failed_run(gate: StopGate, failed: &FailedRun) -> Option<Filed> {
    let StopGate {
        sink,
        project_writes,
    } = gate;
    if !project_writes {
        return None;
    }
    let mut sink = sink?;
    let facts = stop_facts(failed)?;
    match sink.file(&facts) {
        Ok(filed) => Some(filed),
        Err(error) => {
            log::warn!(
                "triggers: filing the failed run {} of trigger {}: {error}",
                failed.run,
                failed.trigger
            );
            None
        }
    }
}

/// The hosted pass's own trigger runs, of `runs`, that ended failed and were not seen failed
/// before; `seen` takes them, so a run is filed once.
pub fn new_failed_runs<'a>(
    runs: &'a [RunInfo],
    own: &BTreeSet<u64>,
    seen: &mut BTreeSet<u64>,
) -> Vec<&'a RunInfo> {
    runs.iter()
        .filter(|run| own.contains(&run.id))
        .filter(|run| run.status == "completed")
        .filter(|run| crate::hosted_pass::run_result(run) == Some(RunResult::Failed))
        .filter(|run| seen.insert(run.id))
        .collect()
}

/// Files each new failed run of the pass's own trigger runs through the gate `gate` makes, each
/// as `trigger` ran it; the runs filed.
pub fn file_failed_pass_runs(
    runs: &[RunInfo],
    own: &BTreeSet<u64>,
    seen: &mut BTreeSet<u64>,
    trigger: &str,
    mut gate: impl FnMut() -> StopGate,
) -> Vec<Filed> {
    new_failed_runs(runs, own, seen)
        .into_iter()
        .filter_map(|run| {
            let failed = FailedRun {
                run: run.id.to_string(),
                workflow: Some(run.workflow.clone()),
                task: None,
                failure: Some(if run.conclusion.as_deref() == Some("timed_out") {
                    "job-time-limit".to_string()
                } else {
                    "failure".to_string()
                }),
                trigger: trigger.to_string(),
                lane_claimed: false,
            };
            file_failed_run(gate(), &failed)
        })
        .collect()
}

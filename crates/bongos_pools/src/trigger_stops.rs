//! A trigger run that ends failed is filed as a stop, so self-healing queues a fix for it.
//!
//! Filing needs both `[self_healing]` on (the gate holds a sink only then) and
//! `workflows.project_writes` on. An automatic end is never a stop, and a run that holds a lane
//! claim ends through the lane's give-back, which files it, so it is not filed here a second time.
//! Repeat failures of one cause fold into the live item through the sink's signature.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use bongos_forge::RunInfo;
use bongos_hosted_model::HostedSettings;
use bongos_hosted_model::healing::{Filed, StopFacts, StopSink, StopSource};
use bongos_pools_model::RunResult;
use bongos_workflow::WorkflowsSettings;
use gpui::App;
use settings::Settings as _;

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
        extra: bongos_hosted_model::healing::StopExtra::default(),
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

/// The sink of a [`PassStops`], shared by the gates it makes.
type SharedSink = Arc<Mutex<Box<dyn StopSink + Send>>>;

/// A gate's sink over a shared one.
struct SharedStopSink(SharedSink);

impl StopSink for SharedStopSink {
    fn file(&mut self, stop: &StopFacts) -> Result<Filed, String> {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .file(stop)
    }
}

/// The hosted pass's filing of its own failed trigger runs: the gate in force for the pass, and
/// the runs it filed already, so a run is filed once.
pub struct PassStops {
    sink: Option<SharedSink>,
    project_writes: bool,
    /// The runs filed by this pass. Once per run across passes rests on the pass deleting the
    /// ended run's firing record in the same pass, so a later pass no longer counts the run as its
    /// own; should one be filed again anyway, the sink folds it into the live item by signature.
    seen: BTreeSet<u64>,
}

impl PassStops {
    pub fn new(gate: StopGate) -> PassStops {
        PassStops {
            sink: gate.sink.map(|sink| Arc::new(Mutex::new(sink))),
            project_writes: gate.project_writes,
            seen: BTreeSet::new(),
        }
    }

    /// Files each new failed run of `own` (run id to the trigger it ran for) among `runs`; the
    /// runs filed.
    pub fn file(&mut self, runs: &[RunInfo], own: &BTreeMap<u64, String>) -> Vec<Filed> {
        let mut by_trigger: BTreeMap<&str, BTreeSet<u64>> = BTreeMap::new();
        for (run, trigger) in own {
            by_trigger.entry(trigger).or_default().insert(*run);
        }
        let PassStops {
            sink,
            project_writes,
            seen,
        } = self;
        let mut filed = Vec::new();
        for (trigger, ids) in by_trigger {
            filed.extend(file_failed_pass_runs(runs, &ids, seen, trigger, || {
                StopGate {
                    sink: sink
                        .clone()
                        .map(|sink| Box::new(SharedStopSink(sink)) as Box<dyn StopSink + Send>),
                    project_writes: *project_writes,
                }
            }));
        }
        filed
    }
}

/// The hosted settings of a project as this process last read them.
pub type HostedSettingsOf = Rc<dyn Fn(&str, &App) -> Option<HostedSettings>>;

/// The gate of the app's triggers of `project`: `workflows.project_writes`, and the sink the
/// project's stops are filed through under its `[self_healing]` table as `hosted` last read it
/// (none while either is off, so the queues are not even asked for).
pub fn app_stop_gate(project: String, hosted: HostedSettingsOf) -> StopGateSource {
    Rc::new(move |cx| {
        let project_writes =
            WorkflowsSettings::try_get(cx).is_some_and(|settings| settings.project_writes);
        let sink = if project_writes {
            let hosted = hosted(&project, cx);
            let unattended = hosted
                .as_ref()
                .is_some_and(|hosted| hosted.approvals.unattended);
            let healing = hosted.map(|hosted| hosted.self_healing).unwrap_or_default();
            if healing.enabled {
                bongos_lanes::github_host::stop_sink(&project, &healing, unattended, cx)
            } else {
                None
            }
        } else {
            None
        };
        StopGate {
            sink,
            project_writes,
        }
    })
}

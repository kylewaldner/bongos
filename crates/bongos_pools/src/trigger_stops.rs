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
use bongos_hosted_model::healing::{
    Filed, StopFacts, StopSink, StopSource, cap_tests, is_time_limit,
};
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
    /// Whether a run at the job time limit is a stop (`github_lanes.run_reporting`).
    pub time_limits: bool,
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
    /// The hosted run (`BONGOS_HOSTED_RUN_ID`) the run is, when it is one.
    pub hosted_run: Option<String>,
    /// Whether a run at the job time limit is filed (`github_lanes.run_reporting`).
    pub time_limits: bool,
    /// Whether the hosted job cancelled the run at its usage limit (the cancel named
    /// `usage-limit`): the run gave no verdict, so it is filed whoever holds it.
    pub usage_cut: bool,
    /// The failing test lines of the run's checks nodes, secrets already removed on a hosted job
    /// (empty with `github_lanes.run_reporting` off).
    pub tests: Vec<String>,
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
/// and an automatic end is never a stop, except a time limit (with run reporting on) and a cancel
/// at the hosted job's usage limit, which leave the run's commit without a verdict.
pub fn stop_facts(failed: &FailedRun) -> Option<StopFacts> {
    let reason = reason_of(failed.failure.as_deref());
    // A time limit is filed even for a lane-claimed run: the lane's give-back never files an
    // automatic reason.
    if failed.time_limits && is_time_limit(&reason) {
        let id = failed.hosted_run.as_deref().unwrap_or(&failed.run);
        return Some(StopFacts::time_limit(
            id,
            failed.hosted_run.is_some(),
            failed.workflow.as_deref(),
            failed.task.as_deref(),
            StopSource::Trigger {
                trigger: failed.trigger.clone(),
            },
        ));
    }
    let subject = format!(
        "trigger:{}:{}:{}",
        failed.trigger,
        failed.workflow.as_deref().unwrap_or(""),
        failed.task.as_deref().unwrap_or("")
    );
    // A run the hosted job cancelled at its usage limit gave its commit no verdict, and its
    // trigger does not fire for that commit again: it is filed, for a lane-claimed run too (the
    // give-back never files an automatic reason), as its own item per run so the commit it
    // checked is checked again.
    if failed.usage_cut {
        let run = match failed.hosted_run.as_deref() {
            Some(hosted) => format!("hosted-run:{hosted}"),
            None => format!("run:{}", failed.run),
        };
        return Some(StopFacts {
            run: Some(failed.run.clone()),
            workflow: failed.workflow.clone(),
            task: failed.task.clone(),
            reason,
            class: TRIGGER_RUN_CLASS.to_string(),
            source: StopSource::Trigger {
                trigger: failed.trigger.clone(),
            },
            evidence: None,
            extra: bongos_hosted_model::healing::StopExtra {
                subject: Some(format!("{subject}:usage-limit:{run}")),
                run_name: Some(failed.trigger.clone()),
                ..Default::default()
            },
        });
    }
    if failed.lane_claimed {
        return None;
    }
    if StopFacts::is_automatic(&reason) {
        return None;
    }
    let mut extra = bongos_hosted_model::healing::StopExtra::default();
    // The trigger is part of the cause: two triggers failing alike are two items.
    extra.run_name = Some(failed.trigger.clone());
    if failed.tests.is_empty() {
        extra.subject = Some(subject);
    } else {
        // The failing tests are part of the cause: a different red test set is a different item.
        // Sorted, so the same set in another order is the same item, then capped like the item.
        let mut sorted = failed.tests.clone();
        sorted.sort();
        let (signed, _) = cap_tests(&sorted);
        extra.subject = Some(format!("{subject}:tests:{}", signed.join("\n")));
        (extra.tests, extra.tests_more) = cap_tests(&failed.tests);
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
        extra,
    })
}

/// Files `failed` through `sink`: the filed item, or `None` when nothing was filed (the setting
/// off, no sink, not a stop, or a queue that failed, which is logged and changes nothing about the
/// run).
pub fn file_failed_run(gate: StopGate, failed: &FailedRun) -> Option<Filed> {
    match try_file_failed_run(gate, failed) {
        Ok(filed) => filed,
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

/// As [`file_failed_run`], but a sink that fails is an error: nothing is filed and the caller may
/// try again.
pub fn try_file_failed_run(gate: StopGate, failed: &FailedRun) -> Result<Option<Filed>, String> {
    let StopGate {
        sink,
        project_writes,
        ..
    } = gate;
    if !project_writes {
        return Ok(None);
    }
    let Some(mut sink) = sink else {
        return Ok(None);
    };
    let Some(facts) = stop_facts(failed) else {
        return Ok(None);
    };
    sink.file(&facts).map(Some)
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
/// as `trigger` ran it; the runs filed. A run whose sink call failed leaves `seen` and goes into
/// `unfiled`, so a later pass files it again.
pub fn file_failed_pass_runs(
    runs: &[RunInfo],
    own: &BTreeSet<u64>,
    seen: &mut BTreeSet<u64>,
    unfiled: &mut BTreeSet<u64>,
    trigger: &str,
    gate: impl FnMut() -> StopGate,
) -> Vec<Filed> {
    file_pass_runs(runs, own, seen, unfiled, trigger, &BTreeMap::new(), gate)
}

/// As [`file_failed_pass_runs`] for runs a task claim names (`claimed`, each with its task): only
/// those that timed out are filed, with their task.
pub fn file_claimed_pass_runs(
    runs: &[RunInfo],
    claimed: &BTreeMap<u64, String>,
    seen: &mut BTreeSet<u64>,
    unfiled: &mut BTreeSet<u64>,
    trigger: &str,
    gate: impl FnMut() -> StopGate,
) -> Vec<Filed> {
    let timed_out: BTreeSet<u64> = runs
        .iter()
        .filter(|run| claimed.contains_key(&run.id) && is_timed_out(run))
        .map(|run| run.id)
        .collect();
    file_pass_runs(runs, &timed_out, seen, unfiled, trigger, claimed, gate)
}

fn is_timed_out(run: &RunInfo) -> bool {
    run.conclusion.as_deref() == Some("timed_out")
}

fn file_pass_runs(
    runs: &[RunInfo],
    ids: &BTreeSet<u64>,
    seen: &mut BTreeSet<u64>,
    unfiled: &mut BTreeSet<u64>,
    trigger: &str,
    tasks: &BTreeMap<u64, String>,
    mut gate: impl FnMut() -> StopGate,
) -> Vec<Filed> {
    let mut filed = Vec::new();
    for run in new_failed_runs(runs, ids, seen) {
        let gate = gate();
        let failed = FailedRun {
            run: run.id.to_string(),
            workflow: Some(run.workflow.clone()),
            task: tasks.get(&run.id).cloned(),
            failure: Some(if is_timed_out(run) {
                "job-time-limit".to_string()
            } else {
                "failure".to_string()
            }),
            trigger: trigger.to_string(),
            lane_claimed: false,
            hosted_run: Some(run.id.to_string()),
            time_limits: gate.time_limits,
            usage_cut: false,
            tests: Vec::new(),
        };
        match try_file_failed_run(gate, &failed) {
            Ok(Some(item)) => filed.push(item),
            Ok(None) => {}
            Err(error) => {
                log::warn!(
                    "triggers: filing the failed run {} of trigger {trigger}: {error}",
                    run.id
                );
                if failed.time_limits {
                    seen.remove(&run.id);
                    unfiled.insert(run.id);
                }
            }
        }
    }
    filed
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
    time_limits: bool,
    /// The runs whose sink call failed in the last [`PassStops::file`]: the pass keeps their
    /// firing records so a later pass files them.
    unfiled: BTreeSet<u64>,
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
            time_limits: gate.time_limits,
            unfiled: BTreeSet::new(),
            seen: BTreeSet::new(),
        }
    }

    /// The runs whose filing failed in the last [`PassStops::file`].
    pub fn unfiled(&self) -> BTreeSet<u64> {
        self.unfiled.clone()
    }

    /// Files each new failed run of `own` (run id to the trigger it ran for) among `runs`, and
    /// each run of `claimed` (a task claim names it, with its trigger and task) that timed out;
    /// the runs filed.
    pub fn file(
        &mut self,
        runs: &[RunInfo],
        own: &BTreeMap<u64, String>,
        claimed: &BTreeMap<u64, (String, String)>,
    ) -> Vec<Filed> {
        let mut by_trigger: BTreeMap<&str, BTreeSet<u64>> = BTreeMap::new();
        for (run, trigger) in own {
            by_trigger.entry(trigger).or_default().insert(*run);
        }
        let mut claimed_by_trigger: BTreeMap<&str, BTreeMap<u64, String>> = BTreeMap::new();
        for (run, (trigger, task)) in claimed {
            claimed_by_trigger
                .entry(trigger)
                .or_default()
                .insert(*run, task.clone());
        }
        let PassStops {
            sink,
            project_writes,
            time_limits,
            unfiled,
            seen,
        } = self;
        unfiled.clear();
        let mut gate = || StopGate {
            sink: sink
                .clone()
                .map(|sink| Box::new(SharedStopSink(sink)) as Box<dyn StopSink + Send>),
            project_writes: *project_writes,
            time_limits: *time_limits,
        };
        let mut filed = Vec::new();
        for (trigger, ids) in by_trigger {
            filed.extend(file_failed_pass_runs(
                runs, &ids, seen, unfiled, trigger, &mut gate,
            ));
        }
        for (trigger, tasks) in claimed_by_trigger {
            filed.extend(file_claimed_pass_runs(
                runs, &tasks, seen, unfiled, trigger, &mut gate,
            ));
        }
        filed
    }
}

/// Whether `github_lanes.run_reporting` is on.
pub fn run_reporting(cx: &App) -> bool {
    bongos_project_repo::GithubLanesSettings::try_get(cx)
        .is_some_and(|settings| settings.run_reporting)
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
            time_limits: run_reporting(cx),
        }
    })
}

//! The `lanes-status 1` document: what `bongos lanes status --json` prints and what the engine
//! host answers a `status` request with besides its text. Every field of a lane is always
//! present (`null` when it has no value); `master_split` is present only while master is split,
//! so the schema stays compatible when a later version adds a field.

use bongos_lanes_model::{LaneId, LaneState, TaskId};
use bongos_project_repo::{SplitMaster, WAITING_MASTER_SPLIT};
use bongos_workflow_model::{FailureReason, RunState};
use serde_json::{Value, json};

use crate::dry_run::{Arrivals, no_arrivals};
use crate::lane_control::{DispatcherPhase, LanesStatus};
use crate::wait_text::WaitTextFormatters;

/// The `schema` field of the document.
pub const STATUS_SCHEMA: &str = "lanes-status 1";

/// What the document needs besides the lanes' own status.
pub struct StatusFacts<'a> {
    pub project: &'a str,
    /// `ProjectRepo::split_master()`.
    pub split: Option<&'a SplitMaster>,
    /// The goal of a task.
    pub goal: &'a dyn Fn(&TaskId) -> Option<String>,
    /// The lifecycle of a run (`running`, `halted`, ...).
    pub run_lifecycle: &'a dyn Fn(&str) -> Option<String>,
    /// Whether the lane's job waits on a landing now.
    pub waits_on_landing: &'a dyn Fn(&LaneId) -> bool,
}

fn state_name(state: LaneState) -> &'static str {
    match state {
        LaneState::Running => "running",
        LaneState::Idle => "idle",
        LaneState::Paused => "paused",
        LaneState::Stopped => "stopped",
        LaneState::Halted => "halted",
        LaneState::Waiting => "waiting",
    }
}

fn phase_name(phase: Option<DispatcherPhase>) -> &'static str {
    match phase {
        None => "not started",
        Some(DispatcherPhase::Running) => "running",
        Some(DispatcherPhase::Pausing) => "pausing",
        Some(DispatcherPhase::Ended(_)) => "ended",
    }
}

/// The document for `status`.
pub fn status_doc(status: &LanesStatus, facts: &StatusFacts) -> Value {
    status_doc_with(status, facts, &WaitTextFormatters::default())
}

/// [`status_doc`] with the registered `wait_text` formatters giving each reason's text.
pub fn status_doc_with(
    status: &LanesStatus,
    facts: &StatusFacts,
    wait_text: &WaitTextFormatters,
) -> Value {
    status_doc_with_arrivals(status, facts, wait_text, &no_arrivals)
}

/// [`status_doc_with`] with an additive `arrival` object (`value`, `text`, `chain`, `since`,
/// `as_of`) on each lane that has a reason and a task `arrivals` knows. A lane without one has no
/// `arrival` key at all, never `null`, so the document is unchanged with no graph.
pub fn status_doc_with_arrivals(
    status: &LanesStatus,
    facts: &StatusFacts,
    wait_text: &WaitTextFormatters,
    arrivals: Arrivals,
) -> Value {
    let count = |state: LaneState| {
        status
            .lanes
            .iter()
            .filter(|lane| lane.state == state)
            .count()
    };
    let lanes: Vec<Value> = status
        .lanes
        .iter()
        .map(|lane| {
            let split_wait = facts.split.is_some()
                && lane.state == LaneState::Running
                && (facts.waits_on_landing)(&lane.id);
            let reason = if split_wait {
                Some(WAITING_MASTER_SPLIT.to_string())
            } else {
                lane.reason.as_ref().map(|reason| wait_text.text(reason))
            };
            let arrival = reason
                .as_ref()
                .and(lane.task.as_ref())
                .and_then(arrivals);
            let mut entry = json!({
                "id": lane.id.to_string(),
                "kind": lane.id.kind,
                "state": state_name(lane.state),
                "reason": reason,
                "task": lane.task.as_ref().map(|task| task.0.clone()),
                "goal": lane.task.as_ref().and_then(|task| (facts.goal)(task)),
                "run": lane.job.as_ref().map(|job| job.run_id.clone()),
                "workflow": lane.job.as_ref().map(|job| job.workflow.clone()),
                "run_lifecycle": lane.job.as_ref().and_then(|job| (facts.run_lifecycle)(&job.run_id)),
                "job_started": lane.job.as_ref().map(|job| job.started.clone()),
                "jobs_done": lane.jobs_done,
            });
            if let Some(arrival) = arrival {
                entry["arrival"] = arrival.json();
            }
            entry
        })
        .collect();
    let mut doc = json!({
        "schema": STATUS_SCHEMA,
        "project": facts.project,
        "header": {
            "dispatcher": phase_name(status.phase),
            "lanes": status.lanes.len(),
            "running": count(LaneState::Running),
            "idle": count(LaneState::Idle),
            "waiting": count(LaneState::Waiting),
            "paused": count(LaneState::Paused),
            "stopped": count(LaneState::Stopped),
            "halted": count(LaneState::Halted),
            "table_commit": status.table_commit,
            "table_wait": status.table_wait,
        },
        "lanes": lanes,
    });
    if let Some(split) = facts.split {
        doc["master_split"] = json!({
            "change_id": split.change_id,
            "main": split.main,
            "verified": split.verified,
        });
    }
    doc
}

/// The key a lane entry carries while its run waits on a usage limit: `{ "until": <unix
/// seconds> }`, `until` being `null` when the reset time is not known. A lane whose run does not
/// wait on one has no such key at all, so the document is unchanged for it.
pub use bongos_hosted::job::USAGE_LIMIT_KEY;

/// Whether `state` waits on a usage limit (`Some`), and when it resets in unix seconds if known:
/// the latest next check of its usage waits (the reset time and its margin), else the latest
/// reset time a try stopped at.
pub fn usage_limit_of(state: &RunState) -> Option<Option<u64>> {
    let seconds = |text: &str| {
        chrono::DateTime::parse_from_rfc3339(text)
            .ok()
            .and_then(|time| u64::try_from(time.timestamp()).ok())
    };
    let mut waits = state
        .env_waits
        .values()
        .filter(|wait| wait.reason == FailureReason::UsageLimit)
        .peekable();
    waits.peek()?;
    let next_check = waits
        .filter_map(|wait| wait.next_check.as_deref().and_then(seconds))
        .max();
    Some(next_check.or_else(|| {
        state
            .usage_limits
            .values()
            .filter_map(|stop| stop.resets_at.as_deref().and_then(seconds))
            .max()
    }))
}

/// Adds [`USAGE_LIMIT_KEY`] to each lane of `doc` whose run `limit` says waits on a usage limit
/// (see [`usage_limit_of`]).
pub fn add_usage_limits(doc: &mut Value, limit: &dyn Fn(&str) -> Option<Option<u64>>) {
    let Some(lanes) = doc["lanes"].as_array_mut() else {
        return;
    };
    for entry in lanes {
        let Some(until) = entry["run"].as_str().and_then(limit) else {
            continue;
        };
        entry[USAGE_LIMIT_KEY] = json!({ "until": until });
    }
}

/// The key a lane entry carries while its run waits on an agent that is not installed or logged
/// out (its agent token refused or expired): `true`. A lane whose run does not has no such key.
pub use bongos_hosted::job::AGENT_LOGGED_OUT_KEY;

/// Whether `state` waits on an agent that is not installed or logged out.
pub fn agent_logged_out(state: &RunState) -> bool {
    state
        .env_waits
        .values()
        .any(|wait| wait.reason == FailureReason::AgentNotInstalledOrLoggedOut)
}

/// Adds [`AGENT_LOGGED_OUT_KEY`] to each lane of `doc` whose run `logged_out` says waits on a
/// logged-out agent (see [`agent_logged_out`]).
pub fn add_agent_logged_outs(doc: &mut Value, logged_out: &dyn Fn(&str) -> bool) {
    let Some(lanes) = doc["lanes"].as_array_mut() else {
        return;
    };
    for entry in lanes {
        if entry["run"].as_str().is_some_and(logged_out) {
            entry[AGENT_LOGGED_OUT_KEY] = json!(true);
        }
    }
}

/// The key of the document's list of the open fixes that wait, a line each.
pub const FIX_WAITS_KEY: &str = "fix_waits";

/// Adds [`FIX_WAITS_KEY`] to `doc` with `lines`, only when there are some.
pub fn add_fix_waits(doc: &mut Value, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    doc[FIX_WAITS_KEY] = json!(lines);
}

/// The key a lane entry carries while its run gives its task back: `{ "class": <end class
/// word>, "reason": <text> }`. A lane whose run does not has no such key.
pub use bongos_hosted::job::GIVE_BACK_KEY;

/// Adds [`GIVE_BACK_KEY`] to each lane of `doc` whose run `given_back` says gives its task back,
/// with the class word and the reason.
pub fn add_give_backs(doc: &mut Value, given_back: &dyn Fn(&str) -> Option<(String, String)>) {
    let Some(lanes) = doc["lanes"].as_array_mut() else {
        return;
    };
    for entry in lanes {
        let Some((class, reason)) = entry["run"].as_str().and_then(given_back) else {
            continue;
        };
        entry[GIVE_BACK_KEY] = json!({ "class": class, "reason": reason });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lane_control::LaneStatus;
    use bongos_lanes_model::JobRecord;
    use bongos_lanes_model::RunSubject;

    fn lane(index: u32, state: LaneState, task: Option<&str>, job: bool) -> LaneStatus {
        let id = LaneId::new("build", index);
        LaneStatus {
            id,
            state,
            reason: None,
            task: task.map(TaskId::new),
            pause_requested: false,
            stop_requested: false,
            asked: None,
            job: job.then(|| JobRecord {
                run_id: "run-1".to_string(),
                subject: RunSubject::Task(TaskId::new("t1")),
                workflow: "build".to_string(),
                started: "2026-01-01T00:00:00Z".to_string(),
                definition_commit: None,
                extension: None,
            }),
            jobs_done: 2,
            runs_on: None,
        }
    }

    fn facts<'a>(split: Option<&'a SplitMaster>) -> StatusFacts<'a> {
        StatusFacts {
            project: "p1",
            split,
            goal: &|task| Some(format!("goal of {task}")),
            run_lifecycle: &|_| Some("running".to_string()),
            waits_on_landing: &|_| true,
        }
    }

    fn status() -> LanesStatus {
        LanesStatus {
            phase: Some(DispatcherPhase::Running),
            table_commit: Some("abc".to_string()),
            table_wait: None,
            lanes: vec![
                lane(1, LaneState::Running, Some("t1"), true),
                lane(2, LaneState::Idle, None, false),
            ],
        }
    }

    #[test]
    fn every_field_is_present_and_the_split_only_when_set() {
        let doc = status_doc(&status(), &facts(None));
        assert_eq!(doc["schema"], "lanes-status 1");
        assert_eq!(doc["header"]["running"], 1);
        assert_eq!(doc["header"]["idle"], 1);
        let first = doc["lanes"][0].as_object().unwrap();
        for key in [
            "id",
            "kind",
            "state",
            "reason",
            "task",
            "goal",
            "run",
            "workflow",
            "run_lifecycle",
            "job_started",
            "jobs_done",
        ] {
            assert!(first.contains_key(key), "missing {key}");
        }
        assert_eq!(doc["lanes"][1]["task"], Value::Null);
        assert!(doc.get("master_split").is_none());
    }

    #[test]
    fn a_split_master_adds_its_field_and_the_landing_wait_keeps_the_task() {
        let split = SplitMaster {
            change_id: "c1".to_string(),
            main: "m".to_string(),
            verified: "v".to_string(),
            old: "o".to_string(),
        };
        let doc = status_doc(&status(), &facts(Some(&split)));
        assert_eq!(doc["master_split"]["change_id"], "c1");
        assert_eq!(doc["lanes"][0]["state"], "running");
        assert_eq!(doc["lanes"][0]["task"], "t1");
        assert_eq!(doc["lanes"][0]["reason"], "waiting: master is split");
        assert_eq!(doc["lanes"][1]["reason"], Value::Null);
    }

    fn usage_wait(next_check: Option<&str>) -> bongos_workflow_model::EnvWait {
        bongos_workflow_model::EnvWait {
            reason: FailureReason::UsageLimit,
            class: FailureReason::UsageLimit.class(),
            action: bongos_workflow_model::WaitAction::Wait,
            waits_for: String::new(),
            since: "2026-01-01T00:00:00Z".to_string(),
            next_check: next_check.map(str::to_string),
            reading: None,
        }
    }

    #[test]
    fn a_run_waiting_on_a_usage_limit_marks_its_lane_with_the_reset_time() {
        let mut state = RunState::default();
        assert_eq!(usage_limit_of(&state), None);
        state.usage_limits.insert(
            bongos_workflow_model::NodeKey::new("agent", 1),
            bongos_workflow_model::UsageLimitStop {
                runner: "claude".to_string(),
                resets_at: Some("1970-01-01T00:16:40Z".to_string()),
                session_id: None,
            },
        );
        assert_eq!(usage_limit_of(&state), None, "a stop with no wait is over");
        state.env_waits.insert(None, usage_wait(None));
        assert_eq!(usage_limit_of(&state), Some(Some(1_000)));
        state
            .env_waits
            .insert(None, usage_wait(Some("1970-01-01T00:20:00Z")));
        assert_eq!(usage_limit_of(&state), Some(Some(1_200)));

        let mut doc = status_doc(&status(), &facts(None));
        add_usage_limits(&mut doc, &|run| {
            (run == "run-1").then(|| usage_limit_of(&state)).flatten()
        });
        assert_eq!(doc["lanes"][0][USAGE_LIMIT_KEY]["until"], 1_200);
        assert!(doc["lanes"][1].get(USAGE_LIMIT_KEY).is_none());
    }

    #[test]
    fn a_run_waiting_on_a_logged_out_agent_marks_its_lane() {
        let mut state = RunState::default();
        state.env_waits.insert(None, usage_wait(None));
        assert!(
            !agent_logged_out(&state),
            "a usage limit is not a logged-out agent"
        );
        let logged_out = bongos_workflow_model::EnvWait {
            reason: FailureReason::AgentNotInstalledOrLoggedOut,
            class: FailureReason::AgentNotInstalledOrLoggedOut.class(),
            ..usage_wait(None)
        };
        state.env_waits.insert(None, logged_out);
        assert!(agent_logged_out(&state));

        let mut doc = status_doc(&status(), &facts(None));
        add_agent_logged_outs(&mut doc, &|run| run == "run-1" && agent_logged_out(&state));
        assert_eq!(doc["lanes"][0][AGENT_LOGGED_OUT_KEY], true);
        assert!(doc["lanes"][1].get(AGENT_LOGGED_OUT_KEY).is_none());
        assert!(doc["lanes"][0].get(USAGE_LIMIT_KEY).is_none());
    }

    #[test]
    fn waiting_fixes_are_listed_under_fix_waits_only_when_there_are_some() {
        let mut doc = status_doc(&status(), &facts(None));
        let before = doc.clone();
        add_fix_waits(&mut doc, &[]);
        assert_eq!(doc, before);
        assert!(doc.get(FIX_WAITS_KEY).is_none());

        let line = "fixes#3 waits: waits for task group Invoice export (area billing)";
        add_fix_waits(&mut doc, &[line.to_string()]);
        assert_eq!(doc[FIX_WAITS_KEY], json!([line]));
    }

    #[test]
    fn a_run_that_gives_its_task_back_marks_its_lane_with_the_class() {
        let mut doc = status_doc(&status(), &facts(None));
        add_give_backs(&mut doc, &|run| {
            (run == "run-1").then(|| ("fan-waited".to_string(), "no job took it".to_string()))
        });
        assert_eq!(doc["lanes"][0][GIVE_BACK_KEY]["class"], "fan-waited");
        assert_eq!(doc["lanes"][0][GIVE_BACK_KEY]["reason"], "no job took it");
        assert!(doc["lanes"][1].get(GIVE_BACK_KEY).is_none());
    }
}

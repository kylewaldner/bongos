use std::collections::BTreeMap;

use crate::state::{RunState, RunSystem};

/// What is known of one lane.
#[derive(Clone, Debug, PartialEq)]
pub struct LaneFact {
    /// The lane id.
    pub id: String,
    /// The state of the lane's run.
    pub state: RunState,
    /// The task the lane works on.
    pub task: Option<String>,
    /// When the lane started, in Unix milliseconds.
    pub started: Option<i64>,
    /// Where the lane runs.
    pub runs_on: Option<String>,
    /// The URL of the lane's hosted run.
    pub run_url: Option<String>,
    /// The id of the lane's run.
    pub run_id: Option<String>,
    /// The phase the lane is in.
    pub phase: Option<String>,
}

impl Default for LaneFact {
    fn default() -> Self {
        Self {
            id: String::new(),
            state: RunState::Running,
            task: None,
            started: None,
            runs_on: None,
            run_url: None,
            run_id: None,
            phase: None,
        }
    }
}

/// What is known of one job, local or hosted.
#[derive(Clone, Debug, PartialEq)]
pub struct JobFact {
    /// The run id.
    pub run: String,
    /// The lane the job belongs to.
    pub lane: String,
    /// The task of the job.
    pub task: Option<String>,
    /// When the job started, in Unix milliseconds.
    pub started: i64,
    /// When the job ended, in Unix milliseconds.
    pub ended: Option<i64>,
    /// The state of the job.
    pub state: RunState,
    /// Where the job runs.
    pub system: RunSystem,
    /// The engine of a hosted job.
    pub engine: Option<String>,
    /// The URL of a hosted job.
    pub run_url: Option<String>,
}

impl Default for JobFact {
    fn default() -> Self {
        Self {
            run: String::new(),
            lane: String::new(),
            task: None,
            started: 0,
            ended: None,
            state: RunState::Running,
            system: RunSystem::Local,
            engine: None,
            run_url: None,
        }
    }
}

/// Everything the chart is built from.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Inputs {
    /// The lanes.
    pub lanes: Vec<LaneFact>,
    /// Jobs that ran on this machine.
    pub local_jobs: Vec<JobFact>,
    /// Jobs read from the remote; each carries its engine.
    pub remote_jobs: Vec<JobFact>,
    /// The state of each run, by run id.
    pub run_states: BTreeMap<String, RunState>,
    /// The goal of each task, by task id.
    pub goals: BTreeMap<String, String>,
    /// When the remote was last read, in Unix milliseconds.
    pub remote_read_at: Option<i64>,
    /// When the newest commit was made, in Unix milliseconds.
    pub newest_commit: Option<i64>,
    /// Why the last read of the remote failed.
    pub remote_error: Option<String>,
}

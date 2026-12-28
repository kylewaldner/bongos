use crate::state::{RunState, RunSystem};

/// How a run is identified.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RunKey {
    /// A local run, by run id.
    Local(String),
    /// A hosted run, by its URL.
    Url(String),
    /// A hosted run, by engine and run id.
    Engine {
        /// The engine name.
        engine: String,
        /// The run id within the engine.
        run: String,
    },
}

/// The key of a chart row: a group's task, and optionally one run in it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RowKey {
    /// The group's task id.
    pub task: String,
    /// The run, or `None` for the group row.
    pub run: Option<RunKey>,
}

impl RowKey {
    /// The key of a group row.
    pub fn group(task: impl Into<String>) -> Self {
        Self {
            task: task.into(),
            run: None,
        }
    }

    /// The key of a run row inside a group.
    pub fn run(task: impl Into<String>, key: RunKey) -> Self {
        Self {
            task: task.into(),
            run: Some(key),
        }
    }
}

/// One run on the chart.
#[derive(Clone, Debug, PartialEq)]
pub struct ChartRun {
    /// The identity of the run.
    pub key: RunKey,
    /// Where the run executes.
    pub system: RunSystem,
    /// The lane the run belongs to.
    pub lane: String,
    /// The engine of a hosted run.
    pub engine: Option<String>,
    /// The task the run works on.
    pub task: Option<String>,
    /// The step the run is on.
    pub step: Option<String>,
    /// The state of the run.
    pub state: RunState,
    /// When the run started, in Unix milliseconds.
    pub start: i64,
    /// When the run ended, in Unix milliseconds.
    pub end: Option<i64>,
    /// The run id.
    pub run_id: Option<String>,
    /// The URL of a hosted run.
    pub run_url: Option<String>,
    /// Whether the data of the run is out of date.
    pub stale: bool,
    /// Whether the run has ended (set on every ended run that survives the filters), drawn dimmed.
    pub dimmed: bool,
    /// Whether the clocks of this hosted run disagree with the local clock.
    pub skewed: bool,
}

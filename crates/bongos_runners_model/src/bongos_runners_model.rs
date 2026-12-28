//! Pure model of the active runners chart: the runs of lanes and hosted jobs over time.

mod collect;
mod input;
mod layout;
mod model;
mod settings;
mod state;

#[cfg(test)]
mod perf_tests;

pub use collect::{DEFAULT_STALE_AFTER_SECONDS, collect, collect_with, skew_seconds};
pub use input::{Inputs, JobFact, LaneFact};
pub use layout::{NO_TASK_GROUP, Page, SpanSlot, StyleSpan, ViewState, layout};
pub use model::{ChartRun, RowKey, RunKey};
pub use settings::{
    ChartSettings, DEFAULT_FOLD_FINISHED_GROUPS, DEFAULT_KEEP_FINISHED_MINUTES,
    DEFAULT_SKEW_TOLERANCE_SECONDS, DEFAULT_WINDOW_MINUTES, ProjectTable, ProjectValue, Resolved,
    SettingsValues, UserRunners,
};
pub use state::{
    AttentionFact, ColorRole, LaneStateFact, LifecycleFact, OutcomeFact, RunState, RunStatusFact,
    RunSystem,
};

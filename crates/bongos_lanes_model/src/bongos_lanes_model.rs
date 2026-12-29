//! Lane model for bongos: the lane table (`lanes.toml`) parsed with line numbers and validated,
//! the expansion of binding tokens, the run state of lanes, and the picker with the graph view
//! it reads.
//!
//! This crate is plain Rust: no gpui, no store, no file access.

pub mod binding;
pub mod graph;
pub mod group_jobs;
pub mod picker;
pub mod pipeline_edit;
pub mod problem;
pub mod rank;
pub mod stamp;
pub mod state;
pub mod table;
pub mod work_ahead;

pub use binding::{TokenError, TokenValues, check_tokens, expand_tokens};
pub use bongos_workflow_model::EnvEdit;
pub use graph::{
    EdgeKind, LiveFacts, OpenTodo, PickEdge, PickGraph, PickTask, Shape, TaskState, from_work_tree,
};
pub use group_jobs::{
    BehindFact, BusyUnit, GROUP_JOB_KIND, GroupCandidate, GroupChild, GroupJob, GroupPick,
    GroupWait, GroupWaitReason, GroupWaiting, GroupWorkflows, PickGroup, group_candidates,
    updated_since_landing,
};
pub use picker::{
    AreaExemption, AssignedWork, Assignment, DryRun, ExtensionTree, HOSTED_ENGINE_PREFIX,
    HostedPick, InstanceUse, LaneHold, OwnerChange, PickBound, PickOptions, PickOutcome, Refresh,
    WORK_AHEAD_CHANGED_INPUT, Waiting, area_conflict, claim_candidates, explain, lane_in_table,
    parallel, pick, pick_planned, prefer_first, table_lanes,
};
pub use problem::Problem;
pub use rank::{Chains, RankKey, RankLevel, critical_path};
pub use stamp::{GraphStamp, STAMP_SCHEMA, StampDiff, StampError, StampFile, StampTask};
pub use state::{
    AdoptOutcome, AdoptRefusal, AdoptRequest, Author, Bound, BranchState, CountPlan, FanProgress,
    IndexProgress, JobEnd, JobEndInput, JobRecord, LaneId, LaneRecord, LaneState, LanesState,
    NodeProgress, OwnerRecord, OwnerState, PinTarget, Progress, ProgressAttention,
    ProgressLifecycle, ProgressWait, RunSubject, StopCause, TaskId, Transition, UncountedWait,
    WaitReason, WorkAheadMark, adopt, lane_after_retry, owner_adoptable_by, owner_after_job_end,
    owner_after_stop, reconcile_counts, short_run, stop_at_job_boundary, stop_lane,
};
pub use table::{
    Binding, Diagnostic, DispatchRule, Exemption, LaneKind, LaneTable, Locations,
    POOLS_LANE_TABLE_KEYS, ParseError, Parsed, Pin, RawFields, TreeMode, TreeSpec,
    ValidationContext, is_runner_label, lane_table_warnings, lane_table_warnings_in,
    names_lane_instance, parse, parse_accepting, prompt_lane_problems, validate_lane_table,
};
pub use work_ahead::{
    Counters, ParentChange, PendingMerge, PipelineSettings, WorkAheadJudgement, WorkAheadLine,
    WorkAheadReason, WorkAheadRecord, WorkAheadState, WorkAheadVerdict, judge,
};

#[cfg(test)]
mod area_order_tests;
#[cfg(test)]
mod binding_tests;
#[cfg(test)]
mod graph_tests;
#[cfg(test)]
mod group_jobs_tests;
#[cfg(test)]
mod picker_tests;
#[cfg(test)]
mod problem_tests;
#[cfg(test)]
mod stamp_tests;
#[cfg(test)]
mod state_tests;
#[cfg(test)]
mod table_tests;
#[cfg(test)]
mod work_ahead_tests;

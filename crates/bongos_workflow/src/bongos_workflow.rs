//! The engine of bongos workflows (feature 20): the `workflows` settings, the engine with its run
//! lifecycle, the `workflows` live-modes and needs-you sources, and what the views show of a run,
//! which needs no window. The views themselves (the `workflow` actions, gate toasts, run view,
//! Runs panel and status bar item) live outside this crate and are reached through
//! [`ViewHooks`]. Workflows are on by default, and enabling starts nothing by itself. While
//! `workflows.enabled` is false nothing is read or written and no run starts.

pub mod actions;
pub mod admission;
pub mod agent_confinement;
pub mod branch_files;
pub mod builtin_document_write;
pub mod builtin_group_give_back;
pub mod builtin_group_guard;
pub mod builtin_group_update;
pub mod builtin_land_group;
pub mod builtin_merge;
pub mod builtin_nodes;
pub mod builtin_publish;
pub mod builtin_queue_push;
pub mod builtin_records;
pub mod builtin_run;
pub mod builtin_wait;
pub mod commands;
pub mod completion;
pub mod consent;
pub mod deferred_approval;
pub mod definitions;
pub mod detached;
pub mod dispatch;
mod dispatch_agent;
mod dispatch_program;
pub mod documents_source;
pub mod engine;
pub mod env_waits;
pub mod fan_placement;
pub mod gate_policy;
pub mod graph_edits;
pub mod landing;
pub mod launch_extras;
pub mod lifecycle;
pub mod mcp;
pub mod memory_source;
pub mod merge_repos;
pub mod model_routing;
pub mod node_env;
pub mod node_status;
pub mod outcomes;
pub mod prereq_waits;
pub mod present;
pub mod process;
pub mod project_sources;
mod project_unattended;
pub mod project_writes;
pub mod records_read;
pub mod remote;
pub mod repo_access;
pub mod repo_trees;
pub mod reports;
pub mod run_end_checks;
pub mod run_sections;
pub mod runner_claude;
pub mod runner_program;
pub mod runs_view;
pub mod runtime;
mod sandbox_switch;
#[cfg(any(test, feature = "test-support"))]
pub mod scripted;
mod settings;
pub mod shipped;
pub mod sources;
mod start_overrides;
pub mod start_preflight;
pub mod start_refusal;
pub mod supervisor;
pub mod task_link;
#[cfg(any(test, feature = "test-support"))]
pub mod test_world;
pub mod tool_policy;
mod view_hooks;
pub mod wait_arrival;
pub mod work_ahead_hook;
pub mod workflow_tests;
pub mod worktrees;

use ::settings::Settings as _;
use gpui::App;

pub use admission::{
    Admission, NEEDS_NOT_AVAILABLE, NeedsValidator, NodeAdmission, NodeNeeds, NodeWait,
    register_admission,
};
pub use bongos_workflow_model::ValidationHook;
pub use bongos_workflow_model::record::RepoTree;
pub use builtin_nodes::{BuiltinNode, BuiltinNodes, BuiltinStart};
pub use completion::{CompletionHook, CompletionHooks};
pub use deferred_approval::{DeferredApprovalHook, DeferredRefusal, DeferredRelease};
pub use definitions::{HookView, run_hooks_on_disk};
#[cfg(not(any(test, feature = "test-support")))]
pub(crate) use engine::SharedLifecycle;
#[cfg(any(test, feature = "test-support"))]
pub use engine::SharedLifecycle;
pub use engine::{
    EngineRoots, EngineRunner, LiveRun, LiveRunIndex, StartOutcome, UnattendedTextsSource,
    WorkflowEngine, live_run_index,
};
pub use env_waits::{
    EnvironmentProbe, EnvironmentProbes, NodeGo, NodeStartGate, NodeStartGates, Recheck, WaitDue,
};
pub use graph_edits::{GraphEditReceipt, GraphEditRequest, GraphEditSink, GraphEditSinks};
pub use lifecycle::{
    JUDGE_HALT_NEEDS_PERSON, NOT_JUDGE_HALTED, NewDecision, ProjectRunFacts, Refusal, RefusalKind,
    RunId, RunStatus, RunTree, StartRequest, StartSubject, WorkflowEvent,
};
pub use model_routing::{LandedRouting, RoutingSeam};
pub use node_status::{NodeStatus, NodeStatusSource, NodeStatusSources};
pub use prereq_waits::PrereqGoals;
// Temporary old-path re-exports of the modules moved under `present`.
pub use present::documents_view;
pub use present::gates;
pub use present::run_view;
pub use present::runs_panel;
pub use present::status_item;
pub use present::summary;
pub use project_unattended::ProjectUnattended;
pub use remote::{
    InstalledJudgePass, InstalledWorkflowRemote, JudgePass, JudgePassSender, WorkflowPayload,
    WorkflowRemote, WorkflowVerb, execute, execute_awaited,
};
pub use reports::{Deletions, UnattendedRules};
pub use run_end_checks::{JudgeStep, RunEndCheck, RunEndChecks, RunJudge, RunRef, VerifyStep};
pub use run_sections::{RunSection, RunSectionSource, RunSections};
pub use runs_view::RunsView;
pub use runtime::{ProcessOutput, ProcessRequest, RunFacts};
pub use settings::{WorkflowsSettings, record_fields_limit};
pub use start_preflight::{
    ProjectId, REFUSAL as PROFILE_REFUSAL, StartPreflight, StartPreflights, refusal_text,
    refused_problems, summary as refusal_summary,
};
pub use start_refusal::{OnRefusal, RefusalChoice, StartRefusalPolicy};
pub use summary::{
    ChoiceReader, ChoiceWriter, StartChoice, StartPreview, SummaryChoices, SummaryFacts,
    SummaryLine, SummaryLines,
};
pub use view_hooks::ViewHooks;

/// Registers the `workflows` settings and, when `workflows.enabled` is already true, creates the
/// [`WorkflowEngine`]; while it is false nothing is read or written. Call before the views' init.
pub fn init(cx: &mut App) {
    WorkflowsSettings::register(cx);
    landing::register(cx);
    builtin_run::register(cx);
    sandbox_switch::register(cx);
    engine::init(cx);
}

/// Gives this test process a job roots registry of its own, as the app's startup does with its
/// data directory: confining a program node records its writable roots there. The registry lies
/// in a fresh temporary directory, so no two test processes share one, removed when the process
/// exits.
#[cfg(test)]
#[ctor::ctor(unsafe)]
fn init_test_job_roots() {
    static DIRECTORY: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    #[cfg(unix)]
    extern "C" fn remove_directory() {
        if let Some(directory) = DIRECTORY.get() {
            std::fs::remove_dir_all(directory).ok();
        }
    }
    let directory = tempfile::TempDir::new()
        .expect("a temporary directory for the job roots registry")
        .keep();
    util::job_roots::init(&directory.join("roots.json")).ok();
    DIRECTORY.set(directory).ok();
    // SAFETY: registers a function that only reads a static and removes a directory.
    #[cfg(unix)]
    unsafe {
        libc::atexit(remove_directory);
    }
}

#[cfg(test)]
mod admission_tests;
#[cfg(test)]
mod branch_files_tests;
#[cfg(test)]
mod builtin_document_write_tests;
#[cfg(test)]
mod builtin_group_give_back_tests;
#[cfg(test)]
mod builtin_group_guard_tests;
#[cfg(test)]
mod builtin_group_update_tests;
#[cfg(test)]
mod builtin_land_group_tests;
#[cfg(test)]
mod builtin_publish_tests;
#[cfg(test)]
mod builtin_queue_push_tests;
#[cfg(test)]
mod builtin_records_tests;
#[cfg(test)]
mod builtin_run_tests;
#[cfg(test)]
mod builtin_wait_tests;
#[cfg(test)]
mod definitions_tests;
#[cfg(test)]
mod dispatch_flow_tests;
#[cfg(test)]
mod dispatch_tests;
#[cfg(test)]
mod documents_view_tests;
#[cfg(test)]
mod drain_tests;
#[cfg(test)]
mod env_waits_tests;
#[cfg(test)]
mod extra_policy_tests;
#[cfg(test)]
mod fan_placement_tests;
#[cfg(test)]
mod gate_policy_tests;
#[cfg(test)]
mod graph_edits_tests;
#[cfg(test)]
mod handover_tests;
#[cfg(test)]
mod hosted_documents_source_tests;
#[cfg(test)]
mod instances_tests;
#[cfg(test)]
mod layers_regression_tests;
#[cfg(test)]
mod lifecycle_tests;
#[cfg(test)]
mod mcp_tests;
#[cfg(test)]
mod merge_repos_tests;
#[cfg(test)]
mod model_routing_tests;
#[cfg(test)]
mod policy_runtime_tests;
#[cfg(test)]
mod prereq_waits_tests;
#[cfg(test)]
mod program_tests;
#[cfg(test)]
mod project_writes_tests;
#[cfg(test)]
mod readme_tests;
#[cfg(test)]
mod records_read_tests;
#[cfg(test)]
mod repo_access_tests;
#[cfg(test)]
mod reports_tests;
#[cfg(test)]
mod run_sections_tests;
#[cfg(test)]
mod runner_claude_tests;
#[cfg(test)]
mod runner_claude_usage_tests;
#[cfg(test)]
mod runs_panel_tests;
#[cfg(test)]
mod runs_view_tests;
#[cfg(test)]
mod runtime_tests;
#[cfg(test)]
mod sandbox_scenario_tests;
#[cfg(test)]
mod settings_tests;
#[cfg(test)]
mod ship_group_tests;
#[cfg(test)]
mod shipped_review_tests;
#[cfg(test)]
mod shipped_tests;
#[cfg(test)]
mod start_gate_tests;
#[cfg(test)]
mod summary_tests;
#[cfg(test)]
mod test_mode_tests;
#[cfg(test)]
mod verify_runtime_tests;
#[cfg(test)]
mod view_hooks_tests;
#[cfg(test)]
mod worktree_tests;

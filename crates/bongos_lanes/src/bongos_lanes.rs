//! Lanes for bongos, on top of the lane model: the `lanes` settings, the `lanes` definition folder
//! and the prompt check of workflow validation, the run state of lanes in a project's state store
//! with its snapshot exporter, the live and activity sources a project repository reads, the
//! `lane-run-scope` approval hook, and the host side of the lane commands. The views (the `lanes`
//! actions, the lanes view, the last window close, the summary and dry run buffers) are in
//! `bongos_lanes_ui`; nothing here depends on a UI crate.
//! Also where a lane's trees and directories go and how they are made (`locations`, `create`,
//! `prepare`), the job environment (`env`), the project profile seam and the job hooks; a job's
//! trees (`job_trees`), the reset and save of a lane's persistent tree and the merge in it
//! (`lane_tree`), the worktree roots lanes give a hand start (`roots`), and a task's trees with
//! the exclusive leases of a lane's second tree that the checks ask for (`task_trees`). The
//! dispatcher (`dispatcher`, `dispatch_job`) picks, starts and ends the lanes' jobs in one loop,
//! with the pick extensions of other features (`pick_extension`) taking part in its picks;
//! `adopt` gives a stopped or halted task to a free lane, and `accept_graph` lands the graph stamp.
//! A prepared task's first job runs its rule's staleness script first (`staleness`). Other
//! features decide what a waiting lane does through the lane wait handlers (`lane_waits`), whose
//! asks reach the Work panel through the `lanes` needs-you source. After a crash,
//! `recovery` reconciles the lanes with the loaded runs when a process becomes the writer and at
//! every `lanes: start`: a dead host's dispatcher is closed, unstarted jobs are cleared and
//! `on_interruption` decides whether an interrupted lane run is resumed once or waits.

mod accept_graph;
mod adopt;
mod blocker_source;
mod create;
mod definitions;
mod dispatch_job;
mod dispatcher;
mod done_owners;
mod dry_run;
mod engine_scope;
mod env;
mod exporter;
pub mod fan_seam;
#[allow(dead_code)]
mod fix_facts;
mod gate_notify;
mod github_branch;
pub mod github_host;
mod group_facts;
pub mod group_finish;
pub mod group_jobs;
mod hooks;
mod host;
mod hosted_progress;
pub mod hosted_support;
pub mod hosted_write_filter;
mod job_trees;
mod lane_control;
mod lane_git;
mod lane_tree;
mod lane_waits;
mod lanes_rows;
mod locations;
pub mod notify;
mod pick_extension;
pub mod pipeline_counters;
mod prepare;
mod profile;
pub mod read_modes;
mod recovery;
pub mod remote_claims;
mod roots;
mod run_notify;
mod runs;
mod scope;
mod set_pipeline;
mod settings;
mod staleness;
mod status_doc;
mod store;
mod summary;
mod task_trees;
mod wait_graph_source;
mod wait_text;
mod window_lanes;
mod work_ahead_resolve;
mod work_ahead_watch;

use std::rc::Rc;
use std::sync::Arc;

use bongos_project_repo::{LiveSources, project_hooks};
use gpui::App;

pub use accept_graph::{
    ACCEPT_SUBJECT, Accepted, STAMP_FILE, accept_graph, accept_graph_for_peer, accept_graph_now,
    lane_table_at, read_stamp, stamp_at, stamp_path,
};
pub use adopt::{AdoptRequest, Adopted, LeftWork};
/// The writers' participants live in the engine host, which drains them at a handover; lanes
/// and other features register theirs here.
pub use bongos_engine_host::{WriterParticipant, WriterParticipants};
pub use bongos_lanes_model::{AssignedWork, Assignment, EnvEdit, LaneId, Problem, StopCause};
pub use bongos_workflow::ProjectUnattended;
pub use create::{CreateError, check_root, create_below_existing, lexical};
pub use definitions::{
    LANES_FILE, LANES_FOLDER, RULES, contribute, lanes_diagnostics, prompt_lane_diagnostics,
};
pub use dispatch_job::{DROPPED_BEFORE_START, HISTORY_BY};
pub use dispatcher::{
    AheadLanding, DEFAULT_DISPATCHER, DISPATCHER_KEY, Dispatcher, DispatcherConfig,
    DispatcherRecord, JobCommit, JobDefinitionPolicies, JobDefinitionPolicy, JobEngine, JobSetup,
    Lanes, LanesHost, LanesParts, LanesStarted, NOT_STARTED_BEFORE_A_CRASH, NOTHING_READY,
    PROJECT_UNATTENDED, PolicyFactory, RecordedBound, StartLanes, StartRefusal,
    VerifiedCommitPolicy, dispatcher_record, put_dispatcher,
};
pub use done_owners::CLEARED_NO_CHECKS;
pub use dry_run::{
    Arrivals, DryRunInputs, HostedWait, HostedWaits, PipelineCounters, dry_run_buffer,
    dry_run_buffer_counted, dry_run_buffer_in, dry_run_buffer_with, dry_run_text,
    dry_run_text_with, idle_reasons, idle_reasons_with, no_arrivals, nothing_reason,
    nothing_reason_with, work_ahead_text,
};
pub use engine_scope::{EngineScope, RUNNER_LABEL_ENV, runs_on_label};
pub use env::{apply_env, second_tree_env, tip_env};
pub use exporter::{EXPORT_NAMESPACE, LanesExporter, STATE_FILE};
pub use fix_facts::{GraphFacts, fix_holds, queue_plan, queue_plan_parked};
pub use gate_notify::{notify_open_gates, observe_gates, record_open_gates};
pub use group_jobs::{GroupJobs, group_job_request};
pub use hooks::{AFTER_TREE_CREATED, BEFORE_JOB, BeforeJob, JobEnd, JobHook, JobHookCx, JobHooks};
pub use host::{
    HOST_PREFIX, HostDispatcher, LanesPayload, ParkedJobs, ParkedSource, ProjectLanesHost,
    WINDOW_PREFIX, dispatcher_running, drain_dispatcher, ensure_window_lanes,
    lanes_host_with_authority, live_facts, live_facts_on_disk, pick_now_in, project_authority,
    project_authority_from, project_authority_with, register_host, remote_authority,
    remote_authority_with, window_lanes,
};
pub use job_trees::{
    CurrentJobTrees, ExtraRepositories, JobRepositories, JobRepository, JobStart, JobTrees,
    LaneJobRequest, RunSync, StartedTrees, forbidden_for, prepare_lane_job, start_job_trees,
};
pub use lane_control::{
    BOUND_REASON, DispatcherPhase, LaneEvent, LaneEvents, LaneStatus, LaneTarget, LanesStatus,
    RunEnd, status_from_read, stop_lanes_in,
};
pub use lane_tree::{
    Forbidden, LaneMerge, LaneMergeError, LaneMerged, LastEnd, LastRun, MergeTarget, ResetOutcome,
    ResetRequest, SAVE_EMAIL, SAVE_NAME, SAVED_REFS, SaveError, SaveTarget, Saved, add_tree,
    check_own_tree, git_tree_maker, lane_tree, merge_in_lane_tree, reset_tree, save_left_work,
};
pub use lane_waits::{
    ASK_PREFIX, LaneAsk, LaneWaitAction, LaneWaitHandler, LaneWaitHandlers, NEEDS_YOU_SOURCE,
    read_asks, register_needs_you,
};
pub use lanes_rows::{
    BranchRow, CapUsage, HOSTED_PLACE, HaltedRow, HostedCapUsage, HostedHalted, HostedLaneFacts,
    HostedReadProvenance, HostedRow, LaneRow, LanesViewRows, NeedsYouRow, RowFacts, WorkAheadFact,
    WorkAheadNote, apply_pipeline_counters, apply_work_ahead, branch_link, branch_state_text,
    caps_line, halted_rows, hosted_rows, hosted_rows_of_status, lanes_view_rows,
    lanes_view_rows_with, run_lifecycle_text, runs_on_text, time_in_job,
};
pub use locations::{
    Fallback, LaneLocation, LaneLocations, Layer, LocationInputs, Place, RepositoryPlace,
    binding_of, check_lanes, check_overlap, resolve_lane, table_lane_ids, tree_name, tree_slug,
};
pub use pick_extension::{
    ExtensionPick, Holds, JobChange, LaneAfterJob, PickContext, PickExtension, PickExtensions,
    PlannedPick, instance_room, pick_context, pick_holds, run_at_node, run_created, run_failure,
    task_active_run, transaction_project, with_pick_context, with_pick_extensions,
};
pub use prepare::{
    FreeSpace, MakeTree, PrepareRequest, PreparedLane, TreeRequest, check_floors, prepare_lane,
    system_free_space, wait_lane,
};
pub use profile::{LaneProfileSource, LaneProfiles};
pub use recovery::{
    HOST_STOPPED, INTERRUPTIONS_PREFIX, InterruptionRecord, RECOVERY_RETRY, Recovered,
    interruption_policy, read_interruption, recover,
};
pub use remote_claims::{
    ClaimClass, ClaimNotes, ClaimOutcome, ClaimRequest, ExecutorWaiter, LanesAuthority,
    RemoteAuthority, TreeOf,
};
pub use roots::{LaneRootResolver, LaneTables};
pub use runs::{LaneActivity, LaneLiveSource, LaneRuns, OwnedScope, SOURCE_NAME};
pub use scope::LaneRunScope;
pub use set_pipeline::{PipelineSet, pipeline_set_message, toggle_pipeline, toggle_pipeline_now};
pub use settings::{LanesHostSettings, LanesOnInterruption, LanesOnLastWindowClose, LanesSettings};
pub use staleness::{
    PinnedTree, Staleness, StalenessCheck, run_staleness_script, staleness_answer,
    staleness_program,
};
pub use status_doc::{
    STATUS_SCHEMA, StatusFacts, status_doc, status_doc_with, status_doc_with_arrivals,
};
pub use store::{
    LANE_PREFIX, LANES_NAMESPACE, OWNER_PREFIX, delete_lane, delete_owner, put_lane, put_owner,
    put_work_ahead, read_state, read_state_in, read_work_ahead, set_job_commit, write_state,
};
pub use summary::{
    HandoverNote, KindCount, StartableWorkflow, SummaryAbout, SummaryInputs, SummarySection,
    SummarySections, UnattendedChoice, WorkflowSummary, summary_text,
};
pub use task_trees::{
    LaneLease, LaneTaskTrees, LaneTreeSetup, OwedTasks, ProcessEnv, SecondTreeLeases, TopLevelOf,
    TreeHold, no_top_level, open_projects_owed, process_env,
};
pub use wait_graph_source::{LanesEdgeSource, sync_wait_graph_source};
pub use wait_text::{WaitTextFn, WaitTextFormatters};
pub use window_lanes::{OFF_MESSAGE, WindowLanes, accepted_message, adopted_message};
pub use work_ahead_resolve::{
    ParentChoice, RebaseArgs, ResolveRequest, continue_on, park, rebase_onto_default, split_leaves,
    waiting_children,
};

/// Registers the settings, the `lanes` definition folder and the prompt check, the `lanes` state
/// exporter, the live and activity sources, and the `lane-run-scope` approval hook, all over one
/// [`LaneRuns`] kept as a global, the lanes' [`LaneTaskTrees`] as the checks' tree provider, and
/// the `lanes` needs-you source.
/// Nothing here starts a lane; while `lanes.enabled` is false no lanes state is known, so the
/// sources and the hook say nothing and no tree is lent.
pub fn init(cx: &mut App) {
    use ::settings::Settings as _;
    LanesSettings::register(cx);
    definitions::register(cx);
    LanesExporter::register(&bongos_project_repo::project_hooks_or_install(cx));
    // A group's finish guard reads its steps' results (and where they landed) from their task
    // records under a remote authority.
    let wiring = bongos_workflow::extensions::EngineExtensions::update(cx, |extensions| {
        extensions.wiring.clone()
    });
    wiring.set_step_results(Arc::new(|fresh| {
        remote_claims::record_results(
            fresh
                .records
                .iter()
                .map(|(key, record)| (key, record.body.as_str())),
        )
    }));
    let runs = LaneRuns::default();
    LiveSources::register(Arc::new(LaneLiveSource { runs: runs.clone() }), cx);
    if let Some(hooks) = project_hooks(cx) {
        hooks
            .activity_sources
            .push(Arc::new(LaneActivity { runs: runs.clone() }));
    }
    LaneRunScope::register(runs.clone(), cx);
    bongos_work_engine::BlockerSources::register(
        Rc::new(blocker_source::LaneBlockers::new(runs.clone())),
        cx,
    );
    cx.set_global(runs.clone());
    bongos_work_engine::WorktreeRootResolvers::register(Arc::new(LaneRootResolver), cx);
    bongos_work_engine::overview::RootLayers::register(roots::open_project_root_layer, cx);
    let trees = LaneTaskTrees::new(
        runs,
        CurrentJobTrees::global(cx),
        no_top_level(),
        process_env(),
    );
    trees.set_owed(open_projects_owed(
        bongos_work_engine::project_repos::OpenProjectRepos::global(cx),
    ));
    trees.register(cx);
    register_needs_you(cx);
    register_host(cx);
    read_modes::register(cx);
    github_host::register(cx);
    observe_gates(cx);
    run_notify::init(cx);
    WriterParticipants::register(Rc::new(recovery::LanesRecovery), cx);
    wait_graph_source::init(cx);
}

#[cfg(test)]
mod accept_graph_tests;
#[cfg(test)]
mod blocker_source_tests;
#[cfg(test)]
mod create_tests;
#[cfg(test)]
mod definitions_tests;
#[cfg(test)]
mod dispatch_job_tests;
#[cfg(test)]
mod dispatch_sync_tests;
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(not(test), allow(unused))]
mod dispatcher_tests;
#[cfg(test)]
mod done_owners_tests;
#[cfg(test)]
mod engine_scope_tests;
#[cfg(test)]
mod env_tests;
#[cfg(test)]
mod exporter_tests;
#[cfg(test)]
mod fan_seam_tests;
#[cfg(test)]
mod fix_facts_tests;
#[cfg(test)]
mod github_host_alerts_tests;
#[cfg(test)]
mod github_host_give_back_tests;
#[cfg(test)]
mod github_host_jobs_tests;
#[cfg(test)]
mod github_host_pass_queues_tests;
#[cfg(test)]
mod github_host_pass_seams_tests;
#[cfg(test)]
mod github_host_pass_tests;
#[cfg(test)]
mod github_host_plan_tests;
#[cfg(test)]
mod github_host_settings_tests;
#[cfg(test)]
mod github_host_view_tests;
#[cfg(test)]
mod github_host_writers_tests;
#[cfg(test)]
mod host_tests;
#[cfg(test)]
mod hosted_progress_tests;
#[cfg(test)]
mod hosted_records_tests;
#[cfg(test)]
mod hosted_write_filter_tests;
#[cfg(test)]
mod job_trees_tests;
#[cfg(test)]
mod lane_tree_recovery_tests;
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(not(test), allow(unused))]
mod lane_tree_tests;
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(not(test), allow(unused))]
mod locations_tests;
#[cfg(test)]
mod pipeline_counters_tests;
#[cfg(test)]
mod prepare_tests;
#[cfg(test)]
mod progress_write_tests;
#[cfg(test)]
mod remote_claims_tests;
#[cfg(test)]
mod roots_tests;
#[cfg(test)]
mod runs_tests;
#[cfg(test)]
mod scope_tests;
#[cfg(test)]
mod staleness_tests;
#[cfg(test)]
mod store_tests;
#[cfg(test)]
mod task_trees_tests;
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(not(test), allow(unused))]
pub mod test_support;
#[cfg(test)]
mod wait_graph_scenarios_tests;
#[cfg(test)]
mod wait_graph_source_tests;
#[cfg(test)]
mod work_ahead_resolve_tests;
#[cfg(test)]
mod work_ahead_watch_tests;

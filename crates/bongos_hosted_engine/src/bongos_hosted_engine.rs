//! The hosted engine: the `github` host command and read mode (the router), and `github branch`,
//! one branch of a fan-out spread over hosted jobs. It reads the lanes crate's hosted code through
//! `bongos_lanes::github_host` and `bongos_lanes::hosted_support`.

mod branch;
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
mod give_back;
mod job_setup;
mod job_verbs;
mod parts;
#[cfg(test)]
mod parts_tests;
mod pass;
mod pass_queues;
mod pass_seams;
mod plan;
#[cfg(test)]
mod progress_write_tests;
mod router;
mod settings;
#[cfg(test)]
mod test_support {
    pub mod hosted;
}
mod view;
mod writers;

use gpui::App;

pub use job_verbs::{clear_pause_from_window, evidence_from_window, release_from_window};
pub use parts::{
    ChangedRecordsPart, HealBudgetPart, HealingParts, HealingProbePart, HoldsPart, HostedParts,
    HostedServices, ItemGiveBackPart, JobParts, ObserverPart, PassParts, PreflightPart, QueuesPart,
    SettingsParts, StopSinkPart, StopTriggersPart, TriggersPart, VerifyPart, WatchPart,
};
pub use pass_queues::{
    HostedQueues, assignment_item, free_fix_item, graph_with_verdicts, hosted_explain, queue_fixes,
};
pub use pass_seams::{
    CodeRefs, HostHealth, HostMerged, HostSeams, HostWarm, HostWatch, PassState,
    ambient_actions_options, ended_items_of, fix_items_of, health_step, records_of, watchers_step,
    workflow_repository,
};
pub use plan::{
    PlanBuildError, api_limits, fan_cap, held_read, held_view_of, load, max_pause_minutes,
    plan_from_files, planned_kinds, read_status_records,
};
pub use settings::{
    HostedRead, PlanSettings, fan_out_of, hosted_read_async, hosted_settings_read,
    hosted_settings_read_kept, hosted_settings_readable, hosted_settings_shown, job_budget,
    job_budget_async, plan_settings, plan_settings_async, settings_of_file,
    settings_of_file_placed, spread_limit_of, watch_hosted_settings,
};
pub use view::read_hosted_view;
pub use writers::{
    EVIDENCE_OFF, EvidenceFlight, EvidenceSource, FORCED_EVIDENCE_WAITS, GiveBackEvidence,
    SharedEvidence, SharedWriter, begin_evidence, begin_write, evidence_input, evidence_now,
    evidence_source_of, evidence_write, kind_of_engine, process_evidence_writer, progress,
    run_write, unix_now,
};

/// Registers the host command and the read mode `github`, and sets the app's [`HostedServices`]
/// (once: a second call replaces nothing).
pub fn init(cx: &mut App) {
    router::register(cx);
    if HostedServices::install(cx) {
        let names = cx.global::<HostedServices>().parts.names();
        log::info!("hosted parts: {}", names.join(", "));
    }
}

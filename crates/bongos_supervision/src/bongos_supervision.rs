//! Supervision for bongos: the `supervision` settings, the landing check `heal-tiers` (which
//! refuses a change that names a healing tier the routing table does not declare), the
//! tool-call guard of heal runs ([`heal_guard`]), the `watchers/` definition folder and the
//! watcher host, which runs the watchers over the writer's snapshot in a process of its own
//! (`bongos --watcher-host <project id>`), the writer's side of it (the snapshot writer and the
//! [`SupervisionParticipant`] that keeps the host running), the `healing/` and `supervision/`
//! definition folders, the landing check `compatibility-mark` and the approval hooks of heals'
//! changes.

pub mod alert_router;
pub mod compatibility_mark;
pub mod declaration_edit;
pub mod estimate_writer;
pub mod hand_off;
pub mod heal_approval;
pub mod heal_check;
pub mod heal_command_engine;
pub mod heal_coordinator;
pub mod heal_exporter;
pub mod heal_guard;
pub mod heal_handoff;
pub mod heal_host_command;
pub mod heal_hub;
pub mod heal_landing;
mod heal_landing_events;
pub mod heal_notes;
pub mod heal_overrun;
pub mod heal_promote;
pub mod heal_promote_engine;
pub mod heal_recovery;
pub mod heal_rerun;
pub mod heal_rows;
pub mod heal_seams;
pub mod heal_starter;
pub mod heal_store;
mod heal_tiers;
pub mod heal_triage;
pub mod heal_wiring;
pub mod notices;
pub mod progress_input;
pub mod roll_coordinator;
pub mod roll_mark;
pub mod roll_rollout;
pub mod roll_wiring;
pub mod router_seams;
pub mod router_store;
pub mod run_tests;
pub mod sections;
pub mod settings_rows;
pub mod snapshot_writer;
pub mod supervision_folders;
pub mod supervision_participant;
pub mod supervision_rows;
mod supervision_settings;
pub mod supervision_source;
pub mod test_mode;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod toast_tracker;
pub mod toast_wiring;
pub mod unattended_protected;
pub mod watcher_folder;
pub mod watcher_host;
pub mod watcher_reader;
pub mod watcher_scripts;
pub mod writer_wiring;

#[cfg(test)]
mod alert_router_tests;
#[cfg(test)]
mod compatibility_mark_tests;
#[cfg(test)]
mod declaration_edit_tests;
#[cfg(test)]
mod default_settings_tests;
#[cfg(test)]
mod desktop_notify_tests;
#[cfg(test)]
mod estimate_writer_tests;
#[cfg(test)]
mod hand_off_tests;
#[cfg(test)]
mod heal_approval_tests;
#[cfg(test)]
mod heal_check_tests;
#[cfg(test)]
mod heal_command_engine_tests;
#[cfg(test)]
mod heal_coordinator_tests;
#[cfg(test)]
mod heal_exporter_tests;
#[cfg(test)]
mod heal_guard_tests;
#[cfg(test)]
mod heal_landing_tests;
#[cfg(test)]
mod heal_notes_tests;
#[cfg(test)]
mod heal_overrun_tests;
#[cfg(test)]
mod heal_promote_tests;
#[cfg(test)]
mod heal_recovery_tests;
#[cfg(test)]
mod heal_rerun_tests;
#[cfg(test)]
mod heal_starter_tests;
#[cfg(test)]
mod heal_tiers_tests;
#[cfg(test)]
mod heal_triage_tests;
#[cfg(test)]
mod heal_wiring_tests;
#[cfg(test)]
mod hosted_watch_tests;
#[cfg(test)]
mod notices_tests;
#[cfg(test)]
mod perf_tests;
#[cfg(test)]
mod progress_input_tests;
#[cfg(test)]
mod roll_coordinator_tests;
#[cfg(test)]
mod roll_mark_tests;
#[cfg(test)]
mod roll_rollout_tests;
#[cfg(test)]
mod roll_wiring_tests;
#[cfg(test)]
mod run_tests_tests;
#[cfg(test)]
mod sections_tests;
#[cfg(test)]
mod snapshot_writer_tests;
#[cfg(test)]
mod supervision_folders_tests;
#[cfg(test)]
mod supervision_source_tests;
#[cfg(test)]
mod test_mode_tests;
#[cfg(test)]
mod unattended_protected_tests;
#[cfg(test)]
mod wait_graph_starved_tests;
#[cfg(test)]
mod watcher_host_tests;
#[cfg(test)]
mod writer_wiring_tests;

use std::sync::Arc;

use bongos_project_repo::{
    DefinitionRuleSet, FolderValidator, LandingChecks, RuleContext, install_contributor,
};
use gpui::App;
use settings::{Settings as _, SettingsStore};

pub use bongos_supervision_model;
pub use compatibility_mark::{
    COMPATIBILITY_MARK_CHECK, CompatibilityMarkCheck, compatibility_mark_outcome,
};
pub use hand_off::{HandOffInput, HandOffRun, OpenDecision};
pub use heal_approval::{
    HEALER_NOTES_HOOK, HEALER_PROTECTED_HOOK, HEALER_REVIEW_HOOK, Switch, heal_hooks,
    register_heal_hooks,
};
pub use heal_command_engine::{HealCommand, apply_with};
pub use heal_coordinator::{Coordinator, CoordinatorSeams, Outcome};
pub use heal_exporter::HealExporter;
pub use heal_guard::{HealGuard, register_heal_guard};
pub use heal_hub::{HealHub, HealHubGlobal};
pub use heal_rows::{
    HEAL_NAMESPACE, HealChangeKind, HealChangeRow, HealReviewRow, HealRows, ProjectStateRows,
    change_digest, change_key, review_key,
};
pub use heal_starter::{
    HEAL_WORKFLOW, HealEngine, HealFailure, HealFailures, HealProject, HealRouting, HealRunSeams,
    HealRunStarter, HealWorkingCopies,
};
pub use heal_tiers::{HEAL_TIERS_CHECK, HealTiers, HealTree, heal_tier_problems};
pub use heal_triage::TriageOutcome;
pub use notices::{InboxOff, NoticeFanout};
pub use roll_coordinator::{
    Applied, HandStartedRuns, NoHandStartedRuns, RollCoordinator, RollJobHook, RollNotices,
    RollPolicy, RollRouting, RollSeams, install_roll,
};
pub use roll_rollout::{
    AGREE_NEEDS_A_WINDOW, Agreement, InboxNotices, LanesRollout, LogNotices, RolloutLanes,
    install_rollout,
};
pub use sections::{OpenTarget, SectionsInput, SupervisionSections};
pub use snapshot_writer::{
    HostSpawner, Liveness, Observed, ObservedRun, SnapshotWriter, WATCHER_HOST_FLAG,
};
pub use supervision_participant::{
    RouterWiring, SnapshotSource, StoreFactory, SupervisionParticipant,
};
pub use supervision_rows::SupervisionRows;
pub use supervision_settings::{
    DiskFloor, HealSettings, ReviewSettings, RollSettings, SupervisionSettings, Wake, WatchSettings,
};
pub use supervision_source::{StoreSupervision, SupervisionSource};
pub use unattended_protected::{
    UNATTENDED_PROTECTED_HOOK, UnattendedProtected, register_unattended_protected,
};
pub use writer_wiring::{SupervisionWriter, init_writer};

/// Registers the `supervision` settings, the `heal-tiers` and `compatibility-mark` landing
/// checks, the `watchers`, `healing` and `supervision` definition folders, the approval hooks of
/// heals' changes and the heal guard. The checks and hooks read whether supervision is on when
/// they run, so a settings change is seen by the next one; while it is off they pass and have no
/// opinion. The guard applies to every run the healer started, whatever the settings say. The
/// `unattended-protected` hook reads master's unattended-approvals setting instead.
pub fn init(cx: &mut App) {
    install(cx);
}

/// The folders and checks of supervision as an installable contributor.
pub const RULES: bongos_project_repo::Contributor = bongos_project_repo::Contributor {
    name: "supervision",
    contribute,
};

/// Adds the `watchers`, `healing` and `supervision` folders and the names of the `heal-tiers` and
/// `compatibility-mark` checks to `set`, whatever the context's settings say (the folders are validated
/// whether supervision is on or off). The `heal-tiers` check over a tree's files judges nothing
/// unless `supervision.enabled` is on in the context's settings, and reads the routing table at
/// `unattended_runs.routing.table`.
pub fn contribute(set: &mut DefinitionRuleSet, context: &RuleContext) {
    set.add_check_name(heal_tiers::HEAL_TIERS_CHECK);
    let (table, enabled) = heal_tiers::tree_check_values(context.settings());
    set.add_tree_rule(heal_tiers::HEAL_TIERS_CHECK, move |files, _| {
        heal_tiers::heal_tree_diagnostics(files, &table, enabled)
    });
    set.add_check_name(compatibility_mark::COMPATIBILITY_MARK_CHECK);
    set.add_folder_validator(
        watcher_folder::WATCHERS_FOLDER,
        FolderValidator::new(
            std::any::type_name_of_val(&watcher_folder::validate_folder),
            |path, text, _| watcher_folder::folder_diagnostics(path, text),
        ),
    );
    set.add_folder_validator(
        supervision_folders::HEALING_FOLDER,
        FolderValidator::new(
            std::any::type_name_of_val(&supervision_folders::validate_healing),
            |path, text, _| supervision_folders::healing_diagnostics(path, text),
        ),
    );
    set.add_folder_validator(
        supervision_folders::SUPERVISION_FOLDER,
        FolderValidator::new(
            std::any::type_name_of_val(&supervision_folders::validate_supervision),
            |path, text, _| supervision_folders::supervision_diagnostics(path, text),
        ),
    );
}

/// What [`init`] does, returning the registered `heal-tiers` check.
fn install(cx: &mut App) -> HealTiers {
    install_with_switch(cx).0
}

/// What [`init`] does, returning the registered `heal-tiers` check and the switch the other
/// checks and hooks read.
fn install_with_switch(cx: &mut App) -> (HealTiers, Switch) {
    SupervisionSettings::register(cx);
    install_contributor(RULES, cx);
    let check = HealTiers::new();
    check.sync(cx);
    let switch = Switch::new(SupervisionSettings::get_global(cx).enabled);
    let observed = check.clone();
    let observed_switch = switch.clone();
    cx.observe_global::<SettingsStore>(move |cx| {
        observed.sync(cx);
        observed_switch.set(SupervisionSettings::get_global(cx).enabled);
    })
    .detach();
    LandingChecks::register(Arc::new(check.clone()), cx);
    LandingChecks::register(Arc::new(CompatibilityMarkCheck::new(switch.clone())), cx);
    bongos_lanes::github_host::set_pass_watch(std::rc::Rc::new(hosted_watch_rules), cx);
    register_heal_hooks(
        &switch,
        Arc::new(heal_rows::ProjectStateRows::of_this_machine()),
        cx,
    );
    register_unattended_protected(cx);
    register_heal_guard(cx);
    HealExporter::register(&switch);
    // The check works in the heal run's working copy of a project this process holds the writer
    // of, read through the app's heal wiring.
    let heal = heal_wiring::HealContext::global(cx);
    heal_check::register_heal_check(Arc::new(heal_wiring::RepoHealCheck(heal)), cx);
    heal_host_command::install(cx);
    progress_input::register(cx);
    test_mode::install(cx);
    (check, switch)
}

/// The rules of the hosted dispatcher pass's watchers step: the declarations in force over the
/// project's `watchers/` files at the commit the pass reads (the shipped ones with the project's
/// laid over them, as the watcher host reads them) and the thresholds the watch settings give.
/// While supervision is off the pass has no watchers step.
pub fn hosted_watch_rules(
    files: Result<std::collections::BTreeMap<String, String>, String>,
    cx: &mut App,
) -> Option<bongos_lanes::github_host::PassWatchRules> {
    let settings = SupervisionSettings::get_global(cx);
    if !settings.enabled {
        return None;
    }
    let handover = bongos_lanes::LanesSettings::try_get(cx)
        .map_or(0, |lanes| lanes.host.handover_timeout.as_secs());
    let long_hours = bongos_unattended::UnattendedRunsSettings::try_get(cx).map_or(0, |runs| {
        u64::try_from(runs.waits.long.num_hours().max(0)).unwrap_or(0)
    });
    Some(bongos_lanes::github_host::PassWatchRules {
        declarations: files.map(|files| watcher_declarations(&files)),
        thresholds: watch_thresholds(&settings.watch, handover, long_hours),
    })
}

/// The declarations in force over the project's `watchers/` files; one that does not check is
/// left out (a shipped one it would replace stays) and logged.
pub fn watcher_declarations(
    files: &std::collections::BTreeMap<String, String>,
) -> Vec<bongos_supervision_model::watchers::Declaration> {
    let (declarations, problems) = watcher_folder::effective(files);
    for (name, problem) in problems {
        log::warn!("watchers: the declaration {name} is not used: {problem}");
    }
    declarations.into_values().collect()
}

/// The pass thresholds the `supervision.watch` settings give, over the built-in defaults;
/// `handover_timeout_seconds` is `lanes.host.handover_timeout_seconds` and `long_hours`
/// `unattended_runs.wait.long_hours`, which the caller reads.
pub fn watch_thresholds(
    watch: &WatchSettings,
    handover_timeout_seconds: u64,
    long_hours: u64,
) -> bongos_supervision_model::pass::Thresholds {
    bongos_supervision_model::pass::Thresholds {
        stall_minutes: watch.stall_minutes,
        heartbeat_minutes: watch.heartbeat_minutes,
        repeat_minutes: watch.repeat_minutes,
        debounce_seconds: watch.debounce.as_secs(),
        linger_minutes: watch.linger_minutes,
        long_hours,
        stuck_hold_hours: watch.stuck_hold_hours,
        starved_minutes: watch.starved_minutes,
        overrun_cold_minutes: watch.overrun_cold_minutes,
        overrun_extend_factor: watch.overrun_extend_factor,
        overrun_wait_extra: watch.overrun_wait_extra,
        overrun_silence_minutes: watch.overrun_silence_minutes,
        overrun_stale_minutes: watch.overrun_stale_minutes,
        overrun_limit_guard_minutes: watch.overrun_limit_guard_minutes,
        stall_enabled: true,
        disk_min_bytes: watch.disk_floor.min_bytes,
        disk_min_percent: u64::from(watch.disk_floor.min_percent),
        disk_rearm_percent: u64::from(watch.disk_rearm_percent),
        interval_seconds: watch.interval.as_secs(),
        handover_timeout_seconds,
    }
}

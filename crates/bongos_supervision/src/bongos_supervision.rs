//! Supervision for bongos: the `supervision` settings, the landing check `heal-tiers` (which
//! refuses a change that names a healing tier the routing table does not declare), the
//! tool-call guard of heal runs ([`heal::heal_guard`]), the `watchers/` definition folder and the
//! watcher host, which runs the watchers over the writer's snapshot in a process of its own
//! (`bongos --watcher-host <project id>`), the writer's side of it (the snapshot writer and the
//! [`SupervisionParticipant`] that keeps the host running), the `healing/` and `supervision/`
//! definition folders, the landing check `compatibility-mark` and the approval hooks of heals'
//! changes.

pub mod compatibility_mark;
pub mod core;
pub mod declaration_edit;
pub mod heal;
pub mod roll;
pub mod router;
pub mod sections;
pub mod settings_rows;
pub mod supervision_folders;
pub mod supervision_rows;
mod supervision_settings;
pub mod supervision_source;
pub mod test_mode;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod unattended_protected;
pub mod watch;

#[cfg(test)]
mod compatibility_mark_tests;
#[cfg(test)]
mod declaration_edit_tests;
#[cfg(test)]
mod default_settings_tests;
#[cfg(test)]
mod desktop_notify_tests;
#[cfg(test)]
mod hosted_watch_tests;
#[cfg(test)]
mod perf_tests;
#[cfg(test)]
mod sections_tests;
#[cfg(test)]
mod supervision_folders_tests;
#[cfg(test)]
mod test_mode_tests;
#[cfg(test)]
mod unattended_protected_tests;
#[cfg(test)]
mod wait_graph_starved_tests;

use std::rc::Rc;
use std::sync::Arc;

use anyhow::anyhow;
use bongos_project_repo::{
    DefinitionRuleSet, FolderValidator, LandingChecks, RuleContext, install_contributor,
};
use gpui::App;
use settings::{Settings as _, SettingsStore};

pub use bongos_supervision_model;
pub use compatibility_mark::{
    COMPATIBILITY_MARK_CHECK, CompatibilityMarkCheck, compatibility_mark_outcome,
};
pub use core::heal_hub::{HealHub, HealHubGlobal};
pub use heal::hand_off::{HandOffInput, HandOffRun, OpenDecision};
pub use heal::heal_approval::{
    HEALER_NOTES_HOOK, HEALER_PROTECTED_HOOK, HEALER_REVIEW_HOOK, Switch, heal_hooks,
    register_heal_hooks,
};
pub use heal::heal_command_engine::{HealCommand, apply_with};
pub use heal::heal_coordinator::{Coordinator, CoordinatorSeams, Outcome};
pub use heal::heal_exporter::HealExporter;
pub use heal::heal_guard::{HealGuard, register_heal_guard};
pub use heal::heal_rows::{
    HEAL_NAMESPACE, HealChangeKind, HealChangeRow, HealReviewRow, HealRows, ProjectStateRows,
    change_digest, change_key, review_key,
};
pub use heal::heal_starter::{
    HEAL_WORKFLOW, HealEngine, HealFailure, HealFailures, HealProject, HealRouting, HealRunSeams,
    HealRunStarter, HealWorkingCopies,
};
pub use heal::heal_tiers::{HEAL_TIERS_CHECK, HealTiers, HealTree, heal_tier_problems};
pub use heal::heal_triage::TriageOutcome;
pub use roll::roll_coordinator::{
    Applied, HandStartedRuns, NoHandStartedRuns, RollCoordinator, RollJobHook, RollNotices,
    RollPolicy, RollRouting, RollSeams, install_roll,
};
pub use roll::roll_rollout::{
    AGREE_NEEDS_A_WINDOW, Agreement, InboxNotices, LanesRollout, LogNotices, RolloutLanes,
    install_rollout,
};
pub use router::notices::{InboxOff, NoticeFanout};
pub use router::writer_wiring::{SupervisionWriter, init_writer};
pub use sections::{OpenTarget, SectionsInput, SupervisionSections};
pub use supervision_rows::SupervisionRows;
pub use supervision_settings::{
    DiskFloor, HealSettings, ReviewSettings, RollSettings, SupervisionSettings, Wake, WatchSettings,
};
pub use supervision_source::{StoreSupervision, SupervisionSource};
pub use unattended_protected::{
    UNATTENDED_PROTECTED_HOOK, UnattendedProtected, register_unattended_protected,
};
pub use watch::snapshot_writer::{
    HostSpawner, Liveness, Observed, ObservedRun, SnapshotWriter, WATCHER_HOST_FLAG,
};
pub use watch::supervision_participant::{
    RouterWiring, SnapshotSource, StoreFactory, SupervisionParticipant,
};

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
    set.add_check_name(heal::heal_tiers::HEAL_TIERS_CHECK);
    let (table, enabled) = heal::heal_tiers::tree_check_values(context.settings());
    set.add_tree_rule(heal::heal_tiers::HEAL_TIERS_CHECK, move |files, _| {
        heal::heal_tiers::heal_tree_diagnostics(files, &table, enabled)
    });
    set.add_check_name(compatibility_mark::COMPATIBILITY_MARK_CHECK);
    set.add_folder_validator(
        watch::watcher_folder::WATCHERS_FOLDER,
        FolderValidator::new(
            std::any::type_name_of_val(&watch::watcher_folder::validate_folder),
            |path, text, _| watch::watcher_folder::folder_diagnostics(path, text),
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
        Arc::new(heal::heal_rows::ProjectStateRows::of_this_machine()),
        cx,
    );
    register_unattended_protected(cx);
    register_heal_guard(cx);
    HealExporter::register(&switch);
    // The check works in the heal run's working copy of a project this process holds the writer
    // of, read through the app's heal wiring.
    let heal = heal::heal_wiring::HealContext::global(cx);
    heal::heal_check::register_heal_check(Arc::new(heal::heal_wiring::RepoHealCheck(heal)), cx);
    install_roll_wiring(cx);
    heal::heal_host_command::install(Rc::new(roll_host_command), cx);
    heal::progress_input::register(cx);
    test_mode::install(cx);
    (check, switch)
}

/// Where heal and roll meet: installs the process's [`core::roll_starter::RollStarter`], through
/// which the heal wiring starts, stops and installs the roll coordinators, and gives the heal hub
/// the rolls' rerun answers. Once per process; later calls do nothing.
pub fn install_roll_wiring(cx: &mut App) {
    use core::roll_starter::RollStarter;
    if RollStarter::global(cx).is_some() {
        return;
    }
    let rolls = roll::roll_hub::RollHub::global(cx);
    let lookup = rolls.clone();
    HealHubGlobal::get(cx).set_rolls(Arc::new(move |project| {
        lookup
            .roll(project)
            .map(|roll| roll as Arc<dyn core::rerun::HealRoll>)
    }));
    let (stopped, seams) = (rolls.clone(), rolls);
    RollStarter {
        start: Box::new(roll::roll_wiring::start_roll),
        stop: Box::new(move |project, cx| {
            stopped.remove(project);
            roll::roll_wiring::stop_roll(project, cx);
        }),
        install_seams: Box::new(move |cx| roll::roll_coordinator::install_roll_seams(&seams, cx)),
    }
    .install(cx);
}

/// The writer's side of the roll's `supervision` host commands (`roll: apply`, `roll: mark`);
/// `None` for the other commands, which the heal coordinator serves.
fn roll_host_command(
    command: &HealCommand,
    project: &str,
    peer: &bongos_project_repo::PeerIdentity,
    cx: &mut App,
) -> Option<anyhow::Result<serde_json::Value>> {
    let roll_of = |cx: &mut App| {
        roll::roll_hub::RollHub::global(cx)
            .roll(project)
            .ok_or_else(|| anyhow!("this process does not hold the roll of project {project}"))
    };
    let answer = match command {
        HealCommand::RollApply { person } => (|| {
            let roll = roll_of(cx)?;
            let applied = roll
                .apply(Agreement::Client { person, peer })
                .map_err(|error| anyhow!(error))?;
            Ok(serde_json::json!({ "message": heal::heal_command_engine::roll_message(&applied) }))
        })(),
        HealCommand::RollMark {
            seq,
            reason,
            person,
        } => (|| {
            if !peer.may_attest_person() || person.trim().is_empty() {
                anyhow::bail!("only a person at a window marks a change");
            }
            let roll = roll_of(cx)?;
            let author = supervision_source::recorded_author_of(project, &roll, *seq, cx)?;
            let message = roll
                .mark_safe(*seq, person, reason, author.as_ref())
                .map_err(|error| anyhow!(error))?;
            Ok(serde_json::json!({ "message": message }))
        })(),
        _ => return None,
    };
    Some(answer)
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
    let (declarations, problems) = watch::watcher_folder::effective(files);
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

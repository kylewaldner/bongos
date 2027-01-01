//! Supervision for bongos: the `supervision` settings, the landing check `heal-tiers` (which
//! refuses a change that names a healing tier the routing table does not declare), the
//! tool-call guard of heal runs ([`heal::heal_guard`]), the `watchers/` definition folder and the
//! watcher host, which runs the watchers over the writer's snapshot in a process of its own
//! (`bongos --watcher-host <project id>`), the writer's side of it (the snapshot writer and the
//! [`SupervisionParticipant`] that keeps the host running), the `healing/` and `supervision/`
//! definition folders, the landing check `compatibility-mark` and the approval hooks of heals'
//! changes.

pub mod compatibility_mark;
pub(crate) mod core;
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
mod test_support_tests;
#[cfg(test)]
mod unattended_protected_tests;
#[cfg(test)]
mod wait_graph_starved_tests;
#[cfg(test)]
mod watch_thresholds_tests;

use std::rc::Rc;
use std::sync::Arc;

use anyhow::anyhow;
use bongos_project_repo::{
    DefinitionRuleSet, FolderValidator, LandingChecks, RuleContext, install_contributor,
};
use gpui::App;
use settings::{Settings as _, SettingsStore};

use compatibility_mark::CompatibilityMarkCheck;
use core::heal_hub::HealHubGlobal;
use heal::heal_approval::{Switch, register_heal_hooks};
use heal::heal_command_engine::HealCommand;
use heal::heal_exporter::HealExporter;
use heal::heal_guard::register_heal_guard;
use heal::heal_tiers::HealTiers;
use roll::roll_rollout::Agreement;
use unattended_protected::register_unattended_protected;

pub use bongos_supervision_model;
pub use core::roll_error::RecordedAuthor;
pub use router::writer_wiring::init_writer;
pub use supervision_settings::{SupervisionSettings, WatchContext};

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
    // The guard reads the runs' claims, and the check works in the heal run's working copy of a
    // project this process holds the writer of, through the engine port over the app's heal
    // wiring.
    let ports = Arc::new(heal::heal_wiring::HealPorts::new(
        heal::heal_wiring::HealContext::global(cx),
    ));
    register_heal_guard(ports.clone(), cx);
    HealExporter::register(&bongos_project_repo::project_hooks_or_install(cx), &switch);
    heal::heal_check::register_heal_check(ports, cx);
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
        lookup.roll(project).map(|roll| {
            let (commit, includes) = (roll.clone(), roll);
            core::rerun::RollAnswers {
                commit_for_rerun: Box::new(move |project, lane| {
                    commit.commit_for_rerun(project, lane)
                }),
                includes: Box::new(move |project, commit, landed| {
                    includes.includes(project, commit, landed)
                }),
            }
        })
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
            Ok(serde_json::json!({ "message": roll::roll_coordinator::roll_message(&applied) }))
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
    Some(bongos_lanes::github_host::PassWatchRules {
        declarations: files.map(|files| watcher_declarations(&files)),
        thresholds: settings.watch.thresholds(WatchContext::from_app(cx)),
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

//! Project profiles in the app: the per-machine values of a project (drives, locations, lane
//! sizes, timers, variables) kept in `profiles/<slug>/profile.toml` of the project's
//! definitions, and a local pointer that says which one is active on this machine.
//!
//! This crate registers the `profiles/` folder and its validation, the landing check across
//! folders, the approval hook, the snapshot exporter and the global that answers which profile
//! is active. While `project_profile.enabled` is off nothing is registered and every seam
//! answers as with no profile. Opening, cloning or updating a project never sets the pointer
//! and never installs anything.

pub mod applied;
pub mod approval;
pub mod authoring;
pub mod cache_facts;
pub mod changes;
pub mod cli_path;
pub mod command_line;
pub mod commits;
pub mod confirmation;
pub mod definition_files;
pub mod dump;
pub mod engine_only;
pub mod exporter;
pub mod facts;
pub mod folder;
pub mod install;
pub mod install_review;
pub mod landing;
pub mod lane_source;
pub mod lane_values;
pub mod machine_facts;
pub mod pool_source;
pub mod preflight;
pub mod profile_settings;
pub mod profiles;
pub mod protected_dirs;
pub mod report;
pub mod run_preflight;
pub mod scheduler;
pub mod secrets;
pub mod store;
pub mod switch;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod timers;
pub mod uninstall;
pub mod uninstall_review;
pub mod verify;

use std::sync::{Arc, RwLock};

use ::settings::{Settings as _, SettingsStore};
use bongos_project_profile_model::validate::Rules;
use bongos_project_repo::{
    ApprovalHooks, CheckSettings, DefinitionRuleSet, FolderValidator, LandingChecks,
    OVERRIDABLE_PROJECT_KEYS, ProjectRepositorySettings, RuleContext, install_contributor,
};
use gpui::{App, Global};

pub use facts::{ProfileDrive, ProfileFloor};
pub use preflight::PreflightScope;
pub use profile_settings::ProjectProfileSettings;
pub use profiles::{ActiveProfile, MasterProfile, MasterProfiles, ProfileEvent, ProjectProfiles};
pub use verify::{RequirementResult, Status, VerifyReport, VerifyScope};

use crate::approval::ProfileApprovalHook;
use crate::exporter::ProfileExporter;
use crate::folder::{profiles_folder_diagnostics, validate_profiles_folder};
use crate::landing::{ProfileLandingCheck, SharedRules};
use crate::store::Store;

/// What the registration keeps: whether it happened, and the rules the landing check reads.
struct Registration {
    registered: bool,
    rules: SharedRules,
}

impl Global for Registration {}

/// Registers the settings and the global, and everything else once `project_profile.enabled`
/// is on. Called before any project opens; harmless while the feature is off.
pub fn init(cx: &mut App) {
    ProjectProfileSettings::register(cx);
    install_contributor(RULES, cx);
    let enabled = ProjectProfileSettings::get_global(cx).enabled;
    cx.set_global(ProjectProfiles::new(Store::in_state_dir(), enabled));
    cx.set_global(Registration {
        registered: false,
        rules: Arc::new(RwLock::new(folder::default_rules())),
    });
    sync(cx);
    cx.observe_global::<SettingsStore>(sync).detach();

    lane_source::init(cx);
    pool_source::init(cx);
    applied::init(cx);
    verify::init(cx);
    secrets::init(cx);
    report::init(cx);
    facts::init(cx);
    confirmation::init(cx);
    preflight::init(cx);
    run_preflight::init(cx);
    install::init(cx);
    scheduler::init(cx);
    cli_path::init(cx);
    timers::init(cx);
    uninstall::init(cx);
    command_line::init(cx);
}

/// The setting that turns project profiles, and with them the `profiles` folder, on.
const ENABLED_KEY: &str = "project_profile.enabled";

/// The validation rules `settings` give: the built-in ones, with the secret patterns of
/// `project_repository.secret_patterns` and the name patterns of
/// `project_profile.secret_name_patterns` when `settings` list them.
fn rules_from(settings: &CheckSettings) -> Rules {
    let mut rules = Rules::with_defaults(
        OVERRIDABLE_PROJECT_KEYS
            .iter()
            .map(|key| key.to_string())
            .collect(),
    );
    let list = |key: &str| -> Option<Vec<String>> {
        Some(
            settings
                .value_at(key)?
                .as_array()?
                .iter()
                .filter_map(|pattern| pattern.as_str().map(str::to_string))
                .collect(),
        )
    };
    if let Some(patterns) = list("project_repository.secret_patterns") {
        rules.secret_patterns = patterns;
    }
    if let Some(patterns) = list("project_profile.secret_name_patterns") {
        rules.secret_name_patterns = patterns;
    }
    rules
}

/// The `profiles` folder and check as an installable contributor.
pub const RULES: bongos_project_repo::Contributor = bongos_project_repo::Contributor {
    name: "project-profile",
    contribute,
};

/// Adds the `profiles` folder, the name of the `project-profile` check and that check over the
/// files of a tree (its errors only, with no master; the protected locations of this machine are
/// not judged) to `set` while `project_profile.enabled` is on in the context's settings.
pub fn contribute(set: &mut DefinitionRuleSet, context: &RuleContext) {
    let settings = context.settings();
    if settings.bool_at(ENABLED_KEY, false) {
        set.add_check_name(landing::CHECK_NAME);
        let rules = rules_from(settings);
        set.add_tree_rule(landing::CHECK_NAME, move |files, _| {
            landing::tree_diagnostics(files, &rules)
        });
        set.add_folder_validator(
            definition_files::PROFILES_FOLDER,
            FolderValidator::new(
                std::any::type_name_of_val(&validate_profiles_folder),
                |path, text, _| profiles_folder_diagnostics(path, text),
            ),
        );
    }
}

/// Whether the folder, the landing check, the approval hook and the exporter are registered.
pub fn is_registered(cx: &App) -> bool {
    cx.try_global::<Registration>()
        .is_some_and(|registration| registration.registered)
}

/// The validation rules the settings give: the keys a project profile may override and the
/// secret patterns.
pub fn current_rules(cx: &App) -> Rules {
    Rules {
        overridable_keys: OVERRIDABLE_PROJECT_KEYS
            .iter()
            .map(|key| key.to_string())
            .collect(),
        secret_patterns: ProjectRepositorySettings::get_global(cx)
            .secret_patterns
            .clone(),
        secret_name_patterns: ProjectProfileSettings::get_global(cx)
            .secret_name_patterns
            .clone(),
    }
}

fn sync(cx: &mut App) {
    let settings = ProjectProfileSettings::get_global(cx).clone();
    if let Some(profiles) = ProjectProfiles::try_global(cx) {
        profiles.set_enabled(settings.enabled);
    }
    let rules = current_rules(cx);
    let shared = cx.global::<Registration>().rules.clone();
    *shared.write().unwrap_or_else(|error| error.into_inner()) = rules;
    if !settings.enabled || is_registered(cx) {
        return;
    }
    cx.global_mut::<Registration>().registered = true;
    LandingChecks::register(Arc::new(ProfileLandingCheck::new(shared)), cx);
    ApprovalHooks::register(Arc::new(ProfileApprovalHook), cx);
    ProfileExporter::register();
    lane_source::register(cx);
    run_preflight::register(cx);
}

#[cfg(test)]
mod applied_tests;
#[cfg(test)]
mod approval_tests;
#[cfg(test)]
mod cache_facts_tests;
#[cfg(test)]
mod confirmation_tests;
#[cfg(test)]
mod engine_only_tests;
#[cfg(test)]
mod exporter_tests;
#[cfg(test)]
mod install_tests;
#[cfg(test)]
mod landing_tests;
#[cfg(test)]
mod lane_source_tests;
#[cfg(test)]
mod profiles_tests;
#[cfg(test)]
mod protected_dirs_tests;
#[cfg(test)]
mod verify_tests;

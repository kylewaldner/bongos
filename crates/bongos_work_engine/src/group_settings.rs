//! The `task_groups` settings (user level): the defaults of branch-owning task groups.

use bongos_work_model::groups::UserGroupDefaults;
use bongos_work_model::LandingMode;
use settings::settings_content::LandingSetting;
use settings::{RegisterSetting, Settings, SettingsContent};

/// The `task_groups` settings, every field filled from `default.json`.
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct TaskGroupsSettings {
    /// Whether task groups may own a branch.
    pub branches: bool,
    /// How a group branch lands unless the project or the group says.
    pub landing: LandingMode,
    /// How many times landing is retried before the group waits on a person.
    pub landing_retries: u32,
    /// How many commits behind its base a group branch may fall before it is updated.
    pub update_when_behind: u32,
    /// Seconds between two refreshes of a group branch's state.
    pub refresh_interval_seconds: u32,
}

const DEFINED: &str = "default.json defines every `task_groups` setting";

impl Settings for TaskGroupsSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let groups = content.task_groups.clone().expect(DEFINED);
        Self {
            branches: groups.branches.expect(DEFINED),
            landing: landing_mode(groups.landing.expect(DEFINED)),
            landing_retries: groups.landing_retries.expect(DEFINED),
            update_when_behind: groups.update_when_behind.expect(DEFINED),
            refresh_interval_seconds: groups.refresh_interval_seconds.expect(DEFINED),
        }
    }
}

fn landing_mode(setting: LandingSetting) -> LandingMode {
    match setting {
        LandingSetting::Direct => LandingMode::Direct,
        LandingSetting::PullRequest => LandingMode::PullRequest,
    }
}

impl From<&TaskGroupsSettings> for UserGroupDefaults {
    fn from(settings: &TaskGroupsSettings) -> Self {
        Self {
            landing: settings.landing,
            retries: settings.landing_retries,
            behind: settings.update_when_behind,
        }
    }
}

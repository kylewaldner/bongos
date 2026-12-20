use settings::{RegisterSetting, Settings, SettingsContent};

/// The `github_lanes` settings (user level).
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct GithubLanesSettings {
    /// While false, GitHub-hosted lanes are off and nothing here is used.
    pub enabled: bool,
    /// How many seconds pass between two polls of the pull requests of hosted lanes; at least one.
    pub pr_poll_seconds: u32,
    /// How many seconds pass between two refreshes of the status of hosted lanes; at least one.
    pub status_refresh_seconds: u32,
    /// Whether a hosted lane may fan its work out over several hosted jobs.
    pub fan_out: bool,
}

/// The default of `pr_poll_seconds`.
pub const DEFAULT_PR_POLL_SECONDS: u32 = 120;
/// The default of `status_refresh_seconds`.
pub const DEFAULT_STATUS_REFRESH_SECONDS: u32 = 60;

impl Settings for GithubLanesSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let settings = content
            .github_lanes
            .clone()
            .expect("default.json defines `github_lanes`");
        Self {
            enabled: settings
                .enabled
                .expect("default.json defines `github_lanes.enabled`"),
            pr_poll_seconds: settings
                .pr_poll_seconds
                .unwrap_or(DEFAULT_PR_POLL_SECONDS)
                .max(1),
            status_refresh_seconds: settings
                .status_refresh_seconds
                .unwrap_or(DEFAULT_STATUS_REFRESH_SECONDS)
                .max(1),
            fan_out: settings.fan_out.unwrap_or(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use settings::RootUserSettings as _;

    fn settings_from(json: &str) -> GithubLanesSettings {
        let content = SettingsContent::parse_json_with_comments(json).unwrap();
        GithubLanesSettings::from_settings(&content)
    }

    #[test]
    fn default_json_defines_the_block_with_the_defaults() {
        let content =
            SettingsContent::parse_json_with_comments(&settings::default_settings()).unwrap();
        let settings = GithubLanesSettings::from_settings(&content);
        assert!(settings.enabled);
        assert!(!settings.fan_out);
        assert_eq!(settings.pr_poll_seconds, DEFAULT_PR_POLL_SECONDS);
        assert_eq!(
            settings.status_refresh_seconds,
            DEFAULT_STATUS_REFRESH_SECONDS
        );
    }

    #[test]
    fn user_values_are_taken() {
        let settings = settings_from(
            r#"{ "github_lanes": { "enabled": true, "pr_poll_seconds": 30,
                 "status_refresh_seconds": 15 } }"#,
        );
        assert!(settings.enabled);
        assert_eq!(settings.pr_poll_seconds, 30);
        assert_eq!(settings.status_refresh_seconds, 15);
    }

    #[test]
    fn fan_out_is_off_by_default_and_can_be_turned_on() {
        assert!(!settings_from(r#"{ "github_lanes": { "enabled": true } }"#).fan_out);
        assert!(
            settings_from(r#"{ "github_lanes": { "enabled": true, "fan_out": true } }"#).fan_out
        );
    }

    #[test]
    fn the_intervals_are_never_zero() {
        let settings = settings_from(
            r#"{ "github_lanes": { "enabled": true, "pr_poll_seconds": 0,
                 "status_refresh_seconds": 0 } }"#,
        );
        assert_eq!(settings.pr_poll_seconds, 1);
        assert_eq!(settings.status_refresh_seconds, 1);
    }
}

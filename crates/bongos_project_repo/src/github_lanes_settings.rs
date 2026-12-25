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
    /// Whether hosted jobs are shared out by a budget of the account's concurrent jobs.
    pub job_budget: bool,
    /// Whether the checks and programs of a hosted lane, alone or mixed in one fan, fan out over
    /// several hosted jobs.
    pub fan_out_checks: bool,
    /// Whether hosted runs report their progress.
    pub run_reporting: bool,
    /// Whether a hosted project keeps a warm setup.
    pub warm_setup: bool,
    /// Whether hosted runs apply the cache limits. Nothing reads it yet.
    pub cache_limits: bool,
    /// The headless setup of a hosted project.
    pub setup: GithubLanesSetup,
}

/// The `github_lanes.setup` settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GithubLanesSetup {
    pub headless: bool,
    pub api_attempts: u32,
    pub api_timeout_seconds: u32,
    pub files_wait_seconds: u32,
    pub verify_wait_seconds: u32,
    pub poll_seconds: u32,
    pub handoff_statement_seconds: u32,
}

impl Default for GithubLanesSetup {
    fn default() -> Self {
        Self {
            headless: true,
            api_attempts: DEFAULT_SETUP_API_ATTEMPTS,
            api_timeout_seconds: DEFAULT_SETUP_API_TIMEOUT_SECONDS,
            files_wait_seconds: DEFAULT_SETUP_FILES_WAIT_SECONDS,
            verify_wait_seconds: DEFAULT_SETUP_VERIFY_WAIT_SECONDS,
            poll_seconds: DEFAULT_SETUP_POLL_SECONDS,
            handoff_statement_seconds: DEFAULT_SETUP_HANDOFF_STATEMENT_SECONDS,
        }
    }
}

/// The default of `pr_poll_seconds`.
pub const DEFAULT_PR_POLL_SECONDS: u32 = 120;
/// The default of `status_refresh_seconds`.
pub const DEFAULT_STATUS_REFRESH_SECONDS: u32 = 60;
/// The default of `setup.api_attempts`.
pub const DEFAULT_SETUP_API_ATTEMPTS: u32 = 3;
/// The default of `setup.api_timeout_seconds`.
pub const DEFAULT_SETUP_API_TIMEOUT_SECONDS: u32 = 30;
/// The default of `setup.files_wait_seconds`.
pub const DEFAULT_SETUP_FILES_WAIT_SECONDS: u32 = 600;
/// The default of `setup.verify_wait_seconds`.
pub const DEFAULT_SETUP_VERIFY_WAIT_SECONDS: u32 = 600;
/// The default of `setup.poll_seconds`.
pub const DEFAULT_SETUP_POLL_SECONDS: u32 = 10;
/// The default of `setup.handoff_statement_seconds`.
pub const DEFAULT_SETUP_HANDOFF_STATEMENT_SECONDS: u32 = 900;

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
            fan_out: settings.fan_out.unwrap_or(true),
            job_budget: settings.job_budget.unwrap_or(true),
            fan_out_checks: settings.fan_out_checks.unwrap_or(true),
            run_reporting: settings.run_reporting.unwrap_or(true),
            warm_setup: settings.warm_setup.unwrap_or(true),
            cache_limits: settings.cache_limits.unwrap_or(false),
            setup: {
                let setup = settings.setup.unwrap_or_default();
                GithubLanesSetup {
                    headless: setup.headless.unwrap_or(true),
                    api_attempts: setup.api_attempts.unwrap_or(DEFAULT_SETUP_API_ATTEMPTS),
                    api_timeout_seconds: setup
                        .api_timeout_seconds
                        .unwrap_or(DEFAULT_SETUP_API_TIMEOUT_SECONDS),
                    files_wait_seconds: setup
                        .files_wait_seconds
                        .unwrap_or(DEFAULT_SETUP_FILES_WAIT_SECONDS),
                    verify_wait_seconds: setup
                        .verify_wait_seconds
                        .unwrap_or(DEFAULT_SETUP_VERIFY_WAIT_SECONDS),
                    poll_seconds: setup.poll_seconds.unwrap_or(DEFAULT_SETUP_POLL_SECONDS),
                    handoff_statement_seconds: setup
                        .handoff_statement_seconds
                        .unwrap_or(DEFAULT_SETUP_HANDOFF_STATEMENT_SECONDS),
                }
            },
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
        assert!(settings.fan_out);
        assert!(settings.job_budget);
        assert_eq!(settings.pr_poll_seconds, DEFAULT_PR_POLL_SECONDS);
        assert_eq!(
            settings.status_refresh_seconds,
            DEFAULT_STATUS_REFRESH_SECONDS
        );
    }

    #[test]
    fn the_setup_defaults_come_from_default_json_and_from_empty_settings() {
        let content =
            SettingsContent::parse_json_with_comments(&settings::default_settings()).unwrap();
        let from_default_json = GithubLanesSettings::from_settings(&content).setup;
        let from_empty = settings_from(r#"{ "github_lanes": { "enabled": true } }"#).setup;
        assert_eq!(from_default_json, GithubLanesSetup::default());
        assert_eq!(from_empty, GithubLanesSetup::default());
        assert!(from_empty.headless);
        assert_eq!(from_empty.api_attempts, 3);
        assert_eq!(from_empty.api_timeout_seconds, 30);
        assert_eq!(from_empty.files_wait_seconds, 600);
        assert_eq!(from_empty.verify_wait_seconds, 600);
        assert_eq!(from_empty.poll_seconds, 10);
        assert_eq!(from_empty.handoff_statement_seconds, 900);
    }

    #[test]
    fn the_setup_overrides_apply() {
        let setup = settings_from(
            r#"{ "github_lanes": { "enabled": true, "setup": { "headless": false,
                 "api_attempts": 5, "api_timeout_seconds": 7, "files_wait_seconds": 1,
                 "verify_wait_seconds": 2, "poll_seconds": 3,
                 "handoff_statement_seconds": 4 } } }"#,
        )
        .setup;
        assert_eq!(
            setup,
            GithubLanesSetup {
                headless: false,
                api_attempts: 5,
                api_timeout_seconds: 7,
                files_wait_seconds: 1,
                verify_wait_seconds: 2,
                poll_seconds: 3,
                handoff_statement_seconds: 4,
            }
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
    fn fan_out_is_on_by_default_and_can_be_turned_off() {
        assert!(settings_from(r#"{ "github_lanes": { "enabled": true } }"#).fan_out);
        assert!(
            !settings_from(r#"{ "github_lanes": { "enabled": true, "fan_out": false } }"#).fan_out
        );
    }

    #[test]
    fn job_budget_is_on_by_default_and_can_be_turned_off() {
        assert!(settings_from(r#"{ "github_lanes": { "enabled": true } }"#).job_budget);
        assert!(
            !settings_from(r#"{ "github_lanes": { "enabled": true, "job_budget": false } }"#)
                .job_budget
        );
    }

    #[test]
    fn fan_out_checks_is_on_by_default_and_can_be_turned_off() {
        assert!(settings_from(r#"{ "github_lanes": { "enabled": true } }"#).fan_out_checks);
        let content =
            SettingsContent::parse_json_with_comments(&settings::default_settings()).unwrap();
        assert!(GithubLanesSettings::from_settings(&content).fan_out_checks);
        assert!(
            !settings_from(r#"{ "github_lanes": { "enabled": true, "fan_out_checks": false } }"#)
                .fan_out_checks
        );
    }

    #[test]
    fn run_reporting_and_warm_setup_are_on_by_default() {
        let content =
            SettingsContent::parse_json_with_comments(&settings::default_settings()).unwrap();
        let from_default_json = GithubLanesSettings::from_settings(&content);
        assert!(from_default_json.run_reporting);
        assert!(from_default_json.warm_setup);
        let from_empty = settings_from(r#"{ "github_lanes": { "enabled": true } }"#);
        assert!(from_empty.run_reporting);
        assert!(from_empty.warm_setup);
    }

    #[test]
    fn the_readme_names_the_run_reporting_settings_and_warm_install() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../README.md");
        let readme = std::fs::read_to_string(path).unwrap();
        for text in [
            "`github_lanes.run_reporting`",
            "`github_lanes.warm_setup`",
            "`workflows.record_limit_bytes`",
            "`[warm] install`",
            "github: regenerate workflows",
        ] {
            assert!(readme.contains(text), "README lacks {text}");
        }
    }

    #[test]
    fn run_reporting_and_warm_setup_overrides_apply() {
        let settings = settings_from(
            r#"{ "github_lanes": { "enabled": true, "run_reporting": false,
                 "warm_setup": false } }"#,
        );
        assert!(!settings.run_reporting);
        assert!(!settings.warm_setup);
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

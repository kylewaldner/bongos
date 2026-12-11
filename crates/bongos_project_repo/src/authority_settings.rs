use std::time::Duration;

use bongos_project_repo_model::authority::RetryPolicy;
use settings::{RegisterSetting, Settings, SettingsContent};

/// The `project_authority` settings (user level).
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct AuthoritySettings {
    /// While false, project authority is off and nothing here is used.
    pub enabled: bool,
    /// The retry policy of a project that sets none of its own.
    pub retry_default: RetryPolicy,
}

/// A retry policy from raw numbers, made sane: the base delay is at least one millisecond and
/// the max delay is at least the base delay.
pub(crate) fn sane_retry_policy(max: u32, base_delay_ms: u32, max_delay_ms: u32) -> RetryPolicy {
    let base_delay_ms = base_delay_ms.max(1);
    let max_delay_ms = max_delay_ms.max(base_delay_ms);
    RetryPolicy {
        max,
        base_delay: Duration::from_millis(u64::from(base_delay_ms)),
        max_delay: Duration::from_millis(u64::from(max_delay_ms)),
    }
}

impl Settings for AuthoritySettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let settings = content
            .project_authority
            .clone()
            .expect("default.json defines `project_authority`");
        let defaults = RetryPolicy::default();
        let millis = |duration: Duration| u32::try_from(duration.as_millis()).unwrap_or(u32::MAX);
        Self {
            enabled: settings
                .enabled
                .expect("default.json defines `project_authority.enabled`"),
            retry_default: sane_retry_policy(
                settings.retry_max.unwrap_or(defaults.max),
                settings
                    .retry_base_delay_ms
                    .unwrap_or(millis(defaults.base_delay)),
                settings
                    .retry_max_delay_ms
                    .unwrap_or(millis(defaults.max_delay)),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use settings::RootUserSettings as _;

    fn settings_from(json: &str) -> AuthoritySettings {
        let content = SettingsContent::parse_json_with_comments(json).unwrap();
        AuthoritySettings::from_settings(&content)
    }

    #[test]
    fn the_defaults_are_off_and_the_default_retry_policy() {
        let settings = settings_from(r#"{ "project_authority": { "enabled": false } }"#);
        assert!(!settings.enabled);
        assert_eq!(settings.retry_default, RetryPolicy::default());
    }

    #[test]
    fn default_json_defines_the_authority_block_with_the_defaults() {
        let content =
            SettingsContent::parse_json_with_comments(&settings::default_settings()).unwrap();
        let settings = AuthoritySettings::from_settings(&content);
        assert!(!settings.enabled);
        assert_eq!(settings.retry_default, RetryPolicy::default());
    }

    #[test]
    fn user_values_are_taken() {
        let settings = settings_from(
            r#"{ "project_authority": { "enabled": true, "retry_max": 2,
                 "retry_base_delay_ms": 10, "retry_max_delay_ms": 100 } }"#,
        );
        assert!(settings.enabled);
        assert_eq!(
            settings.retry_default,
            RetryPolicy {
                max: 2,
                base_delay: Duration::from_millis(10),
                max_delay: Duration::from_millis(100),
            }
        );
    }

    #[test]
    fn nonsense_user_values_are_made_sane() {
        let settings = settings_from(
            r#"{ "project_authority": { "enabled": true,
                 "retry_base_delay_ms": 0, "retry_max_delay_ms": 0 } }"#,
        );
        assert_eq!(settings.retry_default.base_delay, Duration::from_millis(1));
        assert_eq!(settings.retry_default.max_delay, Duration::from_millis(1));

        let settings = settings_from(
            r#"{ "project_authority": { "enabled": true,
                 "retry_base_delay_ms": 800, "retry_max_delay_ms": 100 } }"#,
        );
        assert_eq!(
            settings.retry_default.base_delay,
            Duration::from_millis(800)
        );
        assert_eq!(settings.retry_default.max_delay, Duration::from_millis(800));
    }
}

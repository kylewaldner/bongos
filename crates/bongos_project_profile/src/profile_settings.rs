use std::time::Duration;

use settings::{RegisterSetting, Settings, SettingsContent};

const DEFINED: &str = "default.json defines every `project_profile` setting";

/// The `project_profile` settings (user level only). No path, drive, tool, count or schedule of
/// any machine or project is here: those live in a project's profile.
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct ProjectProfileSettings {
    /// Whether project profiles are on (off by default). While false, nothing of this feature is
    /// registered and every seam answers as with no profile.
    pub enabled: bool,
    /// Whether a profile the same as the confirmed copy installs without asking again.
    pub confirm_unchanged: bool,
    /// How long the checks before a hand start may take.
    pub preflight_budget: Duration,
    pub probe_timeout: Duration,
    pub deep_probe_timeout: Duration,
    pub command_timeout: Duration,
    /// How much of an install command's output is kept at its end, in bytes.
    pub output_tail_bytes: u64,
    /// Name parts that mark a variable as a secret.
    pub secret_name_patterns: Vec<String>,
}

impl Settings for ProjectProfileSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let profile = content.project_profile.clone().expect(DEFINED);
        Self {
            enabled: profile.enabled.expect(DEFINED),
            confirm_unchanged: profile.confirm_unchanged.expect(DEFINED),
            preflight_budget: Duration::from_millis(profile.preflight_budget_ms.expect(DEFINED)),
            probe_timeout: Duration::from_secs(profile.probe_timeout_seconds.expect(DEFINED)),
            deep_probe_timeout: Duration::from_secs(
                profile.deep_probe_timeout_seconds.expect(DEFINED),
            ),
            command_timeout: Duration::from_secs(profile.command_timeout_seconds.expect(DEFINED)),
            output_tail_bytes: profile.output_tail_kb.expect(DEFINED).saturating_mul(1024),
            secret_name_patterns: profile.secret_name_patterns.expect(DEFINED),
        }
    }
}

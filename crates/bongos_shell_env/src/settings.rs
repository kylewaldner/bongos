use std::path::{Path, PathBuf};

use settings::{RegisterSetting, Settings, SettingsContent};
use settings_content::ShellEnvironmentSettingsContent;

/// The `shell_environment` settings.
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct ShellEnvSettings {
    /// Whether to use the PATH and environment of the login shell.
    pub inherit: bool,
    /// Folders put on PATH ahead of the shell's, in order, with `~` expanded. Empty entries are
    /// dropped; whether a folder exists is checked when the environment is merged.
    pub extra_paths: Vec<PathBuf>,
}

impl ShellEnvSettings {
    /// The settings of `content`, with `~` in the extra folders standing for `home`.
    pub fn from_content(content: &ShellEnvironmentSettingsContent, home: &Path) -> Self {
        Self {
            inherit: content
                .inherit
                .expect("default.json defines `shell_environment.inherit`"),
            extra_paths: content
                .extra_paths
                .as_ref()
                .expect("default.json defines `shell_environment.extra_paths`")
                .iter()
                .filter(|folder| !folder.0.trim().is_empty())
                .map(|folder| expand_home(&folder.0, home))
                .collect(),
        }
    }
}

impl Settings for ShellEnvSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let shell_environment = content
            .shell_environment
            .as_ref()
            .expect("default.json defines `shell_environment`");
        Self::from_content(shell_environment, util::paths::home_dir())
    }
}

/// `~` or `~/...` under `home`; any other path as written.
fn expand_home(folder: &str, home: &Path) -> PathBuf {
    if folder == "~" {
        return home.to_path_buf();
    }
    match folder.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => PathBuf::from(folder),
    }
}

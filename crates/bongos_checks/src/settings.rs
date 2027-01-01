use std::path::{Path, PathBuf};

use gpui::App;
use settings::{RegisterSetting, Settings, SettingsContent};

/// The `task_checks` settings (user level only).
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct TaskChecksSettings {
    /// Whether task checks are on. While false, no check runs, no record is written, and every
    /// task check command is hidden and only says "Task checks are off (task_checks.enabled)".
    pub enabled: bool,
    /// Where output files go; `None` is the task's files folder.
    pub output_dir: Option<PathBuf>,
    pub output_retention_days: u32,
    pub output_limit_mb: u64,
    pub result_file_limit_kb: u64,
    /// The time budget of a check that sets none; `None` is no budget.
    pub default_budget_minutes: Option<u32>,
    pub no_verdict_reruns: u32,
    pub no_verdict_rerun_minutes: u32,
    pub pool_wait_limit_hours: u32,
    pub kill_grace_seconds: u32,
    pub parallel_parts_max: u32,
    /// Where scratch trees for base runs go; `None` is `<data dir>/checks-scratch`.
    pub scratch_dir: Option<PathBuf>,
    pub tree_key_debounce_ms: u32,
    /// At most one live-state write per task per this many milliseconds.
    pub live_write_ms: u32,
    /// `confinement.task_checks`: run each part's process in the sandbox.
    pub confine: bool,
    /// Whether the flaky test registry is on.
    pub flaky_registry: bool,
    /// Whether the flaky test registry also covers parameterized tests.
    pub flaky_parameterized: bool,
    /// Runs again of a landing check that failed on a registered flaky test.
    pub flaky_land_retries: u32,
    /// Lets a run with no task run checks nodes that name a check set.
    pub project_runs: bool,
    /// Whether a new failing test in a slice of a parameterized run is rerun alone and, when it
    /// passes, cleared with a note (default true); see [`crate::flaky_run`].
    pub flaky_slices: bool,
    /// Whether project-run passes of the same check and slice can close a flaky registry entry
    /// (default true).
    pub flaky_project_close: bool,
}

impl TaskChecksSettings {
    /// The folder output files of `task_id` go in: `output_dir` when set, else the task's
    /// folder in the project's `files` folder.
    pub fn output_folder(&self, files: &Path, task_id: &str) -> PathBuf {
        match &self.output_dir {
            Some(dir) => dir.join(task_id),
            None => files.join(task_id).join("checks"),
        }
    }

    /// Whether `task_checks.flaky_registry` is on; false when the settings are not registered.
    pub fn flaky(cx: &App) -> bool {
        Self::try_get(cx).is_some_and(|settings| settings.flaky_registry)
    }

    /// Whether `task_checks.flaky_project_close` is on; false when the settings are not
    /// registered.
    pub fn flaky_project_close(cx: &App) -> bool {
        Self::try_get(cx).is_some_and(|settings| settings.flaky_project_close)
    }

    /// `output_limit_mb` in bytes.
    pub fn output_limit_bytes(&self) -> u64 {
        self.output_limit_mb.saturating_mul(1024 * 1024)
    }

    /// The folder scratch trees go in.
    pub fn scratch_folder(&self) -> PathBuf {
        self.scratch_dir
            .clone()
            .unwrap_or_else(|| paths::data_dir().join("checks-scratch"))
    }
}

fn path(value: Option<String>) -> Option<PathBuf> {
    value
        .filter(|dir| !dir.trim().is_empty())
        .map(PathBuf::from)
}

impl Settings for TaskChecksSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let checks = content
            .task_checks
            .clone()
            .expect("default.json defines `task_checks`");
        Self {
            enabled: checks
                .enabled
                .expect("default.json defines `task_checks.enabled`"),
            output_dir: path(checks.output_dir),
            output_retention_days: checks
                .output_retention_days
                .expect("default.json defines `task_checks.output_retention_days`"),
            output_limit_mb: checks
                .output_limit_mb
                .expect("default.json defines `task_checks.output_limit_mb`"),
            result_file_limit_kb: checks
                .result_file_limit_kb
                .expect("default.json defines `task_checks.result_file_limit_kb`"),
            default_budget_minutes: checks.default_budget_minutes,
            no_verdict_reruns: checks
                .no_verdict_reruns
                .expect("default.json defines `task_checks.no_verdict_reruns`"),
            no_verdict_rerun_minutes: checks
                .no_verdict_rerun_minutes
                .expect("default.json defines `task_checks.no_verdict_rerun_minutes`"),
            pool_wait_limit_hours: checks
                .pool_wait_limit_hours
                .expect("default.json defines `task_checks.pool_wait_limit_hours`"),
            kill_grace_seconds: checks
                .kill_grace_seconds
                .expect("default.json defines `task_checks.kill_grace_seconds`"),
            parallel_parts_max: checks
                .parallel_parts_max
                .expect("default.json defines `task_checks.parallel_parts_max`"),
            scratch_dir: path(checks.scratch_dir),
            tree_key_debounce_ms: checks
                .tree_key_debounce_ms
                .expect("default.json defines `task_checks.tree_key_debounce_ms`"),
            live_write_ms: checks
                .live_write_ms
                .expect("default.json defines `task_checks.live_write_ms`"),
            confine: content
                .confinement
                .as_ref()
                .and_then(|confinement| confinement.task_checks)
                .unwrap_or(true),
            flaky_registry: checks
                .flaky_registry
                .expect("default.json defines `task_checks.flaky_registry`"),
            flaky_parameterized: checks
                .flaky_parameterized
                .expect("default.json defines `task_checks.flaky_parameterized`"),
            flaky_land_retries: checks
                .flaky_land_retries
                .expect("default.json defines `task_checks.flaky_land_retries`"),
            project_runs: checks
                .project_runs
                .expect("default.json defines `task_checks.project_runs`"),
            flaky_slices: checks
                .flaky_slices
                .expect("default.json defines `task_checks.flaky_slices`"),
            flaky_project_close: checks
                .flaky_project_close
                .expect("default.json defines `task_checks.flaky_project_close`"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use settings::RootUserSettings as _;

    fn settings_from_user(json: &str) -> TaskChecksSettings {
        let mut content =
            SettingsContent::parse_json_with_comments(&settings::default_settings()).unwrap();
        let user = SettingsContent::parse_json_with_comments(json).unwrap();
        let user = user.task_checks;
        if let Some(flag) = user.as_ref().and_then(|checks| checks.flaky_parameterized) {
            content.task_checks.as_mut().unwrap().flaky_parameterized = Some(flag);
        }
        if let Some(flag) = user.as_ref().and_then(|checks| checks.project_runs) {
            content.task_checks.as_mut().unwrap().project_runs = Some(flag);
        }
        TaskChecksSettings::from_settings(&content)
    }

    #[test]
    fn flaky_parameterized_is_on_by_default() {
        assert!(settings_from_user("{}").flaky_parameterized);
    }

    #[test]
    fn flaky_parameterized_override_applies() {
        let json = r#"{ "task_checks": { "flaky_parameterized": false } }"#;
        assert!(!settings_from_user(json).flaky_parameterized);
    }

    #[test]
    fn project_runs_is_on_by_default() {
        assert!(settings_from_user("{}").project_runs);
    }

    #[test]
    fn project_runs_can_be_turned_off() {
        let json = r#"{ "task_checks": { "project_runs": false } }"#;
        assert!(!settings_from_user(json).project_runs);
    }

    #[test]
    fn project_runs_override_applies() {
        let json = r#"{ "task_checks": { "project_runs": true } }"#;
        assert!(settings_from_user(json).project_runs);
    }

    /// A test app with the settings registered and the flaky flags set as given.
    fn app_with(cx: &mut gpui::TestAppContext, (registry, project_close): (bool, bool)) {
        use gpui::BorrowAppContext as _;
        cx.update(|cx| {
            let store = settings::SettingsStore::new(cx, &settings::default_settings());
            cx.set_global(store);
            release_channel::init(semver::Version::new(0, 0, 0), cx);
            TaskChecksSettings::register(cx);
            cx.update_global::<settings::SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    let checks = content.task_checks.get_or_insert_default();
                    checks.flaky_registry = Some(registry);
                    checks.flaky_project_close = Some(project_close);
                });
            });
        });
    }

    #[gpui::test]
    fn flaky_answers_the_registry_setting(cx: &mut gpui::TestAppContext) {
        app_with(cx, (true, false));
        assert!(cx.update(|cx| TaskChecksSettings::flaky(cx)));
        app_with(cx, (false, true));
        assert!(!cx.update(|cx| TaskChecksSettings::flaky(cx)));
    }

    #[gpui::test]
    fn flaky_project_close_answers_its_setting(cx: &mut gpui::TestAppContext) {
        app_with(cx, (true, true));
        assert!(cx.update(|cx| TaskChecksSettings::flaky_project_close(cx)));
        app_with(cx, (true, false));
        assert!(!cx.update(|cx| TaskChecksSettings::flaky_project_close(cx)));
        app_with(cx, (false, true));
        assert!(cx.update(|cx| TaskChecksSettings::flaky_project_close(cx)));
    }
}

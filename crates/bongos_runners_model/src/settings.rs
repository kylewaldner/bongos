/// Default for `window_minutes`.
pub const DEFAULT_WINDOW_MINUTES: u32 = 120;
/// Default for `keep_finished_minutes`.
pub const DEFAULT_KEEP_FINISHED_MINUTES: u32 = 30;
/// Default for `skew_tolerance_seconds`.
pub const DEFAULT_SKEW_TOLERANCE_SECONDS: u32 = 5;
/// Default for `fold_finished_groups`.
pub const DEFAULT_FOLD_FINISHED_GROUPS: bool = false;

/// The resolved values of the user's settings; `None` means the default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UserRunners {
    /// How many minutes of history the chart shows.
    pub window_minutes: Option<u32>,
    /// How many minutes a finished run stays on the chart.
    pub keep_finished_minutes: Option<u32>,
    /// How many seconds of clock difference are ignored.
    pub skew_tolerance_seconds: Option<u32>,
    /// Whether finished groups are folded.
    pub fold_finished_groups: Option<bool>,
}

/// The user values with the defaults filled in.
pub type SettingsValues = ChartSettings;

/// A value of a project's table, as read from its file.
#[derive(Clone, Debug, PartialEq)]
pub enum ProjectValue {
    /// An integer.
    Integer(i64),
    /// A boolean.
    Bool(bool),
    /// Any other type, described in words.
    Other(String),
}

/// The `runners` table of a project.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProjectTable {
    /// The project's `window_minutes`.
    pub window_minutes: Option<ProjectValue>,
    /// The project's `keep_finished_minutes`.
    pub keep_finished_minutes: Option<ProjectValue>,
    /// The project's `skew_tolerance_seconds`.
    pub skew_tolerance_seconds: Option<ProjectValue>,
    /// The project's `fold_finished_groups`.
    pub fold_finished_groups: Option<ProjectValue>,
}

/// The settings the chart uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChartSettings {
    /// How many minutes of history the chart shows.
    pub window_minutes: u32,
    /// How many minutes a finished run stays on the chart.
    pub keep_finished_minutes: u32,
    /// How many seconds of clock difference are ignored.
    pub skew_tolerance_seconds: u32,
    /// Whether finished groups are folded.
    pub fold_finished_groups: bool,
}

/// The result of resolving the settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    /// The settings to use.
    pub settings: ChartSettings,
    /// The keys of the project table whose values were refused.
    pub problems: Vec<String>,
}

impl ChartSettings {
    /// The defaults.
    pub const DEFAULT: ChartSettings = ChartSettings {
        window_minutes: DEFAULT_WINDOW_MINUTES,
        keep_finished_minutes: DEFAULT_KEEP_FINISHED_MINUTES,
        skew_tolerance_seconds: DEFAULT_SKEW_TOLERANCE_SECONDS,
        fold_finished_groups: DEFAULT_FOLD_FINISHED_GROUPS,
    };

    /// Resolves the user values and the project's table. A valid project value wins; a bad one
    /// falls back to the user value and its key is named in `problems`.
    pub fn resolve(user: &UserRunners, project_table: Option<&ProjectTable>) -> Resolved {
        let mut problems = Vec::new();
        let table = project_table.cloned().unwrap_or_default();
        let window_minutes = number("window_minutes", &table.window_minutes, 1, &mut problems)
            .or(user.window_minutes)
            .unwrap_or(DEFAULT_WINDOW_MINUTES);
        let keep_finished_minutes = number(
            "keep_finished_minutes",
            &table.keep_finished_minutes,
            0,
            &mut problems,
        )
        .or(user.keep_finished_minutes)
        .unwrap_or(DEFAULT_KEEP_FINISHED_MINUTES);
        let skew_tolerance_seconds = number(
            "skew_tolerance_seconds",
            &table.skew_tolerance_seconds,
            0,
            &mut problems,
        )
        .or(user.skew_tolerance_seconds)
        .unwrap_or(DEFAULT_SKEW_TOLERANCE_SECONDS);
        let fold_finished_groups = match &table.fold_finished_groups {
            Some(ProjectValue::Bool(value)) => Some(*value),
            Some(_) => {
                problems.push("fold_finished_groups".to_string());
                None
            }
            None => None,
        }
        .or(user.fold_finished_groups)
        .unwrap_or(DEFAULT_FOLD_FINISHED_GROUPS);
        Resolved {
            settings: ChartSettings {
                window_minutes,
                keep_finished_minutes,
                skew_tolerance_seconds,
                fold_finished_groups,
            },
            problems,
        }
    }
}

impl Default for ChartSettings {
    fn default() -> Self {
        Self::DEFAULT
    }
}

fn number(
    key: &str,
    value: &Option<ProjectValue>,
    minimum: i64,
    problems: &mut Vec<String>,
) -> Option<u32> {
    match value {
        None => None,
        Some(ProjectValue::Integer(number)) => {
            match u32::try_from(*number).ok().filter(|_| *number >= minimum) {
                Some(valid) => Some(valid),
                None => {
                    problems.push(key.to_string());
                    None
                }
            }
        }
        Some(_) => {
            problems.push(key.to_string());
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user() -> UserRunners {
        UserRunners {
            window_minutes: Some(60),
            keep_finished_minutes: Some(10),
            skew_tolerance_seconds: Some(2),
            fold_finished_groups: Some(true),
        }
    }

    #[test]
    fn absent_table_and_keys_give_user_values_or_defaults() {
        let resolved = ChartSettings::resolve(&UserRunners::default(), None);
        assert_eq!(resolved.settings, ChartSettings::DEFAULT);
        assert_eq!(resolved.settings, ChartSettings::default());
        assert_eq!(
            (
                resolved.settings.window_minutes,
                resolved.settings.keep_finished_minutes,
                resolved.settings.skew_tolerance_seconds,
                resolved.settings.fold_finished_groups
            ),
            (120, 30, 5, false)
        );
        assert!(resolved.problems.is_empty());

        let empty = ProjectTable::default();
        let resolved = ChartSettings::resolve(&user(), Some(&empty));
        assert_eq!(resolved.settings.window_minutes, 60);
        assert_eq!(resolved.settings.keep_finished_minutes, 10);
        assert_eq!(resolved.settings.skew_tolerance_seconds, 2);
        assert!(resolved.settings.fold_finished_groups);
        assert!(resolved.problems.is_empty());
    }

    #[test]
    fn project_value_wins_over_user_value() {
        let table = ProjectTable {
            window_minutes: Some(ProjectValue::Integer(90)),
            keep_finished_minutes: Some(ProjectValue::Integer(0)),
            skew_tolerance_seconds: Some(ProjectValue::Integer(9)),
            fold_finished_groups: Some(ProjectValue::Bool(false)),
        };
        let resolved = ChartSettings::resolve(&user(), Some(&table));
        assert_eq!(
            resolved.settings,
            ChartSettings {
                window_minutes: 90,
                keep_finished_minutes: 0,
                skew_tolerance_seconds: 9,
                fold_finished_groups: false,
            }
        );
        assert!(resolved.problems.is_empty());
    }

    #[test]
    fn bad_project_values_fall_back_and_are_named() {
        let table = ProjectTable {
            window_minutes: Some(ProjectValue::Integer(0)),
            keep_finished_minutes: Some(ProjectValue::Integer(-1)),
            skew_tolerance_seconds: Some(ProjectValue::Integer(i64::from(u32::MAX) + 1)),
            fold_finished_groups: Some(ProjectValue::Other("string".to_string())),
        };
        let resolved = ChartSettings::resolve(&user(), Some(&table));
        assert_eq!(
            resolved.problems,
            [
                "window_minutes",
                "keep_finished_minutes",
                "skew_tolerance_seconds",
                "fold_finished_groups"
            ]
        );
        assert_eq!(resolved.settings.window_minutes, 60);
        assert_eq!(resolved.settings.keep_finished_minutes, 10);
        assert_eq!(resolved.settings.skew_tolerance_seconds, 2);
        assert!(resolved.settings.fold_finished_groups);

        let table = ProjectTable {
            window_minutes: Some(ProjectValue::Bool(true)),
            ..ProjectTable::default()
        };
        let resolved = ChartSettings::resolve(&UserRunners::default(), Some(&table));
        assert_eq!(resolved.problems, ["window_minutes"]);
        assert_eq!(resolved.settings.window_minutes, 120);
    }

    #[test]
    fn keep_finished_zero_is_allowed() {
        let table = ProjectTable {
            keep_finished_minutes: Some(ProjectValue::Integer(0)),
            ..ProjectTable::default()
        };
        let resolved = ChartSettings::resolve(&UserRunners::default(), Some(&table));
        assert_eq!(resolved.settings.keep_finished_minutes, 0);
        assert!(resolved.problems.is_empty());
    }
}

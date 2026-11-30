//! The `[rebalance]` table of `project.toml`.

use std::fmt;

use bongos_work_model::ProjectFile;

/// The name of the table in `project.toml`.
pub const TABLE: &str = "rebalance";

/// How a project rebalances its graph. Every key is optional.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RebalanceSettings {
    /// The largest size a task may have; unset never reports a task as oversized.
    pub max_size: Option<u32>,
    /// How many tags the report lists.
    pub report_top_tags: u32,
    /// Whether a landing runs the rebalancer.
    pub on_landing: bool,
    /// The workflow the rebalancer runs.
    pub workflow: String,
}

impl Default for RebalanceSettings {
    fn default() -> Self {
        Self {
            max_size: None,
            report_top_tags: 5,
            on_landing: true,
            workflow: "rebalance".to_string(),
        }
    }
}

/// Why the `[rebalance]` table cannot be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsRefusal {
    /// The key at fault, `rebalance` for the table itself.
    pub key: String,
    pub reason: String,
}

impl fmt::Display for SettingsRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.key == TABLE {
            write!(f, "project.toml [{TABLE}]: {}", self.reason)
        } else {
            write!(f, "project.toml [{TABLE}] {}: {}", self.key, self.reason)
        }
    }
}

impl std::error::Error for SettingsRefusal {}

impl RebalanceSettings {
    /// The settings of `project`: the defaults where its `[rebalance]` table (or the table
    /// itself) is absent, and a refusal naming the first bad key.
    pub fn from_project(project: &ProjectFile) -> Result<Self, SettingsRefusal> {
        let mut settings = Self::default();
        let Some(value) = project.extra.get(TABLE) else {
            return Ok(settings);
        };
        let refuse = |key: &str, reason: &str| SettingsRefusal {
            key: key.to_string(),
            reason: reason.to_string(),
        };
        let table = value
            .as_table()
            .ok_or_else(|| refuse(TABLE, "must be a table"))?;
        for (key, value) in table {
            match key.as_str() {
                "max_size" => {
                    let size = value
                        .as_integer()
                        .and_then(|size| u32::try_from(size).ok())
                        .filter(|size| *size >= 1)
                        .ok_or_else(|| refuse(key, "must be a whole number of at least 1"))?;
                    settings.max_size = Some(size);
                }
                "report_top_tags" => {
                    settings.report_top_tags = value
                        .as_integer()
                        .and_then(|count| u32::try_from(count).ok())
                        .ok_or_else(|| refuse(key, "must be a whole number of at least 0"))?;
                }
                "on_landing" => {
                    settings.on_landing = value
                        .as_bool()
                        .ok_or_else(|| refuse(key, "must be true or false"))?;
                }
                "workflow" => {
                    settings.workflow = value
                        .as_str()
                        .map(str::trim)
                        .filter(|name| !name.is_empty())
                        .ok_or_else(|| refuse(key, "must be a workflow name"))?
                        .to_string();
                }
                _ => return Err(refuse(key, "is not a key of this table")),
            }
        }
        Ok(settings)
    }
}

//! The rows of the Supervision section of the settings page: every `supervision` key with its
//! value and the layer it comes from. A heal key is shown once for the project and once for
//! each workflow, resolved by [`crate::bounds::effective`]; the `watch` and `roll` keys come
//! from the project's `project.toml`, the user's settings or the shipped default.

use std::collections::BTreeMap;

use bongos_workflow_model::definition::HealDecl;
use serde_json::Value;

use crate::bounds::{self, AppHeal, EffectiveHeal, HealBounds, HealLimits, Layer, ProjectHeal};

/// The setting of the unattended runs that lowers the heal rounds.
pub const FIX_ROUNDS_CAP: &str = "unattended.max_fix_rounds";

/// Where a shown value comes from, most specific first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowLayer {
    /// A workflow's definition (`[heal]` of its `workflow.toml`).
    Workflow,
    /// The project's `project.toml` (`[heal]`, `[heal.workflow.<name>]`, `[watch]`, `[roll]`).
    Project,
    /// The user's settings.
    User,
    /// The shipped default.
    Default,
}

impl RowLayer {
    pub fn label(self) -> &'static str {
        match self {
            RowLayer::Workflow => "workflow",
            RowLayer::Project => "project",
            RowLayer::User => "user",
            RowLayer::Default => "default",
        }
    }
}

/// One setting with its value and layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingRow {
    /// The workflow a heal row is for; `None` for the project-wide rows.
    pub workflow: Option<String>,
    /// The dotted key, such as `heal.max_per_job`.
    pub key: String,
    pub value: String,
    pub layer: RowLayer,
    /// The unattended-runs setting that lowered the value, if one did.
    pub capped_by: Option<&'static str>,
}

impl SettingRow {
    /// The row as a line of text.
    pub fn line(&self) -> String {
        let mut line = match &self.workflow {
            Some(workflow) => format!("[{workflow}] {}: {}", self.key, self.value),
            None => format!("{}: {}", self.key, self.value),
        };
        line.push_str(&format!(" ({})", self.layer.label()));
        if let Some(cap) = self.capped_by {
            line.push_str(&format!(", capped by {cap}"));
        }
        line
    }
}

/// The rows for the focused project (if one is open).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SettingsRows {
    /// The focused project; `None` when none is open (project layers are then not read).
    pub project: Option<String>,
    pub rows: Vec<SettingRow>,
}

/// What the rows are computed from.
pub struct RowsInput<'a> {
    /// The `supervision` object of the shipped default settings.
    pub defaults: &'a Value,
    /// The `supervision` object of the user's settings (`null` when it has none).
    pub user: &'a Value,
    /// A key of the project's `project.toml` (dotted, such as `heal.max_per_job`).
    pub project: &'a dyn Fn(&str) -> Option<toml::Value>,
    /// The project's workflows, each with the `[heal]` table of its definition.
    pub workflows: &'a [(String, Option<HealDecl>)],
    /// The value of `unattended.max_fix_rounds`, which lowers the heal rounds of an unattended
    /// heal.
    pub fix_rounds_cap: Option<u32>,
}

type Pick = fn(&EffectiveHeal) -> (String, Layer);

macro_rules! pick {
    ($field:ident) => {
        |heal: &EffectiveHeal| (heal.$field.value.to_string(), heal.$field.layer)
    };
}

/// The heal keys in the order they are shown; the flag says the key may differ per workflow.
const HEAL_KEYS: [(&str, bool, Pick); 16] = [
    ("enabled", true, pick!(enabled)),
    ("max_per_job", true, pick!(max_per_job)),
    ("same_key_limit", true, pick!(same_key_limit)),
    ("fix_rounds", true, pick!(fix_rounds)),
    ("timeout_minutes", true, pick!(timeout_minutes)),
    ("rerun", true, pick!(rerun)),
    ("context_limit_percent", false, pick!(context_limit_percent)),
    ("notes_path", false, pick!(notes_path)),
    ("notes_max_lines", false, pick!(notes_max_lines)),
    ("recurrence_runs", false, pick!(recurrence_runs)),
    ("recurrence_days", false, pick!(recurrence_days)),
    ("triage_tier", false, pick!(triage_tier)),
    ("fix_tier", false, pick!(fix_tier)),
    ("overrun_cancel", false, pick!(overrun_cancel)),
    ("review.rounds", true, pick!(review_rounds)),
    ("review.tier", true, pick!(review_tier)),
];

const WATCH_KEYS: [&str; 24] = [
    "interval_seconds",
    "stall_minutes",
    "heartbeat_minutes",
    "disk_floor.min_bytes",
    "disk_floor.min_percent",
    "disk_rearm_percent",
    "repeat_minutes",
    "wake",
    "debounce_seconds",
    "linger_minutes",
    "script_seconds",
    "host_restarts_per_hour",
    "alert_retention_days",
    "stuck_hold_hours",
    "starved_minutes",
    "estimate_history",
    "estimate_min_jobs",
    "estimate_margin_percent",
    "overrun_cold_minutes",
    "overrun_extend_factor",
    "overrun_wait_extra",
    "overrun_silence_minutes",
    "overrun_stale_minutes",
    "overrun_limit_guard_minutes",
];

const ROLL_KEYS: [&str; 2] = ["canary_jobs", "automatic"];

/// `key` (dotted) in `value`; `null` is no value.
fn dig<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    let mut found = value;
    for part in key.split('.') {
        found = found.get(part)?;
    }
    (!found.is_null()).then_some(found)
}

fn text_of(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Whether `found` has the kind of value `like` has.
fn same_kind(found: &Value, like: &Value) -> bool {
    matches!(
        (found, like),
        (Value::Bool(_), Value::Bool(_))
            | (Value::Number(_), Value::Number(_))
            | (Value::String(_), Value::String(_))
    )
}

fn project_json(project: &dyn Fn(&str) -> Option<toml::Value>, key: &str) -> Option<Value> {
    serde_json::to_value(project(key)?)
        .ok()
        .filter(|value| !value.is_null())
}

fn bool_at(project: &dyn Fn(&str) -> Option<toml::Value>, key: &str) -> Option<bool> {
    project(key)?.as_bool()
}

fn number_at(project: &dyn Fn(&str) -> Option<toml::Value>, key: &str) -> Option<u32> {
    u32::try_from(project(key)?.as_integer()?).ok()
}

fn text_at(project: &dyn Fn(&str) -> Option<toml::Value>, key: &str) -> Option<String> {
    Some(project(key)?.as_str()?.to_string())
}

/// The bounds `[heal]` (or `[heal.workflow.<name>]`) of the project sets, under `prefix`.
fn bounds_at(project: &dyn Fn(&str) -> Option<toml::Value>, prefix: &str) -> HealBounds {
    let at = |key: &str| format!("{prefix}.{key}");
    HealBounds {
        enabled: bool_at(project, &at("enabled")),
        max_per_job: number_at(project, &at("max_per_job")),
        same_key_limit: number_at(project, &at("same_key_limit")),
        fix_rounds: number_at(project, &at("fix_rounds")),
        timeout_minutes: number_at(project, &at("timeout_minutes")),
        rerun: bool_at(project, &at("rerun")),
        review_rounds: number_at(project, &at("review.rounds")),
        review_tier: text_at(project, &at("review.tier")),
    }
}

fn limits_at(project: &dyn Fn(&str) -> Option<toml::Value>, prefix: &str) -> HealLimits {
    let at = |key: &str| format!("{prefix}.{key}");
    HealLimits {
        context_limit_percent: number_at(project, &at("context_limit_percent")),
        notes_path: text_at(project, &at("notes_path")),
        notes_max_lines: number_at(project, &at("notes_max_lines")),
        recurrence_runs: number_at(project, &at("recurrence_runs")),
        recurrence_days: number_at(project, &at("recurrence_days")),
        triage_tier: text_at(project, &at("triage_tier")),
        fix_tier: text_at(project, &at("fix_tier")),
        overrun_cancel: bool_at(project, &at("overrun_cancel")),
    }
}

/// The app layer of the heal keys: the user's value, else the shipped default's.
fn app_heal(defaults: &Value, user: &Value) -> AppHeal {
    let app = |key: &str| {
        let key = format!("heal.{key}");
        dig(user, &key).or_else(|| dig(defaults, &key)).cloned()
    };
    let number = |key: &str| app(key)?.as_u64().and_then(|n| u32::try_from(n).ok());
    let boolean = |key: &str| app(key)?.as_bool();
    let text = |key: &str| Some(app(key)?.as_str()?.to_string());
    AppHeal {
        bounds: HealBounds {
            enabled: boolean("enabled"),
            max_per_job: number("max_per_job"),
            same_key_limit: number("same_key_limit"),
            fix_rounds: number("fix_rounds"),
            timeout_minutes: number("timeout_minutes"),
            rerun: boolean("rerun"),
            review_rounds: number("review.rounds"),
            review_tier: text("review.tier"),
        },
        limits: HealLimits {
            context_limit_percent: number("context_limit_percent"),
            notes_path: text("notes_path"),
            notes_max_lines: number("notes_max_lines"),
            recurrence_runs: number("recurrence_runs"),
            recurrence_days: number("recurrence_days"),
            triage_tier: text("triage_tier"),
            fix_tier: text("fix_tier"),
            overrun_cancel: boolean("overrun_cancel"),
        },
    }
}

/// The heal rows of `workflow` (`None` for the project's own), resolved by
/// [`bounds::effective`].
fn heal_rows(
    input: &RowsInput,
    workflow: Option<&(String, Option<HealDecl>)>,
    project: &ProjectHeal,
    app: &AppHeal,
) -> Vec<SettingRow> {
    let (name, definition) = match workflow {
        Some((name, definition)) => (name.as_str(), definition.as_ref()),
        None => ("", None),
    };
    let effective = bounds::effective(definition, name, project, app);
    HEAL_KEYS
        .iter()
        .filter(|(_, per_workflow, _)| workflow.is_none() || *per_workflow)
        .map(|(key, _, pick)| {
            let (mut value, layer) = pick(&effective);
            let layer = match layer {
                Layer::Definition => RowLayer::Workflow,
                Layer::ProjectWorkflow | Layer::Project => RowLayer::Project,
                Layer::App => {
                    if dig(input.user, &format!("heal.{key}")).is_some() {
                        RowLayer::User
                    } else {
                        RowLayer::Default
                    }
                }
            };
            let mut capped_by = None;
            if let (Some(cap), "fix_rounds" | "review.rounds") = (input.fix_rounds_cap, *key)
                && value.parse::<u32>().is_ok_and(|rounds| rounds > cap)
            {
                value = cap.to_string();
                capped_by = Some(FIX_ROUNDS_CAP);
            }
            SettingRow {
                workflow: workflow.map(|(name, _)| name.clone()),
                key: format!("heal.{key}"),
                value,
                layer,
                capped_by,
            }
        })
        .collect()
}

/// A `watch` or `roll` key: the project's value, else the user's, else the default's.
fn plain_row(input: &RowsInput, key: String) -> Option<SettingRow> {
    let default = dig(input.defaults, &key);
    let user = dig(input.user, &key).filter(|found| default.is_none_or(|d| same_kind(found, d)));
    let project = project_json(input.project, &key)
        .filter(|found| default.is_none_or(|d| same_kind(found, d)));
    let (value, layer) = match (project, user, default) {
        (Some(value), _, _) => (value, RowLayer::Project),
        (None, Some(value), _) => (value.clone(), RowLayer::User),
        (None, None, Some(value)) => (value.clone(), RowLayer::Default),
        (None, None, None) => return None,
    };
    Some(SettingRow {
        workflow: None,
        key,
        value: text_of(&value),
        layer,
        capped_by: None,
    })
}

/// Every supervision setting with its value and layer: `supervision.enabled`, the heal keys for
/// the project and for each workflow, then the `watch` and `roll` keys.
pub fn rows(input: &RowsInput) -> Vec<SettingRow> {
    let mut rows = Vec::new();
    let enabled = dig(input.user, "enabled").filter(|found| found.is_boolean());
    rows.push(SettingRow {
        workflow: None,
        key: "supervision.enabled".to_string(),
        value: text_of(
            enabled
                .or_else(|| dig(input.defaults, "enabled"))
                .unwrap_or(&Value::Bool(false)),
        ),
        layer: if enabled.is_some() {
            RowLayer::User
        } else {
            RowLayer::Default
        },
        capped_by: None,
    });

    let app = app_heal(input.defaults, input.user);
    let workflow_tables: BTreeMap<String, HealBounds> = input
        .workflows
        .iter()
        .map(|(name, _)| {
            (
                name.clone(),
                bounds_at(input.project, &format!("heal.workflow.{name}")),
            )
        })
        .collect();
    let project = ProjectHeal {
        workflow: workflow_tables,
        general: bounds_at(input.project, "heal"),
        limits: limits_at(input.project, "heal"),
    };
    rows.extend(heal_rows(input, None, &project, &app));
    for workflow in input.workflows {
        rows.extend(heal_rows(input, Some(workflow), &project, &app));
    }

    for key in WATCH_KEYS {
        rows.extend(plain_row(input, format!("watch.{key}")));
    }
    for key in ROLL_KEYS {
        rows.extend(plain_row(input, format!("roll.{key}")));
    }
    rows
}

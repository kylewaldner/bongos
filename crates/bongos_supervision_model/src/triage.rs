//! The result of a heal's triage node, read from the fenced block the try ended with and checked
//! strictly against the schema the node declares.
//!
//! The schema is `{ cause, evidence: [..], layer, action, revise_comment?, suspicions: [..] }`.
//! A rejection names the schema path and the value found there.

use bongos_workflow_model::definition::{FieldType, ItemType, OutputField};
use bongos_workflow_model::result::{ExtractError, extract};
use bongos_workflow_model::schema::{OutputSchema, format_errors, validate};
use serde_json::Value;

/// The layers a cause can be in.
pub const LAYERS: &[&str] = &[
    "prompt",
    "script",
    "route",
    "routing",
    "watcher",
    "notes",
    "task",
    "environment",
    "protected",
    "unknown",
];

/// The layers that are a workflow's definition: a cause there is one the healer may edit.
pub const DEFINITION_LAYERS: &[&str] = &[
    "prompt",
    "script",
    "route",
    "routing",
    "watcher",
    "notes",
    "protected",
];

/// Whether `layer` is one of the [`DEFINITION_LAYERS`].
pub fn is_definition_layer(layer: &str) -> bool {
    DEFINITION_LAYERS.contains(&layer.trim())
}

/// What triage says would remove the cause.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriageAction {
    Edit,
    Retry,
    Revise,
    Person,
}

impl TriageAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Edit => "edit",
            Self::Retry => "retry",
            Self::Revise => "revise",
            Self::Person => "person",
        }
    }
}

/// A triage result that passed the schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Triage {
    pub cause: String,
    pub evidence: Vec<String>,
    pub layer: String,
    pub action: TriageAction,
    pub revise_comment: Option<String>,
    pub suspicions: Vec<String>,
}

impl Triage {
    /// Triage stated no cause: the cause is empty or says `unknown`.
    pub fn no_cause(&self) -> bool {
        let cause = self.cause.trim();
        cause.is_empty() || cause.eq_ignore_ascii_case("unknown")
    }
}

fn field(name: &str, field_type: FieldType, optional: bool) -> OutputField {
    OutputField {
        name: name.to_string(),
        line: 0,
        field_type,
        optional,
        outcome: None,
    }
}

/// The declared output of the triage node of the shipped `heal` workflow.
pub fn triage_fields() -> Vec<OutputField> {
    let choice =
        |values: &[&str]| FieldType::Choice(values.iter().map(|v| v.to_string()).collect());
    vec![
        field("cause", FieldType::Text, false),
        field("evidence", FieldType::List(ItemType::Text), false),
        field("layer", choice(LAYERS), false),
        field(
            "action",
            choice(&["edit", "retry", "revise", "person"]),
            false,
        ),
        field("revise_comment", FieldType::Text, true),
        field("suspicions", FieldType::List(ItemType::Text), false),
    ]
}

/// The compiled triage schema.
pub fn triage_schema() -> OutputSchema {
    OutputSchema::from_fields(&triage_fields()).expect("the triage schema compiles")
}

/// Reads the fenced triage block of `final_text` and checks it. The error names the schema path
/// and the value of each problem, or says that no block was found.
pub fn parse_triage(final_text: &str) -> Result<Triage, String> {
    let value = extract(None, final_text).map_err(|error: ExtractError| error.to_string())?;
    if let Err(errors) = validate(&triage_schema(), &value) {
        return Err(format_errors(&errors));
    }
    let text = |name: &str| value.get(name).and_then(Value::as_str).map(str::to_string);
    let list = |name: &str| {
        value
            .get(name)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    let action = match text("action").as_deref() {
        Some("edit") => TriageAction::Edit,
        Some("retry") => TriageAction::Retry,
        Some("revise") => TriageAction::Revise,
        _ => TriageAction::Person,
    };
    Ok(Triage {
        cause: text("cause").unwrap_or_default(),
        evidence: list("evidence"),
        layer: text("layer").unwrap_or_default(),
        action,
        revise_comment: text("revise_comment").filter(|comment| !comment.trim().is_empty()),
        suspicions: list("suspicions"),
    })
}

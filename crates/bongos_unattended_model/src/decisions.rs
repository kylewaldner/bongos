//! Decisions: the choices unattended runs made without a person (a `bongos_decisions` entry, or
//! a question whose default was taken), kept so a person can review them later.
//!
//! Each decision is a row `d/<decision id>` of the `kv` namespace `decisions` in the project's
//! state store; an overturn's change is a row `overturn/<change id>` naming the decision. After
//! every change the writer regenerates `<project folder>/state/decisions.md` from the rows
//! ([`render_markdown`]): one entry per decision, newest first, readable with `cat`.
//!
//! A decision starts `Pending`. A person accepts it (`Accepted`) or overturns it: the overturn
//! adds a rework task under the decision's task in a working copy (`Overturned`), and once that
//! change landed the decision is `OverturnLanded`.

use serde::{Deserialize, Serialize};

/// The state store namespace of the decisions, and the snapshot folder its exporter owns.
pub const DECISIONS_NAMESPACE: &str = "decisions";
/// The key prefix of a decision's row, followed by the decision id.
pub const DECISION_PREFIX: &str = "d/";
/// The key prefix of an overturn change's row, followed by the change id; the value is the
/// decision id.
pub const OVERTURN_PREFIX: &str = "overturn/";
/// The file in the project's state folder the decisions are written to.
pub const DECISIONS_FILE: &str = "decisions.md";
/// The name of the approval hook that holds an overturn's change for a person.
pub const OVERTURNED_DECISION_HOOK: &str = "overturned-decision";

/// The key of decision `id`'s row.
pub fn decision_key(id: &str) -> String {
    format!("{DECISION_PREFIX}{id}")
}

/// The key of the overturn row of the change `change_id`.
pub fn overturn_key(change_id: &str) -> String {
    format!("{OVERTURN_PREFIX}{change_id}")
}

/// Where a decision stands. Times are RFC 3339.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DecisionStatus {
    /// Nobody looked at it yet.
    #[default]
    Pending,
    /// `by` agreed with the default.
    Accepted { by: String, at: String },
    /// `by` asked for another option: the change `change_id` reworks it.
    Overturned {
        change_id: String,
        by: String,
        at: String,
    },
    /// The overturn's change landed as `commit`.
    OverturnLanded { commit: String },
}

impl DecisionStatus {
    /// The status as a person reads it.
    pub fn label(&self) -> String {
        match self {
            Self::Pending => "pending".to_string(),
            Self::Accepted { by, at } => format!("accepted by {by} at {at}"),
            Self::Overturned { change_id, by, at } => {
                format!("overturned by {by} at {at}, change {change_id} waits to land")
            }
            Self::OverturnLanded { commit } => format!("overturn landed in {commit}"),
        }
    }

    /// Whether a person may still accept or overturn it.
    pub fn is_open(&self) -> bool {
        matches!(self, Self::Pending | Self::Accepted { .. })
    }
}

/// One decision as the store keeps it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    pub id: String,
    pub question: String,
    #[serde(default)]
    pub options: Vec<String>,
    /// The option the run took.
    pub default: String,
    #[serde(default)]
    pub why: String,
    pub run: String,
    /// The node key of the try that made it, as the run shows it.
    pub node: String,
    /// The task the run worked on.
    pub task: String,
    /// When the store first saw it (RFC 3339).
    pub at: String,
    #[serde(default)]
    pub status: DecisionStatus,
}

impl Decision {
    /// The goal of the rework task an overturn adds: use `option` instead of the default.
    pub fn rework_goal(&self, option: &str) -> String {
        format!(
            "Rework: {}: use {} instead of {} (decision {})",
            self.question.trim(),
            option.trim(),
            self.default.trim(),
            self.id
        )
    }

    /// The decision as the rework task's document tells it.
    pub fn rework_document(&self, option: &str) -> String {
        let mut text = String::from("# Overturned decision\n\n");
        push_fields(&mut text, self);
        text.push_str(&format!("\nTake `{}` instead.\n", option.trim()));
        text
    }
}

/// What the `overturned-decision` hook says of the change of an overturn of `decision_id`.
pub fn overturn_reason(decision_id: &str) -> String {
    format!("overturns decision {decision_id}; a person approves it")
}

/// The order of `decisions.md`: newest first, by when they were seen, then by id (ids are
/// time-ordered).
pub fn newest_first(decisions: &mut [Decision]) {
    decisions.sort_by(|a, b| b.at.cmp(&a.at).then_with(|| b.id.cmp(&a.id)));
}

/// One line per field, Markdown list items.
fn push_fields(text: &mut String, decision: &Decision) {
    let none = |value: &str| {
        if value.trim().is_empty() {
            "(none)".to_string()
        } else {
            one_line(value)
        }
    };
    let options = if decision.options.is_empty() {
        "(none)".to_string()
    } else {
        decision
            .options
            .iter()
            .map(|option| one_line(option))
            .collect::<Vec<_>>()
            .join("; ")
    };
    let fields = [
        ("id", none(&decision.id)),
        ("status", decision.status.label()),
        ("question", none(&decision.question)),
        ("options", options),
        ("default", none(&decision.default)),
        ("why", none(&decision.why)),
        ("run", none(&decision.run)),
        ("node", none(&decision.node)),
        ("task", none(&decision.task)),
        ("at", none(&decision.at)),
    ];
    for (name, value) in fields {
        text.push_str(&format!("- {name}: {value}\n"));
    }
}

/// `value` on one line: an agent's text may hold line breaks, which would break the entry.
fn one_line(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The text of `decisions.md` for `decisions`, newest first: a heading per decision, then every
/// field and the status in plain text.
pub fn render_markdown(decisions: &[Decision]) -> String {
    let mut sorted = decisions.to_vec();
    newest_first(&mut sorted);
    let mut text = String::from("# Decisions\n");
    if sorted.is_empty() {
        text.push_str("\nNo decisions yet.\n");
    }
    for decision in &sorted {
        text.push_str(&format!(
            "\n## Decision {}: {}\n\n",
            decision.id,
            one_line(&decision.question)
        ));
        push_fields(&mut text, decision);
    }
    text
}

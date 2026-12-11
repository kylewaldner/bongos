//! Which layers state each `unattended_runs` setting. The settings page shows the layers of a
//! setting beside it; one table keeps the page and the readers in step, and a test of the app
//! checks it against the keys of the shipped default settings.
//!
//! The layers, nearest first: the workflow (a key of its definition, such as `judge` or `policy`),
//! the routing table's own settings, the project (`project.toml`), and the app (the user's
//! settings). A key lists only the layers its reader looks at; most keys are the app's alone.

/// A place a setting may be stated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    Workflow,
    RoutingTable,
    Project,
    App,
}

impl Layer {
    pub fn name(self) -> &'static str {
        match self {
            Layer::Workflow => "workflow",
            Layer::RoutingTable => "routing table",
            Layer::Project => "project",
            Layer::App => "app",
        }
    }
}

use Layer::{App, Project, RoutingTable, Workflow};

/// Every key under `unattended_runs` (dotted, relative to it) with the layers that may state it,
/// nearest first. A list or a table the settings hold whole is one key.
pub const LAYERS: &[(&str, &[Layer])] = &[
    ("enabled", &[App]),
    ("runs_unattended", &[Project, App]),
    ("wait.usage_margin_seconds", &[App]),
    ("wait.usage_retry_minutes", &[App]),
    ("wait.usage_chunk_minutes", &[App]),
    ("wait.max_resumes", &[App]),
    ("wait.usage_ceiling_hours", &[App]),
    ("wait.hold_limit_minutes", &[App]),
    ("wait.cleanup_tries", &[App]),
    ("wait.long_hours", &[App]),
    ("wait.recheck_seconds", &[App]),
    ("routing.table", &[App]),
    ("routing.ceiling", &[RoutingTable, Project, App]),
    ("routing.escalate", &[RoutingTable, Project, App]),
    ("policy.mode", &[Workflow, Project, App]),
    ("unattended.policy", &[App]),
    ("unattended.max_deletions", &[App]),
    ("unattended.max_fix_rounds", &[App]),
    ("unattended.max_questions_per_node", &[App]),
    ("unattended.max_prereq_reports", &[App]),
    ("unattended.secret_patterns", &[App]),
    ("unattended.stop_list.items", &[App]),
    ("unattended.stop_list.drop", &[App]),
    ("usage_limit_patterns", &[App]),
    ("judge", &[Workflow, App]),
    ("judge_tail_lines", &[App]),
    ("ledger.sample_seconds", &[App]),
    ("ledger.sample_retention_days", &[App]),
    ("ledger.refusal_retention_days", &[App]),
    ("ledger.throughput_offer_minutes", &[App]),
    ("ledger.throughput_kinds", &[App]),
    ("ledger.samplers", &[App]),
];

/// The layers of `key` (relative to `unattended_runs`), nearest first.
pub fn layers_of(key: &str) -> Option<&'static [Layer]> {
    LAYERS
        .iter()
        .find(|(known, _)| *known == key)
        .map(|(_, layers)| *layers)
}

/// The sentence that says where `key` is stated, such as "Stated in: workflow, then app.".
pub fn layer_note(key: &str) -> String {
    match layers_of(key) {
        Some(layers) => format!(
            "Stated in: {}.",
            layers
                .iter()
                .map(|layer| layer.name())
                .collect::<Vec<_>>()
                .join(", then ")
        ),
        None => "Stated in: unknown layer.".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_is_listed_once_with_a_layer() {
        let mut seen = std::collections::BTreeSet::new();
        for (key, layers) in LAYERS {
            assert!(seen.insert(*key), "{key} is listed twice");
            assert!(!layers.is_empty(), "{key} has no layer");
            assert!(layers.contains(&App), "{key} is not stated in the app");
        }
    }

    #[test]
    fn the_note_names_the_layers_nearest_first() {
        assert_eq!(
            layer_note("policy.mode"),
            "Stated in: workflow, then project, then app."
        );
        assert_eq!(layer_note("wait.max_resumes"), "Stated in: app.");
        assert_eq!(layer_note("judge"), "Stated in: workflow, then app.");
        assert_eq!(layer_note("enabled"), "Stated in: app.");
    }
}

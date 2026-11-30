use settings::{RegisterSetting, Settings, SettingsContent};

/// The `graph_edits` settings (user level only).
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct GraphEditsSettings {
    /// Whether a workflow step may change the task graph (off by default). While false nothing
    /// of graph edits is registered, and a step that returns graph edits fails with "graph edits
    /// are off (graph_edits.enabled)".
    pub enabled: bool,
    /// The most landed graph edits `graph: show edits` lists.
    pub show_limit: u32,
}

const DEFINED: &str = "default.json defines every `graph_edits` setting";

impl Settings for GraphEditsSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let graph_edits = content.graph_edits.clone().expect(DEFINED);
        Self {
            enabled: graph_edits.enabled.expect(DEFINED),
            show_limit: graph_edits.show_limit.expect(DEFINED),
        }
    }
}

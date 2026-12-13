use settings::{
    DiagramDirection, DiagramReviewClickMode, RegisterSetting, Settings, SettingsContent,
};

/// The `diagram` settings (user level only).
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct DiagramSettings {
    /// Whether diagrams are on. While false every diagram command is hidden and only says
    /// "Diagrams are off (diagram.enabled)".
    pub enabled: bool,
    pub direction: DiagramDirection,
    pub minimap: bool,
    pub review_click_mode: DiagramReviewClickMode,
    pub rebind_debounce_ms: u32,
    pub max_boxes: u32,
    pub generate_workflow: String,
    /// Whether freeform diagrams are on. While false their commands are hidden and only say
    /// "Freeform diagrams are off (diagram.freeform)".
    pub freeform: bool,
    pub grid_size: u32,
    pub snap: bool,
    pub palette: bool,
    pub handoff_prompt: String,
    pub export_scale: u32,
    /// Whether publishing a diagram is on. While false the publish commands are hidden and only
    /// say "Diagram publishing is off (diagram.publish)".
    pub publish: bool,
    pub publish_permalinks: bool,
    pub publish_hosts: Vec<String>,
    pub publish_timeout_secs: u32,
    pub suggestions: DiagramSuggestionSettings,
}

/// The `diagram.suggestions` settings (user level only).
#[derive(Clone, Debug, PartialEq)]
pub struct DiagramSuggestionSettings {
    pub enabled: bool,
    pub call_cap: u32,
    pub model: String,
    /// The local model endpoint; `None` uses the hosted model.
    pub local_endpoint: Option<String>,
    pub idle_ms: u32,
    pub turns_per_process: u32,
    pub silence_after: u32,
    pub silence_min_accepted: u32,
}

impl Settings for DiagramSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let diagram = content
            .diagram
            .clone()
            .expect("default.json defines `diagram`");
        Self {
            enabled: diagram
                .enabled
                .expect("default.json defines `diagram.enabled`"),
            direction: diagram
                .direction
                .expect("default.json defines `diagram.direction`"),
            minimap: diagram
                .minimap
                .expect("default.json defines `diagram.minimap`"),
            review_click_mode: diagram
                .review_click_mode
                .expect("default.json defines `diagram.review_click_mode`"),
            rebind_debounce_ms: diagram
                .rebind_debounce_ms
                .expect("default.json defines `diagram.rebind_debounce_ms`"),
            max_boxes: diagram
                .max_boxes
                .expect("default.json defines `diagram.max_boxes`"),
            generate_workflow: diagram
                .generate_workflow
                .expect("default.json defines `diagram.generate_workflow`"),
            freeform: diagram
                .freeform
                .expect("default.json defines `diagram.freeform`"),
            grid_size: diagram
                .grid_size
                .expect("default.json defines `diagram.grid_size`"),
            snap: diagram.snap.expect("default.json defines `diagram.snap`"),
            palette: diagram
                .palette
                .expect("default.json defines `diagram.palette`"),
            handoff_prompt: diagram
                .handoff_prompt
                .expect("default.json defines `diagram.handoff_prompt`"),
            export_scale: diagram
                .export_scale
                .expect("default.json defines `diagram.export_scale`"),
            publish: diagram
                .publish
                .expect("default.json defines `diagram.publish`"),
            publish_permalinks: diagram
                .publish_permalinks
                .expect("default.json defines `diagram.publish_permalinks`"),
            publish_hosts: diagram
                .publish_hosts
                .expect("default.json defines `diagram.publish_hosts`"),
            publish_timeout_secs: diagram
                .publish_timeout_secs
                .expect("default.json defines `diagram.publish_timeout_secs`"),
            suggestions: {
                let suggestions = diagram
                    .suggestions
                    .expect("default.json defines `diagram.suggestions`");
                DiagramSuggestionSettings {
                    enabled: suggestions
                        .enabled
                        .expect("default.json defines `diagram.suggestions.enabled`"),
                    call_cap: suggestions
                        .call_cap
                        .expect("default.json defines `diagram.suggestions.call_cap`"),
                    model: suggestions
                        .model
                        .expect("default.json defines `diagram.suggestions.model`"),
                    local_endpoint: suggestions.local_endpoint,
                    idle_ms: suggestions
                        .idle_ms
                        .expect("default.json defines `diagram.suggestions.idle_ms`"),
                    turns_per_process: suggestions
                        .turns_per_process
                        .expect("default.json defines `diagram.suggestions.turns_per_process`"),
                    silence_after: suggestions
                        .silence_after
                        .expect("default.json defines `diagram.suggestions.silence_after`"),
                    silence_min_accepted: suggestions
                        .silence_min_accepted
                        .expect("default.json defines `diagram.suggestions.silence_min_accepted`"),
                }
            },
        }
    }
}

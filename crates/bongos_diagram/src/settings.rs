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
        }
    }
}

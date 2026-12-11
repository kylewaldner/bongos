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
        }
    }
}

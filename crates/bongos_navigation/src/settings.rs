use settings::{QuickStyleContent, RegisterSetting, Settings, SettingsContent};
use workspace::MinibufferStyle;

/// The `navigation` settings.
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct NavigationSettings {
    /// Whether the buffer switcher lists recently closed files after the open buffers.
    pub include_recent_closed: bool,
    /// The largest file, in bytes, that a preview shows.
    pub preview_max_file_size: u64,
}

impl Settings for NavigationSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let navigation = content
            .navigation
            .clone()
            .expect("default.json defines `navigation`");
        Self {
            include_recent_closed: navigation
                .include_recent_closed
                .expect("default.json defines `navigation.include_recent_closed`"),
            preview_max_file_size: navigation
                .preview_max_file_size
                .expect("default.json defines `navigation.preview_max_file_size`"),
        }
    }
}

/// The `project_search` settings.
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct ProjectSearchQuickSettings {
    /// Where quick project search opens, read when a search opens.
    pub quick_style: MinibufferStyle,
}

impl Settings for ProjectSearchQuickSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let search = content
            .project_search
            .clone()
            .expect("default.json defines `project_search`");
        Self {
            quick_style: match search
                .quick_style
                .expect("default.json defines `project_search.quick_style`")
            {
                QuickStyleContent::Modal => MinibufferStyle::Modal,
                QuickStyleContent::Minibuffer => MinibufferStyle::Minibuffer,
            },
        }
    }
}

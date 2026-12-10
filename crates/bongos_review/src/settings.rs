use settings::{RegisterSetting, ReviewFileList, ReviewLayout, Settings, SettingsContent};

/// The `review` settings (user level only).
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct ReviewSettings {
    /// Whether Review mode is on. While false every review command is hidden and only says
    /// "Review mode is off (review.enabled)".
    pub enabled: bool,
    pub gh_command: String,
    pub gh_timeout_seconds: u32,
    pub layout: ReviewLayout,
    pub file_list: ReviewFileList,
    pub show_artifacts_strip: bool,
    pub refresh_after_seconds: u32,
    pub eager_load_files: u32,
    pub collapse_changed_lines: u32,
    pub collapse_file_bytes: u64,
    pub generated_patterns: Vec<String>,
    pub workflows: Vec<String>,
    /// The folder holding the git mirrors of reviewed repositories; `None` is the default under
    /// the data directory.
    pub mirror_dir: Option<String>,
}

impl Settings for ReviewSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let review = content
            .review
            .clone()
            .expect("default.json defines `review`");
        Self {
            enabled: review
                .enabled
                .expect("default.json defines `review.enabled`"),
            gh_command: review
                .gh_command
                .expect("default.json defines `review.gh_command`"),
            gh_timeout_seconds: review
                .gh_timeout_seconds
                .expect("default.json defines `review.gh_timeout_seconds`"),
            layout: review.layout.expect("default.json defines `review.layout`"),
            file_list: review
                .file_list
                .expect("default.json defines `review.file_list`"),
            show_artifacts_strip: review
                .show_artifacts_strip
                .expect("default.json defines `review.show_artifacts_strip`"),
            refresh_after_seconds: review
                .refresh_after_seconds
                .expect("default.json defines `review.refresh_after_seconds`"),
            eager_load_files: review
                .eager_load_files
                .expect("default.json defines `review.eager_load_files`"),
            collapse_changed_lines: review
                .collapse_changed_lines
                .expect("default.json defines `review.collapse_changed_lines`"),
            collapse_file_bytes: review
                .collapse_file_bytes
                .expect("default.json defines `review.collapse_file_bytes`"),
            generated_patterns: review
                .generated_patterns
                .expect("default.json defines `review.generated_patterns`"),
            workflows: review
                .workflows
                .expect("default.json defines `review.workflows`"),
            mirror_dir: review.mirror_dir.filter(|dir| !dir.trim().is_empty()),
        }
    }
}

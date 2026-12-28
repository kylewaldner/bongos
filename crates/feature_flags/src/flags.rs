use crate::{FeatureFlag, PresenceFlag, register_feature_flag};

pub struct PanicFeatureFlag;

impl FeatureFlag for PanicFeatureFlag {
    const NAME: &'static str = "panic";
    type Value = PresenceFlag;
}
register_feature_flag!(PanicFeatureFlag);

pub struct DiffReviewFeatureFlag;

impl FeatureFlag for DiffReviewFeatureFlag {
    const NAME: &'static str = "diff-review";
    type Value = PresenceFlag;

    fn enabled_for_staff() -> bool {
        false
    }
}
register_feature_flag!(DiffReviewFeatureFlag);

pub struct ProjectPanelUndoRedoFeatureFlag;

impl FeatureFlag for ProjectPanelUndoRedoFeatureFlag {
    const NAME: &'static str = "project-panel-undo-redo";
    type Value = PresenceFlag;

    fn enabled_for_staff() -> bool {
        true
    }
}
register_feature_flag!(ProjectPanelUndoRedoFeatureFlag);

/// Shows the "LLM Providers" sub-page, where API keys and settings for LLM
/// providers are configured, in the settings UI.
pub struct AgentSettingsUiFeatureFlag;

impl FeatureFlag for AgentSettingsUiFeatureFlag {
    const NAME: &'static str = "agent-settings-ui";
    type Value = PresenceFlag;
}
register_feature_flag!(AgentSettingsUiFeatureFlag);

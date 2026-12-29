//! The settings editor: the actions that open it, the palette gate, the staged file and the
//! view of every setting with its value controls.

mod actions;
mod choices;
mod controls;
mod editor_file;
mod header;
mod keyed_editor;
mod list_editor;
mod nested;
mod pickers;
mod row_notes;
mod settings;
mod view;

pub use actions::{ENABLED_ACTIONS, OFF_MESSAGE, SettingsEditorToast, action_types};
pub use choices::{ChoiceList, ChoiceProvider, RuntimeChoices, choice_list};
pub use controls::*;
pub use editor_file::{EditorFile, EditorFiles, OutsideChange};
pub use header::{
    HeaderModel, KEEP_MINE_TEXT, OPEN_FILE_TEXT, OUTSIDE_NOTICE, RELOAD_TEXT, SAVED_NOT_APPLIED,
    save_will_change,
};
pub use pickers::{
    BROWSE_TEXT, NO_DIALOG_NOTE, PortalState, browse_available, is_portal_missing, prompt_options,
};
pub use row_notes::RowNotes;
pub use settings::SettingsEditorSettings;
pub use view::{
    RowDisplay, SectionDisplay, SettingsEditorView, UnknownKeyDisplay, ViewModel, open_section,
    view_model,
};

use gpui::App;

/// Registers the settings editor actions on every workspace and keeps the palette gate in step
/// with `settings_editor.enabled`.
pub fn init(cx: &mut App) {
    actions::init(cx);
}

#[cfg(test)]
mod controls_tests;
#[cfg(test)]
mod list_tests;
#[cfg(test)]
mod palette_gate_tests;
#[cfg(test)]
mod pickers_tests;
#[cfg(test)]
mod save_tests;
#[cfg(test)]
mod tests;

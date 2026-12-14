//! The settings editor: the actions that open it, the palette gate, the staged file and the
//! view of every setting with its value controls.

mod actions;
mod controls;
mod editor_file;
mod settings;
mod view;

pub use actions::{ENABLED_ACTIONS, OFF_MESSAGE, SettingsEditorToast, action_types};
pub use controls::*;
pub use editor_file::{EditorFile, EditorFiles};
pub use settings::SettingsEditorSettings;
pub use view::{
    RowDisplay, SectionDisplay, SettingsEditorView, UnknownKeyDisplay, ViewModel, view_model,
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
mod tests;

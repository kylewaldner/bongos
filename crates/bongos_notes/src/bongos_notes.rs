//! Task notes for bongos: the `notes` settings, the `notes` actions and the scopes a note
//! command can work on. Everything is behind `notes.enabled`, which is off by default; while it
//! is off the commands are hidden from the palette and only echo that notes are off.

mod actions;
pub mod scope;
mod settings;

use gpui::App;

pub use actions::{
    NOT_AVAILABLE_MESSAGE, OFF_MESSAGE, action_types, init_palette, notes, register,
};
pub use scope::{NO_PROJECT_MESSAGE, Scope, ScopeKind, Scopes, resolve};
pub use settings::NotesSettings;

/// Registers the settings and declares the prefix argument meaning of each action.
pub fn init(cx: &mut App) {
    use ::settings::Settings as _;
    NotesSettings::register(cx);
    actions::declare_prefix_meanings(cx);
}

#[cfg(test)]
mod notes_tests;
#[cfg(test)]
mod scope_tests;

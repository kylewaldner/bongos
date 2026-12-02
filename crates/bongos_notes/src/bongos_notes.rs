//! Task notes for bongos: the `notes` settings, the `notes` actions and the scopes a note
//! command can work on. Everything is behind `notes.enabled`, which is off by default; while it
//! is off the commands are hidden from the palette and only echo that notes are off.

mod actions;
pub mod commands;
pub mod list;
pub mod notion;
pub mod rewriters;
pub mod scope;
mod settings;

use gpui::App;

#[cfg(any(test, feature = "test-support"))]
pub use notion::FakeNotionBridge;
pub use notion::{NotionBridge, notion_bridge, set_notion_bridge};
pub use rewriters::{ReferenceRewriter, add_reference_rewriter, rewrite_references};

pub use actions::{
    NOT_AVAILABLE_MESSAGE, OFF_MESSAGE, action_types, init_palette, notes, register,
};
pub use list::{
    HOST as LIST_HOST, ListAction, add_list_action, list_actions, open_entry, set_docs_home_probe,
};
pub use scope::{NO_PROJECT_MESSAGE, Scope, ScopeKind, Scopes, resolve};
pub use settings::NotesSettings;

/// Registers the settings and declares the prefix argument meaning of each action.
pub fn init(cx: &mut App) {
    use ::settings::Settings as _;
    NotesSettings::register(cx);
    actions::declare_prefix_meanings(cx);
    list::register_notion_actions(cx);
}

#[cfg(test)]
mod list_tests;
#[cfg(test)]
#[path = "commands_tests.rs"]
mod commands_tests;
#[cfg(test)]
mod notes_tests;
#[cfg(test)]
mod notion_tests;
#[cfg(test)]
mod rewriters_tests;
#[cfg(test)]
mod scope_tests;

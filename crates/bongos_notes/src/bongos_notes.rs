//! Task notes for bongos: the `notes` settings, the `notes` actions and the scopes a note
//! command can work on. Everything is behind `notes.enabled`, which is on by default; while
//! it is off the commands are hidden from the palette and only echo that notes are off.

mod actions;
pub mod chat_hook;
pub mod commands;
pub mod counts;
pub mod edit_commands;
pub mod list;
pub mod move_commands;
pub mod notion;
pub mod open;
pub mod references;
pub mod rewriters;
pub mod scope;
mod settings;
pub mod small_commands;
pub mod work_sources;

use gpui::App;

#[cfg(any(test, feature = "test-support"))]
pub use notion::FakeNotionBridge;
pub use notion::{NotionBridge, notion_bridge, set_notion_bridge};
pub use rewriters::{ReferenceRewriter, add_reference_rewriter, rewrite_references};

pub use actions::{OFF_MESSAGE, action_types, init_palette, notes, register};
pub use counts::{Count, NoteCounts, ScopeNotes};
pub use edit_commands::{OpenNoteTab, clean_tabs_of, reopen_editors, reopen_tabs};
pub use list::{
    HOST as LIST_HOST, ListAction, add_list_action, docs_home_is_git, list_actions, open_entry,
    set_docs_home_probe,
};
pub use move_commands::record_move;
pub use scope::{NO_PROJECT_MESSAGE, Scope, ScopeKind, Scopes, resolve, scope_of};
pub use settings::NotesSettings;

/// Registers the settings, declares the prefix argument meaning of each action, and starts the
/// note counts and their Work panel chips and section (all idle while `notes.enabled` is false).
/// Installs the palette gate ([`init_palette`]). Call after `Part::Work` started by
/// `engine_parts::init` (`bongos_work::init`).
pub fn init(cx: &mut App) {
    use ::settings::Settings as _;
    NotesSettings::register(cx);
    actions::declare_prefix_meanings(cx);
    list::register_notion_actions(cx);
    small_commands::init(cx);
    edit_commands::init(cx);
    move_commands::init(cx);
    counts::init(cx);
    chat_hook::init(cx);
    work_sources::init(cx);
    references::init(cx);
    init_palette(cx);
}

#[cfg(test)]
mod chat_hook_tests;
#[cfg(test)]
#[path = "commands_tests.rs"]
mod commands_tests;
#[cfg(test)]
mod counts_tests;
#[cfg(test)]
mod edit_commands_tests;
#[cfg(test)]
mod list_tests;
#[cfg(test)]
mod move_commands_tests;
#[cfg(test)]
mod notes_tests;
#[cfg(test)]
mod notion_tests;
#[cfg(test)]
mod references_tests;
#[cfg(test)]
mod rewriters_tests;
#[cfg(test)]
mod scope_tests;
#[cfg(test)]
mod small_commands_tests;
#[cfg(test)]
mod work_sources_tests;

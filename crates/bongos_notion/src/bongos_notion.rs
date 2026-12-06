//! The app side of the bongos Notion sync: the `notion` settings, the `notion` actions and
//! `project: set docs home`, hidden from the command palette while `notion.enabled` is false.
//! While it is false each handler only says that the sync is off and nothing here reaches the
//! network. The sync state ([`sync::NotionSync`]) holds the API, whether a token exists and the
//! documents with a command in flight; its gate is open only inside a command.

mod actions;
mod settings;
pub mod sync;

use std::sync::Arc;

use ::settings::Settings as _;
use gpui::App;

pub use actions::{NotionToast, action_types, init_palette, notion, project_actions, register};
pub use settings::{NotionSettings, notion_enabled};

/// Registers the `notion` settings and creates the sync state with an API that refuses every
/// request until a client is installed. Call before [`init_palette`].
pub fn init(cx: &mut App) {
    NotionSettings::register(cx);
    sync::NotionSync::init(cx, Arc::new(sync::UnconfiguredNotion));
}

#[cfg(test)]
mod actions_tests;
#[cfg(test)]
mod sync_tests;

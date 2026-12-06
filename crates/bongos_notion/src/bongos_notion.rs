//! The app side of the bongos Notion sync: the `notion` settings, the `notion` actions and
//! `project: set docs home`, hidden from the command palette while `notion.enabled` is false.
//! While it is false each handler only says that the sync is off and nothing here reaches the
//! network. The sync state ([`sync::NotionSync`]) holds the API, whether a token exists and the
//! documents with a command in flight; its gate is open only inside a command.

mod actions;
pub mod docs_home;
mod settings;
pub mod sync;
mod token;

use std::sync::Arc;

use ::settings::Settings as _;
use gpui::App;

pub use actions::{NotionToast, action_types, init_palette, notion, project_actions, register};
pub use docs_home::{GIT_HOME_MESSAGE, require_notion_home};
pub use settings::{NotionSettings, notion_enabled};
pub use token::{
    CREDENTIAL_URL, CREDENTIAL_USER, ClientFactory, ENV_VAR, NO_TOKEN_MESSAGE, SetTokenModal,
    Token, install_client_factory, read_token, token_is_set, with_token,
};
#[cfg(any(test, feature = "test-support"))]
pub use token::{install_credentials_provider, install_env};

/// Registers the `notion` settings and creates the sync state with an API that refuses every
/// request until a client is installed. Call before [`init_palette`].
pub fn init(cx: &mut App) {
    NotionSettings::register(cx);
    sync::NotionSync::init(cx, Arc::new(sync::UnconfiguredNotion));
    docs_home::install_probe(cx);
}

#[cfg(test)]
mod actions_tests;
#[cfg(test)]
mod docs_home_tests;
#[cfg(test)]
mod sync_tests;
#[cfg(test)]
mod token_tests;

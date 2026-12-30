//! The app side of the bongos Notion sync: the `notion` settings, the `notion` actions and
//! `project: set docs home`, hidden from the command palette while `notion.enabled` is false.
//! While it is false each handler only says that the sync is off and nothing here reaches the
//! network. The sync state ([`sync::NotionSync`]) holds the API, whether a token exists and the
//! documents with a command in flight; its gate is open only inside a command.

mod actions;
pub mod bridge;
mod client;
pub mod diff_view;
pub mod docs_home;
pub mod errors;
pub mod new_page;
pub mod pull;
pub mod push;
mod settings;
mod settings_rows;
pub mod sync;
mod token;
pub mod visibility;

use std::sync::Arc;

use ::settings::Settings as _;
use gpui::App;

pub use actions::{NotionToast, action_types, init_palette, notion, project_actions, register};
pub use bridge::{NotionBridgeImpl, PULL_HOST, PUSH_HOST, init_bridge};
pub use client::{
    ENDPOINT, HttpNotion, Limiter, MAX_RESPONSE_BYTES, NOTION_VERSION, OVERRIDE_ENV,
    REQUEST_SPACING, TIMEOUT, resolve_endpoint,
};
pub use diff_view::{RemoteChanges, open_diff_view, remote_changes};
pub use docs_home::{GIT_HOME_MESSAGE, require_notion_home};
pub use new_page::NEW_PAGE_HOST;
pub use settings::{NotionSettings, notion_enabled};
pub use token::{
    CREDENTIAL_URL, CREDENTIAL_USER, ClientFactory, ENV_VAR, NO_TOKEN_MESSAGE, SetTokenModal,
    Token, install_client_factory, read_token, token_is_set, with_token,
};
#[cfg(any(test, feature = "test-support"))]
pub use token::{install_credentials_provider, install_env};
pub use visibility::{CONFIRM_HOST, Confirmation, confirm_human_only};

/// Registers the `notion` settings, creates the sync state with an API that refuses every request
/// until a client is installed, and arranges for the notes bridge and the docs home probe to be
/// installed the first time `notion.enabled` is true. Installs the palette gate ([`init_palette`]).
pub fn init(cx: &mut App) {
    NotionSettings::register(cx);
    sync::NotionSync::init(cx, Arc::new(sync::UnconfiguredNotion));
    bridge::init_bridge(cx);
    init_palette(cx);
    settings_rows::register(cx);
}

/// Installs the builder of the client that talks to Notion over the application's HTTP client, so
/// the proxy rules apply. Call once the HTTP client is set. A client is built only when a command
/// has read a token; until this runs `notion: set token` cannot check one and says so. While the
/// sync is on, it also learns whether a token exists.
pub fn init_client(cx: &mut App) {
    install_client_factory(
        client::http_factory(cx.http_client(), cx.background_executor().clone()),
        cx,
    );
    token::prime_token(cx);
}

#[cfg(test)]
mod actions_tests;
#[cfg(test)]
mod client_tests;
#[cfg(test)]
mod diff_view_tests;
#[cfg(test)]
mod docs_home_tests;
#[cfg(test)]
mod new_page_tests;
#[cfg(test)]
mod pull_tests;
#[cfg(test)]
mod push_tests;
#[cfg(test)]
mod repull_tests;
#[cfg(test)]
mod settings_rows_tests;
#[cfg(test)]
mod sync_tests;
#[cfg(test)]
mod token_tests;
#[cfg(test)]
mod visibility_tests;

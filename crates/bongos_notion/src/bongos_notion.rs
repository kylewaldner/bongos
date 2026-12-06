//! The app side of the bongos Notion sync: the `notion` settings, the `notion` actions and
//! `project: set docs home`, hidden from the command palette while `notion.enabled` is false.
//! While it is false each handler only says that the sync is off and nothing here reaches the
//! network. The sync state ([`sync::NotionSync`]) holds the API, whether a token exists and the
//! documents with a command in flight; its gate is open only inside a command.

mod actions;
mod client;
pub mod docs_home;
mod settings;
pub mod sync;
mod token;

use std::sync::Arc;

use ::settings::Settings as _;
use gpui::App;

pub use actions::{NotionToast, action_types, init_palette, notion, project_actions, register};
pub use client::{
    ENDPOINT, HttpNotion, Limiter, MAX_RESPONSE_BYTES, NOTION_VERSION, OVERRIDE_ENV,
    REQUEST_SPACING, TIMEOUT, resolve_endpoint,
};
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

/// Installs the builder of the client that talks to Notion over the application's HTTP client, so
/// the proxy rules apply. Call once the HTTP client is set. A client is built only when a command
/// has read a token; until this runs `notion: set token` cannot check one and says so.
pub fn init_client(cx: &mut App) {
    install_client_factory(
        client::http_factory(cx.http_client(), cx.background_executor().clone()),
        cx,
    );
}

#[cfg(test)]
mod actions_tests;
#[cfg(test)]
mod client_tests;
#[cfg(test)]
mod docs_home_tests;
#[cfg(test)]
mod sync_tests;
#[cfg(test)]
mod token_tests;

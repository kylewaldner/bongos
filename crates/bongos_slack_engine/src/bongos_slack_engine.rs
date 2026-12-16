//! The engine side of the bongos Slack integration, with no window or view code: the `slack`
//! settings (`settings`), the HTTP client of the Slack Web API (`client`), the connection and its
//! secret store (`connection`), the allowed lists (`allowed_list`), the service every request goes
//! through (`service`), the conversation data the readers share (`read_data`, `message_link`) and
//! the workflow steps `slack-read` and `slack-post` (`workflow_node`).

pub mod allowed_list;
pub mod client;
pub mod connection;
pub mod message_link;
pub mod read_data;
pub mod service;
pub mod settings;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod workflow_node;

use std::path::PathBuf;

use ::settings::Settings as _;
use gpui::{App, Entity};

pub use service::{SlackError, SlackService, SlackState};
pub use settings::SlackSettings;

/// Registers the `slack` settings, reads the connection state from `connection.toml` (the
/// credential store is not touched), installs the Slack client over the application's HTTP
/// client and the Slack service, and registers the workflow steps `slack-read` and `slack-post`.
/// Nothing here sends a request. The window's `init` calls this once the HTTP client is set.
pub fn init_engine(cx: &mut App) {
    let service = init_service(connection::default_dir(), cx);
    workflow_node::register(&service, None, cx);
}

/// The Slack of an engine host (a process with no window): the `slack` settings, the connection
/// from `connection.toml`, the client over the process's HTTP client, a service of its own and
/// the workflow steps `slack-read` and `slack-post`, which read `connection.toml` and the user
/// settings file again before every try (the window may disconnect or turn Slack off meanwhile).
/// No status item and no actions. Nothing here sends a request. Call once the user settings are
/// loaded and the HTTP client is set.
pub fn init_engine_host(cx: &mut App) {
    init_engine_host_in(
        connection::default_dir(),
        paths::settings_file().clone(),
        cx,
    );
}

/// [`init_engine_host`] with the Slack directory `dir` and the user settings file
/// `settings_file`.
pub fn init_engine_host_in(dir: PathBuf, settings_file: PathBuf, cx: &mut App) {
    let service = init_service(dir, cx);
    workflow_node::register(&service, Some(settings_file), cx);
}

fn init_service(dir: PathBuf, cx: &mut App) -> Entity<SlackService> {
    SlackSettings::register(cx);
    connection::install(dir, cx);
    client::init_client(cx);
    SlackService::init(cx)
}

#[cfg(test)]
mod client_tests;
#[cfg(test)]
mod connection_tests;
#[cfg(test)]
mod service_tests;
#[cfg(test)]
mod workflow_node_tests;

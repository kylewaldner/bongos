//! The app side of the bongos Slack integration: the `slack` settings and the `slack` actions,
//! hidden from the command palette while `slack.enabled` is false, the HTTP
//! client of the Slack Web API (`client`), the connection (`connection`, `token_prompt`):
//! `slack: connect` and `slack: disconnect`, the token in the secret store and the files beside
//! it (`allowed`, with `slack: allow channel` and `slack: disallow channel`), the service every
//! request goes through (`service`), the status bar item with `slack: status` (`status_item`),
//! the read commands (`read_commands`), `slack: post` and `slack: reply` (`post`), the workflow
//! steps `slack-read` and `slack-post` (`workflow_node`), and the chat agents' `bongos --slack`
//! bridge with its pending posts and `slack: review pending posts` (`bridge_handler`).

mod actions;
pub mod allowed;
pub mod allowed_list;
pub mod bridge_handler;
pub mod client;
pub mod connection;
pub mod dump;
pub mod message_link;
pub mod post;
pub mod read_buffer;
mod read_commands;
pub mod read_data;
pub mod read_view;
pub mod service;
mod settings;
pub mod status_item;
pub mod token_prompt;
pub mod workflow_node;

use std::path::PathBuf;

use ::settings::Settings as _;
use gpui::App;
use workspace::Workspace;

pub use actions::{action_types, init_palette, register, slack};
pub use bongos_slack_model as model;
pub use service::{SlackError, SlackService, SlackState};
pub use settings::SlackSettings;
pub use status_item::SlackStatusItem;

/// Registers the `slack` settings, reads the connection state from `connection.toml` (the
/// credential store is not touched), installs the Slack client over the application's HTTP
/// client, the Slack service and the disconnect hook that deletes the state dump, registers the workflow steps `slack-read` and `slack-post`, and
/// registers the action handlers on every workspace. Nothing here sends a request. Call once the
/// HTTP client is set and before [`init_palette`].
pub fn init(cx: &mut App) {
    let service = init_service(connection::default_dir(), cx);
    connection::install_disconnect_hook(dump::remove_dump, cx);
    workflow_node::register(&service, None, cx);
    cx.observe_new(|workspace: &mut Workspace, _, _| register(workspace))
        .detach();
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

fn init_service(dir: PathBuf, cx: &mut App) -> gpui::Entity<SlackService> {
    SlackSettings::register(cx);
    connection::install(dir, cx);
    client::init_client(cx);
    SlackService::init(cx)
}

#[cfg(test)]
mod actions_tests;
#[cfg(test)]
mod allowed_tests;
#[cfg(test)]
mod bridge_handler_tests;
#[cfg(test)]
mod client_tests;
#[cfg(test)]
mod connection_tests;
#[cfg(test)]
mod dump_tests;
#[cfg(test)]
mod post_tests;
#[cfg(test)]
mod read_buffer_tests;
#[cfg(test)]
mod read_view_tests;
#[cfg(test)]
mod service_tests;
#[cfg(test)]
mod workflow_node_tests;

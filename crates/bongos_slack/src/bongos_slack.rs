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
pub mod bridge_handler;
pub mod dump;
pub mod post;
pub mod read_buffer;
mod read_commands;
pub mod read_view;
pub mod status_item;
pub mod token_prompt;

use gpui::App;
use workspace::Workspace;

pub use actions::{action_types, init_palette, register, slack};
pub use bongos_slack_engine::{
    SlackError, SlackService, SlackSettings, SlackState, allowed_list, client, connection,
    init_engine, init_engine_host, init_engine_host_in, message_link, read_data, service,
    settings, workflow_node,
};
pub use bongos_slack_model as model;
pub use status_item::SlackStatusItem;

/// Runs the engine's [`init_engine`] (the `slack` settings, the connection from
/// `connection.toml`, the client, the service and the workflow steps `slack-read` and
/// `slack-post`), installs the disconnect hook that deletes the state dump and registers the
/// action handlers on every workspace. Nothing here sends a request. Call once the HTTP client
/// is set and before [`init_palette`].
pub fn init(cx: &mut App) {
    init_engine(cx);
    connection::install_disconnect_hook(dump::remove_dump, cx);
    cx.observe_new(|workspace: &mut Workspace, _, _| register(workspace))
        .detach();
}

#[cfg(test)]
mod actions_tests;
#[cfg(test)]
mod allowed_tests;
#[cfg(test)]
mod bridge_handler_tests;
#[cfg(test)]
mod dump_tests;
#[cfg(test)]
mod post_tests;
#[cfg(test)]
mod read_buffer_tests;
#[cfg(test)]
mod read_view_tests;
#[cfg(test)]
mod service_status_tests;

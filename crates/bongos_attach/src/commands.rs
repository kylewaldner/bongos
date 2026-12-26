//! The `attach:` commands: `attach: detach agents`, `attach: show log` and `attach: show setup`.
//! They are registered in every app, attach or not, and have no key bindings. In an app that was
//! not started with attach each one only says so.

use std::borrow::Cow;

use gpui::{App, Context, Entity, actions};
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

use bongos_mcp_ui::log_view::{ATTACH_LOG_TITLE, open_log_view};

use crate::server::AttachServer;

pub use bongos_mcp_ui::log_view::attach::ShowLog;

actions!(
    attach,
    [
        /// Stops the attach server, closes every agent connection and revokes the token.
        DetachAgents,
        /// Shows how to register the attach bridge with an agent.
        ShowSetup
    ]
);

/// What each command says when this app is not attachable.
pub const NOT_ATTACHABLE_MESSAGE: &str =
    "this bongos is not attachable; start it with `bongos --agent-attach`";

const SETUP_TITLE: &str = "Attach Setup";

struct AttachToast;

/// The attach server, or the message that the app is not attachable.
fn attach_server(cx: &App) -> Result<Entity<AttachServer>, &'static str> {
    AttachServer::global(cx).ok_or(NOT_ATTACHABLE_MESSAGE)
}

/// The text of `attach: show setup`, or the not-attachable message.
pub fn setup_report(cx: &App) -> Result<String, &'static str> {
    attach_server(cx).map(|_| bongos_attach_model::setup_text())
}

/// Detaches the agents: the server stops for good until the app is restarted.
pub fn detach_agents(cx: &mut App) -> Result<(), &'static str> {
    let server = attach_server(cx)?;
    server.update(cx, |server, cx| server.detach(cx));
    Ok(())
}

/// The message of the last toast of the attach commands, for tests.
#[cfg(test)]
pub(crate) struct LastToast(pub String);

#[cfg(test)]
impl gpui::Global for LastToast {}

fn say(workspace: &mut Workspace, message: &str, cx: &mut Context<Workspace>) {
    #[cfg(test)]
    cx.set_global(LastToast(message.to_string()));
    workspace.show_toast(
        Toast::new(NotificationId::unique::<AttachToast>(), message.to_string()),
        cx,
    );
}

/// Registers the `attach:` commands on `workspace`.
pub fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &DetachAgents, _window, cx| {
        if let Err(message) = detach_agents(cx) {
            say(workspace, message, cx);
        }
    });
    workspace.register_action(|workspace, _: &ShowLog, window, cx| {
        let Some(server) = AttachServer::global(cx) else {
            say(workspace, NOT_ATTACHABLE_MESSAGE, cx);
            return;
        };
        let (log, events) =
            server.read_with(cx, |server, _| (server.log().clone(), server.log_events()));
        open_log_view(workspace, ATTACH_LOG_TITLE, &log, &events, window, cx);
    });
    workspace.register_action(
        |workspace, _: &ShowSetup, _window, cx| match setup_report(cx) {
            Ok(text) => cx.emit(workspace::Event::OpenBundledFile {
                text: Cow::Owned(text),
                title: SETUP_TITLE,
                language: "Plain Text",
            }),
            Err(message) => say(workspace, message, cx),
        },
    );
}

/// Registers the `attach:` commands on every workspace, present and future, whether or not the app
/// was started with attach.
pub fn register_everywhere(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| register(workspace))
        .detach();
}

#[cfg(test)]
#[path = "commands_tests.rs"]
mod tests;

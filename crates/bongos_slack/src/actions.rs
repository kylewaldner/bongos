//! The `slack` actions, hidden from the command palette while `slack.enabled` is false and shown
//! while it is true. They are unbound in every keymap. `slack: connect` and `slack: disconnect`
//! have handlers (see `token_prompt`), as does `slack: status` (see `status_item`), the three
//! read commands (see `read_commands`), `slack: post` and `slack: reply` (see `post`) and
//! `slack: allow channel` and `slack: disallow channel` (see `allowed`); while `slack.enabled` is
//! false they only say Slack is off. `slack: review pending posts` is `bridge_handler`'s and `slack: dump state` is `dump`'s
//! and exists in dev builds only (it is neither registered nor shown otherwise).

use std::any::TypeId;

use command_palette_hooks::{FeatureGate, register_gated_action};
use gpui::{App, Context, Window};
use settings::Settings as _;
use workspace::Workspace;

use crate::SlackSettings;
use crate::allowed;
use crate::bridge_handler;
use crate::dump;
use crate::post;
use crate::read_commands;
use crate::status_item;
use crate::token_prompt::{self, show_toast};

/// Actions in the `slack` namespace.
pub mod slack {
    use gpui::actions;

    actions!(
        slack,
        [
            /// Asks for a Slack token, checks it and stores it.
            Connect,
            /// Removes the stored Slack token.
            Disconnect,
            /// Shows whether Slack is connected, as whom and with which scopes.
            Status,
            /// Reads the latest messages of a channel.
            ReadChannel,
            /// Reads a thread.
            ReadThread,
            /// Loads the messages before the oldest one shown.
            LoadOlderMessages,
            /// Posts a message to a channel, after confirming it.
            Post,
            /// Replies in a thread, after confirming it.
            Reply,
            /// Lets runs and chat agents post to a channel without asking.
            AllowChannel,
            /// Makes runs and chat agents ask again before posting to a channel.
            DisallowChannel,
            /// Shows the posts waiting for an answer.
            ReviewPendingPosts,
            /// Writes what Slack shows to a file in the logs directory.
            DumpState,
        ]
    );
}

/// Every `slack` action, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    vec![
        TypeId::of::<slack::Connect>(),
        TypeId::of::<slack::Disconnect>(),
        TypeId::of::<slack::Status>(),
        TypeId::of::<slack::ReadChannel>(),
        TypeId::of::<slack::ReadThread>(),
        TypeId::of::<slack::LoadOlderMessages>(),
        TypeId::of::<slack::Post>(),
        TypeId::of::<slack::Reply>(),
        TypeId::of::<slack::AllowChannel>(),
        TypeId::of::<slack::DisallowChannel>(),
        TypeId::of::<slack::ReviewPendingPosts>(),
        TypeId::of::<slack::DumpState>(),
    ]
}

/// The palette gate of the `slack` actions: shown while `slack.enabled` is true, hidden while it
/// is false, and `slack: dump state` hidden outside dev builds.
fn palette_gate() -> FeatureGate {
    FeatureGate::new("slack", action_types(), slack_enabled)
        .hide_when(vec![TypeId::of::<slack::DumpState>()], |_| {
            !dump::available()
        })
}

/// Hides the `slack` actions from the command palette while `slack.enabled` is false and shows
/// them while it is true. [`crate::init`] calls it; calling it again does nothing.
pub fn init_palette(cx: &mut App) {
    palette_gate().install(cx);
}

fn slack_enabled(cx: &App) -> bool {
    SlackSettings::get_global(cx).enabled
}

/// The toast a command shows while `slack.enabled` is false.
pub(crate) const OFF_MESSAGE: &str = "Slack is off (slack.enabled)";

fn show_off_toast(workspace: &mut Workspace, _: &mut Window, cx: &mut Context<Workspace>) {
    show_toast(workspace, OFF_MESSAGE.to_string(), cx);
}

/// Registers the handler of `$action` that runs `$handler` while `slack.enabled` is true and
/// shows the off toast while it is false.
macro_rules! register_direct {
    ($workspace:expr, $action:ty, $handler:path) => {
        register_gated_action::<$action>(
            $workspace,
            slack_enabled,
            show_off_toast,
            |workspace, _, window, cx| $handler(workspace, window, cx),
        )
    };
}

/// Registers the handlers of the `slack` actions on `workspace`.
pub fn register(workspace: &mut Workspace) {
    register_direct!(workspace, slack::Connect, token_prompt::connect);
    register_direct!(workspace, slack::Disconnect, token_prompt::disconnect);
    register_direct!(workspace, slack::Status, status_item::show_status);
    register_direct!(workspace, slack::ReadChannel, read_commands::read_channel);
    register_direct!(
        workspace,
        slack::LoadOlderMessages,
        read_commands::load_older
    );
    register_direct!(
        workspace,
        slack::ReadThread,
        read_commands::read_thread_command
    );
    register_direct!(workspace, slack::Post, post::post);
    register_direct!(workspace, slack::Reply, post::reply);
    register_direct!(workspace, slack::AllowChannel, allowed::allow_channel);
    register_direct!(workspace, slack::DisallowChannel, allowed::disallow_channel);
    register_direct!(
        workspace,
        slack::ReviewPendingPosts,
        bridge_handler::review_pending_posts
    );
    if dump::available() {
        register_direct!(workspace, slack::DumpState, dump::dump_state);
    }
}

//! `slack: connect` and `slack: disconnect` in a window: the three-way choice, the masked
//! [`TokenModal`], the replace confirmation and the toasts.
//!
//! The token is typed only into [`TokenModal`], the shared masked view (not a prompt of the
//! minibuffer, so it has no history), which blocks copy, cut and kill while the token is in it,
//! so neither the clipboard nor the kill ring can receive it.

use std::rc::Rc;

use bongos_integration_core::Secret;
use bongos_integration_gpui::{ReadErrorMode, SlotSpec};
use bongos_integration_ui::{ModalSpec, Submit};
use bongos_slack_engine::connection::SlackSpec;
use bongos_slack_model::scopes::admin_request_text;
use bongos_slack_model::token::SlackKey;
use chrono::Utc;
use editor::{Editor, MultiBuffer};
use gpui::{App, AppContext as _, ClipboardItem, Context, Entity, WeakEntity, Window};
use language::Capability;
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

use crate::actions::slack;
use crate::connection::{self, ConnectError};
use crate::service::NOT_CONNECTED_MESSAGE;

/// The host name of the Slack prompts in the minibuffer.
const HOST: &str = "slack";

/// The texts of the Slack token modal. The token is stored where [`SlackSpec`] says, by
/// [`connection::connect`].
pub struct SlackPrompt;

impl SlotSpec for SlackPrompt {
    type Kind = SlackKey;
    type Client = <SlackSpec as SlotSpec>::Client;

    const NAME: &'static str = SlackSpec::NAME;
    const CREDENTIAL_URL: &'static str = SlackSpec::CREDENTIAL_URL;
    const CREDENTIAL_USER: &'static str = SlackSpec::CREDENTIAL_USER;
    const ENV_VAR: Option<&'static str> = SlackSpec::ENV_VAR;
    const READ_ERRORS: ReadErrorMode = SlackSpec::READ_ERRORS;
    const NOT_TEXT: &'static str = SlackSpec::NOT_TEXT;

    // `parse` keeps the default: any non-blank text reaches `connection::connect`, which refuses
    // a token of the wrong kind with its own message.
}

impl ModalSpec for SlackPrompt {
    const TITLE: &'static str = "Slack token";
    const PLACEHOLDER: &'static str = "";
    const HINT: &'static str = "Checked with Slack, then stored in the secret store";
    const KEY_CONTEXT: &'static str = "SlackTokenPrompt";
    const NOT_SAVED_PREFIX: &'static str = "Slack token not saved";
    const COULD_NOT_SAVE_PREFIX: &'static str = "Could not save the Slack token";
    const NOT_AVAILABLE: &'static str =
        "The Slack client is not available, so the token was not checked or saved";

    fn saved(detail: &str) -> String {
        format!("Connected to Slack: {detail}")
    }
}

/// The masked one-line modal the token is typed into.
pub type TokenModal = bongos_integration_ui::TokenModal<SlackPrompt>;

/// A toast of the Slack commands.
pub struct SlackToast;

pub(crate) fn show_toast(workspace: &mut Workspace, message: String, cx: &mut Context<Workspace>) {
    workspace.show_toast(
        Toast::new(NotificationId::unique::<SlackToast>(), message),
        cx,
    );
}

/// The question that follows the not-connected toast.
pub(crate) const OFFER_CONNECT: &str = "Connect Slack now?";

/// Says Slack is not connected and offers `slack: connect`: yes runs it.
pub(crate) fn offer_connect(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    show_toast(workspace, NOT_CONNECTED_MESSAGE.to_string(), cx);
    bongos_minibuffer::yes_or_no(
        workspace,
        HOST,
        OFFER_CONNECT,
        false,
        |yes, window, cx| {
            if yes {
                window.dispatch_action(Box::new(slack::Connect), cx);
            }
        },
        window,
        cx,
    );
}

/// Shows `message`, offering `slack: connect` when it says Slack is not connected.
pub(crate) fn show_error(
    workspace: &mut Workspace,
    message: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if message == NOT_CONNECTED_MESSAGE {
        offer_connect(workspace, window, cx);
    } else {
        show_toast(workspace, message, cx);
    }
}

fn toast(workspace: &WeakEntity<Workspace>, message: String, cx: &mut App) {
    workspace
        .update(cx, |workspace, cx| show_toast(workspace, message, cx))
        .ok();
}

/// `slack: connect`: asks to replace a connection first, then offers the three-way choice.
pub(crate) fn connect(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if connection::is_busy(cx) {
        show_toast(workspace, ConnectError::AlreadyRunning.to_string(), cx);
        return;
    }
    let Some(current) = connection::current(cx) else {
        choose(workspace, window, cx);
        return;
    };
    let weak = cx.entity().downgrade();
    bongos_minibuffer::yes_or_no(
        workspace,
        HOST,
        format!("Replace the connection to {}?", current.workspace),
        false,
        move |yes, window, cx| {
            if yes {
                weak.update(cx, |workspace, cx| choose(workspace, window, cx))
                    .ok();
            }
        },
        window,
        cx,
    );
}

/// The three-way choice: paste a token, how to make the app, the admin request.
fn choose(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let weak = cx.entity().downgrade();
    let prompt = bongos_minibuffer::ReadKey::new(HOST, "Connect Slack:")
        .key('p', "paste a token")
        .key('h', "how to make the Slack app")
        .key('a', "my workspace needs an admin to approve apps")
        .on_answer(move |key, window, cx| {
            weak.update(cx, |workspace, cx| match key {
                'p' => open_token_prompt(workspace, window, cx),
                'h' => open_text_buffer(
                    "How to make the Slack app".to_string(),
                    connection::how_to_make_the_app(),
                    workspace,
                    window,
                    cx,
                ),
                'a' => copy_admin_text(workspace, cx),
                _ => {}
            })
            .ok();
        });
    bongos_minibuffer::read_key(workspace, prompt, window, cx);
}

fn copy_admin_text(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    cx.write_to_clipboard(ClipboardItem::new_string(admin_request_text()));
    show_toast(
        workspace,
        "Copied the request for a Slack admin to the clipboard".to_string(),
        cx,
    );
}

fn open_token_prompt(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let weak = cx.entity().downgrade();
    let submit: Submit<SlackPrompt> =
        Rc::new(move |token, _, cx| check_and_store(weak.clone(), token, cx));
    workspace.toggle_modal(window, cx, |window, cx| TokenModal::new(submit, window, cx));
}

/// Opens `text` in a read-only buffer titled `title`; nothing is written to disk.
pub(crate) fn open_text_buffer(
    title: String,
    text: String,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let project = workspace.project().clone();
    let buffer = project.update(cx, |project, cx| project.create_buffer(None, false, cx));
    cx.spawn_in(window, async move |workspace, cx| {
        let Ok(buffer) = buffer.await else {
            workspace
                .update(cx, |workspace, cx| {
                    show_toast(workspace, "Could not open the buffer".to_string(), cx)
                })
                .ok();
            return;
        };
        buffer.update(cx, |buffer, cx| {
            buffer.set_text(text, cx);
            buffer.set_capability(Capability::ReadOnly, cx);
        });
        workspace
            .update_in(cx, |workspace, window, cx| {
                add_read_only_editor(workspace, buffer, title, window, cx);
            })
            .ok();
    })
    .detach();
}

/// Shows `buffer` in a read-only editor titled `title` in the active pane.
pub(crate) fn add_read_only_editor(
    workspace: &mut Workspace,
    buffer: Entity<language::Buffer>,
    title: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Entity<Editor> {
    let project = workspace.project().clone();
    let multi_buffer = cx.new(|cx| MultiBuffer::singleton(buffer, cx).with_title(title));
    let editor = cx.new(|cx| {
        let mut editor = Editor::for_multibuffer(multi_buffer, Some(project), window, cx);
        editor.set_read_only(true);
        editor
    });
    workspace.add_item_to_active_pane(Box::new(editor.clone()), None, true, window, cx);
    editor
}

/// Checks and stores the token typed in the prompt, then says how it went. When the workspace
/// has not approved the app, offers to copy the admin request text.
fn check_and_store(workspace: WeakEntity<Workspace>, token: Secret<SlackKey>, cx: &mut App) {
    let task = connection::connect(token.expose(), Utc::now(), cx);
    drop(token);
    cx.spawn(async move |cx| {
        let result = task.await;
        workspace
            .update_in(cx, |workspace, window, cx| match result {
                Ok(connection) => show_toast(
                    workspace,
                    SlackPrompt::saved(&format!("{} as {}", connection.workspace, connection.user)),
                    cx,
                ),
                Err(ConnectError::NeedsAdmin) => {
                    let weak = cx.entity().downgrade();
                    bongos_minibuffer::yes_or_no(
                        workspace,
                        HOST,
                        format!(
                            "{}. Copy the request for an admin?",
                            ConnectError::NeedsAdmin
                        ),
                        true,
                        move |yes, _, cx| {
                            if yes {
                                weak.update(cx, |workspace, cx| copy_admin_text(workspace, cx))
                                    .ok();
                            }
                        },
                        window,
                        cx,
                    );
                }
                Err(error) => show_toast(workspace, error.to_string(), cx),
            })
            .ok();
    })
    .detach();
}

/// `slack: disconnect`.
pub(crate) fn disconnect(_: &mut Workspace, _: &mut Window, cx: &mut Context<Workspace>) {
    let task = connection::disconnect(cx);
    cx.spawn(async move |workspace, cx| {
        let message = match task.await {
            Ok(()) => "Disconnected from Slack".to_string(),
            Err(error) => error.to_string(),
        };
        cx.update(|cx| toast(&workspace, message, cx));
    })
    .detach();
}

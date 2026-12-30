//! The one token flow every integration shares: a masked one-line modal and the check-then-store
//! step behind it.
//!
//! [`TokenModal`] masks what is typed, blocks copy, cut and the Emacs kill commands while it is
//! open, and hands the non-empty text to a callback on confirm. [`check_and_store`] runs the
//! integration's own check and writes the token to the credential store through the integration's
//! [`CredentialSlot`] only after the check was accepted, then returns a [`StoreOutcome`] (saved or not, and the text to toast). A
//! rejected check stores nothing; every text built from an error passes through the token's
//! redactor.

use std::future::Future;
use std::marker::PhantomData;
use std::rc::Rc;

use bongos_integration_core::Secret;
use bongos_integration_gpui::{CredentialSlot, SlotSpec};
use credentials_provider::CredentialsProvider;
use editor::Editor;
use editor::actions::{Copy, CopyAndTrim, Cut, CutToEndOfLine, KillRingCut};
use gpui::{
    App, AppContext as _, AsyncApp, Context, DismissEvent, Entity, EventEmitter, FocusHandle,
    Focusable, IntoElement, Render, Styled, WeakEntity, Window,
};
use ui::{
    ActiveTheme as _, DynamicSpacing, Headline, HeadlineSize, Icon, IconName, IconSize,
    InteractiveElement as _, Label, LabelCommon as _, LabelSize, ParentElement as _,
    StyledExt as _, StyledTypography as _, div, h_flex, v_flex,
};
use workspace::notifications::NotificationId;
use workspace::{ModalView, Toast, Workspace};

/// The texts of one integration's token modal and toasts.
pub trait ModalSpec: SlotSpec {
    /// The modal's headline ("Linear API key").
    const TITLE: &'static str;
    /// What the empty input shows.
    const PLACEHOLDER: &'static str;
    /// The line under the input ("Checked with Linear, then stored in the credential store").
    const HINT: &'static str;
    /// The key context of the modal.
    const KEY_CONTEXT: &'static str;
    /// Starts the toast of a check that failed or was rejected; the error follows after ": ".
    const NOT_SAVED_PREFIX: &'static str;
    /// Starts the toast of a store that failed after an accepted check; the error follows after
    /// ": ".
    const COULD_NOT_SAVE_PREFIX: &'static str;
    /// The toast when the integration cannot check a token at all.
    const NOT_AVAILABLE: &'static str;

    /// The toast of a saved token; `detail` is what the check returned (an organization name).
    fn saved(detail: &str) -> String;
}

/// What [`check_and_store`] did: whether the token is now in the store, and the text to toast
/// (redacted of the token).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreOutcome {
    /// True only when the check was accepted and the write succeeded; a caller adopts the token
    /// (builds its client) only then.
    pub saved: bool,
    /// The text to toast.
    pub message: String,
}

/// Runs `check`, and only when it returns `Ok(detail)` writes `secret` to the store. Returns a
/// [`StoreOutcome`] whose message is [`ModalSpec::saved`], or the not-saved or could-not-save text,
/// all redacted of the token. The write starts strictly after the check completed, so a rejected
/// check, or a crash before the check ends, stores nothing. The caller's own gate refuses a
/// second submit (the check may return `Err`).
pub async fn check_and_store<P: ModalSpec>(
    secret: &Secret<P::Kind>,
    check: impl Future<Output = Result<String, String>>,
    provider: &dyn CredentialsProvider,
    cx: &AsyncApp,
) -> StoreOutcome {
    let redactor = secret.redactor();
    let (saved, message) = match check.await {
        Ok(detail) => match CredentialSlot::<P>::store(provider, secret, cx).await {
            Ok(()) => {
                log::info!("stored the {} token", P::NAME);
                (true, P::saved(&detail))
            }
            Err(error) => (false, format!("{}: {error}", P::COULD_NOT_SAVE_PREFIX)),
        },
        Err(error) => (false, format!("{}: {error}", P::NOT_SAVED_PREFIX)),
    };
    StoreOutcome {
        saved,
        message: redactor.redact_str(&message).into_owned(),
    }
}

/// Marks the toast notification of the integration `P`.
pub struct ModalToast<P>(PhantomData<fn() -> P>);

/// Shows `message` as the integration's toast, replacing its earlier one.
pub fn show_toast<P: 'static>(
    workspace: &mut Workspace,
    message: String,
    cx: &mut Context<Workspace>,
) {
    workspace.show_toast(
        Toast::new(NotificationId::unique::<ModalToast<P>>(), message),
        cx,
    );
}

/// Toasts `message` in `workspace`, if it is still alive.
pub fn toast_in<P: 'static>(workspace: &WeakEntity<Workspace>, message: String, cx: &mut App) {
    workspace
        .update(cx, |workspace, cx| show_toast::<P>(workspace, message, cx))
        .ok();
}

/// What a confirmed modal calls with the typed token.
pub type Submit<P> = Rc<dyn Fn(Secret<<P as SlotSpec>::Kind>, &mut Window, &mut App)>;

/// The masked one-line modal. Its own view: no history, and not a picker or a prompt.
pub struct TokenModal<P: ModalSpec> {
    editor: Entity<Editor>,
    submit: Submit<P>,
}

impl<P: ModalSpec> TokenModal<P> {
    pub fn new(submit: Submit<P>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_masked(true, cx);
            editor.set_placeholder_text(P::PLACEHOLDER, window, cx);
            editor
        });
        Self { editor, submit }
    }

    /// The input, for tests.
    pub fn editor(&self) -> &Entity<Editor> {
        &self.editor
    }

    fn cancel(&mut self, _: &menu::Cancel, window: &mut Window, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |editor, cx| editor.clear(window, cx));
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.editor.update(cx, |editor, cx| {
            let text = editor.text(cx);
            editor.clear(window, cx);
            text
        });
        cx.emit(DismissEvent);
        if let Some(token) = P::parse(&text) {
            (self.submit)(token, window, cx);
        }
    }
}

impl<P: ModalSpec> EventEmitter<DismissEvent> for TokenModal<P> {}
impl<P: ModalSpec> ModalView for TokenModal<P> {}

impl<P: ModalSpec> Focusable for TokenModal<P> {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl<P: ModalSpec> Render for TokenModal<P> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context(P::KEY_CONTEXT)
            // The editor masks what it shows, not what it copies: while the token is typed, the
            // copy, cut and Emacs kill commands do nothing, so neither the clipboard nor the kill
            // ring can receive it. Capture runs before the editor's own handlers.
            .capture_action(|_: &Copy, _, cx| cx.stop_propagation())
            .capture_action(|_: &CopyAndTrim, _, cx| cx.stop_propagation())
            .capture_action(|_: &Cut, _, cx| cx.stop_propagation())
            .capture_action(|_: &CutToEndOfLine, _, cx| cx.stop_propagation())
            .capture_action(|_: &KillRingCut, _, cx| cx.stop_propagation())
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .elevation_2(cx)
            .size_full()
            .child(
                h_flex()
                    .font_buffer(cx)
                    .px(DynamicSpacing::Base12.rems(cx))
                    .pt(DynamicSpacing::Base08.rems(cx))
                    .pb(DynamicSpacing::Base04.rems(cx))
                    .w_full()
                    .gap_1p5()
                    .child(Icon::new(IconName::LockOutlined).size(IconSize::XSmall))
                    .child(Headline::new(P::TITLE).size(HeadlineSize::XSmall)),
            )
            .child(
                div()
                    .font_buffer(cx)
                    .text_buffer(cx)
                    .py_2()
                    .px_3()
                    .bg(cx.theme().colors().editor_background)
                    .border_t_1()
                    .border_color(cx.theme().colors().border_variant)
                    .size_full()
                    .overflow_hidden()
                    .child(self.editor.clone())
                    .child(Label::new(P::HINT).size(LabelSize::Small)),
            )
    }
}

#[cfg(test)]
mod bongos_integration_ui_tests;

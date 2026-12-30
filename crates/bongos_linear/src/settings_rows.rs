//! The Linear token row of the settings editor, right after the `linear.enabled` row: whether a
//! token is set (never the token), and buttons that run `linear: set token` and
//! `linear: clear token` in the workspace window of the editor. The row writes nothing itself, so
//! neither the settings file nor the editor's staged changes are touched.

use std::rc::Rc;

use bongos_settings_editor::{ExtraRow, Placement, register_extra};
use gpui::{
    App, Context, IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription,
    Window,
};
use ui::{Button, Color, Label, LabelCommon as _, LabelSize, prelude::*};
use workspace::Workspace;

use crate::actions::linear;
use crate::sync::token_is_set;

/// The path of the setting this row follows.
const ENABLED_ROW: &str = "linear.enabled";
pub(crate) const ANCHOR: &str = "linear.token";

pub(crate) const TITLE: &str = "Linear Token";
pub(crate) const SET_TEXT: &str = "Set token";
pub(crate) const CLEAR_TEXT: &str = "Clear token";
pub(crate) const CLEAR_DESCRIPTION: &str = "Remove the stored token.";
pub(crate) const TOKEN_SET: &str = "Token: set";
pub(crate) const TOKEN_NOT_SET: &str = "Token: not set";

pub(crate) fn register(cx: &mut App) {
    register_extra(
        ExtraRow {
            anchor: ANCHOR,
            placement: Placement::AfterRow(ENABLED_ROW),
            label: TITLE.into(),
            render: Rc::new(|window, cx| {
                window
                    .use_keyed_state(ANCHOR, cx, |window, cx| TokenRow::new(window, cx))
                    .into_any_element()
            }),
        },
        cx,
    );
}

/// The row. The token actions finish after the click (the credential store is asynchronous) and
/// end by showing a toast, which redraws the workspace; the row redraws with it.
pub(crate) struct TokenRow {
    _workspace: Option<Subscription>,
}

impl TokenRow {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let workspace = Workspace::for_window(window, cx)
            .map(|workspace| cx.observe(&workspace, |_, _, cx| cx.notify()));
        Self {
            _workspace: workspace,
        }
    }

    fn status(cx: &App) -> &'static str {
        if token_is_set(cx) {
            TOKEN_SET
        } else {
            TOKEN_NOT_SET
        }
    }

    /// Every text the row shows, in order. The token is not among them.
    pub(crate) fn lines(&self, cx: &App) -> Vec<SharedString> {
        vec![
            TITLE.into(),
            Self::status(cx).into(),
            CLEAR_DESCRIPTION.into(),
            SET_TEXT.into(),
            CLEAR_TEXT.into(),
        ]
    }

    /// Runs `linear: set token` in this window.
    pub(crate) fn set_token(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.dispatch_action(Box::new(linear::SetToken), cx);
    }

    /// Runs `linear: clear token` in this window.
    pub(crate) fn clear_token(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.dispatch_action(Box::new(linear::ClearToken), cx);
    }
}

impl Render for TokenRow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lines = self.lines(cx);
        v_flex()
            .id(ANCHOR)
            .min_w_0()
            .gap_1p5()
            .child(Label::new(lines[0].clone()))
            .child(Label::new(lines[1].clone()).color(Color::Muted))
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("linear-set-token", lines[3].clone())
                            .label_size(LabelSize::Small)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.set_token(window, cx);
                            })),
                    )
                    .child(
                        Button::new("linear-clear-token", lines[4].clone())
                            .label_size(LabelSize::Small)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.clear_token(window, cx);
                            })),
                    ),
            )
            .child(
                Label::new(lines[2].clone())
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .into_any_element()
    }
}

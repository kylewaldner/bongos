//! The pending-key hint as a status bar item, for the `modal` minibuffer style, where the strip
//! draws nothing. It reads the hint of the window's strip and draws it: the keys in the muted
//! text color, the continuation dash in the placeholder color. It shows while a dialog is open
//! too, and the list of keys that can follow rises from it. In the `minibuffer` style it draws
//! nothing, because the strip shows the hint.

use gpui::{App, Entity, Subscription, Window};
use ui::prelude::*;
use workspace::{HideStatusItem, ItemHandle, MinibufferRouting, MinibufferStyle, StatusItemView};

use crate::strip::{Minibuffer, minibuffer_for_window};

/// The status bar item that shows the pending-key hint of the window's strip.
#[derive(Default)]
pub struct KeyHintItem {
    strip: Option<(Entity<Minibuffer>, Subscription)>,
}

impl KeyHintItem {
    pub fn new() -> Self {
        Self::default()
    }

    fn observe(&mut self, strip: Option<Entity<Minibuffer>>, cx: &mut Context<Self>) {
        let observed = self.strip.as_ref().map(|(strip, _)| strip);
        if observed == strip.as_ref() {
            return;
        }
        self.strip = strip.map(|strip| {
            let subscription = cx.observe(&strip, |_, _, cx| cx.notify());
            (strip, subscription)
        });
    }
}

impl StatusItemView for KeyHintItem {
    fn set_active_pane_item(
        &mut self,
        _: Option<&dyn ItemHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let strip = minibuffer_for_window(window.window_handle(), cx);
        self.observe(strip, cx);
    }

    fn is_shown(&self, cx: &App) -> bool {
        let modal = cx
            .try_global::<MinibufferRouting>()
            .is_some_and(|routing| routing.style() == MinibufferStyle::Modal);
        modal
            && self
                .strip
                .as_ref()
                .is_some_and(|(strip, _)| strip.read(cx).hint_text().is_some())
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        None
    }
}

impl Render for KeyHintItem {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let strip = minibuffer_for_window(window.window_handle(), cx);
        self.observe(strip.clone(), cx);
        let modal = cx
            .try_global::<MinibufferRouting>()
            .is_some_and(|routing| routing.style() == MinibufferStyle::Modal);
        let text = strip
            .as_ref()
            .filter(|_| modal)
            .and_then(|strip| strip.read(cx).hint_text());
        let (Some(strip), Some(text)) = (strip, text) else {
            return div().into_any_element();
        };
        // The text ends in the dash that says more keys can follow.
        let (keys, continuation) = match text.strip_suffix('-') {
            Some(keys) => (keys.to_string(), "-"),
            None => (text.to_string(), ""),
        };
        div()
            .id("key-hint")
            .relative()
            .debug_selector(|| "key-hint".to_string())
            .child(
                h_flex()
                    .child(Label::new(keys).color(Color::Muted).single_line())
                    .child(
                        Label::new(continuation)
                            .color(Color::Placeholder)
                            .single_line(),
                    ),
            )
            .children(strip.read(cx).hint_list(cx))
            .into_any_element()
    }
}

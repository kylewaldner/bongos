//! The mode line (design D11): "prompt 7/12 · pending · auto-submit on" (or "sent 14:02" for a
//! sent block). The center shows it as a status bar item while the active item is an editor with
//! the mode; the Chats panel's session header shows it through the pane provider.

use editor::Editor;
use gpui::{App, Context, Entity, IntoElement, Render, SharedString, Subscription, Window, div};
use ui::prelude::*;
use workspace::{ItemHandle, StatusItemView, StatusText, StatusTone};

use crate::attach;
use crate::mode::{PromptsMode, mode_of};

impl PromptsMode {
    /// The mode line text. Auto-submit is the effective value of the chat of the file (design
    /// D15), or the global value while no chat uses it.
    pub fn mode_line(&self, cx: &App) -> String {
        let total = self.index.block_count();
        let (number, state) = match &self.current {
            Some(block) => (
                block.index + 1,
                match block.marker.and_then(|marker| marker.sent) {
                    Some(sent) => format!("sent {}", sent.format("%H:%M")),
                    None => "pending".to_string(),
                },
            ),
            None => (1, "pending".to_string()),
        };
        let chat = self
            .buffer
            .read(cx)
            .file()
            .and_then(|file| file.as_local())
            .map(|file| file.abs_path(cx))
            .and_then(|path| attach::mode_line_chat(self.chat.as_deref(), &path, cx));
        let auto_submit = if attach::effective_auto_submit(chat.as_deref(), cx) {
            "on"
        } else {
            "off"
        };
        format!("prompt {number}/{total} · {state} · auto-submit {auto_submit}")
    }
}

/// The mode line of `editor`, or `None` when it does not have the mode.
pub fn mode_line(editor: &Editor, cx: &App) -> Option<SharedString> {
    let mode = mode_of(editor)?;
    let text = mode.borrow().mode_line(cx);
    Some(text.into())
}

/// The status bar item of the center: empty unless the active item is an editor with the mode.
#[derive(Default)]
pub struct PromptsModeLine {
    editor: Option<Entity<Editor>>,
    _observation: Option<Subscription>,
}

impl PromptsModeLine {
    pub fn new() -> Self {
        Self::default()
    }

    /// What the item shows, or `None` when it shows nothing.
    pub fn text(&self, cx: &App) -> Option<SharedString> {
        mode_line(self.editor.as_ref()?.read(cx), cx)
    }
}

/// The tone of the mode line: normal system text.
pub(crate) fn mode_line_tone() -> StatusTone {
    StatusTone::Muted
}

impl Render for PromptsModeLine {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(text) = self.text(cx) else {
            return div().hidden().into_any_element();
        };
        div()
            .child(StatusText::new(text, mode_line_tone()))
            .into_any_element()
    }
}

impl StatusItemView for PromptsModeLine {
    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn ItemHandle>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor = active_pane_item.and_then(|item| item.act_as::<Editor>(cx));
        // The editor notifies on every selection change and when the mode attaches or detaches.
        self._observation = self
            .editor
            .as_ref()
            .map(|editor| cx.observe(editor, |_, _, cx| cx.notify()));
        cx.notify();
    }

    fn is_shown(&self, cx: &App) -> bool {
        self.text(cx).is_some()
    }

    fn hide_setting(&self, _: &App) -> Option<workspace::HideStatusItem> {
        // The item appears only while `prompts.enabled` is true and a prompts file is active.
        None
    }
}

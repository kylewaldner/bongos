//! The mode indicator of the status bar: the major mode of the active item and its minor modes.

use bongos_buffers_core::live;
use gpui::{Context, IntoElement, Render, SharedString, Subscription, Window, div};
use settings::SettingsStore;
use ui::{Label, LabelSize, prelude::*};
use workspace::{ItemHandle, StatusItemView};

/// The status bar item that names the modes of the active item, such as `rust-mode (auto-save)`.
/// It shows nothing while `buffers.enabled` is false or no item is active.
pub struct ModeIndicator {
    item: Option<Box<dyn ItemHandle>>,
    _settings: Subscription,
}

impl ModeIndicator {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            item: None,
            _settings: cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
        }
    }

    /// What the indicator shows, or `None` when it shows nothing.
    pub fn text(&self, cx: &gpui::App) -> Option<SharedString> {
        if !live::enabled(cx) {
            return None;
        }
        let item = self.item.as_ref()?;
        let major = item.major_mode(cx);
        let minors: Vec<String> = item
            .minor_modes(cx)
            .iter()
            .map(|minor| minor.to_string())
            .collect();
        if minors.is_empty() {
            Some(major.to_string().into())
        } else {
            Some(format!("{major} ({})", minors.join(" ")).into())
        }
    }
}

impl Render for ModeIndicator {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(text) = self.text(cx) else {
            return div().hidden().into_any_element();
        };
        div()
            .child(Label::new(text).size(LabelSize::Small).color(Color::Muted))
            .into_any_element()
    }
}

impl StatusItemView for ModeIndicator {
    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn ItemHandle>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.item = active_pane_item.map(|item| item.boxed_clone());
        cx.notify();
    }

    fn hide_setting(&self, _: &gpui::App) -> Option<workspace::HideStatusItem> {
        // The indicator appears only while `buffers.enabled` is true.
        None
    }
}

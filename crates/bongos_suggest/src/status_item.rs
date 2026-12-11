//! The status bar item of diagram suggestions: the word "suggesting" while a request is in flight,
//! the fallback origin of the candidates, a pause, the call cap, a missing Claude login (or the note saying why
//! suggestions failed or stopped) and the session spend.
//! It never draws on the canvas, and shows nothing while suggestions are off or idle.

use bongos_diagram::suggest::{GlobalSuggestStatus, GlobalSuggester, suggest_status};
use bongos_suggest_model::types::{CandidateOrigin, SuggestStatus};
use gpui::{
    App, Context, IntoElement, ParentElement as _, Render, Styled as _, Subscription, Window, div,
};
use workspace::{ItemHandle, StatusItemView, StatusText, StatusTone};

/// The text of the item for `status`, or `None` when there is nothing to show. Parts are joined
/// by two spaces.
pub fn label(status: &SuggestStatus) -> Option<String> {
    let mut parts = Vec::new();
    if status.fetching {
        parts.push("suggesting".to_string());
    }
    match status.origin {
        Some(CandidateOrigin::References) => parts.push("sugg: refs".to_string()),
        Some(CandidateOrigin::ModelOnly) => parts.push("sugg: model".to_string()),
        Some(CandidateOrigin::CallHierarchy) | None => {}
    }
    if status.paused {
        parts.push("paused".to_string());
    }
    if status.call_cap > 0 && status.calls >= status.call_cap {
        parts.push("cap reached".to_string());
    }
    if status.login_missing {
        parts.push("no Claude login".to_string());
    } else if let Some(note) = status.note.as_deref().filter(|note| !note.is_empty()) {
        // Why suggestions failed or stopped; a missing login says it more briefly above.
        parts.push(note.to_string());
    }
    if status.calls > 0 || status.spend_usd > 0.0 {
        parts.push(format!("${:.2}", status.spend_usd));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("  "))
    }
}

/// The status bar item. One per workspace; every one shows the same status.
pub struct SuggestStatusItem {
    _subscription: Subscription,
}

impl SuggestStatusItem {
    pub fn new(cx: &mut Context<Self>) -> Self {
        cx.default_global::<GlobalSuggestStatus>();
        Self {
            _subscription: cx.observe_global::<GlobalSuggestStatus>(|_, cx| cx.notify()),
        }
    }

    /// What the item shows, or `None` while suggestions are off or there is nothing to say.
    pub fn text(&self, cx: &App) -> Option<String> {
        if !cx.has_global::<GlobalSuggester>() {
            return None;
        }
        label(&suggest_status(cx))
    }
}

impl Render for SuggestStatusItem {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(text) = self.text(cx) else {
            return div().hidden().into_any_element();
        };
        div()
            .child(StatusText::new(text, StatusTone::Muted))
            .into_any_element()
    }
}

impl StatusItemView for SuggestStatusItem {
    fn set_active_pane_item(
        &mut self,
        _active_pane_item: Option<&dyn ItemHandle>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }

    fn is_shown(&self, cx: &App) -> bool {
        self.text(cx).is_some()
    }

    fn hide_setting(&self, _: &App) -> Option<workspace::HideStatusItem> {
        None
    }
}

#[cfg(test)]
#[path = "status_item_tests.rs"]
mod tests;

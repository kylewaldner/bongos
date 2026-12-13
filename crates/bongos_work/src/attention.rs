//! The "need you" pill of the status bar's attention group: how many tasks the sources say need
//! the owner. It draws nothing at zero, while `work.enabled` is false or without a work store;
//! it has no hover and no click, and the status bar draws no divider for the group while it is
//! hidden.

use gpui::{
    App, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    Subscription, Window, div,
};
use ui::{Badge, prelude::*};
use workspace::{HideStatusItem, ItemHandle, StatusItemView};

use crate::{WorkStore, WorkStoreEvent};

/// The status bar item. One per workspace; every one shows the same global count.
pub struct NeedsYouPill {
    _subscriptions: Vec<Subscription>,
}

impl NeedsYouPill {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut subscriptions = Vec::new();
        if let Some(store) = WorkStore::global(cx) {
            subscriptions.push(cx.subscribe(&store, |_, _, event, cx| {
                if *event == WorkStoreEvent::NeedsYouChanged {
                    cx.notify();
                }
            }));
        }
        Self {
            _subscriptions: subscriptions,
        }
    }

    /// How many tasks need the owner, or `None` when the pill shows nothing.
    pub fn count(&self, cx: &App) -> Option<usize> {
        let store = WorkStore::global(cx)?;
        let store = store.read(cx);
        if !store.is_enabled() {
            return None;
        }
        let count = store.needs_you().len();
        (count > 0).then_some(count)
    }

    /// The label the pill shows, such as `2 need you`, or `None` when it shows nothing.
    pub fn label(&self, cx: &App) -> Option<SharedString> {
        self.count(cx)
            .map(|count| Badge::need_you(count as u64).label())
    }
}

impl Render for NeedsYouPill {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(count) = self.count(cx) else {
            return div().hidden().into_any_element();
        };
        div()
            .flex_none()
            .debug_selector(|| "needs-you-pill".to_string())
            .child(Badge::need_you(count as u64))
            .into_any_element()
    }
}

impl StatusItemView for NeedsYouPill {
    fn set_active_pane_item(
        &mut self,
        _active_pane_item: Option<&dyn ItemHandle>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        // The pill appears only while `work.enabled` is true and something needs the owner.
        None
    }

    fn is_shown(&self, cx: &App) -> bool {
        self.count(cx).is_some()
    }
}

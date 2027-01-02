//! The status bar item of workflows (D14): how many runs need Kyle, and the nodes now running.
//! It sits beside the Work focus item and shows nothing while no run is active. What it shows is
//! a [`Summary`] of [`bongos_workflow::present::status_item`], which needs no window; the engine tells
//! the item that runs changed with [`bongos_workflow::present::status_item::changed`].

use gpui::{App, Context, IntoElement, ParentElement as _, Render, Subscription, Window, div};
use ui::{ButtonCommon as _, Clickable as _, Tooltip, prelude::*};
use workspace::{ItemHandle, StatusItemView, StatusText, StatusTone, status_button};

use crate::actions::workflow;
use bongos_workflow::engine::WorkflowEngine;
use bongos_workflow::present::status_item::{Revision, Summary};

/// The tone of a [`Summary`]'s text.
pub trait SummaryTone {
    fn tone(&self) -> StatusTone;
}

impl SummaryTone for Summary {
    /// The tone of the text: a run that needs the user is a warning, anything else is normal
    /// system text.
    fn tone(&self) -> StatusTone {
        if self.needing > 0 {
            StatusTone::Warning
        } else {
            StatusTone::Muted
        }
    }
}

/// Calls `f` whenever the engine reports a change.
pub(crate) fn observe_changes<T: 'static>(
    cx: &mut Context<T>,
    mut f: impl FnMut(&mut T, &mut Context<T>) + 'static,
) -> Subscription {
    cx.default_global::<Revision>();
    cx.observe_global::<Revision>(move |this, cx| f(this, cx))
}

/// The status bar item. One per workspace; every one shows the same runs.
pub struct WorkflowStatus {
    _subscription: Subscription,
}

impl WorkflowStatus {
    pub fn new(cx: &mut Context<Self>) -> Self {
        cx.default_global::<Revision>();
        Self {
            _subscription: cx.observe_global::<Revision>(|_, cx| cx.notify()),
        }
    }

    /// What the item shows, or `None` while workflows are off or nothing is active.
    pub fn text(&self, cx: &App) -> Option<String> {
        self.summary(cx)?.text()
    }

    fn summary(&self, cx: &App) -> Option<Summary> {
        let engine = cx.try_global::<WorkflowEngine>()?;
        Some(engine.read(Summary::of))
    }
}

impl Render for WorkflowStatus {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(summary) = self.summary(cx) else {
            return div().hidden().into_any_element();
        };
        let Some(text) = summary.text() else {
            return div().hidden().into_any_element();
        };
        div()
            .child(
                status_button("workflow-status", StatusText::new(text, summary.tone()))
                    .tooltip(Tooltip::for_action_title(
                        "Show the workflow run",
                        &workflow::ShowRun,
                    ))
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(workflow::ShowRun), cx)
                    }),
            )
            .into_any_element()
    }
}

impl StatusItemView for WorkflowStatus {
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

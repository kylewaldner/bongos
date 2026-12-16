//! The status bar item of workflows (D14): how many runs need Kyle, and the nodes now running.
//! It sits beside the Work focus item and shows nothing while no run is active.

use gpui::{
    App, Context, Global, IntoElement, ParentElement as _, Render, Subscription, Window, div,
};
use ui::{ButtonCommon as _, Clickable as _, Tooltip, prelude::*};
use workspace::{ItemHandle, StatusItemView, StatusText, StatusTone, status_button};

use crate::actions::workflow;
use crate::engine::WorkflowEngine;
use crate::gates;
use crate::lifecycle::Lifecycle;
use crate::runtime::Runner;

/// What the item shows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Summary {
    /// The runs that need Kyle: at a gate, failed or interrupted.
    pub needing: usize,
    /// The names of the running nodes, in order, without repeats.
    pub running: Vec<String>,
}

impl Summary {
    pub fn of<R: Runner>(lifecycle: &Lifecycle<R>) -> Self {
        let mut summary = Self::default();
        for run in lifecycle.shown_active_runs() {
            let Some(state) = lifecycle.shown_state(&run) else {
                continue;
            };
            if !gates::reasons(&state).is_empty() {
                summary.needing += 1;
            }
            for key in state.running.keys() {
                if !summary.running.contains(&key.node) {
                    summary.running.push(key.node.clone());
                }
            }
        }
        summary
    }

    /// The tone of the text: a run that needs the user is a warning, anything else is normal
    /// system text.
    pub fn tone(&self) -> StatusTone {
        if self.needing > 0 {
            StatusTone::Warning
        } else {
            StatusTone::Muted
        }
    }

    /// The chip text, or `None` when there is nothing to show.
    pub fn text(&self) -> Option<String> {
        let mut parts = Vec::new();
        if self.needing > 0 {
            parts.push(format!("{} need you", self.needing));
        }
        if !self.running.is_empty() {
            parts.push(format!("running {}", self.running.join(", ")));
        }
        if parts.is_empty() {
            None
        } else {
            Some(format!("Workflows: {}", parts.join("; ")))
        }
    }
}

/// Bumped whenever the engine reports a change, so the item refreshes.
#[derive(Default)]
struct Revision(u64);

impl Global for Revision {}

/// Tells every item that the runs changed.
pub(crate) fn changed(cx: &mut App) {
    let next = cx.default_global::<Revision>().0 + 1;
    cx.set_global(Revision(next));
    crate::view_hooks::ViewHooks::call_changed(cx);
}

/// How many times [`changed`] ran: tests compare it before and after.
#[cfg(test)]
pub(crate) fn revision(cx: &App) -> u64 {
    cx.try_global::<Revision>().map_or(0, |revision| revision.0)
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
        Some(Summary::of(&engine.lifecycle()))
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
mod tests {
    use gpui::TestAppContext;

    use super::*;

    fn summary(needing: usize, running: &[&str]) -> Summary {
        Summary {
            needing,
            running: running.iter().map(|name| name.to_string()).collect(),
        }
    }

    #[test]
    fn tone_is_muted_until_a_run_needs_the_user() {
        assert_eq!(summary(0, &[]).tone(), StatusTone::Muted);
        assert_eq!(summary(0, &["build"]).tone(), StatusTone::Muted);
        assert_eq!(summary(1, &[]).tone(), StatusTone::Warning);
        assert_eq!(summary(2, &["build"]).tone(), StatusTone::Warning);
    }

    #[test]
    fn the_words_are_unchanged() {
        assert_eq!(summary(0, &[]).text(), None);
        assert_eq!(
            summary(2, &["build", "test"]).text().as_deref(),
            Some("Workflows: 2 need you; running build, test")
        );
        assert_eq!(
            summary(0, &["build"]).text().as_deref(),
            Some("Workflows: running build")
        );
    }

    #[gpui::test]
    fn the_item_is_hidden_while_there_are_no_runs(cx: &mut TestAppContext) {
        let (status, cx) = cx.add_window_view(|_, cx| WorkflowStatus::new(cx));
        assert_eq!(status.read_with(cx, |status, cx| status.text(cx)), None);
        assert!(!status.read_with(cx, |status, cx| status.is_shown(cx)));
    }
}

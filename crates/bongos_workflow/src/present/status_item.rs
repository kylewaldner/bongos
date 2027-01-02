//! What the status bar item of workflows (D14) shows: how many runs need Kyle, and the nodes now
//! running ([`Summary`]), and the revision the engine bumps whenever runs change ([`changed`]).
//! The item itself is a view, outside this crate, which observes [`Revision`]; with
//! [`crate::ViewHooks`] installed a change also runs the views' `changed` hook.

#[cfg(test)]
use gpui::App;

use crate::lifecycle::Lifecycle;
use crate::present::gates;
use crate::runs_view::RunsView;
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
    pub fn of(view: &RunsView<'_>) -> Self {
        Self::of_in(view.lifecycle())
    }

    /// [`Self::of`] over any lifecycle.
    pub(crate) fn of_in<R: Runner>(lifecycle: &Lifecycle<R>) -> Self {
        let mut summary = Self::default();
        for run in lifecycle.shown_active_runs() {
            let Some(shown) = lifecycle.shown(&run) else {
                continue;
            };
            let state = shown.into_state();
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

pub use crate::view_hooks::Revision;

/// Tells every item that the runs changed.
#[cfg(test)]
pub(crate) fn changed(cx: &mut App) {
    crate::view_hooks::ViewHooks::call_changed(cx);
}

/// How many times [`changed`] ran: tests compare it before and after.
#[cfg(test)]
pub(crate) fn revision(cx: &App) -> u64 {
    crate::view_hooks::revision(cx)
}

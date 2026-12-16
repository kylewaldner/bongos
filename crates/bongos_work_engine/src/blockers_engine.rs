//! The blocker sources: another crate that runs work registers a [`BlockerSource`] to say who owns
//! a blocker and what it does now. The `task: show blockers` buffer that reads them is in the work
//! app.

use std::rc::Rc;

use gpui::{App, Global};

/// Where a blocker stands, as far as the source knows. Every field is optional; one the source
/// does not know is left out of the line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Standing {
    /// The lane that owns the blocker's top-level task.
    pub owner_lane: Option<String>,
    /// The owner record's state, such as `active`.
    pub owner_state: Option<String>,
    /// The blocker's active run.
    pub run: Option<String>,
    /// The node of that run in flight.
    pub node: Option<String>,
    /// Why nothing is working on the blocker now, when nothing is.
    pub picker_reason: Option<String>,
}

/// A source of [`Standing`]s.
pub trait BlockerSource {
    /// The standing of `task` of `project`, whose top-level task is `top`. `None` when the source
    /// knows nothing of it.
    fn standing(&self, project: &str, task: &str, top: &str, cx: &App) -> Option<Standing>;
}

/// The registered blocker sources, asked in the order they were registered.
#[derive(Clone, Default)]
pub struct BlockerSources(Vec<Rc<dyn BlockerSource>>);

impl Global for BlockerSources {}

impl BlockerSources {
    pub fn register(source: Rc<dyn BlockerSource>, cx: &mut App) {
        cx.default_global::<Self>().0.push(source);
    }

    /// The first standing a source gives.
    pub fn standing(&self, project: &str, task: &str, top: &str, cx: &App) -> Option<Standing> {
        self.0
            .iter()
            .find_map(|source| source.standing(project, task, top, cx))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

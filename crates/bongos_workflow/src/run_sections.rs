//! Extra sections of the run view another crate supplies: a source registered here answers, for
//! a run, a titled block of lines the view shows after the run's own lines. With no source
//! registered the view shows nothing more.

use std::rc::Rc;

use gpui::{App, Global};

use crate::lifecycle::RunId;

/// A titled block of lines shown in the run view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunSection {
    pub title: String,
    pub lines: Vec<String>,
}

/// Answers the section it adds to the view of a run, or `None` when it has nothing to add.
pub trait RunSectionSource {
    fn section(&self, run: &RunId, cx: &App) -> Option<RunSection>;
}

/// The registered [`RunSectionSource`]s, in registration order.
#[derive(Default, Clone)]
pub struct RunSections {
    sources: Vec<Rc<dyn RunSectionSource>>,
}

impl Global for RunSections {}

impl RunSections {
    /// Registers `source` for the life of the app.
    pub fn register(source: Rc<dyn RunSectionSource>, cx: &mut App) {
        cx.default_global::<Self>().sources.push(source);
    }

    /// The sections of `run`, one per source that answers, in registration order.
    pub fn all(run: &RunId, cx: &App) -> Vec<RunSection> {
        let Some(sources) = cx
            .try_global::<Self>()
            .map(|sections| sections.sources.clone())
        else {
            return Vec::new();
        };
        sources
            .iter()
            .filter_map(|source| source.section(run, cx))
            .collect()
    }
}

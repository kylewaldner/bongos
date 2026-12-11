//! Diagram suggestions in the diagram view.

pub mod accept;
pub mod commands;
pub mod ghost;
pub mod schedule;
pub mod title_complete;

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use bongos_diagram_model::CodeBinding;
use bongos_suggest_model::types::{
    Candidates, ProjectContext, SuggestReply, SuggestRequest, SuggestStatus, TitleCandidate,
};
use gpui::{App, BorrowAppContext as _, Global, Task, WeakEntity};
use project::Project;

/// Starts the suggestion part of diagrams: Tab accepts a ghost before it creates a box.
pub fn init(cx: &mut App) {
    crate::view::set_tab_hook(cx);
}

/// Asks a model for diagram proposals.
pub trait Suggester: 'static {
    /// Starts a request and resolves to the model's reply.
    fn suggest(&self, req: SuggestRequest, cx: &mut App) -> Task<Result<SuggestReply>>;

    /// A diagram tab opened with suggestions on: a backend may start warming up, so the first
    /// turn does not pay for the start.
    fn diagram_opened(&self, _cx: &mut App) {}

    /// A tab that [`diagram_opened`](Self::diagram_opened) told of closed.
    fn diagram_closed(&self) {}
}

/// Finds code symbols related to a binding.
pub trait CandidateSource: 'static {
    /// Starts a lookup of candidates for the symbol the binding names.
    fn candidates(
        &self,
        project: WeakEntity<Project>,
        binding: CodeBinding,
        cx: &mut App,
    ) -> Task<Candidates>;
}

/// Reads what the project says about the current task.
pub trait ContextSource: 'static {
    /// Starts reading the context of the task in `task_dir`; `None` when there is none.
    fn context(
        &self,
        project: WeakEntity<Project>,
        task_dir: PathBuf,
        cx: &mut App,
    ) -> Task<Option<Arc<ProjectContext>>>;
}

/// Completes box titles while typing.
pub trait TitleSource: 'static {
    /// Starts a lookup of titles that continue `prefix`.
    fn complete(
        &self,
        project: WeakEntity<Project>,
        prefix: String,
        cx: &mut App,
    ) -> Task<Vec<TitleCandidate>>;
}

/// The app's [`Suggester`].
pub struct GlobalSuggester(pub Arc<dyn Suggester>);
impl Global for GlobalSuggester {}

/// The app's [`CandidateSource`].
pub struct GlobalCandidateSource(pub Arc<dyn CandidateSource>);
impl Global for GlobalCandidateSource {}

/// The app's [`ContextSource`].
pub struct GlobalContextSource(pub Arc<dyn ContextSource>);
impl Global for GlobalContextSource {}

/// The app's [`TitleSource`].
pub struct GlobalTitleSource(pub Arc<dyn TitleSource>);
impl Global for GlobalTitleSource {}

/// What the suggestion machinery is doing right now.
#[derive(Default)]
pub struct GlobalSuggestStatus(pub SuggestStatus);
impl Global for GlobalSuggestStatus {}

/// The current status; the default when nothing has set it.
pub fn suggest_status(cx: &App) -> SuggestStatus {
    cx.try_global::<GlobalSuggestStatus>()
        .map(|status| status.0.clone())
        .unwrap_or_default()
}

/// Changes the status in place, creating it first if needed, and tells whoever observes the
/// global (the status bar item).
pub fn update_suggest_status(cx: &mut App, f: impl FnOnce(&mut SuggestStatus)) {
    cx.update_default_global::<GlobalSuggestStatus, _>(|status, _| f(&mut status.0));
}

#[cfg(test)]
#[path = "suggest_tests.rs"]
mod tests;

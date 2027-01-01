//! What becomes of a run whose start preflight refused it.
//!
//! By default the run ends failed and is cancelled ([`OnRefusal::End`]). Another crate may set a
//! [`StartRefusalPolicy`] that makes it wait on the environment instead ([`OnRefusal::Wait`]):
//! the run then holds a wait of the whole run with the refusal's problems, and no tree, worktree,
//! pool, session or run slot, until the wait clears and its trees are made. The preflight is not
//! asked again on that clear, so it runs once per pass.
//!
//! Only starts the preflight holds reach the policy: a lane's, a trigger's, a landing check's and
//! the dispatcher's runs are checked by their own source and never ask it.

use std::sync::Arc;

use bongos_workflow_model::Failure;
use bongos_workflow_model::record::RunToml;
use gpui::App;

use crate::extensions::EngineExtensions;

/// What a refused start becomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnRefusal {
    /// The run ends failed and is cancelled.
    End,
    /// The run waits on the environment, with its trees unmade.
    Wait,
}

/// Chooses what becomes of the run `run` whose start preflight refused it with `failure`. Called
/// on the main thread before the engine is locked, so it may read settings; it should not lock
/// the engine itself.
pub type RefusalChoice = fn(&RunToml, &Failure, &App) -> OnRefusal;

/// The policy of the app, held by [`EngineExtensions::start_refusal`]; with none set a refused
/// start ends.
pub struct StartRefusalPolicy;

impl StartRefusalPolicy {
    /// Chooses with `choice` from now on; a later one replaces it.
    pub fn set(choice: RefusalChoice, cx: &mut App) {
        EngineExtensions::update(cx, |extensions| {
            extensions.start_refusal.set(Arc::new(choice))
        });
    }

    /// What becomes of `run`, refused with `failure`: [`OnRefusal::End`] with no policy set.
    pub fn choose(run: &RunToml, failure: &Failure, cx: &App) -> OnRefusal {
        EngineExtensions::try_read(cx)
            .and_then(|extensions| extensions.start_refusal.get())
            .map_or(OnRefusal::End, |choice| (*choice)(run, failure, cx))
    }
}

/// How a start that waits on the environment reads: "run <id> is waiting on the environment:
/// <first problem>".
pub fn waiting_text(run: &str, problems: &str) -> String {
    let first = problems
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    format!("run {run} is waiting on the environment: {first}")
}

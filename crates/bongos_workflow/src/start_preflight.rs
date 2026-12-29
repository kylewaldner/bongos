//! The check of the machine a run's start waits for.
//!
//! A start that counts as another source's (a lane, a trigger, a landing check, a dispatcher) is
//! not checked: its own source checks it. Any other run is made, recorded and held, then every
//! registered [`StartPreflight`] is awaited before its worktree, branch or process is made. A
//! refusal ends the run failed with [`FailureReason::ProfileVerifyFailed`] and cancels it, so it
//! never counts as active, unless the [`crate::StartRefusalPolicy`] makes it wait on the
//! environment instead ([`crate::start_refusal`]).
//!
//! [`FailureReason::ProfileVerifyFailed`]: bongos_workflow_model::FailureReason::ProfileVerifyFailed

use std::sync::Arc;

use bongos_workflow_model::record::RunToml;
use gpui::{App, Task};

use crate::extensions::EngineExtensions;

/// The id of the project a run belongs to: its repository's id, else its slug when no repository is open.
pub type ProjectId = String;

/// One check of a start.
pub trait StartPreflight {
    /// Resolves to `Err(message)` when the run of `project` must not start. The message is the
    /// whole refusal, one problem per line after the first.
    fn check(&self, project: &ProjectId, run: &RunToml, cx: &mut App) -> Task<Result<(), String>>;
}

/// The registered checks, in registration order, held by
/// [`EngineExtensions::start_preflights`].
pub struct StartPreflights;

impl StartPreflights {
    pub fn register(check: Arc<dyn StartPreflight>, cx: &mut App) {
        EngineExtensions::update(cx, |extensions| extensions.start_preflights.push(check));
    }

    /// Whether any check is registered.
    pub fn any(cx: &App) -> bool {
        EngineExtensions::try_read(cx)
            .is_some_and(|extensions| !extensions.start_preflights.is_empty())
    }

    /// Every registered check on `run`; resolves to the first refusal, else `Ok`.
    pub fn check(project: &ProjectId, run: &RunToml, cx: &mut App) -> Task<Result<(), String>> {
        let checks = EngineExtensions::try_read(cx)
            .map(|extensions| extensions.start_preflights.snapshot())
            .unwrap_or_else(|| Arc::from(Vec::new()));
        let tasks: Vec<_> = checks
            .iter()
            .map(|check| check.check(project, run, cx))
            .collect();
        cx.spawn(async move |_| {
            for task in tasks {
                task.await?;
            }
            Ok(())
        })
    }
}

/// What a refused start's failure says before its problems.
pub const REFUSAL: &str = "project profile verify failed: ";

/// The one-line message of a refusal with `problems` (one per line): the first problem, then how
/// many more there are.
pub fn summary(problems: &str) -> String {
    let mut lines = problems.lines().filter(|line| !line.trim().is_empty());
    let first = lines.next().unwrap_or_default().trim();
    match lines.count() {
        0 => format!("{REFUSAL}{first}"),
        more => format!("{REFUSAL}{first} (and {more} more)"),
    }
}

/// The text the CLI shows for a refused start: the [`summary`], then every problem when there
/// are several.
pub fn refusal_text(problems: &str) -> String {
    let lines: Vec<&str> = problems
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    if lines.len() > 1 {
        format!("{}\n{}", summary(problems), lines.join("\n"))
    } else {
        summary(problems)
    }
}

/// The problems (one per line) of a run whose start the preflight refused: the run is cancelled
/// and its end is the failed one the refusal recorded.
pub fn refused_problems(state: &bongos_workflow_model::RunState) -> Option<String> {
    use bongos_workflow_model::FailureReason;
    use bongos_workflow_model::record::EndState;
    match &state.ended {
        Some((EndState::Failed, Some(failure)))
            if state.cancelled && failure.reason == FailureReason::ProfileVerifyFailed =>
        {
            Some(failure.detail.clone())
        }
        _ => None,
    }
}

/// How a run the preflight refused reads in the Runs panel and the run view.
pub fn cancelled_text(problems: &str) -> String {
    format!("Cancelled: {}", summary(problems))
}

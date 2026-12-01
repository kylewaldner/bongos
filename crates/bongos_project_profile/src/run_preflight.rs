//! The start preflight of every other workflow run: a run of the project that is not a lane's,
//! a trigger's, a landing check's or the dispatcher's is checked against the active profile
//! (the fast requirements, [`PreflightScope::Run`]) before its worktree, branch or process is made.
//! A refusal ends the run failed and cancelled, with the problems one per line.
//!
//! A window shows a refusal as a notification with the problems and a button that runs
//! `project profile: verify`.

use std::sync::Arc;

use bongos_lanes::Problem;
use bongos_workflow::{ProjectId, StartPreflight, StartPreflights};
use bongos_workflow_model::record::RunToml;
use futures::StreamExt as _;
use gpui::{App, Task};

use crate::preflight::PreflightScope;
use crate::profiles::{ProfileEvent, ProjectProfiles};

/// The label of the button of the notification of a refused run.
pub const VERIFY_BUTTON: &str = "verify";

pub fn init(_cx: &mut App) {}

/// Registers the check with the workflow engine. With `project_profile.enabled` off or no active
/// profile the check passes at once.
pub fn register(cx: &mut App) {
    let Some(profiles) = ProjectProfiles::try_global(cx).cloned() else {
        return;
    };
    StartPreflights::register(Arc::new(RunPreflight { profiles }), cx);
}

struct RunPreflight {
    profiles: ProjectProfiles,
}

impl StartPreflight for RunPreflight {
    fn check(
        &self,
        project: &ProjectId,
        _run: &RunToml,
        cx: &mut App,
    ) -> Task<Result<(), String>> {
        run_check(&self.profiles, project, cx)
    }
}

/// The check of a run of `project`: resolves to the problems, one per line, that refuse it.
pub(crate) fn run_check(
    profiles: &ProjectProfiles,
    project: &str,
    cx: &mut App,
) -> Task<Result<(), String>> {
    let checking = profiles.preflight(project, PreflightScope::Run, cx);
    cx.spawn(async move |_| checking.await.map_err(|problems| problem_lines(&problems)))
}

/// The problems' messages, one per line.
pub(crate) fn problem_lines(problems: &[Problem]) -> String {
    problems
        .iter()
        .map(|problem| problem.message.replace('\n', " "))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The text of the notification of a refused run: what was refused, then each problem.
pub(crate) fn refusal_message(problems: &[Problem]) -> String {
    format!(
        "A run was not started: project profile verify failed\n{}",
        problem_lines(problems)
    )
}

/// Calls `show` with the notification text of every refusal of a run (not of another scope) until
/// the events end or `show` returns false.
pub(crate) async fn pump_refusals(
    mut events: futures::channel::mpsc::UnboundedReceiver<ProfileEvent>,
    mut show: impl FnMut(String) -> bool,
) {
    while let Some(event) = events.next().await {
        if let ProfileEvent::Refused {
            scope: PreflightScope::Run,
            problems,
            ..
        } = event
            && !show(refusal_message(&problems))
        {
            break;
        }
    }
}

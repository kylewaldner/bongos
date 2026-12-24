//! The project default of the unattended setting: the project's `runs.unattended`, else the user
//! default `unattended_runs.runs_unattended`. Lane, trigger and queue starts read it through the
//! seams of the lanes and the engine.

use bongos_work_engine::project_repos::OpenProjectRepos;
use bongos_workflow::ProjectUnattended;
use bongos_workflow::UnattendedTextsSource;
use gpui::App;

use crate::{UnattendedRunsSettings, texts};

/// The project key that states the setting.
pub const PROJECT_KEY: &str = "runs.unattended";

/// Whether a run of `project` is unattended when nothing nearer states it.
pub fn project_unattended(project: &str, cx: &App) -> bool {
    let from_project = OpenProjectRepos::listed(cx)
        .into_iter()
        .map(|loaded| loaded.repo().clone())
        .find(|repo| repo.location().id == project)
        .and_then(|repo| repo.project_value(PROJECT_KEY).value)
        .and_then(|value| value.as_bool());
    from_project.unwrap_or_else(|| user_default(cx))
}

/// The user default `unattended_runs.runs_unattended`; on until the settings are registered.
pub fn user_default(cx: &App) -> bool {
    use settings::Settings as _;
    UnattendedRunsSettings::try_get(cx).is_none_or(|settings| settings.runs_unattended)
}

/// Fills the project-default seam and the snapshot's texts: the shipped ones, and for a run of a
/// project that replaces either, the project's, read where the run starts.
pub fn register(cx: &mut App) {
    ProjectUnattended::set(project_unattended, cx);
    UnattendedTextsSource::set(|_| texts::shipped(), cx);
    UnattendedTextsSource::set_for_project(
        |repo, _| {
            let definitions = repo
                .location()
                .repository
                .join(bongos_project_repo_model::layout::DEFINITIONS_DIR);
            let found = texts::texts(&definitions);
            (found != texts::shipped()).then_some(found)
        },
        cx,
    );
}

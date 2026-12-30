//! The Supervision section of the settings page: what the rows are computed from (the user's
//! settings, the shipped default, the open project's `project.toml` and the `[heal]` table of
//! each workflow definition). The rows themselves come from
//! [`bongos_supervision_model::settings_rows::rows`].

use bongos_project_repo::ProjectRepo;
use bongos_supervision_model::settings_rows::{RowsInput, SettingsRows, rows};
use bongos_work::OpenProjectRepos;
use bongos_workflow::shipped::{
    DISPATCHERS, LANDING_WORKFLOWS, PROJECT_WORKFLOWS, TEMPLATES, Template, files_of,
};
use bongos_workflow_model::definition::{self, HealDecl};
use gpui::App;
use serde_json::Value;
use settings::SettingsStore;

use crate::supervision_source::StoreSupervision;

/// The file of a workflow definition.
const DEFINITION_FILE: &str = "workflow.toml";

/// The `[heal]` table of the shipped definitions, by workflow name.
fn shipped_decls() -> Vec<(String, Option<HealDecl>)> {
    let all: [&[Template]; 4] = [TEMPLATES, DISPATCHERS, LANDING_WORKFLOWS, PROJECT_WORKFLOWS];
    all.iter()
        .flat_map(|templates| templates.iter())
        .map(|template| {
            let heal = files_of(template)
                .find(|(path, _)| *path == DEFINITION_FILE)
                .and_then(|(_, text)| definition::parse(text).ok())
                .and_then(|parsed| parsed.heal);
            (template.name.to_string(), heal)
        })
        .collect()
}

/// The workflows of the project and the shipped ones, each with its definition's `[heal]` table;
/// a project definition replaces the shipped one of its name. The project's definitions are read
/// off the main thread; until they are, only the shipped ones are listed, and
/// [`crate::supervision_source::DefinitionsRead`] counts the read when it ends.
fn workflow_decls(repo: &ProjectRepo, cx: &App) -> Vec<(String, Option<HealDecl>)> {
    let mut decls = shipped_decls();
    let source = StoreSupervision::new(repo.clone());
    source.request_definitions(cx);
    for (name, heal) in source.project_workflow_decls() {
        match decls.iter_mut().find(|(known, _)| *known == name) {
            Some(known) => known.1 = heal,
            None => decls.push((name, heal)),
        }
    }
    decls
}

/// The rows of the Supervision section for the settings as they stand and the only open
/// project. The project layers and the workflows are read only while `supervision.enabled` is
/// on; with it off, the rows hold the user's values and the defaults.
pub fn settings_rows(cx: &App) -> SettingsRows {
    let store = cx.global::<SettingsStore>();
    let json = |content: Option<&settings::SupervisionSettingsContent>| {
        content
            .and_then(|content| serde_json::to_value(content).ok())
            .unwrap_or(Value::Null)
    };
    let defaults = json(store.raw_default_settings().supervision.as_ref());
    let user = json(
        store
            .raw_user_settings()
            .and_then(|user| user.content.supervision.as_ref()),
    );
    let merged = store.merged_settings();
    let enabled = merged
        .supervision
        .as_ref()
        .and_then(|supervision| supervision.enabled)
        .unwrap_or(false);
    let fix_rounds_cap = merged
        .unattended_runs
        .as_ref()
        .and_then(|unattended| unattended.unattended.as_ref())
        .and_then(|limits| limits.max_fix_rounds);

    let repos = OpenProjectRepos::listed(cx);
    let repo = match repos.as_slice() {
        [loaded] if enabled => Some(loaded.repo().clone()),
        _ => None,
    };
    let workflows = repo
        .as_ref()
        .map(|repo| workflow_decls(repo, cx))
        .unwrap_or_default();
    let project = |key: &str| repo.as_ref().and_then(|repo| repo.project_value(key).value);
    SettingsRows {
        project: repo.as_ref().map(|repo| repo.location().id.clone()),
        rows: rows(&RowsInput {
            defaults: &defaults,
            user: &user,
            project: &project,
            workflows: &workflows,
            fix_rounds_cap,
        }),
    }
}

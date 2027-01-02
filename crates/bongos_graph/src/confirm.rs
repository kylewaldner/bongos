//! Confirming a definition's graph edits: the lines the pre-run summaries of `workflow: run` and
//! `lanes: start` show for the projects a run's graph edits need a person's confirmation for, and
//! Enter on Start, which writes `graph/confirmed/<definition hash>/<project id>` = `{ by, at }`
//! into the run's project state. An edit into another project, and any edit by a profile
//! definition, waits for a person until that row exists; a new definition hash needs a new one.
//! The row is written only here, from a context still holding the attestation of a person at the
//! keyboard.

use bongos_lanes::{SummaryAbout, SummarySection};
use bongos_project_repo::ProjectRepo;
use bongos_project_repo_model::AuthorKind;
use bongos_work_model::commands::Context as WorkContext;
use bongos_workflow::present::summary::{SummaryFacts, SummaryLine};
use bongos_workflow_model::definition::Scope;
use bongos_workflow_model::{Definition, Layer};
use gpui::App;

use crate::edits::{GRAPH_NAMESPACE, OpenProject};
use crate::scope_hook::confirmed_key;

/// A project a definition's graph edits need a person's confirmation for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// The name the declaration gives it (or the run's project's title).
    pub name: String,
    /// The project's id; `None` when it is not open, so nothing can be confirmed for it.
    pub id: Option<String>,
    /// Whether it is the run's own project (confirmed because the definition is a profile one).
    pub own: bool,
}

impl Target {
    /// "can edit the task graph of: website (another project)".
    pub fn line(&self) -> String {
        let why = match (self.own, self.id.is_some()) {
            (true, _) => "its own project, by a profile definition",
            (false, true) => "another project",
            (false, false) => "another project, not open",
        };
        format!("can edit the task graph of: {} ({why})", self.name)
    }
}

/// The projects the graph edits of `definition` (from `layer`), run in the project
/// `run_project`, need a person's confirmation for: each declared project other than the run's,
/// and the run's own for a profile definition.
pub fn targets(
    definition: &Definition,
    layer: Layer,
    run_project: &str,
    projects: &[OpenProject],
) -> Vec<Target> {
    let Some(decl) = &definition.graph_edits else {
        return Vec::new();
    };
    let own = projects.iter().find(|project| project.id() == run_project);
    let own_target = || Target {
        name: own.map_or_else(|| run_project.to_string(), |project| project.title.clone()),
        id: Some(run_project.to_string()),
        own: true,
    };
    match decl.scope.value {
        Scope::None => Vec::new(),
        Scope::OwnSubtree | Scope::OwnProject => {
            if layer == Layer::Profile {
                vec![own_target()]
            } else {
                Vec::new()
            }
        }
        Scope::Projects => {
            let mut targets: Vec<Target> = Vec::new();
            for name in &decl.projects {
                let found = projects
                    .iter()
                    .find(|project| project.is_named(&name.value));
                let target = match found {
                    Some(project) if project.id() == run_project => {
                        if layer != Layer::Profile {
                            continue;
                        }
                        own_target()
                    }
                    Some(project) => Target {
                        name: name.value.clone(),
                        id: Some(project.id().to_string()),
                        own: false,
                    },
                    None => Target {
                        name: name.value.clone(),
                        id: None,
                        own: false,
                    },
                };
                if !targets
                    .iter()
                    .any(|earlier| earlier.id.is_some() && earlier.id == target.id)
                {
                    targets.push(target);
                }
            }
            targets
        }
    }
}

/// Writes the confirmation of each target of `targets` into `run_repo`'s state, as the person of
/// `ctx`. Nothing is written unless `ctx` still holds a person's attestation at the keyboard.
pub fn confirm_targets(
    run_repo: &ProjectRepo,
    definition_hash: &str,
    targets: &[Target],
    ctx: &WorkContext,
) -> anyhow::Result<usize> {
    if !ctx.has_attestation() || ctx.author.kind() != AuthorKind::Person {
        anyhow::bail!("confirming graph edits needs a person at a bongos window");
    }
    let ids: Vec<&str> = targets
        .iter()
        .filter_map(|target| target.id.as_deref())
        .collect();
    if ids.is_empty() {
        return Ok(0);
    }
    let writer = run_repo
        .state()
        .and_then(|state| state.writer())
        .ok_or_else(|| anyhow::anyhow!("the run's project is open in another bongos process"))?;
    let mut row = toml::Table::new();
    row.insert("by".to_string(), ctx.author.name.clone().into());
    row.insert("at".to_string(), toml::Value::Datetime(ctx.at));
    writer.transact(|tx| {
        for id in &ids {
            tx.kv(GRAPH_NAMESPACE).put(
                &confirmed_key(definition_hash, id),
                toml::Value::Table(row.clone()),
            )?;
        }
        Ok(())
    })?;
    Ok(ids.len())
}

/// The open projects of the app.
fn open_projects(cx: &App) -> Vec<OpenProject> {
    (crate::edits::app_projects())(cx)
}

fn run_repo(projects: &[OpenProject], id: &str) -> Option<ProjectRepo> {
    projects
        .iter()
        .find(|project| project.id() == id)
        .map(|project| project.repo.clone())
}

/// The lines of the `workflow: run` summary.
pub struct RunSummaryLines;

impl SummaryLine for RunSummaryLines {
    fn lines(&self, facts: &SummaryFacts, cx: &App) -> Vec<String> {
        let Some(project) = facts.project_id.as_deref().filter(|_| crate::is_on()) else {
            return Vec::new();
        };
        targets(&facts.definition, facts.layer, project, &open_projects(cx))
            .iter()
            .map(Target::line)
            .collect()
    }

    fn confirm(&self, facts: &SummaryFacts, ctx: &WorkContext, cx: &mut App) {
        let Some(project) = facts.project_id.as_deref().filter(|_| crate::is_on()) else {
            return;
        };
        let projects = open_projects(cx);
        let targets = targets(&facts.definition, facts.layer, project, &projects);
        if targets.is_empty() {
            return;
        }
        let Some(repo) = run_repo(&projects, project) else {
            return;
        };
        if let Err(error) = confirm_targets(&repo, &facts.definition_hash, &targets, ctx) {
            log::warn!("graph edits: the confirmation was not recorded: {error:#}");
        }
    }
}

/// The `graph edits` section of the `lanes: start` summary: every workflow a dispatch rule may
/// start that declares graph edits, with the projects its runs need a confirmation for.
pub struct LanesSummarySection;

impl SummarySection for LanesSummarySection {
    fn title(&self) -> String {
        "graph edits".to_string()
    }

    fn lines(&self, _cx: &App) -> Vec<String> {
        Vec::new()
    }

    fn lines_about(&self, about: &SummaryAbout, cx: &App) -> Vec<String> {
        if !crate::is_on() {
            return Vec::new();
        }
        let projects = open_projects(cx);
        let mut lines = Vec::new();
        for workflow in &about.workflows {
            let Some(decl) = &workflow.definition.graph_edits else {
                continue;
            };
            lines.push(format!("{}: {}", workflow.name, decl.scope.value.as_str()));
            for target in targets(
                &workflow.definition,
                workflow.layer,
                &about.project_id,
                &projects,
            ) {
                lines.push(format!("  {}", target.line()));
            }
        }
        lines
    }

    fn confirm(&self, about: &SummaryAbout, ctx: &WorkContext, cx: &mut App) {
        if !crate::is_on() {
            return;
        }
        let projects = open_projects(cx);
        let Some(repo) = run_repo(&projects, &about.project_id) else {
            return;
        };
        for workflow in &about.workflows {
            let targets = targets(
                &workflow.definition,
                workflow.layer,
                &about.project_id,
                &projects,
            );
            if targets.is_empty() {
                continue;
            }
            if let Err(error) = confirm_targets(&repo, &workflow.definition_hash, &targets, ctx) {
                log::warn!(
                    "graph edits: the confirmation of {} was not recorded: {error:#}",
                    workflow.name
                );
            }
        }
    }
}

//! The landing checks of graph edits a project's `project.toml` configures:
//!
//! - `graph-review` (before the queue, on changes touching tasks): when the project's
//!   `[graph] require_review` is true and a workflow wrote the change, it starts the project's
//!   `graph.review_workflow` (by default the shipped "review graph edit") on the change itself, as a
//!   project run in the change's materialized tree, and takes its end for its verdict. A `ship` end
//!   passes; a `revise` end or any other failure fails the landing with the review's text, never
//!   waiting for a person. Otherwise it passes: review not required. The table is read from master,
//!   as the declared checks are, so a change cannot turn its own review off.
//! - `graph-settings` (in the queue): the `[graph]` and `[rebalance]` tables of the change's
//!   `project.toml` must be well formed. `[graph]` is validated strictly; `[rebalance]` by the
//!   rebalancer's own reading of it ([`RebalanceSettings::from_project`]), so the check refuses
//!   exactly what the rebalancer cannot read.
//!
//! Both are registered whatever `graph_edits.enabled` says: whether a project wants its graph
//! edits reviewed, and whether its tables are well formed, is the project's to say, the same in
//! every app that lands into it.

use std::path::Path;
use std::sync::Arc;

use bongos_graph_model::rebalance::RebalanceSettings;
use bongos_project_repo::{CheckInput, CheckOutcome, CheckPhase, LandingCheck, Stamp};
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, PROJECT_FILE};
use bongos_project_repo_model::{AuthorKind, ChangeSummary};
use bongos_work_model::ProjectFile;
use bongos_workflow::EngineWiring;
use bongos_workflow::landing::{ChangeRun, verdict};
use bongos_workflow::shipped::REVIEW_GRAPH_EDIT;
use futures::FutureExt as _;
use futures::future::BoxFuture;

/// The name of the review check.
pub const GRAPH_REVIEW_CHECK: &str = "graph-review";
/// The name of the settings check.
pub const GRAPH_SETTINGS_CHECK: &str = "graph-settings";
/// Why a change is not reviewed.
pub const REVIEW_NOT_REQUIRED: &str = "review not required";
/// The output field of the review node whose text a `revise` end's failure carries.
pub const REVIEW_TEXT_FIELD: &str = "review";

const GRAPH_TABLE: &str = "graph";
const REQUIRE_REVIEW: &str = "require_review";
const REVIEW_WORKFLOW: &str = "review_workflow";

/// The type a key of a settings table holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyType {
    Bool,
    /// An integer above 0.
    Positive,
    /// A non-empty string.
    Name,
}

/// The keys of `[graph]` and their types.
const GRAPH_KEYS: &[(&str, KeyType)] = &[
    (REQUIRE_REVIEW, KeyType::Bool),
    (REVIEW_WORKFLOW, KeyType::Name),
];

/// A project's `[graph]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphSettings {
    /// Whether a workflow's change to the tasks is reviewed before it lands.
    pub require_review: bool,
    /// The workflow that reviews it.
    pub review_workflow: String,
}

impl Default for GraphSettings {
    fn default() -> Self {
        Self {
            require_review: false,
            review_workflow: REVIEW_GRAPH_EDIT.to_string(),
        }
    }
}

impl GraphSettings {
    /// The `[graph]` table of `project`, validated strictly; the defaults when it has none. The
    /// problems, one line each, when it is not well formed.
    pub fn of(project: &ProjectFile) -> Result<Self, Vec<String>> {
        let problems = graph_problems(project);
        if !problems.is_empty() {
            return Err(problems);
        }
        let mut settings = Self::default();
        if let Some(table) = project
            .extra
            .get(GRAPH_TABLE)
            .and_then(toml::Value::as_table)
        {
            if let Some(require) = table.get(REQUIRE_REVIEW).and_then(toml::Value::as_bool) {
                settings.require_review = require;
            }
            if let Some(workflow) = table.get(REVIEW_WORKFLOW).and_then(toml::Value::as_str) {
                settings.review_workflow = workflow.trim().to_string();
            }
        }
        Ok(settings)
    }

    /// The `[graph]` table of the `project.toml` under the tree at `root`; the defaults when the
    /// tree has no `project.toml`.
    pub fn in_tree(root: &Path) -> Result<Self, Vec<String>> {
        let path = root.join(DEFINITIONS_DIR).join(PROJECT_FILE);
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Ok(Self::default());
        };
        let project: ProjectFile = toml::from_str(&text)
            .map_err(|error| vec![format!("{PROJECT_FILE} does not parse: {error}")])?;
        Self::of(&project)
    }
}

/// The workflow that reviews a change by an author of `author` under `settings`, or
/// [`REVIEW_NOT_REQUIRED`].
pub fn review_workflow(author: AuthorKind, settings: &GraphSettings) -> Result<&str, &'static str> {
    if settings.require_review && author == AuthorKind::Workflow {
        Ok(&settings.review_workflow)
    } else {
        Err(REVIEW_NOT_REQUIRED)
    }
}

/// What is wrong with the `[graph]` table of `project`, one line each.
pub fn graph_problems(project: &ProjectFile) -> Vec<String> {
    table_problems(project, GRAPH_TABLE, GRAPH_KEYS)
}

/// What is wrong with the `[graph]` and `[rebalance]` tables of `project`, one line each.
pub fn settings_problems(project: &ProjectFile) -> Vec<String> {
    let mut problems = graph_problems(project);
    if let Err(refusal) = RebalanceSettings::from_project(project) {
        problems.push(refusal.to_string());
    }
    problems
}

fn table_problems(project: &ProjectFile, name: &str, keys: &[(&str, KeyType)]) -> Vec<String> {
    let Some(value) = project.extra.get(name) else {
        return Vec::new();
    };
    let Some(table) = value.as_table() else {
        return vec![format!("[{name}] must be a table")];
    };
    let known: Vec<&str> = keys.iter().map(|(key, _)| *key).collect();
    let mut problems = Vec::new();
    for (key, value) in table {
        let Some((_, kind)) = keys.iter().find(|(known, _)| known == key) else {
            problems.push(format!(
                "[{name}] has no key {key:?}; it takes {}",
                known.join(", ")
            ));
            continue;
        };
        let fits = match kind {
            KeyType::Bool => value.is_bool(),
            KeyType::Positive => value.as_integer().is_some_and(|number| number > 0),
            KeyType::Name => value.as_str().is_some_and(|text| !text.trim().is_empty()),
        };
        if !fits {
            let wanted = match kind {
                KeyType::Bool => "true or false",
                KeyType::Positive => "an integer above 0",
                KeyType::Name => "the name of a workflow",
            };
            problems.push(format!("[{name}] {key} must be {wanted}"));
        }
    }
    problems
}

/// `graph-review`; see the module documentation.
pub struct GraphReview {
    wiring: Arc<EngineWiring>,
}

impl GraphReview {
    /// The check starting its review runs through the engine of `wiring`.
    pub fn new(wiring: Arc<EngineWiring>) -> Self {
        Self { wiring }
    }
}

impl LandingCheck for GraphReview {
    fn name(&self) -> &str {
        GRAPH_REVIEW_CHECK
    }

    fn phase(&self) -> CheckPhase {
        CheckPhase::BeforeQueue
    }

    fn applies(&self, summary: &ChangeSummary) -> bool {
        !summary.touches_no_task()
    }

    /// The tree and what master's `[graph]` table asks, so a change of the table on master
    /// judges the change again.
    fn stamp(&self, input: &CheckInput) -> Stamp {
        let asks = match GraphSettings::in_tree(input.master_root) {
            Ok(settings) if settings.require_review => settings.review_workflow,
            Ok(_) => "none".to_string(),
            Err(_) => "invalid".to_string(),
        };
        Stamp(format!("{} review={asks}", input.tree.0))
    }

    fn run(&self, input: CheckInput) -> BoxFuture<'static, CheckOutcome> {
        if input.meta.author.kind() != AuthorKind::Workflow {
            return ready(CheckOutcome::Pass);
        }
        let settings = match GraphSettings::in_tree(input.master_root) {
            Ok(settings) => settings,
            Err(problems) => {
                return ready(CheckOutcome::fail(format!(
                    "the project's [graph] table on master is not well formed: {}",
                    problems.join("; ")
                )));
            }
        };
        let workflow = match review_workflow(input.meta.author.kind(), &settings) {
            Ok(workflow) => workflow.to_string(),
            Err(_) => return ready(CheckOutcome::Pass),
        };
        let Some(mut change) = ChangeRun::of(&input) else {
            return ready(CheckOutcome::fail(format!(
                "the project has no id to start workflow {workflow} on"
            )));
        };
        change.failure_text = Some(REVIEW_TEXT_FIELD.to_string());
        let Some(run) = self.wiring.run_on_change(&workflow, change) else {
            return ready(CheckOutcome::no_verdict(
                "the workflow engine is not running",
            ));
        };
        async move { verdict(&workflow, run.await) }.boxed()
    }
}

/// `graph-settings`; see the module documentation.
pub struct GraphSettingsCheck;

impl LandingCheck for GraphSettingsCheck {
    fn name(&self) -> &str {
        GRAPH_SETTINGS_CHECK
    }

    fn phase(&self) -> CheckPhase {
        CheckPhase::InQueue
    }

    fn run(&self, input: CheckInput) -> BoxFuture<'static, CheckOutcome> {
        ready(settings_outcome(input.project))
    }
}

/// The outcome of `graph-settings` over `project`: a failure with one line per problem, or a
/// pass. The landing check and the tree check run this.
pub fn settings_outcome(project: &ProjectFile) -> CheckOutcome {
    CheckOutcome::from_refusals(settings_problems(project))
}

fn ready(outcome: CheckOutcome) -> BoxFuture<'static, CheckOutcome> {
    std::future::ready(outcome).boxed()
}

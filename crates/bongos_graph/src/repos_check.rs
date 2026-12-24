//! The `repositories-valid` landing check (in the queue): every task the change adds, or whose
//! `repository` or `repositories` it changes, and that lists `repositories`, must name only
//! repositories the change's `project.toml` lists and this machine's `work.repositories` knows,
//! with `repository` (when set) the first of them, each once. A task that has started keeps its
//! repositories: adding or removing one is refused with "<task> has started; change its
//! repositories before it starts", and reordering them so another comes first with "<task> has
//! started; change its primary repository before it starts". A task with only `repository` is not
//! judged here.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use bongos_graph_model::repos::{naming_problems, repositories_of};
use bongos_project_repo::{CheckInput, CheckOutcome, CheckPhase, LandingCheck};
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_project_repo_model::{DefinitionTree, TaskDefinition};
use futures::FutureExt as _;
use futures::future::BoxFuture;

/// The name of the check.
pub const REPOSITORIES_CHECK: &str = "repositories-valid";

/// The names of this machine's `work.repositories`, kept current by the app. Cloning shares them.
#[derive(Clone, Default)]
pub struct MachineRepositories(Arc<Mutex<Vec<String>>>);

impl MachineRepositories {
    pub fn new(names: Vec<String>) -> Self {
        Self(Arc::new(Mutex::new(names)))
    }

    pub fn set(&self, names: Vec<String>) {
        *self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = names;
    }

    pub fn names(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

/// `repositories-valid`; see the module documentation.
pub struct RepositoriesValid {
    machine: MachineRepositories,
}

impl RepositoriesValid {
    pub fn new(machine: MachineRepositories) -> Self {
        Self { machine }
    }
}

impl LandingCheck for RepositoriesValid {
    fn name(&self) -> &str {
        REPOSITORIES_CHECK
    }

    fn phase(&self) -> CheckPhase {
        CheckPhase::InQueue
    }

    fn run(&self, input: CheckInput) -> BoxFuture<'static, CheckOutcome> {
        let outcome = match (
            DefinitionTree::parse_dir(&input.root.join(DEFINITIONS_DIR)),
            DefinitionTree::parse_dir(&input.master_root.join(DEFINITIONS_DIR)),
        ) {
            (Ok(new), master) => {
                let master = master.unwrap_or_default();
                // A repository the project declares travels with it, so it is known here.
                let mut machine = self.machine.names();
                for declared in bongos_project_repo_model::declared_repositories(input.project) {
                    if !machine.contains(&declared.name) {
                        machine.push(declared.name);
                    }
                }
                CheckOutcome::from_refusals(refusals(
                    &new,
                    &master,
                    &input.project.repositories,
                    &machine,
                    &|task| input.live.started(task),
                ))
            }
            // The definitions check refuses a tree that does not parse.
            (Err(_), _) => CheckOutcome::Pass,
        };
        std::future::ready(outcome).boxed()
    }
}

/// What is wrong with the repositories of the tasks of `new` that differ from `master`, one line
/// each. `project` is the change's `project.toml` list, `machine` this machine's names.
pub fn refusals(
    new: &DefinitionTree,
    master: &DefinitionTree,
    project: &[String],
    machine: &[String],
    started: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let mut refusals = Vec::new();
    for node in new.nodes() {
        let task = &node.definition;
        let before = master.task(&task.id);
        if before.is_some_and(|before| same_repositories(before, task)) {
            continue;
        }
        let listed = &task.repositories;
        let had_list = before.is_some_and(|before| !before.repositories.is_empty());
        if listed.is_empty() && !had_list {
            continue;
        }
        for problem in naming_problems(task.repository.as_deref(), listed) {
            refusals.push(format!("{}: {problem}", task.id));
        }
        for name in listed {
            if !project.contains(name) {
                refusals.push(format!(
                    "{}: repository {name} is not in the project's repositories",
                    task.id
                ));
            }
            if !machine.contains(name) {
                refusals.push(format!(
                    "{}: repository {name} is not in work.repositories on this machine",
                    task.id
                ));
            }
        }
        if let Some(before) = before
            && started(&task.id)
        {
            if effective(before) != effective(task) {
                refusals.push(format!(
                    "{} has started; change its repositories before it starts",
                    task.id
                ));
            } else if primary(before) != primary(task) {
                refusals.push(format!(
                    "{} has started; change its primary repository before it starts",
                    task.id
                ));
            }
        }
    }
    refusals
}

fn same_repositories(a: &TaskDefinition, b: &TaskDefinition) -> bool {
    a.repository == b.repository && a.repositories == b.repositories
}

/// The primary repository of a definition: the first it works in.
fn primary(definition: &TaskDefinition) -> Option<String> {
    repositories_of(definition.repository.as_deref(), &definition.repositories)
        .into_iter()
        .next()
}

/// The set of repositories a definition works in.
fn effective(definition: &TaskDefinition) -> BTreeSet<String> {
    repositories_of(definition.repository.as_deref(), &definition.repositories)
        .into_iter()
        .collect()
}

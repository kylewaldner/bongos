//! The task of a branch job that runs checks away from the Work tree: an ephemeral
//! [`TaskChecks`] over a worktree of a clone, whose records go to a throwaway state store under
//! the job's scratch folder and never to the project's state.
//!
//! [`open`] builds it, with the store, and hands back the [`PreparedRun`] that
//! [`crate::ChecksEngine::run_prepared`] runs. The store's host lock is held by its writer and
//! goes with it; the store itself goes with the scratch folder. One scratch folder holds one
//! store: a second [`open`] over it while the first writer lives is refused.
//!
//! The store is seeded with the flake-rate history the request carried ([`history_toml`]), so
//! the rate threshold reads in the branch what a run at the fan's start would. Every entry the
//! run appends beyond the seed is journaled whole ([`appended`]), so the bundle carries what the
//! history window would otherwise have cut.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context as _;
use bongos_checks_model::bundle::HistoryEntry;
use bongos_checks_model::effective::run_set;
use bongos_checks_model::flaky::{FlakeHistory, Platform, Registry};
use bongos_project_repo::{Location, ProjectRepo, StateApplyHooks, StateStore, StateWriter};
use gpui::App;
use serde::{Deserialize, Serialize};

use crate::definitions::named_sets;
use crate::engine::{PreparedRun, Refusal};
use crate::flaky_history::append_outcomes_in;
use crate::flaky_state::{AppendedRow, get_appended, put_appended};
use crate::pin::master_definitions;
use crate::task_source::{TREE_KEYS_FOLDER, TaskChecks, effective_set_of};
use crate::task_tree::TaskTree;

/// The folder under the scratch folder holding the throwaway state store.
pub const STATE_FOLDER: &str = "checks-state";
/// The folder under the scratch folder the synthetic project location points into.
const PROJECT_FOLDER: &str = "checks-project";
/// The folder under the scratch folder holding the task's output.
const OUTPUT_FOLDER: &str = "checks-output";

/// What a branch job knows of the task whose checks it runs.
#[derive(Clone)]
pub struct EphemeralTask {
    /// The id of the run's real task, so the records carry it.
    pub task: Option<String>,
    /// A project run's subject id ([`crate::subject::run_subject`]), whose records the run makes
    /// in place of a task's; it takes `set`'s checks at the project's master.
    pub subject: Option<String>,
    /// The named check set a subject runs.
    pub set: Option<String>,
    /// The task's own repository, as `work.repositories` names it: the one `tree` is of.
    pub repo: Option<String>,
    /// The task's base branch, for checks that run on the base tree.
    pub base_branch: Option<String>,
    /// The worktree the checks run in: a linked worktree of `code_repository`.
    pub tree: PathBuf,
    /// The project repository whose main holds the definitions and the flaky registry.
    pub project: Option<ProjectRepo>,
    /// The primary checkout `tree` is a linked worktree of.
    pub code_repository: PathBuf,
    /// The job's own folder: the output, the tree-key index and the throwaway store go here.
    pub scratch: PathBuf,
    /// The frozen flake-rate history, as [`history_toml`] writes it; `None` or empty seeds
    /// nothing.
    pub history: Option<String>,
    /// The complete environment the checks' processes start from ([`PreparedRun::env`]); `None`
    /// is bongos's own.
    pub env: Option<Vec<(String, String)>>,
}

/// The TOML form of a frozen flake-rate history.
#[derive(Default, Serialize, Deserialize)]
struct FrozenHistory {
    /// Each test signature's outcomes, oldest first, `true` when the test flaked.
    #[serde(default)]
    tests: BTreeMap<String, Vec<bool>>,
}

/// A frozen history as it is read back: each test signature's outcomes, oldest first.
pub type FrozenOutcomes = BTreeMap<String, Vec<bool>>;

/// The TOML text [`open`] reads as `history`: each test is written under its signature on the
/// default platform, as the store keeps it.
pub fn history_toml(history: &FlakeHistory) -> String {
    let tests = history
        .iter()
        .map(|(id, outcomes)| {
            (
                Registry::signature(id, Platform::default()),
                outcomes.clone(),
            )
        })
        .collect();
    toml::to_string(&FrozenHistory { tests }).unwrap_or_default()
}

/// Parses a frozen history; empty text is an empty history.
pub fn parse_history(text: &str) -> anyhow::Result<FrozenOutcomes> {
    if text.trim().is_empty() {
        return Ok(FrozenOutcomes::new());
    }
    let frozen: FrozenHistory = toml::from_str(text).context("parsing the frozen flake history")?;
    Ok(frozen.tests)
}

/// The prepared run of `spec`'s task (or subject) on its tree, with its throwaway store open and
/// seeded. Refused, with nothing run, when the spec names neither a task nor a subject, no
/// project, a subject without a known set, or when the store cannot be opened or seeded.
pub fn open(spec: EphemeralTask, cx: &App) -> Result<PreparedRun, Refusal> {
    let _ = cx;
    let subject = spec.subject.clone().filter(|subject| !subject.is_empty());
    let Some(task_id) = subject
        .clone()
        .or_else(|| spec.task.clone().filter(|task| !task.is_empty()))
    else {
        return Err(Refusal::NotPrepared {
            task: "the branch".to_string(),
            why: "the request names no task".to_string(),
        });
    };
    let refused = |why: String| Refusal::NotPrepared {
        task: task_id.clone(),
        why,
    };
    let Some(project) = spec.project.clone() else {
        return Err(refused(
            "the request names no project repository".to_string(),
        ));
    };
    let set = match subject {
        Some(_) => {
            let Some(name) = spec.set.as_deref().filter(|set| !set.is_empty()) else {
                return Err(refused("the request names no check set".to_string()));
            };
            run_set(&named_sets(&master_definitions(&project)), name).ok_or_else(|| {
                Refusal::UnknownSet {
                    set: name.to_string(),
                }
            })?
        }
        None => effective_set_of(&project, &task_id, &|_| false)
            .ok_or_else(|| refused("the project's definitions do not parse".to_string()))?,
    };
    let history = parse_history(spec.history.as_deref().unwrap_or_default())
        .map_err(|error| refused(format!("{error:#}")))?;
    let state = open_store(&project, &spec)
        .map_err(|error| refused(format!("opening the checks state: {error:#}")))?;
    seed(&state, &history).map_err(|error| refused(format!("{error:#}")))?;
    let task = TaskChecks {
        task_id: task_id.clone(),
        name: task_id,
        repo: spec.repo.filter(|repo| !repo.is_empty()),
        worktree: Some(spec.tree.clone()),
        set,
        project,
        base_branch: spec.base_branch.filter(|base| !base.is_empty()),
        output_dir: spec.scratch.join(OUTPUT_FOLDER),
        index_dir: spec.scratch.join(TREE_KEYS_FOLDER),
        code_repositories: vec![spec.code_repository],
        state: Some(state),
    };
    Ok(PreparedRun {
        task,
        tree: TaskTree {
            path: spec.tree,
            run: None,
        },
        file_flaky: false,
        env: spec.env,
        rerun_by: None,
    })
}

/// The throwaway store at `scratch/checks-state`, over a location with the project's id whose
/// every part is under the scratch folder, running no state hook.
fn open_store(project: &ProjectRepo, spec: &EphemeralTask) -> anyhow::Result<Arc<StateWriter>> {
    let folder = spec.scratch.join(PROJECT_FOLDER);
    let state = spec.scratch.join(STATE_FOLDER);
    std::fs::create_dir_all(&state).with_context(|| format!("creating {}", state.display()))?;
    let location = Location {
        id: project.location().id.clone(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state,
        folder,
        remote: None,
        converted_from: None,
    };
    let writer = StateStore::open_writer_with_hooks(&location, &StateApplyHooks::default())?;
    Ok(Arc::new(writer))
}

/// Appends each test's frozen outcomes to the empty store, keeping all of them, then starts the
/// journal of what the run appends beyond them ([`appended`]).
fn seed(state: &StateWriter, history: &FrozenOutcomes) -> anyhow::Result<()> {
    let outcomes: Vec<(String, bool)> = history
        .iter()
        .flat_map(|(signature, outcomes)| {
            outcomes
                .iter()
                .map(move |flaked| (signature.clone(), *flaked))
        })
        .collect();
    state
        .transact(|tx| {
            append_outcomes_in(tx, &outcomes, u32::MAX)?;
            put_appended(tx, &AppendedRow::default())
        })
        .context("seeding the flake history")
}

/// The rate-history entries appended to the store [`open`] made, beyond its seed, in order.
pub fn appended(state: &StateWriter) -> anyhow::Result<Vec<HistoryEntry>> {
    let journal = state.read(get_appended)?;
    Ok(journal.map(|row| row.entries).unwrap_or_default())
}

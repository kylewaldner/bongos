//! The checks subject of a project run: a run that works on a project rather than a task. Its
//! checks are a named set read at the project's master pin (never from the run's tree), run in
//! the run's worktree (or a fan-out branch's), and their records go to the project's state store
//! under the subject id [`run_subject`], each carrying the run id, so none ever satisfies a task
//! row or ticks a task.
//!
//! [`open`] builds the [`PreparedRun`] that [`ChecksEngine::run_prepared`] runs; the engine keeps
//! one live run per subject as it does per task.

use std::sync::Arc;

use bongos_checks_model::effective::{Applicability, NamedSets, run_set};
use bongos_project_repo::{ProjectRepo, StateWriter};
use bongos_workflow_model::NodeKey;
use gpui::App;
use settings::Settings as _;

use crate::definitions::named_sets;
use crate::engine::{ChecksEngine, PreparedRun, Refusal, plan_rows};
use crate::pin::master_definitions;
use crate::settings::TaskChecksSettings;
use crate::subject::run_subject;
use crate::task_source::{TREE_KEYS_FOLDER, TaskChecks};
use crate::task_tree::{ProjectRunTree, TaskTree};

/// Why a project run has no tree to check: it works in its own work directory.
pub const NO_CODE_TREE: &str = "the run has no code tree";
/// Why a project run has no tree to check yet: its worktree waits behind a gate.
pub const TREE_NOT_MADE: &str = "the run's tree is not made yet";

/// The prepared run of the checks of set `set` for node `key` of project run `run`. Refused,
/// with nothing run, when `run` is no project run, its project is not open, the set does not
/// exist or has no checks, or the run has no code tree to check.
pub fn open(
    engine: &ChecksEngine,
    run: &str,
    key: &NodeKey,
    set: &str,
    cx: &App,
) -> Result<PreparedRun, Refusal> {
    let subject = run_subject(run);
    let not_prepared = |why: &str| Refusal::NotPrepared {
        task: subject.clone(),
        why: why.to_string(),
    };
    let facts = engine
        .runs
        .project_run(run, cx)
        .ok_or_else(|| not_prepared("it is not a project run"))?;
    let project = project_of(engine, &facts, &subject, cx)?;
    let rows = run_set(&named_sets(&master_definitions(&project)), set).ok_or_else(|| {
        Refusal::UnknownSet {
            set: set.to_string(),
        }
    })?;
    let path = match (&facts.path, &facts.repo) {
        (Some(path), _) => path.clone(),
        (None, None) => return Err(not_prepared(NO_CODE_TREE)),
        (None, Some(_)) => return Err(not_prepared(TREE_NOT_MADE)),
    };
    let tree = match key.branch.last() {
        None => TaskTree {
            path,
            run: Some(run.to_string()),
        },
        // Never the run's own worktree in a branch's stead.
        Some((fan, index)) => engine
            .runs
            .branch_worktree(run, fan, *index, cx)
            .filter(|path| path.is_dir())
            .map(|path| TaskTree {
                path,
                run: Some(run.to_string()),
            })
            .ok_or_else(|| Refusal::NoTree {
                task: subject.clone(),
            })?,
    };
    let repo = facts.repo.as_ref().map(|repo| {
        engine.source.repository_name(repo, cx).unwrap_or_else(|| {
            repo.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
    });
    let mut code_repositories = engine.source.code_repositories(cx);
    if let Some(repo) = &facts.repo
        && !code_repositories.contains(repo)
    {
        code_repositories.push(repo.clone());
    }
    let settings = TaskChecksSettings::get_global(cx);
    let task = TaskChecks {
        task_id: subject.clone(),
        name: subject.clone(),
        repo,
        worktree: Some(tree.path.clone()),
        set: rows,
        base_branch: facts.base.filter(|base| !base.is_empty()),
        output_dir: settings.output_folder(&project.location().files, &subject),
        index_dir: settings.scratch_folder().join(TREE_KEYS_FOLDER),
        code_repositories,
        project,
        state: None,
    };
    if let Err(Refusal::NoChecks { .. }) = plan_rows(&task, None) {
        return Err(Refusal::NoChecks {
            task: format!("check set '{set}'"),
        });
    }
    Ok(PreparedRun {
        task,
        tree,
        file_flaky: true,
        env: None,
    })
}

/// The open project repository of `facts`' project, or the refusal naming `subject`.
fn project_of(
    engine: &ChecksEngine,
    facts: &ProjectRunTree,
    subject: &str,
    cx: &App,
) -> Result<ProjectRepo, Refusal> {
    engine
        .source
        .project_of_task(&facts.project, cx)
        .ok_or_else(|| Refusal::NoState {
            task: subject.to_string(),
        })
}

impl ChecksEngine {
    /// The writer of the project's checks state for project run `run`, with no tree needed:
    /// what reading or cleaning up the subject's records needs once its worktree is gone.
    /// Refused when `run` is no project run, or its project is not open or has no state store.
    pub fn run_writer(&self, run: &str, cx: &App) -> Result<Arc<StateWriter>, Refusal> {
        let subject = run_subject(run);
        let project = self.run_project(run, &subject, cx)?;
        writer_of_project(&project, subject)
    }

    /// The subject of project run `run` as a task with no tree, and the writer of its project's
    /// checks state: what freezing a branch's rate history or adopting its records needs. Its
    /// rows are the set `set` at the project's master, or with `None` every named set's checks
    /// (the first set naming a check gives its row). Refused when the engine recorded no
    /// project for `run`, its project is not open or has no state store, and when the named set
    /// does not exist. The run's project is read without the workflow engine's lock on its runs
    /// ([`RunWorktrees::project_of_run`]): the engine asks for the freeze of a spread fan while it
    /// holds that lock, and taking it again here would never return.
    ///
    /// [`RunWorktrees::project_of_run`]: crate::task_tree::RunWorktrees::project_of_run
    pub fn run_task_and_writer(
        &self,
        run: &str,
        set: Option<&str>,
        cx: &App,
    ) -> Result<(TaskChecks, Arc<StateWriter>), Refusal> {
        let subject = run_subject(run);
        let project_id = self
            .runs
            .project_of_run(run, cx)
            .ok_or_else(|| Refusal::NotPrepared {
                task: subject.clone(),
                why: "it is not a project run".to_string(),
            })?;
        let project = self
            .source
            .project_of_task(&project_id, cx)
            .ok_or_else(|| Refusal::NoState {
                task: subject.clone(),
            })?;
        let writer = writer_of_project(&project, subject.clone())?;
        let sets = named_sets(&master_definitions(&project));
        let rows = match set {
            Some(set) => run_set(&sets, set).ok_or_else(|| Refusal::UnknownSet {
                set: set.to_string(),
            })?,
            None => {
                let empty = NamedSets::parse([(format!("{subject}.toml"), String::new())]);
                let mut all = run_set(&empty, &subject).ok_or(Refusal::NoChecks {
                    task: subject.clone(),
                })?;
                for name in sets.names() {
                    for row in run_set(&sets, name).map(|set| set.rows).unwrap_or_default() {
                        if !all.rows.iter().any(|kept| kept.decl.name == row.decl.name) {
                            all.rows.push(row);
                        }
                    }
                }
                if !all.rows.is_empty() {
                    all.applicability = Applicability::Checks;
                }
                all
            }
        };
        let settings = TaskChecksSettings::get_global(cx);
        let task = TaskChecks {
            task_id: subject.clone(),
            name: subject.clone(),
            repo: None,
            worktree: None,
            set: rows,
            base_branch: None,
            output_dir: settings.output_folder(&project.location().files, &subject),
            index_dir: settings.scratch_folder().join(TREE_KEYS_FOLDER),
            code_repositories: Vec::new(),
            project,
            state: None,
        };
        Ok((task, writer))
    }

    /// The open project repository of project run `run`, whose subject is `subject`.
    fn run_project(&self, run: &str, subject: &str, cx: &App) -> Result<ProjectRepo, Refusal> {
        let facts = self
            .runs
            .project_run(run, cx)
            .ok_or_else(|| Refusal::NotPrepared {
                task: subject.to_string(),
                why: "it is not a project run".to_string(),
            })?;
        project_of(self, &facts, subject, cx)
    }
}

/// The writer of `project`'s checks state, or the refusal naming `subject`.
fn writer_of_project(project: &ProjectRepo, subject: String) -> Result<Arc<StateWriter>, Refusal> {
    project
        .state()
        .and_then(|state| state.writer().cloned())
        .ok_or(Refusal::NoState { task: subject })
}

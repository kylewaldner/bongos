use super::*;
use bongos_workflow_model::Event;

impl<R: Runner> Lifecycle<R> {
    /// The replayed state of the current attempt of `run`.
    pub fn state(&self, run: &str) -> Option<RunState> {
        self.runtime.state(run)
    }

    pub fn status(&self, run: &str) -> Option<RunStatus> {
        self.state(run).map(|state| RunStatus::of(&state))
    }

    /// The run worktree of the current attempt of `run`.
    pub fn worktree(&self, run: &str) -> Option<&RunWorktree> {
        self.entry(run).ok().map(|entry| &entry.worktree)
    }

    /// The directory of `run`'s record (`<task dir>/runs/<id>`).
    pub fn run_dir(&self, run: &str) -> Option<&Path> {
        self.entry(run).ok().map(|entry| entry.dir.as_path())
    }

    /// The record of `run` as written to `run.toml`.
    pub fn record(&self, run: &str) -> Option<&RunToml> {
        self.entry(run).ok().map(|entry| &entry.record)
    }

    /// The task `run` belongs to.
    pub fn task_of(&self, run: &str) -> Option<&str> {
        self.entry(run).ok().map(|entry| entry.task_id.as_str())
    }

    /// The run and task a detached built-in is adopted for: a project run's task id is empty, so
    /// its subject has no task, as does a run this does not know.
    pub(crate) fn node_subject(&self, run: &str) -> crate::builtin_nodes::NodeSubject {
        crate::builtin_nodes::NodeSubject {
            run: run.to_string(),
            task: self
                .task_of(run)
                .filter(|task| !task.is_empty())
                .map(str::to_string),
        }
    }

    /// What a project run works on and where; `None` for a task run, or a run it does not know.
    pub fn project_run(&self, run: &str) -> Option<ProjectRunFacts> {
        let entry = self.entry(run).ok()?;
        let bongos_workflow_model::record::RunSubject::Project { id } = &entry.record.subject
        else {
            return None;
        };
        let (repo, base) = match &entry.record.tree {
            Some(RunTreeRecord::Repository { repo, base, .. }) => {
                (Some(repo.clone()), Some(base.clone()))
            }
            _ => (None, None),
        };
        let path = match &entry.record.tree {
            Some(RunTreeRecord::Work) => None,
            _ => Some(entry.worktree.path.clone()).filter(|path| !path.as_os_str().is_empty()),
        };
        Some(ProjectRunFacts {
            project: id.clone(),
            path,
            repo,
            base,
        })
    }

    /// The active run of `task_id`, if any.
    pub fn active_run_id(&self, task_id: &str) -> Option<RunId> {
        self.runs
            .iter()
            .filter(|entry| entry.task_id == task_id)
            .find(|entry| self.status(&entry.id).is_some_and(RunStatus::is_active))
            .map(|entry| entry.id.clone())
    }

    /// Every run, active or finished, in start order.
    pub fn all_runs(&self) -> Vec<RunId> {
        self.runs.iter().map(|entry| entry.id.clone()).collect()
    }

    /// Every active run, in start order.
    pub fn active_runs(&self) -> Vec<RunId> {
        self.runs
            .iter()
            .filter(|entry| self.status(&entry.id).is_some_and(RunStatus::is_active))
            .map(|entry| entry.id.clone())
            .collect()
    }

    /// Whether `run` is a test-mode run, by its record (a run this process drives, or one it
    /// shows for another); `false` for a run it does not know.
    pub fn is_test_run(&self, run: &str) -> bool {
        self.record(run)
            .or_else(|| self.shown_record(run))
            .is_some_and(RunToml::is_test_mode)
    }

    /// The active runs a lane may see, pick or count, in start order: every active run but a
    /// test-mode one, which no lane ever picks up.
    pub fn lane_runs(&self) -> Vec<RunId> {
        self.active_runs()
            .into_iter()
            .filter(|run| !self.is_test_run(run))
            .collect()
    }

    /// Every run that moves on by itself (see [`RunStatus::progresses_alone`]), in start order.
    pub fn progressing_runs(&self) -> Vec<RunId> {
        self.runs
            .iter()
            .filter(|entry| {
                self.status(&entry.id)
                    .is_some_and(RunStatus::progresses_alone)
            })
            .map(|entry| entry.id.clone())
            .collect()
    }

    /// The active run of `task_id` as the `workflows` live-modes source reports it.
    pub fn active_run(&self, task_id: &str) -> Option<ActiveRun> {
        let id = self.active_run_id(task_id)?;
        let state = self.state(&id)?;
        let entry = self.entry(&id).ok()?;
        let past_runs = self
            .runs
            .iter()
            .filter(|other| other.task_id == task_id && other.id != id)
            .count();
        Some(ActiveRun {
            workflow: entry.record.workflow.clone(),
            status: RunStatus::of(&state).label().to_string(),
            step: step_names(&state),
            past_runs,
        })
    }

    /// The open gates of `run`.
    pub fn open_gates(&self, run: &str) -> Vec<NodeKey> {
        self.state(run)
            .map(|state| state.open_gates.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// The open start gates of built-ins in `run`, the gates `workflow: cancel gate` cancels.
    pub fn start_gates(&self, run: &str) -> Vec<NodeKey> {
        self.state(run)
            .map(|state| {
                state
                    .person_only_gates
                    .iter()
                    .filter(|key| state.open_gates.contains_key(*key))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The task checkout `run` was started from (its worktree and branch).
    pub fn task_checkout(&self, run: &str) -> Option<&TaskCheckout> {
        self.entry(run).ok().map(|entry| &entry.task)
    }

    /// The directory of the current attempt of `run`.
    pub fn current_attempt_dir(&self, run: &str) -> Option<PathBuf> {
        self.entry(run).ok().map(RunEntry::attempt_dir)
    }

    /// Every run shown in the views, in start order: the runs this process drives, then those it
    /// reads for another process ([`Self::observe_runs`]).
    pub fn shown_runs(&self) -> Vec<RunId> {
        self.runs
            .iter()
            .chain(self.observed.iter().map(|observed| &observed.entry))
            .map(|entry| entry.id.clone())
            .collect()
    }

    /// Every active run of [`Self::shown_runs`], in that order.
    pub fn shown_active_runs(&self) -> Vec<RunId> {
        self.shown_runs()
            .into_iter()
            .filter(|run| {
                self.shown_state(run)
                    .is_some_and(|state| RunStatus::of(&state).is_active())
            })
            .collect()
    }

    /// Whether `run` is one another process drives, shown here from its records.
    pub fn is_observed(&self, run: &str) -> bool {
        self.observed_run(run).is_some()
    }

    /// A run this process drives, for the reads the views share with [`Self::shown`]; `None` for
    /// a run it does not drive (an observed one too).
    pub(crate) fn run(&self, run: &str) -> Option<ShownRun<'_>> {
        let entry = self.runs.iter().find(|entry| entry.id == run)?;
        let state = self.runtime.state(run)?;
        Some(ShownRun::Driven(
            entry,
            state,
            self.runtime.definition(run),
            self.runtime.events(run).unwrap_or_default(),
        ))
    }

    /// A run shown in the views: one this process drives, else one it reads for another process.
    pub(crate) fn shown(&self, run: &str) -> Option<ShownRun<'_>> {
        self.run(run)
            .or_else(|| self.observed_run(run).map(ShownRun::Observed))
    }

    /// [`Self::state`] of a shown run: for one another process drives, its log as last read.
    pub fn shown_state(&self, run: &str) -> Option<RunState> {
        self.shown(run).map(ShownRun::into_state)
    }

    /// The branches of a shown run's placed fans (see [`crate::runs_panel::branch_jobs`]), with no
    /// links: for a run another process drives, from its log as last read.
    pub fn shown_branches(&self, run: &str) -> Vec<crate::runs_panel::BranchJob> {
        self.shown(run)
            .map(|run| run.branches())
            .unwrap_or_default()
    }

    /// The definition a shown run runs on.
    pub fn shown_definition(&self, run: &str) -> Option<&Definition> {
        self.shown(run).and_then(|run| run.definition())
    }

    /// [`Self::record`] of a shown run.
    pub fn shown_record(&self, run: &str) -> Option<&RunToml> {
        self.shown(run).map(|run| run.record())
    }

    /// [`Self::task_of`] of a shown run.
    pub fn shown_task_of(&self, run: &str) -> Option<&str> {
        self.shown(run).map(|run| run.task_of())
    }

    /// [`Self::task_checkout`] of a shown run.
    pub fn shown_task_checkout(&self, run: &str) -> Option<&TaskCheckout> {
        self.shown(run).map(|run| run.task_checkout())
    }

    /// [`Self::worktree`] of a shown run.
    pub fn shown_worktree(&self, run: &str) -> Option<&RunWorktree> {
        self.shown(run).map(|run| run.worktree())
    }

    /// [`Self::current_attempt_dir`] of a shown run.
    pub fn shown_attempt_dir(&self, run: &str) -> Option<PathBuf> {
        self.shown(run).map(|run| run.attempt_dir())
    }

    pub(super) fn observed_run(&self, run: &str) -> Option<&ObservedRun> {
        self.observed
            .iter()
            .find(|observed| observed.entry.id == run)
    }
}

/// A run shown in the views, read the same way whoever drives it.
pub(crate) enum ShownRun<'a> {
    /// A run this process drives: its entry, its replayed state, its definition and its log.
    Driven(&'a RunEntry, RunState, Option<&'a Definition>, &'a [Event]),
    /// A run another process drives, read from its records.
    Observed(&'a ObservedRun),
}

impl<'a> ShownRun<'a> {
    fn entry(&self) -> &'a RunEntry {
        match self {
            ShownRun::Driven(entry, ..) => entry,
            ShownRun::Observed(observed) => &observed.entry,
        }
    }

    /// The replayed state; for an observed run, its log as last read.
    pub fn state(&self) -> &RunState {
        match self {
            ShownRun::Driven(_, state, ..) => state,
            ShownRun::Observed(observed) => &observed.state,
        }
    }

    pub(crate) fn into_state(self) -> RunState {
        match self {
            ShownRun::Driven(_, state, ..) => state,
            ShownRun::Observed(observed) => observed.state.clone(),
        }
    }

    pub fn record(&self) -> &'a RunToml {
        &self.entry().record
    }

    pub fn definition(&self) -> Option<&'a Definition> {
        match self {
            ShownRun::Driven(_, _, definition, _) => *definition,
            ShownRun::Observed(observed) => Some(&observed.definition),
        }
    }

    pub fn task_of(&self) -> &'a str {
        self.entry().task_id.as_str()
    }

    pub fn task_checkout(&self) -> &'a TaskCheckout {
        &self.entry().task
    }

    pub fn worktree(&self) -> &'a RunWorktree {
        &self.entry().worktree
    }

    pub fn attempt_dir(&self) -> PathBuf {
        self.entry().attempt_dir()
    }

    /// The branches of the placed fans (see [`crate::runs_panel::branch_jobs`]), with no links.
    pub fn branches(&self) -> Vec<crate::runs_panel::BranchJob> {
        match self {
            ShownRun::Driven(_, _, _, events) => {
                crate::runs_panel::branch_jobs(events, &|_, _| None)
            }
            ShownRun::Observed(observed) => observed.branches.clone(),
        }
    }
}

#[cfg(test)]
#[path = "reads_tests.rs"]
mod reads_tests;

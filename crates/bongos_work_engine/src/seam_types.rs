//! The types other features implement or receive through the work engine's extension points: blocker
//! sources, worktree root resolvers, project sources, definition writers and task start hooks. The
//! registries that hold them are in `registry_engine`, in [`WorkEngineExtensions`](crate::WorkEngineExtensions).
//!
//! Project sources and definition writers are read by the store's session on the background
//! executor, so they are `Send + Sync` and take no app context. A start hook works in other
//! repositories (a task's further code repositories, for example) on its own future, never on the
//! thread that started the task. A hook that fails does not undo the start: the start stands, and
//! says "started in <primary>; <repository> failed: <reason>".

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use bongos_project_repo::ProjectRepo;
use bongos_work_model::commands::{Change, Context};
use bongos_work_model::store::{Project, WorkTree};
use bongos_work_model::worktree_path::Source;
use bongos_work_model::{PersonAtKeyboard, TaskFile};
use futures::future::BoxFuture;
use gpui::App;

use crate::WriteError;
use crate::settings::Repository;

/// Where a blocker stands, as far as the source knows. Every field is optional; one the source
/// does not know is left out of the line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Standing {
    /// The lane that owns the blocker's top-level task.
    pub owner_lane: Option<String>,
    /// The owner record's state, such as `active`.
    pub owner_state: Option<String>,
    /// The blocker's active run.
    pub run: Option<String>,
    /// The node of that run in flight.
    pub node: Option<String>,
    /// Why nothing is working on the blocker now, when nothing is.
    pub picker_reason: Option<String>,
}

/// A source of [`Standing`]s.
pub trait BlockerSource {
    /// The standing of `task` of `project`, whose top-level task is `top`. `None` when the source
    /// knows nothing of it.
    fn standing(&self, project: &str, task: &str, top: &str, cx: &App) -> Option<Standing>;
}

/// One feature's worktree roots.
pub trait WorktreeRootResolver: Send + Sync {
    /// The worktree root template (with `{repo}` and `{slug}`) of `repo`'s worktrees in the
    /// project `project_id`, with the layer that set it; `None` leaves the decision to the next
    /// resolver and then to the settings.
    fn root(&self, project_id: &str, repo: &str, cx: &App) -> Option<(String, Source)>;
}

/// The id of a change waiting to land.
pub type ChangeId = String;

/// What a write did.
#[derive(Clone, Debug, PartialEq)]
pub enum WriteOutcome {
    /// The change is written and the snapshot shows it.
    Applied(Change),
    /// The change waits to land; the snapshot shows it as pending.
    Landing { change: Change, change_id: ChangeId },
}

impl WriteOutcome {
    pub fn change(&self) -> &Change {
        match self {
            WriteOutcome::Applied(change) | WriteOutcome::Landing { change, .. } => change,
        }
    }

    pub fn into_change(self) -> Change {
        match self {
            WriteOutcome::Applied(change) | WriteOutcome::Landing { change, .. } => change,
        }
    }
}

/// A source of loaded new-format projects.
pub trait ProjectSource: Send + Sync + 'static {
    fn name(&self) -> &str;

    /// The projects as they are now. Called on the background executor on every reload.
    fn projects(&self) -> Vec<Project>;
}

/// A writer of changes in new-format projects.
pub trait DefinitionWriter: Send + Sync + 'static {
    fn name(&self) -> &str;

    /// Whether `change`, computed on `tree`, writes anything this writer is responsible for.
    fn owns(&self, tree: &WorkTree, change: &Change) -> bool;

    /// Writes `change`. `attestation` is the person marker the write's context held, moved out
    /// before the command ran, for the approval of a landing. Called on the background executor.
    fn write(
        &self,
        tree: &WorkTree,
        ctx: &Context,
        attestation: Option<PersonAtKeyboard>,
        change: Change,
    ) -> Result<WriteOutcome, WriteError>;
}

/// A start that succeeded, as the hooks see it.
#[derive(Clone)]
pub struct TaskStarted {
    pub task_id: String,
    /// The task's slug, as its worktree folder is named.
    pub slug: String,
    /// The primary repository's name.
    pub repository: String,
    pub branch: String,
    /// What the branch was cut from; `None` for a PR's head.
    pub base: Option<String>,
    pub base_sha: Option<String>,
    /// The worktree made; `None` for a start that cut the branch alone.
    pub worktree: Option<PathBuf>,
    /// The task as the start read it.
    pub file: TaskFile,
    /// The open project repository the task belongs to; `None` for a task of the old layout or of
    /// a repository that is not open.
    pub project: Option<ProjectRepo>,
    /// `work.repositories` when the start was planned.
    pub repositories: Vec<Repository>,
    /// `work.default_worktree_root` when the start was planned.
    pub default_worktree_root: Option<String>,
    /// The worktree root a registered resolver (`WorktreeRootResolvers`: a project's, a profile's
    /// or a lane's) gave each repository of `repositories` in the task's project, by name, when
    /// the start was planned; it wins over the repository's own root and the default.
    pub root_overrides: BTreeMap<String, String>,
    pub home: PathBuf,
    /// The central worktree directory.
    pub central: PathBuf,
}

impl TaskStarted {
    /// Whether the start made a worktree, not only a branch.
    pub fn made_worktree(&self) -> bool {
        self.worktree.is_some()
    }
}

impl fmt::Debug for TaskStarted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TaskStarted")
            .field("task_id", &self.task_id)
            .field("slug", &self.slug)
            .field("repository", &self.repository)
            .field("branch", &self.branch)
            .field("base", &self.base)
            .field("base_sha", &self.base_sha)
            .field("worktree", &self.worktree)
            .field(
                "project",
                &self.project.as_ref().map(|repo| repo.location().id.clone()),
            )
            .finish_non_exhaustive()
    }
}

/// Why a hook failed: the repository it failed in and the reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartHookFailure {
    pub repository: String,
    pub reason: String,
}

/// Work done after a start succeeded.
pub trait TaskStartHook: Send + Sync {
    /// Runs after `started` succeeded; an `Err` is reported with the start and does not undo it.
    fn after_start(&self, started: TaskStarted)
    -> BoxFuture<'static, Result<(), StartHookFailure>>;
}

/// "started in <primary>; <repository> failed: <reason>".
pub fn failure_message(primary: &str, failure: &StartHookFailure) -> String {
    format!(
        "started in {primary}; {} failed: {}",
        failure.repository, failure.reason
    )
}

//! What runs after a task started: `task: start` (a branch and a worktree) and a lane's
//! branch-only start each run the registered [`TaskStartHook`]s once their own work succeeded.
//! A hook works in other repositories (a task's further code repositories, for example) on its
//! own future, never on the thread that started the task. A hook that fails does not undo the
//! start: the start stands, and says "started in <primary>; <repository> failed: <reason>".

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use bongos_project_repo::ProjectRepo;
use bongos_work_model::TaskFile;
use futures::future::BoxFuture;
use gpui::{App, Global};

use crate::settings::Repository;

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

/// The hooks registered in the app, a global, so each app (and each test) has its own.
#[derive(Clone, Default)]
pub struct TaskStartHooks {
    hooks: Vec<Arc<dyn TaskStartHook + Send + Sync>>,
}

impl Global for TaskStartHooks {}

impl TaskStartHooks {
    pub fn register(hook: Arc<dyn TaskStartHook + Send + Sync>, cx: &mut App) {
        cx.default_global::<Self>().hooks.push(hook);
    }

    /// A registry of `hooks` alone, outside any app.
    pub fn of(hooks: impl IntoIterator<Item = Arc<dyn TaskStartHook + Send + Sync>>) -> Self {
        Self {
            hooks: hooks.into_iter().collect(),
        }
    }

    /// The hooks registered in `cx`'s app now, to run off the main thread.
    pub fn registered(cx: &App) -> Self {
        cx.try_global::<Self>().cloned().unwrap_or_default()
    }

    /// Runs every hook in turn after `started`; the message to show when one failed, after
    /// which the rest do not run.
    pub async fn run(self, started: TaskStarted) -> Option<String> {
        for hook in self.hooks {
            if let Err(failure) = hook.after_start(started.clone()).await {
                return Some(failure_message(&started.repository, &failure));
            }
        }
        None
    }
}

/// "started in <primary>; <repository> failed: <reason>".
pub fn failure_message(primary: &str, failure: &StartHookFailure) -> String {
    format!(
        "started in {primary}; {} failed: {}",
        failure.repository, failure.reason
    )
}

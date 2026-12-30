//! The start hook of a task with several code repositories ([`ExtraRepositories`]): after the
//! primary started, each repository after the first in `repositories` gets the same branch name,
//! cut from that repository's base, and, unless the start cut the branch alone, a worktree where
//! `work.repositories` says that repository's worktrees go. Each repository's work is recorded as
//! a `repos` row once it is made, so a retry skips what is recorded and resumes with the rest. A
//! failure removes what this run made (the branches, worktrees and rows of that and earlier
//! repositories) and leaves the primary started. The hook takes no lock; git runs as a child
//! process awaited on the hook's own future.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use bongos_graph_model::repos::{REPOS_NAMESPACE, RepoWork, repo_key, task_repositories};
use bongos_project_repo::StateWriter;
use bongos_work_engine::settings::Repository;
use bongos_work_engine::start_hooks::StartHookFailure;
use bongos_work_engine::start_hooks::TaskStartHook;
use bongos_work_engine::start_hooks::TaskStarted;
use bongos_work_engine::worktrees_engine::exclude_for;
use bongos_work_engine::worktrees_engine::expand_home;
use bongos_work_model::worktree_path::{Configured, ResolveInput, TemplateLayer, resolve};
use futures::FutureExt as _;
use futures::future::BoxFuture;

/// The default branches tried, in turn, for a repository whose `origin/HEAD` is not set.
const DEFAULT_BRANCHES: [&str; 2] = ["main", "master"];

/// Starts a task in its repositories after the primary; see the module documentation.
#[derive(Clone, Default)]
pub struct ExtraRepositories {
    /// Variables set for every git it runs (tests isolate git's configuration with them).
    env: Vec<(OsString, OsString)>,
}

impl ExtraRepositories {
    /// The hook with `env` set for every git it runs.
    pub fn with_env(env: Vec<(OsString, OsString)>) -> Self {
        Self { env }
    }
}

impl TaskStartHook for ExtraRepositories {
    fn after_start(
        &self,
        started: TaskStarted,
    ) -> BoxFuture<'static, Result<(), StartHookFailure>> {
        let hook = self.clone();
        async move { hook.start(&started).await }.boxed()
    }
}

/// What this run made in one repository, to remove when a later step fails.
struct Made {
    repository: PathBuf,
    /// The branch, once this run made it (it did not exist before).
    branch: Option<String>,
    worktree: Option<PathBuf>,
    /// The directories this run made for the worktree, the deepest first.
    dirs: Vec<PathBuf>,
    row: Option<String>,
}

impl ExtraRepositories {
    /// Makes the work of every repository of the task after the primary.
    pub async fn start(&self, started: &TaskStarted) -> Result<(), StartHookFailure> {
        let names = task_repositories(&started.file);
        let Some(first_extra) = names.get(1) else {
            return Ok(());
        };
        let writer = match writer_of(started) {
            Ok(writer) => writer,
            Err(reason) => {
                return Err(StartHookFailure {
                    repository: first_extra.clone(),
                    reason,
                });
            }
        };
        let mut made: Vec<Made> = Vec::new();
        for name in &names[1..] {
            if let Err(reason) = self.start_one(started, &writer, name, &mut made).await {
                let undone = self.undo(&writer, made).await;
                let reason = match undone {
                    Ok(()) => reason,
                    Err(left) => format!("{reason}; {left}"),
                };
                return Err(StartHookFailure {
                    repository: name.clone(),
                    reason,
                });
            }
        }
        Ok(())
    }

    /// The step of the repository `name`: nothing when its row is there, else its branch (and
    /// worktree), then its row. What it made is recorded in `made` as soon as it exists, also when
    /// git made the branch and then failed.
    async fn start_one(
        &self,
        started: &TaskStarted,
        writer: &StateWriter,
        name: &str,
        made: &mut Vec<Made>,
    ) -> Result<(), String> {
        let key = repo_key(&started.task_id, name);
        let recorded = writer
            .read(|read| read.kv(REPOS_NAMESPACE).get(&key))
            .map_err(|error| format!("reading its record: {error:#}"))?;
        if recorded.is_some() {
            return Ok(());
        }
        let repository = started
            .repositories
            .iter()
            .find(|repository| repository.name == name)
            .ok_or_else(|| "it is not in work.repositories".to_string())?;
        let path = expand_home(&repository.path);
        let base = self.base(&path, started.base.as_deref()).await?;
        let base_sha = self
            .sha(&path, &base)
            .await
            .ok_or_else(|| format!("it has no branch {base} to start from"))?;
        let branch = started.branch.as_str();
        if self
            .git(
                &path,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{branch}"),
                ],
            )
            .await
            .is_ok()
        {
            return Err(format!(
                "the branch {branch} already exists there; nothing was created there"
            ));
        }
        let worktree = if started.made_worktree() {
            Some(worktree_path(started, repository)?)
        } else {
            None
        };
        made.push(Made {
            repository: path.clone(),
            branch: None,
            worktree: None,
            dirs: Vec::new(),
            row: None,
        });
        let this = made.last_mut().expect("just pushed");
        let made_it = match &worktree {
            Some(worktree) => {
                if std::fs::symlink_metadata(worktree).is_ok() {
                    return Err(format!(
                        "{} already exists; nothing was created there",
                        worktree.display()
                    ));
                }
                if let Some(parent) = worktree.parent() {
                    this.dirs = missing_dirs(parent);
                    std::fs::create_dir_all(parent)
                        .map_err(|error| format!("creating {}: {error}", parent.display()))?;
                }
                exclude_for(&path, worktree).map_err(|error| format!("{error:#}"))?;
                let worktree_text = worktree.to_string_lossy().into_owned();
                self.git(
                    &path,
                    &[
                        "worktree",
                        "add",
                        "-b",
                        branch,
                        "--",
                        &worktree_text,
                        &base_sha,
                    ],
                )
                .await
            }
            None => {
                self.git(
                    &path,
                    &[
                        "branch",
                        "--no-track",
                        "--end-of-options",
                        branch,
                        &base_sha,
                    ],
                )
                .await
            }
        };
        if let Err(reason) = made_it {
            // git may have made the branch, or the worktree too, before it failed; the branch
            // did not exist before, so whatever is there now is this run's to remove.
            if self.has_local_branch(&path, branch).await {
                this.branch = Some(branch.to_string());
            }
            this.worktree = worktree.filter(|worktree| worktree.exists());
            return Err(reason);
        }
        this.branch = Some(branch.to_string());
        this.worktree = worktree.clone();
        let row = RepoWork {
            branch: branch.to_string(),
            base,
            base_sha,
            worktree,
        };
        let value = toml::Value::try_from(&row).map_err(|error| error.to_string())?;
        writer
            .transact(|tx| tx.kv(REPOS_NAMESPACE).put(&key, value))
            .map_err(|error| format!("recording it: {error:#}"))?;
        this.row = Some(key);
        Ok(())
    }

    /// Removes what this run made, latest first: the rows, the worktrees, the branches and the
    /// directories made for the worktrees (when empty). What could not be removed, when something
    /// could not.
    async fn undo(&self, writer: &StateWriter, made: Vec<Made>) -> Result<(), String> {
        let mut left = Vec::new();
        for made in made.into_iter().rev() {
            if let Some(key) = &made.row
                && let Err(error) = writer.transact(|tx| tx.kv(REPOS_NAMESPACE).delete(key))
            {
                left.push(format!("the record {key} stays: {error:#}"));
            }
            if let Some(worktree) = &made.worktree {
                let text = worktree.to_string_lossy().into_owned();
                if let Err(error) = self
                    .git(
                        &made.repository,
                        &["worktree", "remove", "--force", "--", &text],
                    )
                    .await
                {
                    left.push(format!("the worktree {text} stays: {error}"));
                    continue;
                }
            }
            if let Some(branch) = &made.branch
                && let Err(error) = self
                    .git(&made.repository, &["branch", "-D", "--", branch])
                    .await
            {
                left.push(format!("the branch {branch} stays: {error}"));
            }
            // Only an empty directory is removed: anything since put in it is not this run's.
            for dir in &made.dirs {
                std::fs::remove_dir(dir).ok();
            }
        }
        if left.is_empty() {
            Ok(())
        } else {
            Err(left.join("; "))
        }
    }

    /// `primary_base` when the repository has that branch, else its default branch: what
    /// `origin/HEAD` names, else `main` or `master`. Never the branch its checkout is on, which may
    /// be anyone's work; with no default branch it refuses.
    async fn base(&self, repository: &Path, primary_base: Option<&str>) -> Result<String, String> {
        if let Some(base) = primary_base
            && self.has_local_branch(repository, base).await
        {
            return Ok(base.to_string());
        }
        if let Ok(head) = self
            .git(
                repository,
                &[
                    "symbolic-ref",
                    "--quiet",
                    "--short",
                    "refs/remotes/origin/HEAD",
                ],
            )
            .await
            && let Some(name) = head.strip_prefix("origin/")
        {
            return Ok(name.to_string());
        }
        for name in DEFAULT_BRANCHES {
            if self.sha(repository, name).await.is_some() {
                return Ok(name.to_string());
            }
        }
        let mut tried: Vec<&str> = primary_base
            .filter(|base| !DEFAULT_BRANCHES.contains(base))
            .into_iter()
            .collect();
        tried.extend(DEFAULT_BRANCHES);
        Err(format!(
            "it has no branch to start from: none of {} exists and origin/HEAD is not set",
            tried.join(", ")
        ))
    }

    async fn has_local_branch(&self, repository: &Path, name: &str) -> bool {
        self.git(
            repository,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{name}"),
            ],
        )
        .await
        .is_ok()
    }

    /// The commit of the local branch `branch`, else of `origin/<branch>`.
    async fn sha(&self, repository: &Path, branch: &str) -> Option<String> {
        for name in [
            format!("refs/heads/{branch}^{{commit}}"),
            format!("refs/remotes/origin/{branch}^{{commit}}"),
        ] {
            if let Ok(sha) = self
                .git(repository, &["rev-parse", "--verify", "--quiet", &name])
                .await
            {
                return Some(sha);
            }
        }
        None
    }

    /// Runs git with `args` in `directory`; its trimmed output, or its error output.
    async fn git(&self, directory: &Path, args: &[&str]) -> Result<String, String> {
        let mut command = bongos_git::GitCommand::new("git", &bongos_git::EnvPolicy::PLAIN);
        command.current_dir(directory);
        for (key, value) in &self.env {
            command.env(key, value);
        }
        let output = command
            .args(args.iter().map(OsString::from))
            .output()
            .await
            .map_err(|error| format!("running git {}: {error}", args.join(" ")))?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
        } else {
            Err(format!(
                "git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            ))
        }
    }
}

/// The writer of the task's project, or why there is none to record the work with.
fn writer_of(started: &TaskStarted) -> Result<std::sync::Arc<StateWriter>, String> {
    let project = started.project.as_ref().ok_or_else(|| {
        format!(
            "{} is in no open project repository, so its work there cannot be recorded",
            started.task_id
        )
    })?;
    project
        .state()
        .and_then(|state| state.writer())
        .cloned()
        .ok_or_else(|| {
            format!(
                "this app does not hold the state of project {}, so its work there cannot be \
                 recorded",
                project.location().id
            )
        })
}

/// The directories `create_dir_all(dir)` would make, the deepest first.
fn missing_dirs(dir: &Path) -> Vec<PathBuf> {
    dir.ancestors()
        .take_while(|ancestor| std::fs::symlink_metadata(ancestor).is_err())
        .map(Path::to_path_buf)
        .collect()
}

/// Where the task's worktree of `repository` goes: the root a registered resolver gave it (the
/// project's, a profile's or a lane's, as the primary's own), else its own `worktree_root`, else
/// `work.default_worktree_root`, else the central directory.
fn worktree_path(started: &TaskStarted, repository: &Repository) -> Result<PathBuf, String> {
    let template = started
        .root_overrides
        .get(&repository.name)
        .map(String::as_str)
        .or(repository.worktree_root.as_deref())
        .map(|text| Configured {
            text,
            layer: TemplateLayer::Own,
        })
        .or_else(|| {
            started
                .default_worktree_root
                .as_deref()
                .map(|text| Configured {
                    text,
                    layer: TemplateLayer::Default,
                })
        });
    let resolved = resolve(&ResolveInput {
        template,
        repository_name: &repository.name,
        repository_path: Path::new(&repository.path),
        slug: &started.slug,
        task_id: &started.task_id,
        home: &started.home,
        central_dir: &started.central,
    })
    .map_err(|error| error.to_string())?;
    Ok(resolved.path)
}

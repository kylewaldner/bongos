//! The window-free half of `task: start` (see `worktrees`): where a task's worktree goes, its
//! branch, the git work that makes them, and [`start_task_headless`] and [`make_branch`], which
//! start a task with no window. `worktrees` re-exports everything here.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context as _, Result, anyhow, bail};
use bongos_project_repo::{ProjectRepo, claim_old_project_start};
use bongos_work_model::commands::{self as model, StartedWorktree};
use bongos_work_model::derive::{self, Shape, State};
use bongos_work_model::files::write_atomic;
use bongos_work_model::rules::{Place, linear_branch_segment};
use bongos_work_model::slug::oneoff_slug;
use bongos_work_model::store::{NEEDS_CONVERSION, Task, WorkTree};
use bongos_work_model::worktree_path::{
    Configured, ResolveError, ResolveInput, Source, TemplateLayer, resolve,
};
use bongos_work_model::{Kind, ResultKind, Status, TaskFile};
use bongos_workflow_model::FailureReason;
use fs::Fs;
use git::repository::{CreateWorktreeTarget, GitRepository, Worktree};
use gpui::{AppContext as _, Context, SharedString};
use settings::Settings as _;
use util::ResultExt as _;

use crate::branch_sync::{self, BaseSource, Cut, SyncError, SyncTarget};
use crate::group_settings::TaskGroupsSettings;
use crate::registry_engine::{TaskStartHooks, WorktreeRootResolvers};
use crate::repositories_engine::{RepositorySource, resolve_repository};
use crate::seam_types::TaskStarted;
use crate::settings::Repository;
use crate::{WorkSettings, WorkStore};

/// The directory under a repository's root that held the worktrees of its tasks before the
/// worktree root settings. Worktrees already there stay there.
pub const WORKTREES_DIR: &str = ".bongos-worktrees";
/// The line in `info/exclude` that keeps [`WORKTREES_DIR`] out of `git status`. It is still added
/// for every repository a task starts in, and never removed.
pub const EXCLUDE_LINE: &str = "/.bongos-worktrees/";
/// The file, in the git directory of a review worktree, that holds the commit of the PR head the
/// worktree was checked out at.
pub const REVIEW_HEAD_FILE: &str = "bongos-review-head";
/// The base of a new branch when the repository names no default branch.
const FALLBACK_BASE: &str = "main";

/// Whether a leaf of `kind` works in a worktree. A `document` or `other` leaf never does.
#[doc(hidden)]
pub fn gets_worktree(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::PrShip | Kind::PrMerge | Kind::Spike | Kind::Babysit | Kind::Review
    )
}

/// How the worktree's branch comes to be.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)]
pub enum Branch {
    /// A new branch cut from `base`, or from the repository's default branch when `None`.
    New { name: String, base: Option<String> },
    /// The head of PR `number` of the GitHub repository `github` (`owner/name`), fetched from
    /// the remote whose URL names that repository into the local branch `name`.
    PullRequest {
        name: String,
        github: String,
        number: u64,
    },
}

/// What `task: start` does for one task, decided from the tree and the settings alone.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct Request {
    id: String,
    repository: Repository,
    /// The repository's primary checkout, with `~` expanded.
    repository_path: PathBuf,
    /// Where the worktree goes; `None` for a start that cuts the branch alone (a lane that runs
    /// the leaf in its own tree).
    worktree: Option<PathBuf>,
    location: Location,
    branch: Branch,
    /// The old-format folder (`projects/<slug>` or `oneoffs`) the task is in, claimed while its
    /// worktree is made so a conversion cannot copy it halfway; `None` for a new-format task.
    old_dir: Option<PathBuf>,
    /// The slug the worktree is named after.
    slug: String,
    /// The task as planned, and the settings it was planned with, for the start hooks.
    file: TaskFile,
    repositories: Vec<Repository>,
    layout: Layout,
    /// The worktree root a registered resolver gave each repository of `repositories` in the
    /// task's project, by name, when the start was planned.
    root_overrides: BTreeMap<String, String>,
    /// The remote the new branch is synced with before it is cut (see [`branch_sync`]); `None`
    /// cuts it from the local repository alone.
    sync: Option<SyncTarget>,
    /// The branch of the branch-owning group the task is a leaf of, when group branches are on:
    /// the new branch is cut from that branch on the remote alone
    /// ([`branch_sync::BaseSource::RemoteOnly`]) and records it as its base. `None` cuts it as
    /// before.
    group_branch: Option<String>,
    /// Whether a group branch the remote does not have is made there first, from the default
    /// branch ([`branch_sync::ensure_group_branch`]): a start on a runner, where nobody else makes
    /// it. Off, such a start is refused with [`FailureReason::GroupBranchMissing`].
    ensure_group_branch: bool,
    /// The parent task the leaf is worked ahead of, when a lane works it ahead; `None` for every
    /// other start. Carried along, not read yet.
    work_ahead_parent: Option<bongos_work_model::TaskId>,
}

/// Where the worktrees of `task: start` go besides the repository's own settings: the default
/// template, the home directory and the central directory.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct Layout {
    /// `work.default_worktree_root`; `None` is the central directory.
    pub default_root: Option<String>,
    pub home: PathBuf,
    pub central: PathBuf,
}

/// Where a request's worktree came from, and where it goes when its parent is not writable.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct Location {
    source: Source,
    /// The central path to fall back to, or why there is none; `None` when the worktree is
    /// already in the central directory.
    central: Option<Result<PathBuf, String>>,
}

impl Request {
    /// The name of the new branch, when the request cuts one.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn new_branch_name(&self) -> Option<&str> {
        match &self.branch {
            Branch::New { name, .. } => Some(name),
            Branch::PullRequest { .. } => None,
        }
    }

    /// The base the new branch is cut from, when the request names one besides the default.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn new_branch_base(&self) -> Option<&str> {
        match &self.branch {
            Branch::New { base, .. } => base.as_deref(),
            Branch::PullRequest { .. } => None,
        }
    }

    /// The path the worktree is planned at.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn worktree(&self) -> &Path {
        self.worktree.as_deref().expect("a worktree is planned")
    }

    /// Where the worktree's root came from.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn source(&self) -> &Source {
        &self.location.source
    }

    /// The request with its branch made by `branch` instead.
    #[doc(hidden)]
    pub fn on_branch(self, branch: Branch) -> Self {
        Self { branch, ..self }
    }

    /// The path the worktree is planned at, or the refusal of a branch-only request.
    fn planned_worktree(&self) -> Result<&Path> {
        self.worktree
            .as_deref()
            .context("this start cuts the branch alone and makes no worktree")
    }

    /// The request with its root set by `source` instead.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn with_source(mut self, source: Source) -> Self {
        self.location.source = source;
        self
    }

    /// The request synced with `target` before its branch is cut.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn with_sync(mut self, target: SyncTarget) -> Self {
        self.sync = Some(target);
        self
    }

    /// The request of a leaf of the branch-owning group whose branch is `group_branch`: its new
    /// branch is cut from the fetched `origin/<group_branch>` alone.
    #[doc(hidden)]
    pub fn with_group_branch(mut self, group_branch: Option<String>) -> Self {
        self.group_branch = group_branch;
        self
    }

    /// The request with a missing group branch made on the remote before its branch is cut
    /// (`on`), as a start on a runner does, or refused as missing.
    #[doc(hidden)]
    pub fn ensuring_group_branch(mut self, on: bool) -> Self {
        self.ensure_group_branch = on;
        self
    }

    /// The base a new branch of this request records: the group's branch for a group leaf, else
    /// `base` (its stacked parent's, or `None` for the default branch).
    fn new_base(&self, base: &Option<String>) -> Option<String> {
        self.group_branch.clone().or_else(|| base.clone())
    }

    /// What the start hooks are told of this request once it made `branch` from `base`
    /// (`base_sha`) and `worktree`.
    fn started(
        &self,
        branch: &str,
        base: Option<String>,
        base_sha: Option<String>,
        worktree: Option<PathBuf>,
        project: Option<ProjectRepo>,
    ) -> TaskStarted {
        TaskStarted {
            task_id: self.id.clone(),
            slug: self.slug.clone(),
            repository: self.repository.name.clone(),
            branch: branch.to_string(),
            base,
            base_sha,
            worktree,
            file: self.file.clone(),
            project,
            repositories: self.repositories.clone(),
            default_worktree_root: self.layout.default_root.clone(),
            root_overrides: self.root_overrides.clone(),
            home: self.layout.home.clone(),
            central: self.layout.central.clone(),
        }
    }
}

/// What the task should be started with, or the message of the toast that refuses or reports
/// instead. A babysit task gets its PRs to choose from.
#[doc(hidden)]
pub enum Plan {
    Ready(Request),
    ChoosePullRequest { request: Request, urls: Vec<String> },
}

/// The open project repository the task `id` belongs to, for the start hooks.
#[doc(hidden)]
pub fn project_of(tree: &WorkTree, id: &str, cx: &gpui::App) -> Option<ProjectRepo> {
    let place = Place::locate(tree, id).ok()?;
    crate::project_repos::project_repo_of(place.task, cx)
}

/// Decides what `task: start` does for the task `id`, or why it does nothing, from the settings
/// alone.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn plan(
    tree: &WorkTree,
    id: &str,
    repositories: &[Repository],
    layout: &Layout,
) -> Result<Plan, String> {
    plan_with(tree, id, repositories, layout, &|_, _| None)
}

/// A worktree root decided before the settings: `(project id, repository name)` to the root
/// template and its layer ([`WorktreeRootResolvers::root`] in the app).
pub(crate) type RootOverride<'a> = &'a dyn Fn(&str, &str) -> Option<(String, Source)>;

/// Decides what `task: start` does for the task `id`, or why it does nothing. `root_override` is
/// asked first for the root of a project task's repository; a root it gives from a source that
/// does not fall back (the project, a profile, a lane) never moves to the central directory.
#[doc(hidden)]
pub fn plan_with(
    tree: &WorkTree,
    id: &str,
    repositories: &[Repository],
    layout: &Layout,
    root_override: RootOverride<'_>,
) -> Result<Plan, String> {
    plan_for(tree, id, repositories, layout, root_override, false)
}

/// [`plan_with`]; `ahead` is set for a leaf a lane works ahead of its parent, which the edge to
/// that parent blocks and which is started all the same.
fn plan_for(
    tree: &WorkTree,
    id: &str,
    repositories: &[Repository],
    layout: &Layout,
    root_override: RootOverride<'_>,
    ahead: bool,
) -> Result<Plan, String> {
    let place = Place::locate(tree, id)?;
    let slug = place.slug();
    if place.task.needs_conversion {
        return Err(format!("{slug}: {NEEDS_CONVERSION}"));
    }
    let old_dir = place
        .task
        .definition
        .is_none()
        .then(|| match place.project {
            Some(project) => project.task.dir.clone(),
            None => bongos_work_model::layout::oneoffs_dir(&tree.root),
        });
    let file = place
        .task
        .file
        .as_ref()
        .ok_or_else(|| format!("{slug} has no task.toml"))?;
    if derive::shape(place.task, tree) == Shape::Group {
        return Err(format!(
            "{slug} is a group; only a leaf task gets a worktree"
        ));
    }
    if !gets_worktree(file.kind) {
        return Err(format!(
            "{slug} is of kind {}; only pr-ship, pr-merge, spike, babysit and review tasks get a worktree",
            model::kind_name(file.kind)
        ));
    }
    if file.status != Status::Open {
        return Err(format!("{slug} is not open; reopen it first"));
    }
    if let Some(existing) = &file.worktree {
        return Err(if expand_home(existing).exists() {
            format!("{slug} already has its worktree at {existing}")
        } else {
            gone_worktree(slug, existing, file.branch.as_deref())
        });
    }
    if !ahead && derive::state(place.task, tree) == State::Blocked {
        return Err(format!(
            "{slug} is Blocked; task: show blockers says what holds it back"
        ));
    }
    let repository = resolve_repository(tree, id, repositories).ok_or_else(|| {
        format!(
            "{slug} has no repository: name one on the task, a parent or the project, and list \
             it in work.repositories"
        )
    })?;
    if !repository.has_path() {
        return Err(format!(
            "{slug} is in the repository {name}, which the project declares but this machine has no \
             checkout of: add {name} to work.repositories with its path",
            name = repository.name
        ));
    }
    let repository_path = expand_home(&repository.path);
    // A one-off's directory name carries its date; its slug does not.
    let slug = if place.project.is_none() && place.ancestors.is_empty() {
        oneoff_slug(slug)
    } else {
        slug
    };
    let held: Vec<PathBuf> = tree
        .tasks()
        .into_iter()
        .filter(|task| task.dir != place.task.dir)
        .filter_map(|task| task.file.as_ref()?.worktree.as_deref().map(expand_home))
        .collect();
    let spot = |template| Spot {
        template,
        repository,
        layout,
    };
    let project_id = place.project.and_then(|project| project.task.id());
    let overridden = project_id.and_then(|project| root_override(project, &repository.name));
    let (worktree, location) = match &overridden {
        Some((text, source)) => {
            let template = Some(Configured {
                text,
                layer: TemplateLayer::Own,
            });
            let (worktree, _) =
                worktree_spot(&spot(template), slug, id, &held).map_err(|error| {
                    format!(
                        "the worktree root {text} of {} ({} layer): {error}",
                        repository.name,
                        source.label()
                    )
                })?;
            let central = source
                .falls_back()
                .then(|| worktree_spot(&spot(None), slug, id, &held).map(|(path, _)| path));
            let location = Location {
                source: source.clone(),
                central,
            };
            (worktree, location)
        }
        None => {
            let template = configured(repository, layout);
            let (worktree, _) = worktree_spot(&spot(template), slug, id, &held)?;
            let location = match template {
                None => Location {
                    source: Source::Central,
                    central: None,
                },
                Some(configured) => Location {
                    source: match configured.layer {
                        TemplateLayer::Own => Source::Own,
                        TemplateLayer::Default => Source::Default,
                    },
                    central: Some(
                        worktree_spot(&spot(None), slug, id, &held).map(|(path, _)| path),
                    ),
                },
            };
            (worktree, location)
        }
    };
    // The other repositories of the task get their worktrees from the start hooks, under the
    // roots the resolvers give them now.
    let root_overrides: BTreeMap<String, String> = project_id
        .map(|project| {
            repositories
                .iter()
                .filter_map(|other| {
                    root_override(project, &other.name).map(|(text, _)| (other.name.clone(), text))
                })
                .collect()
        })
        .unwrap_or_default();
    let request = |branch| Request {
        root_overrides: root_overrides.clone(),
        id: id.to_string(),
        repository: repository.clone(),
        repository_path: repository_path.clone(),
        worktree: Some(worktree.clone()),
        location: location.clone(),
        branch,
        old_dir: old_dir.clone(),
        slug: slug.to_string(),
        file: file.clone(),
        repositories: repositories.to_vec(),
        layout: layout.clone(),
        sync: None,
        group_branch: None,
        ensure_group_branch: false,
        work_ahead_parent: None,
    };
    if file.kind == Kind::Review {
        let url = pull_request_urls(file).into_iter().next().ok_or_else(|| {
            format!(
                "{} reviews no PR yet; set its result to the PR first",
                place.slug()
            )
        })?;
        let (github, number) =
            pull_request(&url).ok_or_else(|| format!("{url} is not a GitHub pull request URL"))?;
        return Ok(Plan::Ready(request(Branch::PullRequest {
            name: format!("review-{number}"),
            github,
            number,
        })));
    }
    if file.kind == Kind::Babysit {
        let urls = pull_request_urls(file);
        if urls.is_empty() {
            return Err(format!(
                "{} watches no PR yet; set its result to its PRs first",
                place.slug()
            ));
        }
        let placeholder = Branch::PullRequest {
            name: String::new(),
            github: String::new(),
            number: 0,
        };
        return Ok(Plan::ChoosePullRequest {
            request: request(placeholder),
            urls,
        });
    }
    let taken = taken_names(tree, &place, repository, repositories);
    let branch_for =
        |slug: &str| start_branch_name(&repository.branch_template, slug, file, &place.ancestors);
    let name = branch_for(&branch_slug(&taken, slug, branch_for));
    let base = match &file.stacked_on {
        Some(edge) => {
            let parent = place.sibling(&edge.task).and_then(parent_branch);
            Some(parent.ok_or_else(|| {
                format!(
                    "{} is stacked on {}, which has no branch yet; start {} first",
                    place.slug(),
                    edge.task,
                    edge.task
                )
            })?)
        }
        None => None,
    };
    Ok(Plan::Ready(request(Branch::New { name, base })))
}

/// What to do about a recorded worktree whose directory is gone: bring it back on its branch, or,
/// without a branch, forget it and start again.
fn gone_worktree(slug: &str, worktree: &str, branch: Option<&str>) -> String {
    match branch {
        Some(branch) => format!(
            "{slug} records the worktree {worktree}, which no longer exists; nothing was created. \
             To bring it back, run `git worktree prune` and then `git worktree add {worktree} \
             {branch}` in its repository"
        ),
        None => format!(
            "{slug} records the worktree {worktree}, which no longer exists; nothing was created. \
             Remove the `worktree` line from its task.toml and start it again"
        ),
    }
}

/// `request` for a leaf worked ahead of `parent`: a leaf not stacked on anything is based on the
/// parent's branch, as a stacked one is. A stacked leaf keeps its base; without a parent the
/// request is unchanged.
#[doc(hidden)]
pub fn based_on_work_ahead_parent(
    mut request: Request,
    tree: &WorkTree,
    parent: Option<bongos_work_model::TaskId>,
) -> Result<Request, String> {
    let Some(parent) = parent else {
        return Ok(request);
    };
    if let Branch::New { base, .. } = &mut request.branch
        && base.is_none()
    {
        let branch = tree.task_by_id(&parent).and_then(parent_branch);
        *base = Some(branch.ok_or_else(|| {
            format!(
                "{} is worked ahead of {parent}, which has no branch yet",
                request.id
            )
        })?);
    }
    request.work_ahead_parent = Some(parent);
    Ok(request)
}

fn parent_branch(parent: &Task) -> Option<String> {
    parent.file.as_ref()?.branch.clone()
}

#[doc(hidden)]
pub fn pull_request_urls(file: &TaskFile) -> Vec<String> {
    let Some(result) = &file.result else {
        return Vec::new();
    };
    match result.kind {
        ResultKind::Prs => result.urls.clone(),
        ResultKind::Pr => result.url.iter().cloned().collect(),
        _ => Vec::new(),
    }
}

/// The repository (`owner/name`) and number of a GitHub pull request URL such as
/// `https://github.com/o/r/pull/12/files`.
pub fn pull_request(url: &str) -> Option<(String, u64)> {
    let segments: Vec<&str> = url.split('/').collect();
    let pull = segments.iter().position(|segment| *segment == "pull")?;
    let number = segments.get(pull + 1)?.parse().ok()?;
    let owner = segments.get(pull.checked_sub(2)?)?;
    let name = segments.get(pull - 1)?;
    if owner.is_empty() || name.is_empty() || owner.contains(':') {
        return None;
    }
    Some((format!("{owner}/{name}"), number))
}

/// Whether the remote `url` (HTTPS, SSH or a path) names the GitHub repository `github`
/// (`owner/name`).
#[doc(hidden)]
pub fn remote_names(url: &str, github: &str) -> bool {
    let url = url.trim().trim_end_matches('/');
    let url = url.strip_suffix(".git").unwrap_or(url).to_lowercase();
    let github = github.to_lowercase();
    url.strip_suffix(&github)
        .is_some_and(|rest| rest.ends_with('/') || rest.ends_with(':'))
}

/// The template that decides where `repository`'s worktrees go: its own `worktree_root`, else
/// the default root, else `None` for the central directory.
#[doc(hidden)]
pub fn configured<'a>(repository: &'a Repository, layout: &'a Layout) -> Option<Configured<'a>> {
    repository
        .worktree_root
        .as_deref()
        .map(|text| Configured {
            text,
            layer: TemplateLayer::Own,
        })
        .or_else(|| {
            layout.default_root.as_deref().map(|text| Configured {
                text,
                layer: TemplateLayer::Default,
            })
        })
}

/// `path` with a leading `~` replaced by the home directory.
pub fn expand_home(path: &str) -> PathBuf {
    if path == "~" {
        util::paths::home_dir().clone()
    } else if let Some(rest) = path.strip_prefix("~/") {
        util::paths::home_dir().join(rest)
    } else {
        PathBuf::from(path)
    }
}

/// `path` with symbolic links resolved as far as it exists, so two spellings of one place
/// compare equal even before the last parts of it are created.
pub(crate) fn normalize(path: &Path) -> PathBuf {
    let mut existing = path;
    let mut rest = Vec::new();
    loop {
        if let Ok(canonical) = std::fs::canonicalize(existing) {
            return rest
                .iter()
                .rev()
                .fold(canonical, |path, name| path.join(name));
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                existing = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// Everything besides the task that decides where its worktree goes.
#[doc(hidden)]
pub struct Spot<'a> {
    /// The winning template, or `None` for the central directory.
    pub template: Option<Configured<'a>>,
    pub repository: &'a Repository,
    pub layout: &'a Layout,
}

/// The worktree path of the task `id` with `slug` at `spot`, with `-2`, `-3` and so on added to
/// the slug while another task's recorded worktree is there (slugs are unique only among
/// siblings). Also returns that number, 1 when nothing was added. Refuses with the message of
/// the toast when the template is invalid or the path too long.
#[doc(hidden)]
pub fn worktree_spot(
    spot: &Spot,
    slug: &str,
    id: &str,
    held: &[PathBuf],
) -> Result<(PathBuf, u64), String> {
    let held: Vec<PathBuf> = held.iter().map(|path| normalize(path)).collect();
    let mut number = 1u64;
    loop {
        let (name, task_id) = if number == 1 {
            (slug.to_string(), id.to_string())
        } else {
            // The id changes too, so a shortened slug gets another suffix as well.
            (format!("{slug}-{number}"), format!("{id}-{number}"))
        };
        let resolved = resolve(&ResolveInput {
            template: spot.template,
            repository_name: &spot.repository.name,
            repository_path: Path::new(&spot.repository.path),
            slug: &name,
            task_id: &task_id,
            home: &spot.layout.home,
            central_dir: &spot.layout.central,
        })
        .map_err(|error| match error {
            ResolveError::Template(error) => {
                let setting = match spot.template.map(|configured| configured.layer) {
                    Some(TemplateLayer::Own) => {
                        format!("work.repositories[{}].worktree_root", spot.repository.name)
                    }
                    _ => "work.default_worktree_root".to_string(),
                };
                format!("{setting}: {error}")
            }
            error @ ResolveError::TooLong { .. } => error.to_string(),
        })?;
        if !held.contains(&normalize(&resolved.path)) {
            return Ok((resolved.path, number));
        }
        number += 1;
    }
}

/// The names other tasks of a repository took: the slug and worktree folder name of each task
/// that records a worktree, and the branch it records.
#[derive(Default)]
#[doc(hidden)]
pub struct Taken {
    names: Vec<String>,
    branches: Vec<String>,
}

fn taken_names(
    tree: &WorkTree,
    place: &Place,
    repository: &Repository,
    repositories: &[Repository],
) -> Taken {
    let mut taken = Taken::default();
    for task in tree.tasks() {
        if task.dir == place.task.dir {
            continue;
        }
        let Some(file) = task.file.as_ref() else {
            continue;
        };
        let Some(worktree) = file.worktree.as_deref() else {
            continue;
        };
        let same = resolve_repository(tree, &file.id, repositories)
            .is_some_and(|other| other.name == repository.name);
        if !same {
            continue;
        }
        taken.names.push(oneoff_slug(&task.slug).to_string());
        if let Some(name) = Path::new(worktree).file_name() {
            taken.names.push(name.to_string_lossy().into_owned());
        }
        taken.branches.extend(file.branch.clone());
    }
    taken
}

/// The slug a new branch is named from: `slug`, or `slug-2`, `slug-3` and so on while another
/// task of the repository took the name or the branch `branch_for` makes of it. Decided from the
/// full slug and the recorded tasks alone, never from the worktree path, so the branch does not
/// change with the worktree layout.
fn branch_slug(taken: &Taken, slug: &str, branch_for: impl Fn(&str) -> String) -> String {
    let mut number = 1u64;
    loop {
        let name = if number == 1 {
            slug.to_string()
        } else {
            format!("{slug}-{number}")
        };
        if !taken.names.contains(&name) && !taken.branches.contains(&branch_for(&name)) {
            return name;
        }
        number += 1;
    }
}

/// Whether `file` is a synced Linear link: an identifier and the `[linear_state]` record behind
/// it. A hand-set `linear` and a pending create (no identifier yet) are not.
fn is_synced_link(file: &TaskFile) -> bool {
    file.linear.is_some() && file.linear_state.is_some()
}

/// The branch a started leaf gets (D15). A leaf with a synced Linear link takes
/// [`linear_branch_segment`]. Any other leaf takes [`branch_name`] with its own `linear`, else the
/// nearest ancestor's hand-set one; an ancestor with a synced link is skipped, so a group's
/// identifier never appears in a leaf's branch.
fn start_branch_name(template: &str, slug: &str, file: &TaskFile, ancestors: &[&Task]) -> String {
    if is_synced_link(file)
        && let Some(identifier) = file.linear.as_deref()
    {
        return linear_branch_segment(identifier, template, slug);
    }
    let linear = file.linear.as_deref().or_else(|| {
        ancestors.iter().find_map(|task| {
            let file = task.file.as_ref()?;
            file.linear.as_deref().filter(|_| !is_synced_link(file))
        })
    });
    branch_name(template, slug, linear)
}

/// The branch from `template`: `{slug}` becomes `slug` and `{linear}` the Linear id. Without a
/// Linear id, the separators `{linear}` leaves dangling go too, and an empty name falls back to
/// the slug.
#[doc(hidden)]
pub fn branch_name(template: &str, slug: &str, linear: Option<&str>) -> String {
    let expanded = template
        .replace("{slug}", slug)
        .replace("{linear}", linear.unwrap_or(""));
    if linear.is_some() || !template.contains("{linear}") {
        return expanded;
    }
    let segments: Vec<&str> = expanded
        .split('/')
        .map(|segment| segment.trim_matches(|c| c == '-' || c == '_' || c == '.'))
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.is_empty() {
        slug.to_string()
    } else {
        segments.join("/")
    }
}

/// The git dir every worktree of the repository at `repository` shares: `.git` when it is a
/// directory; for a linked worktree (a `.git` file naming its own git dir), the directory that
/// git dir's `commondir` file names.
#[doc(hidden)]
pub fn common_git_dir(repository: &Path) -> Result<PathBuf> {
    let dot_git = repository.join(".git");
    let metadata = std::fs::metadata(&dot_git)
        .with_context(|| format!("{} is not a git repository", repository.display()))?;
    if metadata.is_dir() {
        return Ok(dot_git);
    }
    let text = std::fs::read_to_string(&dot_git)
        .with_context(|| format!("reading {}", dot_git.display()))?;
    let git_dir = text
        .lines()
        .find_map(|line| line.strip_prefix("gitdir:"))
        .map(str::trim)
        .with_context(|| format!("{} names no gitdir", dot_git.display()))?;
    let git_dir = repository.join(git_dir);
    match std::fs::read_to_string(git_dir.join("commondir")) {
        Ok(common) => Ok(git_dir.join(common.trim())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(git_dir),
        Err(error) => Err(error).with_context(|| format!("reading {}", git_dir.display())),
    }
}

/// Adds `line` to the common git dir's `info/exclude` unless it is there, creating the file and
/// `info/` when missing. `.gitignore` is never touched.
#[doc(hidden)]
pub fn ensure_excluded(repository: &Path, line: &str) -> Result<()> {
    let info = common_git_dir(repository)?.join("info");
    let exclude = info.join("exclude");
    let mut text = match std::fs::read_to_string(&exclude) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error).with_context(|| format!("reading {}", exclude.display())),
    };
    if text.lines().any(|existing| existing.trim() == line) {
        return Ok(());
    }
    std::fs::create_dir_all(&info).with_context(|| format!("creating {}", info.display()))?;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(line);
    text.push('\n');
    write_atomic(&exclude, text.as_bytes())
        .with_context(|| format!("writing {}", exclude.display()))
}

/// The `info/exclude` line for a worktree inside the checkout `repository`: its top directory
/// there, like `/worktrees/`. `None` for a worktree outside the checkout.
#[doc(hidden)]
pub fn inside_line(repository: &Path, worktree: &Path) -> Option<String> {
    let inside = normalize(worktree);
    let relative = inside.strip_prefix(normalize(repository)).ok()?;
    match relative.components().next()? {
        Component::Normal(first) => Some(format!("/{}/", first.to_string_lossy())),
        _ => None,
    }
}

/// Adds the legacy [`EXCLUDE_LINE`] for the repository, and the line of `worktree`'s top
/// directory when it is inside the checkout.
pub fn exclude_for(repository: &Path, worktree: &Path) -> Result<()> {
    ensure_excluded(repository, EXCLUDE_LINE)?;
    if let Some(line) = inside_line(repository, worktree) {
        ensure_excluded(repository, &line)?;
    }
    Ok(())
}

/// Makes the parent of `worktree` and checks that a file can be made in it, with a probe file
/// that is removed at once.
pub(crate) fn prepare_parent(worktree: &Path) -> Result<()> {
    let parent = worktree
        .parent()
        .with_context(|| format!("{} has no parent directory", worktree.display()))?;
    std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    probe_writable(parent)
}

/// Checks that files can be made in `directory` by making one with a unique name (`create_new`)
/// and removing it at once.
pub fn probe_writable(directory: &Path) -> Result<()> {
    static PROBES: AtomicU64 = AtomicU64::new(0);
    let probe = directory.join(format!(
        ".bongos-probe-{}-{}",
        std::process::id(),
        PROBES.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .with_context(|| format!("{} is not writable", directory.display()))?;
    std::fs::remove_file(&probe).with_context(|| format!("removing {}", probe.display()))
}

/// What a worktree start made: the worktree and branch, what else ran, and what was left out.
#[derive(Clone, Debug, PartialEq)]
pub struct StartRecord {
    pub started: StartedWorktree,
    /// What a start hook that failed after the start was recorded says; the start stands.
    pub after_start: Option<String>,
    /// The repository's setup command, which this start did not run.
    pub setup_command: Option<String>,
    /// What this kind of start left out ("setup command not run").
    pub skipped: Vec<String>,
}

/// Why a start did not happen, or was not recorded: its message, and the failure reason a run
/// records when the branch sync refused it ([`branch_sync::SyncError`]: diverged branches are
/// [`FailureReason::PushRejected`], a failed fetch an environment reason).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartRefused {
    pub message: String,
    pub reason: Option<FailureReason>,
}

impl StartRefused {
    /// The refusal `error` says, with the reason of a sync error inside it.
    pub fn of(error: &anyhow::Error) -> Self {
        Self {
            message: format!("{error:#}"),
            reason: error.downcast_ref::<SyncError>().map(|sync| sync.reason),
        }
    }
}

impl From<String> for StartRefused {
    fn from(message: String) -> Self {
        Self {
            message,
            reason: None,
        }
    }
}

impl std::fmt::Display for StartRefused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for StartRefused {}

/// A start that was recorded: the record (its `after_start` still empty) and the start hooks,
/// already running, which resolve with what a failed hook says.
#[doc(hidden)]
pub struct Recorded {
    pub record: StartRecord,
    pub hooks: gpui::Task<Option<String>>,
}

/// Makes (or finds, after a start that was not recorded) the worktree on the background
/// executor, records it on the task through the store with `ctx`, then starts the start hooks on
/// the background executor (a new branch only; a PR's head is one repository's). Resolves as soon
/// as the start is recorded, with the hooks as a second awaitable. The setup command is the
/// caller's. Needs no window: `cx` is the context of any entity. Resolves with the
/// record, or why the start did not happen or was not recorded, with the failure reason when the
/// branch sync refused it. A request that already names its sync target keeps it.
#[doc(hidden)]
pub fn start_planned<T: 'static>(
    request: Request,
    project: Option<ProjectRepo>,
    ctx: model::Context,
    cx: &mut Context<T>,
) -> gpui::Task<Result<Recorded, StartRefused>> {
    let Some(store) = WorkStore::global(cx) else {
        return gpui::Task::ready(Err(crate::WriteError::Off.to_string().into()));
    };
    let fs = store.read(cx).fs();
    let start_hooks = TaskStartHooks::registered(cx);
    let sync = match request.sync.clone() {
        Some(sync) => Some(sync),
        None => branch_sync::start_target(&request.repository, project.as_ref(), cx),
    };
    let group_branch = request.group_branch.clone().or_else(|| {
        let tree = store.read(cx).snapshot()?;
        group_branch_when_on(&tree, &request.id, &request.repository.name, cx)
    });
    // A leaf of a branch group is cut from the group branch as the remote has it, whichever
    // authority the project is under: the group branch lives only in the code remote.
    let sync = match sync {
        None if group_branch.is_some() && request.repository.has_path() => {
            Some(branch_sync::target(&request.repository))
        }
        other => other,
    };
    let request = Request {
        sync,
        group_branch,
        ..request
    };
    // Work starting in an old-format project holds it until the start is recorded, so a
    // conversion cannot run in the middle of it.
    let claim = match request.old_dir.as_deref().map(claim_old_project_start) {
        Some(Err(error)) => return gpui::Task::ready(Err(error.to_string().into())),
        Some(Ok(claim)) => Some(claim),
        None => None,
    };
    cx.spawn(async move |_, cx| {
        let _claim = claim;
        let started = cx
            .background_spawn({
                let request = request.clone();
                async move { make_worktree(fs, &request).await }
            })
            .await
            .map_err(|error| StartRefused::of(&error))?;
        let id = request.id.clone();
        let write = store.update(cx, |store, cx| {
            let started = started.clone();
            store.write(
                ctx,
                move |tree, ctx| model::record_worktree(tree, ctx, &id, started.clone()),
                cx,
            )
        });
        write.await.map_err(|error| {
            format!(
                "The worktree {} was created, but could not be recorded: {error}",
                started.worktree
            )
        })?;
        let mut hooks_task = gpui::Task::ready(None);
        if matches!(request.branch, Branch::New { .. }) {
            let hooks = request.started(
                &started.branch,
                started.base.clone(),
                started.base_sha.clone(),
                Some(PathBuf::from(&started.worktree)),
                project,
            );
            hooks_task = cx.background_spawn(start_hooks.run(hooks));
        }
        Ok(Recorded {
            record: StartRecord {
                started,
                after_start: None,
                setup_command: request.repository.setup_command.clone(),
                skipped: Vec::new(),
            },
            hooks: hooks_task,
        })
    })
}

/// Starts the task `id` with no window, as `task: start` does but with no pick of a PR: the
/// worktree, its record and the start hooks. A babysit task is refused, since it needs a PR's
/// head chosen. Under a runner label the repository's setup command runs once in the new
/// worktree, and a failure of it is added to `after_start`; elsewhere the record says the setup
/// command was not run when the repository has one. A refusal of the branch sync carries its
/// failure reason ([`StartRefused`]). `work_ahead_parent` names the parent a lane works the leaf
/// ahead of, `None` for any other start.
pub fn start_task_headless<T: 'static>(
    id: &str,
    work_ahead_parent: Option<bongos_work_model::TaskId>,
    ctx: model::Context,
    cx: &mut Context<T>,
) -> gpui::Task<Result<StartRecord, StartRefused>> {
    let refuse = |message: String| gpui::Task::ready(Err(StartRefused::from(message)));
    let state = WorkStore::global(cx).map(|store| {
        let store = store.read(cx);
        (store.is_enabled(), store.snapshot())
    });
    let tree = match state {
        Some((true, Some(tree))) => tree,
        Some((true, None)) => {
            return refuse("The Work tree is still loading; try again in a moment".to_string());
        }
        _ => return refuse(crate::WriteError::Off.to_string()),
    };
    let Some(central) = crate::central_worktrees_dir(cx) else {
        return refuse("the central worktree directory is not known".to_string());
    };
    let settings = WorkSettings::get_global(cx);
    let repositories = RepositorySource::all(cx);
    let layout = Layout {
        default_root: settings.default_worktree_root.clone(),
        home: util::paths::home_dir().clone(),
        central,
    };
    let planned = {
        let app: &gpui::App = cx;
        plan_for(
            &tree,
            id,
            &repositories,
            &layout,
            &|project, repo| WorktreeRootResolvers::root(project, repo, app),
            work_ahead_parent.is_some(),
        )
    };
    let request = match planned {
        Ok(Plan::Ready(request)) => {
            match based_on_work_ahead_parent(request, &tree, work_ahead_parent) {
                Ok(request) => request,
                Err(message) => return refuse(message),
            }
        }
        Ok(Plan::ChoosePullRequest { request, .. }) => {
            return refuse(format!(
                "{} is a babysit task, which starts on a PR's head; pass a branch or a base to \
                 start it without a window",
                request.id
            ));
        }
        Err(message) => return refuse(message),
    };
    let project = project_of(&tree, id, cx);
    let runner = RepositorySource::runner_label(cx).is_some();
    // On a runner nobody makes a group branch by hand, so a leaf's start makes a missing one.
    let started = start_planned(request.ensuring_group_branch(runner), project, ctx, cx);
    cx.spawn(async move |_, cx| {
        let Recorded { mut record, hooks } = started.await?;
        record.after_start = hooks.await;
        match record.setup_command.clone() {
            Some(command) if runner => {
                let worktree = PathBuf::from(&record.started.worktree);
                let ran = cx
                    .background_spawn(async move {
                        branch_sync::run_setup_once(&command, &worktree).await
                    })
                    .await;
                if let Err(failed) = ran {
                    record.after_start = Some(match record.after_start.take() {
                        Some(before) => format!("{before}; {failed}"),
                        None => failed,
                    });
                }
            }
            Some(_) => record.skipped.push("setup command not run".to_string()),
            None => {}
        }
        Ok(record)
    })
}

/// The toast of a worktree made: where, or that it fell back to the central directory.
#[doc(hidden)]
pub fn started_message(started: &StartedWorktree) -> String {
    match &started.fallback {
        Some(parent) => {
            format!("Worktree created in the central directory; {parent} is not writable.")
        }
        None => format!("Started {} in {}", started.branch, started.worktree),
    }
}

/// Creates the worktree `request` asks for, or finds it when an earlier start made it but did
/// not record it. Refuses a path or branch something else holds. When the planned parent is not
/// writable and the plan is not already central, the worktree goes to the central path instead.
/// A request with a sync target fetches its branch first and continues the branch when it is
/// already here or on the remote ([`branch_sync::prepare_start`]).
async fn make_worktree(fs: Arc<dyn Fs>, request: &Request) -> Result<StartedWorktree> {
    let planned = request.planned_worktree()?;
    let repository_path = &request.repository_path;
    let git_binary = which::which("git").ok();
    let repository = fs
        .open_repo(&repository_path.join(".git"), git_binary.as_deref())
        .with_context(|| format!("{} is not a git repository", repository_path.display()))?;
    let branch = match &request.branch {
        Branch::New { name, .. } | Branch::PullRequest { name, .. } => name.clone(),
    };
    let branch_ref = format!("refs/heads/{branch}");
    let worktrees = repository.worktrees().await?;
    let on_branch =
        |worktree: &&Worktree| worktree.ref_name.as_deref() == Some(branch_ref.as_str());
    let ours = |path: &Path| {
        let target = normalize(path);
        worktrees
            .iter()
            .filter(on_branch)
            .any(|worktree| normalize(&worktree.path) == target)
    };
    let central = match &request.location.central {
        Some(Ok(central)) => Some(central.as_path()),
        _ => None,
    };
    let planned_parent = || {
        planned
            .parent()
            .unwrap_or(planned)
            .to_string_lossy()
            .into_owned()
    };

    // An earlier start made the worktree but did not record it: at the planned path, or at the
    // central path it fell back to.
    let found = if std::fs::symlink_metadata(planned).is_ok() {
        if !ours(planned) {
            bail!(
                "{} already exists and is not a worktree of {} on {branch}; nothing was created",
                planned.display(),
                request.repository.name
            );
        }
        Some((planned.to_path_buf(), None))
    } else {
        central
            .filter(|central| std::fs::symlink_metadata(central).is_ok() && ours(central))
            .map(|central| (central.to_path_buf(), Some(planned_parent())))
    };
    if let Some((worktree, fallback)) = found {
        // The base moved on since the branch was cut, perhaps; where they meet is what it was
        // cut from.
        let (base, base_sha) = match &request.branch {
            Branch::New { base, .. } => {
                let base = resolve_base(
                    repository.as_ref(),
                    request.new_base(base),
                    request.repository.default_branch.as_deref(),
                )
                .await;
                let tip = base_tip(repository.as_ref(), request, &base).await;
                let base_sha =
                    cut_point(git_binary.as_deref(), repository_path, tip, &branch_ref).await;
                (Some(base), base_sha)
            }
            Branch::PullRequest { .. } => (None, None),
        };
        return Ok(StartedWorktree {
            branch,
            base,
            base_sha,
            worktree: worktree.to_string_lossy().into_owned(),
            fallback,
            work_ahead_parent: request.work_ahead_parent.clone(),
        });
    }
    let synced = synced_cut(repository.as_ref(), request, &branch).await?;
    let exists = repository
        .revparse_batch(vec![branch_ref.clone()])
        .await?
        .into_iter()
        .next()
        .flatten()
        .is_some();
    if exists {
        let place = worktrees
            .iter()
            .find(on_branch)
            .map(|worktree| format!(", checked out in {}", worktree.path.display()))
            .unwrap_or_default();
        // A synced branch that is already here is continued.
        let continued = synced == Some(Cut::Local) && place.is_empty();
        if !continued
            && (!matches!(request.branch, Branch::PullRequest { .. }) || !place.is_empty())
        {
            bail!("The branch {branch} already exists{place}; nothing was created");
        }
    }

    let (worktree, fallback) = writable_spot(request, planned_parent)?;
    match &request.branch {
        Branch::New { base, .. } => {
            let base = resolve_base(
                repository.as_ref(),
                request.new_base(base),
                request.repository.default_branch.as_deref(),
            )
            .await;
            let no_base = || {
                anyhow!(
                    "{} has no branch {base} to start from",
                    request.repository.name
                )
            };
            let (target, base_sha) = match synced {
                Some(Cut::Local) => (
                    CreateWorktreeTarget::ExistingBranch {
                        branch_name: branch.clone(),
                    },
                    None,
                ),
                Some(Cut::Remote { sha }) => (
                    CreateWorktreeTarget::NewBranch {
                        branch_name: branch.clone(),
                        base_sha: Some(sha),
                    },
                    None,
                ),
                Some(Cut::Fresh { sha: Some(sha) }) => (
                    CreateWorktreeTarget::NewBranch {
                        branch_name: branch.clone(),
                        base_sha: Some(sha.clone()),
                    },
                    Some(sha),
                ),
                Some(Cut::Fresh { sha: None }) | None => {
                    let base_sha = base_tip(repository.as_ref(), request, &base)
                        .await
                        .ok_or_else(no_base)?;
                    (
                        CreateWorktreeTarget::NewBranch {
                            branch_name: branch.clone(),
                            base_sha: Some(base_sha.clone()),
                        },
                        Some(base_sha),
                    )
                }
            };
            exclude_for(repository_path, &worktree)?;
            repository.create_worktree(target, worktree.clone()).await?;
            // A continued branch was cut where it meets the base.
            let base_sha = match base_sha {
                Some(base_sha) => Some(base_sha),
                None => {
                    let tip = base_tip(repository.as_ref(), request, &base).await;
                    cut_point(git_binary.as_deref(), repository_path, tip, &branch_ref).await
                }
            };
            Ok(StartedWorktree {
                branch,
                base: Some(base),
                base_sha,
                worktree: worktree.to_string_lossy().into_owned(),
                fallback,
                work_ahead_parent: request.work_ahead_parent.clone(),
            })
        }
        Branch::PullRequest { github, number, .. } => {
            let git_binary =
                git_binary.context("git is not on PATH, so the PR cannot be fetched")?;
            let mut remotes: Vec<(String, String)> =
                repository.remote_urls().await.into_iter().collect();
            remotes.sort();
            let remote = remotes
                .into_iter()
                .find(|(_, url)| remote_names(url, github))
                .map(|(name, _)| name)
                .with_context(|| {
                    format!(
                        "No remote of {} points at {github}, so PR {number} cannot be fetched; \
                         nothing was created",
                        request.repository.name
                    )
                })?;
            let refspec = format!("pull/{number}/head:refs/heads/{branch}");
            // Not forced, so a local branch with commits the PR lacks is refused, not overwritten.
            run_git(&git_binary, repository_path, &["fetch", &remote, &refspec])
                .await
                .with_context(|| format!("Fetching PR {number} from {remote}"))?;
            exclude_for(repository_path, &worktree)?;
            repository
                .create_worktree(
                    CreateWorktreeTarget::ExistingBranch {
                        branch_name: branch.clone(),
                    },
                    worktree.clone(),
                )
                .await?;
            if request.file.kind == Kind::Review {
                record_review_head(&git_binary, repository_path, &worktree, &branch_ref).await?;
            }
            Ok(StartedWorktree {
                branch,
                base: None,
                base_sha: None,
                worktree: worktree.to_string_lossy().into_owned(),
                fallback,
                work_ahead_parent: None,
            })
        }
    }
}

/// Writes the commit `branch_ref` points at, the head of the fetched pull ref, to
/// [`REVIEW_HEAD_FILE`] in the git directory of `worktree`, outside its working tree.
async fn record_review_head(
    git_binary: &Path,
    repository_path: &Path,
    worktree: &Path,
    branch_ref: &str,
) -> Result<()> {
    let commit = format!("{branch_ref}^{{commit}}");
    let sha = run_git(
        git_binary,
        repository_path,
        &["rev-parse", "--verify", &commit],
    )
    .await?;
    let git_dir = run_git(git_binary, worktree, &["rev-parse", "--git-dir"]).await?;
    let file = worktree.join(git_dir).join(REVIEW_HEAD_FILE);
    std::fs::write(&file, format!("{sha}\n")).with_context(|| format!("Writing {}", file.display()))
}

/// The entry of `repositories` that has a remote naming the GitHub repository `github`
/// (`owner/name`), the way `task: start` finds the remote to fetch a PR from.
pub async fn github_repository(
    fs: Arc<dyn Fs>,
    repositories: &[Repository],
    github: &str,
) -> Option<Repository> {
    let git_binary = which::which("git").ok();
    for repository in repositories {
        let path = expand_home(&repository.path);
        let Ok(opened) = fs.open_repo(&path.join(".git"), git_binary.as_deref()) else {
            continue;
        };
        if opened
            .remote_urls()
            .await
            .values()
            .any(|url| remote_names(url, github))
        {
            return Some(repository.clone());
        }
    }
    None
}

/// A leaf to start on its branch alone, with no worktree: a lane that runs the leaf in its own
/// tree starts it this way. The checks, the branch name and its base are those of `task: start`.
#[derive(Clone)]
pub struct BranchStart {
    request: Request,
    /// The open project repository of the task, for the start hooks.
    project: Option<ProjectRepo>,
    /// The start hooks to run once the branch is cut.
    hooks: TaskStartHooks,
}

impl std::fmt::Debug for BranchStart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BranchStart")
            .field("request", &self.request)
            .field(
                "project",
                &self.project.as_ref().map(|repo| repo.location().id.clone()),
            )
            .finish()
    }
}

impl BranchStart {
    pub fn task_id(&self) -> &str {
        &self.request.id
    }

    pub fn branch(&self) -> &str {
        match &self.request.branch {
            Branch::New { name, .. } | Branch::PullRequest { name, .. } => name,
        }
    }

    /// The repository's primary checkout, where the branch is cut.
    pub fn repository_path(&self) -> &Path {
        &self.request.repository_path
    }

    /// The start with the start hooks told the task belongs to `project`.
    pub fn with_project(mut self, project: Option<ProjectRepo>) -> Self {
        self.project = project;
        self
    }

    /// The start with `hooks` to run once the branch is cut.
    pub fn with_hooks(mut self, hooks: TaskStartHooks) -> Self {
        self.hooks = hooks;
        self
    }

    /// The parent task the leaf is worked ahead of, when a lane works it ahead.
    pub fn work_ahead_parent(&self) -> Option<&str> {
        self.request.work_ahead_parent.as_deref()
    }

    /// The start of a leaf worked ahead of `parent` (`None` for any other start).
    pub fn with_work_ahead_parent(mut self, parent: Option<bongos_work_model::TaskId>) -> Self {
        self.request.work_ahead_parent = parent;
        self
    }
}

/// Plans a branch-only start of the leaf `id` with the app's settings, or the refusal `task:
/// start` would give. A babysit leaf starts on a PR's head, so it is refused here.
pub fn plan_branch_start(tree: &WorkTree, id: &str, cx: &gpui::App) -> Result<BranchStart, String> {
    let central = crate::central_worktrees_dir(cx)
        .ok_or_else(|| "the central worktree directory is not known".to_string())?;
    let settings = WorkSettings::get_global(cx);
    let repositories = RepositorySource::all(cx);
    let layout = Layout {
        default_root: settings.default_worktree_root.clone(),
        home: util::paths::home_dir().clone(),
        central,
    };
    let mut start = branch_start(plan_with(tree, id, &repositories, &layout, &|_, _| None))?;
    let project = project_of(tree, id, cx);
    start.request.sync = branch_sync::start_target(&start.request.repository, project.as_ref(), cx);
    start.request.group_branch = group_branch_when_on(tree, id, &start.request.repository.name, cx);
    Ok(start
        .with_project(project)
        .with_hooks(TaskStartHooks::registered(cx)))
}

/// [`group_branch_of`] while `task_groups.branches` is on; `None` while it is off or its
/// settings are not registered, so every start cuts as before.
fn group_branch_when_on(
    tree: &WorkTree,
    id: &str,
    repository: &str,
    cx: &gpui::App,
) -> Option<String> {
    TaskGroupsSettings::try_get(cx)
        .is_some_and(|groups| groups.branches)
        .then(|| group_branch_of(tree, id, repository))
        .flatten()
}

/// The branch of the nearest branch-owning group above the task `id`, when that group's branch
/// is in `repository` (it names that repository, or none).
fn group_branch_of(tree: &WorkTree, id: &str, repository: &str) -> Option<String> {
    let task = tree.task_by_id(id)?;
    let group = bongos_work_model::groups::branch_group_of(task, tree)?;
    let declared = group.file.as_ref()?.group_branch.as_ref()?;
    declared
        .repository
        .as_deref()
        .is_none_or(|named| named == repository)
        .then(|| declared.name.clone())
}

/// The branch-only form of a `task: start` plan: no worktree.
#[doc(hidden)]
pub fn branch_start(planned: Result<Plan, String>) -> Result<BranchStart, String> {
    match planned? {
        Plan::Ready(request) if matches!(request.branch, Branch::PullRequest { .. }) => Err(
            format!("{} starts on a PR's head; start it by hand", request.id),
        ),
        Plan::Ready(request) => Ok(BranchStart {
            request: Request {
                worktree: None,
                ..request
            },
            project: None,
            hooks: TaskStartHooks::default(),
        }),
        Plan::ChoosePullRequest { request, .. } => Err(format!(
            "{} is a babysit task, which starts on a PR's head; start it by hand",
            request.id
        )),
    }
}

/// Cuts the branch of `start` from its base with `git branch` in the primary checkout. Nothing
/// else changes there: no worktree, no checkout, no exclude line. A branch of that name that
/// already exists is refused and left alone, unless the start syncs with the remote
/// ([`branch_sync::prepare_start`]): then the branch is fetched first, and one already here or on
/// the remote is continued, and a refusal of the sync is the error's [`SyncError`] (downcast it,
/// or read it with [`StartRefused::of`]). Then the start hooks run; one that fails leaves the
/// branch made and its message in [`model::StartedBranch::after_start`].
pub async fn make_branch(fs: Arc<dyn Fs>, start: &BranchStart) -> Result<model::StartedBranch> {
    let request = &start.request;
    let Branch::New { name, base } = &request.branch else {
        bail!("a PR's branch is checked out by hand; nothing was created");
    };
    let repository_path = &request.repository_path;
    let git_binary = which::which("git").context("git is not on PATH; nothing was created")?;
    let repository = fs
        .open_repo(&repository_path.join(".git"), Some(&git_binary))
        .with_context(|| format!("{} is not a git repository", repository_path.display()))?;
    let branch_ref = format!("refs/heads/{name}");
    let synced = synced_cut(repository.as_ref(), request, name).await?;
    let exists = repository
        .revparse_batch(vec![branch_ref.clone()])
        .await?
        .into_iter()
        .next()
        .flatten()
        .is_some();
    // A synced branch that is already here is continued.
    if exists && synced != Some(Cut::Local) {
        bail!("The branch {name} already exists; nothing was created");
    }
    let base = resolve_base(
        repository.as_ref(),
        request.new_base(base),
        request.repository.default_branch.as_deref(),
    )
    .await;
    let no_base = || {
        anyhow!(
            "{} has no branch {base} to start from",
            request.repository.name
        )
    };
    let (cut_at, base_sha) = match synced {
        Some(Cut::Local) => (None, None),
        Some(Cut::Remote { sha }) => (Some(sha), None),
        Some(Cut::Fresh { sha: Some(sha) }) => (Some(sha.clone()), Some(sha)),
        Some(Cut::Fresh { sha: None }) | None => {
            let base_sha = base_tip(repository.as_ref(), request, &base)
                .await
                .ok_or_else(no_base)?;
            (Some(base_sha.clone()), Some(base_sha))
        }
    };
    if let Some(cut_at) = &cut_at {
        run_git(
            &git_binary,
            repository_path,
            &["branch", "--no-track", "--end-of-options", name, cut_at],
        )
        .await
        .context("nothing was created")?;
    }
    // A continued branch was cut where it meets the base, else at the base's tip.
    let base_sha = match base_sha {
        Some(base_sha) => base_sha,
        None => {
            let tip = base_tip(repository.as_ref(), request, &base)
                .await
                .ok_or_else(no_base)?;
            cut_point(
                Some(&git_binary),
                repository_path,
                Some(tip.clone()),
                &branch_ref,
            )
            .await
            .unwrap_or(tip)
        }
    };
    let after_start = start
        .hooks
        .clone()
        .run(request.started(
            name,
            Some(base.clone()),
            Some(base_sha.clone()),
            None,
            start.project.clone(),
        ))
        .await;
    Ok(model::StartedBranch {
        branch: name.clone(),
        base,
        base_sha,
        after_start,
    })
}

/// The path to make the worktree at: the planned one when its parent can be made and written,
/// else the central one, with the planned parent as the fallback to report. Refuses when the
/// planned path is already central, there is no central path, or its parent fails too.
#[doc(hidden)]
pub fn writable_spot(
    request: &Request,
    planned_parent: impl Fn() -> String,
) -> Result<(PathBuf, Option<String>)> {
    let planned = request.planned_worktree()?;
    let error = match prepare_parent(planned) {
        Ok(()) => return Ok((planned.to_path_buf(), None)),
        Err(error) => error,
    };
    if request.location.source == Source::Central {
        return Err(error.context("nothing was created"));
    }
    if !request.location.source.falls_back() {
        bail!(
            "{error:#}; the worktree root {} is set {}, so it does not fall back to the central \
             directory; nothing was created",
            planned_parent(),
            match &request.location.source {
                Source::Profile { name } => format!("by project profile {name}"),
                Source::Lane => "by the lane binding".to_string(),
                _ => "by the project".to_string(),
            }
        );
    }
    let central = match &request.location.central {
        Some(Ok(central)) => central.clone(),
        Some(Err(message)) => bail!("{error:#}; {message}"),
        None => return Err(error.context("nothing was created")),
    };
    if std::fs::symlink_metadata(&central).is_ok() {
        bail!(
            "{error:#}, and the central path {} already exists; nothing was created",
            central.display()
        );
    }
    prepare_parent(&central).context("nothing was created")?;
    Ok((central, Some(planned_parent())))
}

/// `base`, else the default branch the project declares, else the repository's default branch,
/// else `main`.
async fn resolve_base(
    repository: &dyn GitRepository,
    base: Option<String>,
    declared: Option<&str>,
) -> String {
    if let Some(base) = base {
        return base;
    }
    if let Some(declared) = declared {
        return declared.to_string();
    }
    default_or_fallback(repository.default_branch(false).await)
}

/// Syncs a new branch of `request` with its remote when the request has a sync target
/// ([`branch_sync::prepare_start`]); `None` without one, or for a PR's head.
async fn synced_cut(
    repository: &dyn GitRepository,
    request: &Request,
    branch: &str,
) -> Result<Option<Cut>> {
    let (sync, Branch::New { base, .. }) = (&request.sync, &request.branch) else {
        return Ok(None);
    };
    let (target, parent, source) = match (sync, &request.group_branch) {
        (None, None) => return Ok(None),
        (None, Some(group)) => bail!(
            "{} is a leaf of a group whose branch {group} is shared through the remote, and \
             {} is not synced with one; nothing was created",
            request.id,
            request.repository.name
        ),
        (Some(target), None) => (target, base.as_deref(), BaseSource::Any),
        (Some(target), Some(group)) => (target, Some(group.as_str()), BaseSource::RemoteOnly),
    };
    let default = resolve_base(
        repository,
        None,
        request.repository.default_branch.as_deref(),
    )
    .await;
    if let (Some(group), true) = (&request.group_branch, request.ensure_group_branch) {
        branch_sync::ensure_group_branch(target, group, &default).await?;
    }
    let cut = branch_sync::prepare_start(target, branch, &default, parent, source).await?;
    // A branch made here from `origin/<branch>` starts at the task's pushed snapshot when it
    // descends from that tip: the work an earlier job left there is continued.
    if let Cut::Remote { sha } = &cut
        && let Some(snapshot) = branch_sync::snapshot_from(target, &request.id, sha).await?
    {
        log::info!(
            "branch sync: {branch} of {} starts at its snapshot {snapshot}, on top of {sha}",
            request.id
        );
        return Ok(Some(Cut::Remote { sha: snapshot }));
    }
    Ok(Some(cut))
}

/// Where `branch_ref` meets `tip`, the tip of its base ([`base_tip`]): the commit it was cut
/// from.
async fn cut_point(
    git_binary: Option<&Path>,
    repository_path: &Path,
    tip: Option<String>,
    branch_ref: &str,
) -> Option<String> {
    let tip = tip?;
    let git_binary = git_binary?;
    run_git(
        git_binary,
        repository_path,
        &["merge-base", &tip, branch_ref],
    )
    .await
    .log_err()
}

/// The default branch git found, else `main`.
#[doc(hidden)]
pub fn default_or_fallback(found: Result<Option<SharedString>>) -> String {
    match found {
        Ok(Some(branch)) => branch.to_string(),
        Ok(None) => FALLBACK_BASE.to_string(),
        Err(error) => {
            log::warn!("finding the default branch: {error:#}");
            FALLBACK_BASE.to_string()
        }
    }
}

/// The tip of `base`, the base of a new branch of `request`: for a group leaf the fetched
/// `origin/<base>` alone (a local branch of the group's name may be stale), else
/// [`resolve_sha`].
async fn base_tip(repository: &dyn GitRepository, request: &Request, base: &str) -> Option<String> {
    if request.group_branch.is_none() {
        return resolve_sha(repository, base).await;
    }
    let tracking = format!("refs/remotes/{}/{base}", branch_sync::ORIGIN);
    match repository.revparse_batch(vec![tracking]).await {
        Ok(shas) => shas.into_iter().flatten().next(),
        Err(error) => {
            log::warn!("resolving {base}: {error:#}");
            None
        }
    }
}

/// The commit of the local branch `branch`, else of `origin/<branch>`.
pub(crate) async fn resolve_sha(repository: &dyn GitRepository, branch: &str) -> Option<String> {
    let revisions = vec![
        format!("refs/heads/{branch}"),
        format!("refs/remotes/origin/{branch}"),
    ];
    match repository.revparse_batch(revisions).await {
        Ok(shas) => shas.into_iter().flatten().next(),
        Err(error) => {
            log::warn!("resolving {branch}: {error:#}");
            None
        }
    }
}

/// Runs git with `args` in `directory` and returns its trimmed output, or its error output as
/// the error.
async fn run_git(git_binary: &Path, directory: &Path, args: &[&str]) -> Result<String> {
    let output = bongos_git::GitCommand::new(git_binary, &bongos_git::EnvPolicy::PLAIN)
        .current_dir(directory)
        .args(args)
        .output()
        .await
        .with_context(|| format!("running git {}", args.join(" ")))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        Err(anyhow!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

#[cfg(test)]
mod hostile_tests {
    use super::run_git;
    use crate::hostile_fixture::{
        assert_child_passes, decoy_git_dir, pair, repository, work_directory,
    };

    #[test]
    fn a_task_worktree_is_made_in_the_work_repository_whatever_git_variables_are_inherited() {
        if bongos_git::testing::in_hostile_child() {
            let work = work_directory();
            let git = which::which("git").unwrap();
            let created = work.parent().unwrap().join("task-tree");
            smol::block_on(async {
                run_git(
                    &git,
                    &work,
                    &[
                        "worktree",
                        "add",
                        "-q",
                        "-b",
                        "task",
                        created.to_str().unwrap(),
                    ],
                )
                .await
                .unwrap();
                let top = run_git(&git, &created, &["rev-parse", "--show-toplevel"])
                    .await
                    .unwrap();
                assert_eq!(std::fs::canonicalize(top).unwrap(), created);
                let listed = run_git(&git, &work, &["worktree", "list", "--porcelain"])
                    .await
                    .unwrap();
                assert!(listed.contains("task-tree"), "{listed}");
            });
            assert!(!decoy_git_dir().join("worktrees").exists());
            return;
        }
        let (_temp, decoy, work) = pair();
        repository(&decoy);
        repository(&work);
        assert_child_passes(
            "worktrees_engine::hostile_tests::a_task_worktree_is_made_in_the_work_repository_whatever_git_variables_are_inherited",
            &decoy,
            &work,
        );
    }
}

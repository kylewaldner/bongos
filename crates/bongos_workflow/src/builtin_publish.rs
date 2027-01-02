//! The shipped `publish` program node: pushes the task branch and makes sure the task has an open
//! pull request for it, then hands the pull request's URL on as its output `pr` (a later node
//! reads it as `nodes.publish.pr`). A definition that wants the URL on the task declares the field
//! with `outcome = "pr"`, and the engine writes the task's result (kind `pr`, state `open`) when
//! the run settles, through the same path every `pr` outcome takes.
//!
//! The order is what makes a rerun safe: the branch is pushed first, then the forge is asked for
//! the branch's pull request ([`Forge::pr_find`]) and only when it has no open one is one opened
//! ([`Forge::pr_open`]). A try that crashed or failed after the pull request was opened finds it
//! on the next try and adopts it, so a pull request is never opened twice. A task whose result is
//! already a pull request of the same repository gets that one back and opens nothing.
//!
//! A task in a branch-owning group (a `task.group_branch.name` input) lands by the group's mode:
//! `direct` pushes and opens nothing (output `pr` empty, `target` `direct`); `pull-request` opens
//! the pull request against the group branch (`target` `group`), except that a worked-ahead child
//! targets its parent's branch until the parent lands (read from the task's current record, so a
//! landed parent no longer counts); the output is still `target` `group`. Outside a group the
//! output is `pr` alone.
//!
//! A run on the branch-owning group itself is published only by a node marked as its finish
//! (`with.group_finish = true`, which `ship group` sets after its `group-finish-guard`); any other
//! `publish` on such a group fails. The finish pushes nothing: the group branch lives on the
//! remote. It adopts the open pull request from the group branch into the default branch
//! (`task.group_branch.default_branch`, else the repository's), else opens one, and outputs `pr`
//! alone; with `outcome = "pr"` the group's result becomes that pull request.
//!
//! `with` keys, all optional text and all expanded (`{{inputs.x}}`, `{{nodes.n.f}}`) first:
//! `repo` (`owner/name`, default read from a GitHub `origin`), `base` (default the task's base),
//! `text` (the delivered pull request text: its first line is the title and the rest the body;
//! the task's goal is the title when there is none) and `draft` (`true` opens a draft). Not
//! expanded: `group_finish` (boolean, see above).
//!
//! The push is the engine's own under GitHub authority (the repository's token goes to git's
//! credential helper alone, [`branch_sync::push`]); without a declared token it is a plain
//! `git push origin` with the user's own credentials. A forge failure fails the node, and the
//! failure's text starts with the class (`rate-limited`, `denied`, `not-found`, `offline`,
//! `other`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bongos_forge::{CallOptions, Forge, ForgeError, PrInfo, PrRequest, PrState, RepoRef, Token};
use bongos_work::branch_sync::{self, Pushed, SyncTarget};
use bongos_work_model::{ResultState, TaskFile};
use bongos_workflow_model::{Failure, FailureReason, NodeKey};
use serde_json::json;

use crate::builtin_nodes::{BuiltinNode, BuiltinStart};
use crate::builtin_run::{EnvLookup, Tries, binding, failure, invalid, node_with};
use crate::builtin_wait::{github_repo, pr_url};
use crate::dispatch_program::{expand_with, task_remote_url};
use crate::repo_access::RepoAccess;
use crate::runtime::{Finish, RunBinding};
use crate::worktrees::Git;

/// The `use` name of the node.
pub const PUBLISH_USE: &str = "publish";

/// What a try needs, read at its start.
struct Publish {
    branch: String,
    repo: RepoRef,
    /// The base branch; `None` when neither `with`, the task nor an input names one, and then the
    /// repository's default branch (else `main`) is the base.
    base: Option<String>,
    /// The pull request URL the task's result already holds while that result is open.
    result_pr: Option<String>,
    goal: String,
    text: String,
    draft: bool,
    /// Set when the pull request is opened against a group branch: the output says so, and the
    /// definition skips the rebase onto a parent pull request.
    grouped: bool,
    /// Whether the branch is pushed first. The finish of a branch-owning group pushes nothing: its
    /// branch is the group branch, which only lives on the remote (landings, updates and
    /// give-backs put every commit there).
    push: bool,
    /// Set for a group's finish: an open pull request from the group branch is adopted only when
    /// it is into the default branch.
    finish: bool,
    target: SyncTarget,
    options: CallOptions,
}

/// How a task in a branch-owning group lands, read from the `task.group_branch.*` inputs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GroupLanding {
    /// The task lands by a merge into the group branch ([`crate::builtin_land_group`]); publish
    /// pushes nothing and opens nothing.
    Direct,
    /// The task's pull request is opened against the group branch, named here.
    PullRequest(String),
}

/// The landing of the task in a group: `None` for a task outside one (no `task.group_branch.name`
/// input with a value). The landing input is the group's own, else its project's `[task_groups]`
/// default; with neither, `user_pull_request` (the user's `task_groups.landing` setting) decides.
pub(crate) fn group_landing(binding: &RunBinding, user_pull_request: bool) -> Option<GroupLanding> {
    let input = |source: &str| {
        binding
            .inputs
            .iter()
            .find(|input| input.source == source)
            .and_then(|input| input.value.as_ref())
            .map(|value| value.to_text().trim().to_string())
            .filter(|text| !text.is_empty())
    };
    let name = input("task.group_branch.name")?;
    let pull_request = match input("task.group_branch.landing").as_deref() {
        Some(landing) => landing == "pull-request",
        None => user_pull_request,
    };
    Some(if pull_request {
        GroupLanding::PullRequest(name)
    } else {
        GroupLanding::Direct
    })
}

/// The `with` key that marks a `publish` node as a group's finish (`ship group`), which runs the
/// `group-finish-guard` before it. Only such a node publishes a branch-owning group.
pub const GROUP_FINISH_KEY: &str = "group_finish";

/// Whether the node's `with` marks it as a group's finish (`group_finish = true`).
pub(crate) fn is_group_finish(with: &toml::Table) -> bool {
    with.get(GROUP_FINISH_KEY)
        .and_then(toml::Value::as_bool)
        .unwrap_or(false)
}

/// The group branch the run's own task declares: set when the run is on a branch-owning group.
/// A leaf of a group declares none of its own (its `task.group_branch.*` inputs are its group's).
pub(crate) fn own_group_branch(binding: &RunBinding) -> Option<String> {
    task_file(binding)?
        .group_branch
        .as_deref()
        .map(|group| group.name.trim().to_string())
        .filter(|name| !name.is_empty())
}

/// The group branch a group's finish publishes from into the default branch: set only when the
/// node is marked a group's finish ([`is_group_finish`]) and the run is on a branch-owning group.
pub(crate) fn finished_group_branch(binding: &RunBinding, with: &toml::Table) -> Option<String> {
    is_group_finish(with)
        .then(|| own_group_branch(binding))
        .flatten()
}

/// Why `publish` refuses to start: a branch-owning group published by a node that is not its
/// finish (which would open an unguarded pull request into the default branch), or a node marked
/// a finish on a task that owns no group branch.
fn finish_refusal(binding: &RunBinding, with: &toml::Table, key: &NodeKey) -> Option<Failure> {
    match (own_group_branch(binding).is_some(), is_group_finish(with)) {
        (true, false) => Some(failure(
            FailureReason::UnfinishedWork,
            key,
            "a branch-owning group is published only by its finish (`ship group`), \
             which checks that every step landed first",
        )),
        (false, true) => Some(invalid(
            key,
            "`with.group_finish` is set but the task owns no group branch",
        )),
        _ => None,
    }
}

/// The `publish` built-in.
pub struct PublishNode {
    forge: Arc<dyn Forge>,
    tries: Tries,
    git: Git,
    /// The writer's environment, the process's own unless a test says otherwise.
    vars: EnvLookup,
    /// The declared repositories with a token, the process's own unless a test says otherwise.
    declared: Option<Vec<RepoAccess>>,
    /// Where the declared repositories are read from when no test says otherwise.
    wiring: Arc<crate::extensions::EngineWiring>,
    /// Whether the user's `task_groups.landing` setting is `pull-request`: the landing of a group
    /// that, with its project, names none.
    user_pull_request: Arc<AtomicBool>,
}

impl PublishNode {
    pub fn new(forge: Arc<dyn Forge>) -> Self {
        Self {
            forge,
            tries: Tries::default(),
            git: Git::new("git"),
            vars: Arc::new(|name| std::env::var(name).ok()),
            declared: None,
            wiring: Arc::default(),
            user_pull_request: Arc::new(AtomicBool::new(false)),
        }
    }

    /// The landing of a group that names none, instead of the user's setting.
    pub fn with_default_pull_request(self, pull_request: bool) -> Self {
        self.user_pull_request.store(pull_request, Ordering::SeqCst);
        self
    }

    /// Keeps the default landing at the user's `task_groups.landing` setting.
    pub fn follow_landing(&self, cx: &mut gpui::App) {
        use ::settings::Settings as _;
        fn read(cx: &gpui::App) -> Option<bool> {
            bongos_work::group_settings::TaskGroupsSettings::try_get(cx)
                .map(|settings| settings.landing == bongos_work_model::LandingMode::PullRequest)
        }
        let landing = self.user_pull_request.clone();
        if let Some(value) = read(cx) {
            landing.store(value, Ordering::SeqCst);
        }
        if cx.has_global::<::settings::SettingsStore>() {
            cx.observe_global::<::settings::SettingsStore>(move |cx| {
                if let Some(value) = read(cx) {
                    landing.store(value, Ordering::SeqCst);
                }
            })
            .detach();
        }
    }

    /// Reads the declared repositories from the engine's `wiring`.
    pub fn with_wiring(mut self, wiring: Arc<crate::extensions::EngineWiring>) -> Self {
        self.wiring = wiring;
        self
    }

    pub fn with_git(mut self, git: Git) -> Self {
        self.git = git;
        self
    }

    pub fn with_vars(mut self, vars: EnvLookup) -> Self {
        self.vars = vars;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_declared(mut self, declared: Vec<RepoAccess>) -> Self {
        self.declared = Some(declared);
        self
    }

    #[cfg(test)]
    pub(crate) fn wait_finished(&self, count: usize) -> Vec<Finish> {
        self.tries.wait_for(count)
    }

    fn plan(&self, start: &BuiltinStart<'_>) -> Result<Publish, Failure> {
        let key = start.key;
        let binding = binding(start)?;
        let mut scope = crate::task_link::prompt_scope(&binding.inputs);
        crate::dispatch_agent::add_results(
            &mut scope,
            start.state,
            start.binding.map(|binding| binding.attempt_dir.as_path()),
        );
        let with = expand_with(node_with(start)?, &scope, true)
            .map_err(|error| invalid(key, format!("`with` cannot be expanded: {error}")))?;
        let option = |name: &str| -> Result<Option<String>, Failure> {
            match with.get(name) {
                None => Ok(None),
                Some(value) => value
                    .as_str()
                    .map(|text| Some(text.trim().to_string()).filter(|text| !text.is_empty()))
                    .ok_or_else(|| invalid(key, format!("`with.{name}` must be text"))),
            }
        };
        // The task's own facts: a declared input of the source wins, else the task itself, so a
        // definition that declares no `task.*` input still publishes the right pull request.
        let task = task_file(binding).map(|mut file| {
            // The setup's copy was taken when the run began; the parent may have landed since,
            // which clears `work_ahead_parent` and resets `base` on disk.
            if let Some(source) = &binding.setup.task_source
                && let Ok(current) = bongos_work_model::io::read_task(&source.task_toml)
            {
                file.work_ahead_parent = current.work_ahead_parent;
                file.base = current.base;
            }
            file
        });
        let input = |source: &str| {
            binding
                .inputs
                .iter()
                .find(|input| input.source == source)
                .and_then(|input| input.value.as_ref())
                .map(|value| value.to_text())
                .filter(|text| !text.trim().is_empty())
        };
        let task_text = |value: Option<&str>| {
            value
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
        };
        // Only an open or approved result counts as the task's pull request (the same live states
        // the work model derives from); a closed or merged one does not.
        let result_pr = task
            .as_ref()
            .and_then(|task| task.result.as_ref())
            .filter(|result| {
                matches!(
                    result.state,
                    Some(ResultState::Open | ResultState::Approved)
                )
            })
            .and_then(|result| task_text(result.url.as_deref()));
        let finished = finished_group_branch(binding, node_with(start)?);
        let (Some(worktree), Some(branch)) = (
            binding.checkout.worktree.clone(),
            finished.clone().or_else(|| binding.checkout.branch.clone()),
        ) else {
            return Err(failure(
                FailureReason::WorktreeUnavailable,
                key,
                "the task has no worktree or branch to publish",
            ));
        };
        let remote = task_remote_url(&self.git, binding);
        let declared = self
            .declared
            .clone()
            .unwrap_or_else(|| self.wiring.declared());
        let access =
            crate::repo_access::task_access(&declared, &binding.setup.repositories, &|| {
                remote.clone()
            });
        // The declared URL first: under GitHub authority the branch is pushed there, so the pull
        // request is opened there too, whatever `origin` (rewritten by git's `insteadOf`, say) says.
        let slug = option("repo")?
            .or_else(|| access.as_ref().and_then(|access| github_repo(&access.url)))
            .or_else(|| remote.as_deref().and_then(github_repo))
            .ok_or_else(|| {
                invalid(
                    key,
                    "cannot tell which repository to open the pull request in; \
                     set `with.repo` to owner/name",
                )
            })?;
        let repo = RepoRef::parse(&slug)
            .ok_or_else(|| invalid(key, format!("`{slug}` is not an owner/name repository")))?;
        let draft = match with.get("draft") {
            None => false,
            Some(value) => value
                .as_bool()
                .or_else(|| value.as_str().map(|text| text == "true"))
                .ok_or_else(|| invalid(key, "`with.draft` must be true or false"))?,
        };
        // A group's finish opens its pull request into the default branch; a leaf that lands by
        // pull request opens its own against the group branch.
        let group_base = match &finished {
            Some(_) => input("task.group_branch.default_branch"),
            None => match group_landing(binding, self.user_pull_request.load(Ordering::SeqCst)) {
                Some(GroupLanding::PullRequest(name)) => Some(name),
                _ => None,
            },
        };
        let (target, options) = match &access {
            // Under GitHub authority: the repository's token reaches git's credential helper and
            // the forge call, nothing else.
            Some(access) => {
                let repository = bongos_work::settings::Repository {
                    name: access.name.clone(),
                    path: worktree.to_string_lossy().into_owned(),
                    setup_command: None,
                    merge_is_ship: true,
                    deployments: false,
                    branch_template: String::new(),
                    worktree_root: None,
                    url: Some(access.url.clone()),
                    default_branch: None,
                    merge_method: None,
                    token: Some(access.token.clone()),
                };
                let vars = self.vars.clone();
                let lookup = move |name: &str| vars(name).map(std::ffi::OsString::from);
                let headless = std::env::current_exe().ok();
                let target = branch_sync::target_with(&repository, &lookup, headless.as_deref());
                let options = (self.vars)(&access.token)
                    .filter(|token| !token.is_empty())
                    .map_or_else(CallOptions::default, |token| {
                        CallOptions::with_token(Token::new(token))
                    });
                (target, options)
            }
            // Otherwise a plain `git push origin` with the user's own credentials.
            None => (SyncTarget::new(slug, worktree), CallOptions::default()),
        };
        Ok(Publish {
            branch,
            repo,
            grouped: finished.is_none() && group_base.is_some(),
            push: finished.is_none(),
            finish: finished.is_some(),
            base: {
                let task_base = || {
                    input("task.base")
                        .or_else(|| task_text(task.as_ref().and_then(|task| task.base.as_deref())))
                };
                // A worked-ahead child's pull request targets its parent's branch until the parent
                // lands, whatever the group lands into (the landing retarget moves it then).
                let worked_ahead = task
                    .as_ref()
                    .is_some_and(|task| task.work_ahead_parent.is_some());
                match option("base")? {
                    Some(base) => Some(base),
                    None if worked_ahead => task_base().or(group_base),
                    None => group_base.or_else(task_base),
                }
            },
            result_pr,
            goal: input("task.goal")
                .or_else(|| task_text(task.as_ref().map(|task| task.goal.as_str())))
                .unwrap_or_default(),
            text: option("text")?.unwrap_or_default(),
            draft,
            target,
            options,
        })
    }
}

/// The title and body of the pull request: the first line of `text` and the rest, or the goal as
/// the title when `text` has none.
pub(crate) fn title_and_body(text: &str, goal: &str, branch: &str) -> (String, String) {
    let text = text.trim();
    let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
    let title = first.trim().trim_start_matches('#').trim();
    let title = if title.is_empty() { goal.trim() } else { title };
    let title = if title.is_empty() { branch } else { title };
    (title.to_string(), rest.trim().to_string())
}

/// The task's own file: the one the work tree joined for a task of a new-format project, else its
/// `task.toml`. `None` when it cannot be read.
pub(crate) fn task_file(binding: &RunBinding) -> Option<TaskFile> {
    match &binding.setup.task_source {
        Some(source) => Some(source.file.clone()),
        None => bongos_work_model::io::read_task(&bongos_work_model::layout::task_file(
            &binding.task_dir,
        ))
        .ok(),
    }
}

/// Whether `url` is a pull request of `repo`.
fn is_pr_of(url: &str, repo: &RepoRef) -> bool {
    pr_url(url).is_some_and(|(_, found)| found.eq_ignore_ascii_case(repo.as_str()))
}

/// A forge failure as the node's failure: its reason, and the class named first in its text.
fn forge_failure(key: &NodeKey, step: &str, error: &ForgeError) -> Failure {
    let (class, reason) = match error {
        ForgeError::RateLimited { .. } => ("rate-limited", FailureReason::HostingRateLimit),
        ForgeError::Denied | ForgeError::Forbidden => ("denied", FailureReason::ForgeAccessRefused),
        ForgeError::NotFound => ("not-found", FailureReason::RepositoryUnavailable),
        ForgeError::Offline => ("offline", FailureReason::ServiceUnavailable),
        ForgeError::Other(_) | ForgeError::Unsupported => {
            ("other", FailureReason::ServiceUnavailable)
        }
    };
    failure(reason, key, format!("forge {class}: {step}: {error}"))
}

fn run(forge: &dyn Forge, plan: &Publish, key: &NodeKey) -> Result<serde_json::Value, Failure> {
    // The branch first, so a later try finds it on the remote.
    if plan.push {
        match futures::executor::block_on(branch_sync::push(&plan.target, &plan.branch)) {
            Ok(Pushed::Pushed) => {}
            Ok(Pushed::NoBranch) => {
                return Err(failure(
                    FailureReason::WorktreeUnavailable,
                    key,
                    format!("there is no branch {} to push", plan.branch),
                ));
            }
            Err(error) => return Err(failure(error.reason, key, error.message)),
        }
    }
    if let Some(url) = plan
        .result_pr
        .as_deref()
        .filter(|url| is_pr_of(url, &plan.repo))
    {
        return Ok(pr_output(plan, url));
    }
    // Then the branch's own pull request, before any is opened.
    let found = forge
        .pr_find(&plan.options, &plan.repo, &plan.branch)
        .map_err(|error| forge_failure(key, "looking for the branch's pull request", &error))?;
    let resolve_base = || match &plan.base {
        Some(base) => base.clone(),
        None => forge
            .repo_view(&plan.options, &plan.repo)
            .ok()
            .map(|info| info.default_branch.trim().to_string())
            .filter(|branch| !branch.is_empty())
            .unwrap_or_else(|| "main".to_string()),
    };
    // A group's finish adopts only a pull request into the default branch: one from the group
    // branch into anywhere else is not the group's.
    let finish_base = plan.finish.then(&resolve_base);
    let adopted = found.filter(|info: &PrInfo| {
        info.state == PrState::Open
            && finish_base
                .as_deref()
                .is_none_or(|base| info.base_branch == base)
    });
    let info = match adopted {
        Some(info) => info,
        None => {
            let (title, body) = title_and_body(&plan.text, &plan.goal, &plan.branch);
            let base = finish_base.unwrap_or_else(&resolve_base);
            forge
                .pr_open(
                    &plan.options,
                    &plan.repo,
                    &PrRequest {
                        title,
                        body,
                        head: plan.branch.clone(),
                        base,
                        draft: plan.draft,
                    },
                )
                .map_err(|error| forge_failure(key, "opening the pull request", &error))?
        }
    };
    Ok(pr_output(plan, &info.url))
}

/// The node's output for the pull request `url`: with `target = "group"` when it is against a
/// group branch.
fn pr_output(plan: &Publish, url: &str) -> serde_json::Value {
    if plan.grouped {
        json!({ "pr": url, "target": "group" })
    } else {
        json!({ "pr": url })
    }
}

impl BuiltinNode for PublishNode {
    fn start(&self, start: BuiltinStart<'_>) -> Result<(), Failure> {
        // A task that lands directly on its group branch has no pull request: nothing is pushed
        // or opened, and the definition routes on `target` to its landing node.
        // A group's own finish always opens its pull request into the default branch.
        let user_pull_request = self.user_pull_request.load(Ordering::SeqCst);
        let bound = binding(&start)?;
        let with = node_with(&start)?;
        if let Some(refusal) = finish_refusal(bound, with, start.key) {
            return Err(refusal);
        }
        if finished_group_branch(bound, with).is_none()
            && group_landing(bound, user_pull_request) == Some(GroupLanding::Direct)
        {
            let id = (start.run.to_string(), start.key.clone(), start.try_number);
            return self
                .tries
                .spawn(id, |_, _| Ok(json!({ "pr": "", "target": "direct" })));
        }
        let plan = self.plan(&start)?;
        let forge = self.forge.clone();
        let key = start.key.clone();
        let id = (start.run.to_string(), key.clone(), start.try_number);
        self.tries
            .spawn(id, move |_, _| run(forge.as_ref(), &plan, &key))
    }

    fn poll(&self) -> Vec<Finish> {
        self.tries.poll()
    }

    fn stop(&self, tries: &[(String, NodeKey)]) {
        self.tries.stop(tries);
    }
}

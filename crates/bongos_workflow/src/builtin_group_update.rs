//! The shipped `group-update` program node: brings the run's group branch up to date with its
//! default branch ([`group_update::update`]), on the remote, with a merge commit. The run's task
//! is the branch-owning group.
//!
//! When the try starts, before anything is fetched, it takes the group's pending update request
//! ([`groups::update_started`] on the group's run record): a request made while it runs stays
//! pending for the next update. An update that left the branch current records when it did
//! ([`groups::update_ended`]), so a rerun after an update that was pushed but not recorded is up
//! to date and records it then.
//!
//! Its output `result` is `up-to-date`, `merged` (with the merge commit as `oid`), `conflict` (with
//! the conflicted paths as `files`, nothing pushed) or `halted` (more lost races than it
//! tolerates, with a `message` naming the group branch); a definition routes on it. An unreachable
//! remote, a denied push or any other failure fails the try with its reason
//! ([`UpdateOutcome::failure_reason`]).
//!
//! `with` keys, all optional and all expanded (`{{inputs.x}}`, `{{nodes.n.f}}`) first:
//! `group_branch` (default the input from `task.group_branch.name`, else the task's own
//! `[group_branch]`), `default_branch` (default the input from `task.group_branch.default_branch`,
//! else the task's base, else `main`), `retries` (default the input from
//! `task.group_branch.landing_retries`, else the group's `landing_retries`, else the
//! `task_groups.landing_retries` setting) and `remote` (default `origin`).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use bongos_project_repo::Git;
use bongos_work::group_branch::GroupRepo;
use bongos_work::group_store::GroupStore;
use bongos_work::group_update::{self, UpdateOutcome, UpdateRequest};
use bongos_work_model::Timestamp;
use bongos_work_model::groups;
use bongos_workflow_model::{Failure, FailureReason, NodeKey};
use serde_json::{Value, json};

use crate::builtin_nodes::{BuiltinNode, BuiltinNodes, BuiltinStart};
use crate::builtin_run::{Tries, binding, failure, invalid, node_with};
use crate::dispatch_program::expand_with;
use crate::runtime::{Finish, RunBinding};

/// The `use` name of the node.
pub const GROUP_UPDATE_USE: &str = bongos_workflow_model::validate::GROUP_UPDATE;

/// The run records of the group a run's binding names, or why there are none.
pub type GroupStores = Arc<dyn Fn(&RunBinding) -> Result<Arc<GroupStore>, String> + Send + Sync>;

/// The time an update that left the branch current is recorded at.
pub type Clock = Arc<dyn Fn() -> Timestamp + Send + Sync>;

/// Registers the `group-update` built-in in the global registry. The group's records are those
/// of the open project repository whose files folder holds the run's task; the default retry bound
/// follows the `task_groups.landing_retries` setting.
pub fn register(cx: &mut gpui::App) {
    let open = bongos_work::OpenProjectRepos::global(cx);
    let executor = cx.background_executor().clone();
    let stores: GroupStores = Arc::new(move |binding: &RunBinding| {
        let repo = open
            .list()
            .into_iter()
            .map(|loaded| loaded.repo().clone())
            .find(|repo| binding.task_dir.starts_with(&repo.location().files))
            .ok_or_else(|| "the run's task is in no open project repository".to_string())?;
        GroupStore::for_project(&repo, executor.clone())
            .map(Arc::new)
            .map_err(|error| format!("{error:#}"))
    });
    let git = match Git::locate() {
        Ok(git) => git,
        Err(error) => {
            log::warn!("workflows: no git for the group-update built-in: {error}");
            return;
        }
    };
    let node = GroupUpdateNode::new(git, stores, Arc::new(bongos_work_model::now));
    follow_retries(node.retries.clone(), cx);
    BuiltinNodes::register(GROUP_UPDATE_USE, Arc::new(node), cx);
}

/// Keeps `retries` at the `task_groups.landing_retries` setting.
pub(crate) fn follow_retries(retries: Arc<AtomicU32>, cx: &mut gpui::App) {
    use ::settings::Settings as _;
    fn read(cx: &gpui::App) -> Option<u32> {
        bongos_work::group_settings::TaskGroupsSettings::try_get(cx)
            .map(|settings| settings.landing_retries)
    }
    if let Some(value) = read(cx) {
        retries.store(value, Ordering::SeqCst);
    }
    if cx.has_global::<::settings::SettingsStore>() {
        cx.observe_global::<::settings::SettingsStore>(move |cx| {
            if let Some(value) = read(cx) {
                retries.store(value, Ordering::SeqCst);
            }
        })
        .detach();
    }
}

/// The retry bound when neither the node, an input nor the group names one, until the settings
/// are read.
pub(crate) const DEFAULT_RETRIES: u32 = 3;

/// What a try needs, read at its start.
struct Plan {
    group: String,
    store: Arc<GroupStore>,
    repo: GroupRepo,
    group_branch: String,
    default_branch: String,
    retries: u32,
    scratch: PathBuf,
}

/// The `group-update` built-in.
pub struct GroupUpdateNode {
    git: Git,
    stores: GroupStores,
    now: Clock,
    /// The retry bound of a group that names none.
    retries: Arc<AtomicU32>,
    tries: Tries,
}

impl GroupUpdateNode {
    pub fn new(git: Git, stores: GroupStores, now: Clock) -> Self {
        Self {
            git,
            stores,
            now,
            retries: Arc::new(AtomicU32::new(DEFAULT_RETRIES)),
            tries: Tries::default(),
        }
    }

    /// The retry bound of a group that names none, instead of the setting.
    pub fn with_default_retries(self, retries: u32) -> Self {
        self.retries.store(retries, Ordering::SeqCst);
        self
    }

    #[cfg(test)]
    pub(crate) fn wait_finished(&self, count: usize) -> Vec<Finish> {
        self.tries.wait_for(count)
    }

    fn plan(&self, start: &BuiltinStart<'_>) -> Result<Plan, Failure> {
        let key = start.key;
        let binding = binding(start)?;
        let target = GroupTarget::read(start, self.retries.load(Ordering::SeqCst))?;
        // Git runs from the trusted checkout `start_group` set, never the run's tree: the run's
        // agent wrote that tree, so a crafted `.git` there could run code or redirect pushes.
        let directory = binding.checkout.worktree.clone().ok_or_else(|| {
            failure(
                FailureReason::WorktreeUnavailable,
                key,
                "the group run has no trusted checkout to update its branch from",
            )
        })?;
        let store = (self.stores)(binding).map_err(|error| {
            failure(
                FailureReason::ServiceUnavailable,
                key,
                format!("the group's run record cannot be reached: {error}"),
            )
        })?;
        Ok(Plan {
            group: binding.task_id.clone(),
            store,
            repo: GroupRepo::new(self.git.clone(), directory, target.remote),
            group_branch: target.group_branch,
            default_branch: target.default_branch,
            retries: target.retries,
            scratch: target.scratch,
        })
    }
}

/// The group branch a group built-in writes and how, read from the node's `with`, the run's
/// inputs and the task at the start of a try.
pub(crate) struct GroupTarget {
    pub group_branch: String,
    pub default_branch: String,
    pub retries: u32,
    pub remote: String,
    /// The run's directory, where temporary worktrees are made.
    pub scratch: PathBuf,
}

impl GroupTarget {
    /// The target of the try `start` (see the module documentation for the `with` keys);
    /// `default_retries` is the bound when neither the node, an input nor the group names one.
    pub(crate) fn read(start: &BuiltinStart<'_>, default_retries: u32) -> Result<Self, Failure> {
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
        // A declared input of the source wins over the task itself, so a definition that declares
        // no `task.group_branch.*` input still writes the group's own branch.
        let input = |source: &str| {
            binding
                .inputs
                .iter()
                .find(|input| input.source == source)
                .and_then(|input| input.value.as_ref())
                .map(|value| value.to_text().trim().to_string())
                .filter(|text| !text.is_empty())
        };
        let task = crate::builtin_publish::task_file(binding);
        let declared = task.as_ref().and_then(|task| task.group_branch.as_deref());
        let group_branch = option("group_branch")?
            .or_else(|| input("task.group_branch.name"))
            .or_else(|| declared.map(|group| group.name.trim().to_string()))
            .filter(|name| !name.is_empty())
            .ok_or_else(|| {
                invalid(
                    key,
                    "the task declares no [group_branch] and `with.group_branch` names none",
                )
            })?;
        let default_branch = option("default_branch")?
            .or_else(|| input("task.group_branch.default_branch"))
            .or_else(|| {
                task.as_ref()
                    .and_then(|task| task.base.as_deref())
                    .map(str::trim)
                    .filter(|base| !base.is_empty())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "main".to_string());
        let count = |text: String, from: &str| {
            text.parse::<u32>()
                .map_err(|_| invalid(key, format!("{from} must be a whole number, not {text:?}")))
        };
        let retries = match with.get("retries") {
            Some(value) => match value.as_integer() {
                Some(number) => u32::try_from(number)
                    .map_err(|_| invalid(key, "`with.retries` must be a whole number"))?,
                None => count(
                    value.as_str().unwrap_or_default().trim().to_string(),
                    "`with.retries`",
                )?,
            },
            None => match input("task.group_branch.landing_retries") {
                Some(text) => count(text, "the input `task.group_branch.landing_retries`")?,
                None => declared
                    .and_then(|group| group.landing_retries)
                    .unwrap_or(default_retries),
            },
        };
        let remote = option("remote")?.unwrap_or_else(|| "origin".to_string());
        let scratch = start.scratch().ok_or_else(|| {
            failure(
                FailureReason::WorktreeUnavailable,
                key,
                "the run has no directory to write the group branch from",
            )
        })?;
        Ok(Self {
            group_branch,
            default_branch,
            retries,
            remote,
            scratch,
        })
    }
}

/// The try's result or failure for `outcome`.
pub(crate) fn finish_value(key: &NodeKey, outcome: &UpdateOutcome) -> Result<Value, Failure> {
    match outcome {
        UpdateOutcome::UpToDate => Ok(json!({ "result": "up-to-date" })),
        UpdateOutcome::Merged { oid } => Ok(json!({ "result": "merged", "oid": oid })),
        UpdateOutcome::Conflict { files } => Ok(json!({ "result": "conflict", "files": files })),
        UpdateOutcome::Halted(message) => Ok(json!({ "result": "halted", "message": message })),
        other => Err(failure(
            other
                .failure_reason()
                .unwrap_or(FailureReason::WorktreeUnavailable),
            key,
            other.to_string(),
        )),
    }
}

fn run(plan: &Plan, now: &Clock, key: &NodeKey) -> Result<Value, Failure> {
    let unreachable = |doing: &str, error: anyhow::Error| {
        failure(
            FailureReason::ServiceUnavailable,
            key,
            format!("{doing} the group's run record: {error:#}"),
        )
    };
    // The pending request is taken before anything is fetched: one made from now on is the next.
    futures::executor::block_on(plan.store.apply(&plan.group, groups::update_started))
        .map_err(|error| unreachable("clearing the update request on", error))?
        .map_err(|refusal| invalid(key, refusal.to_string()))?;
    let outcome = futures::executor::block_on(group_update::update(UpdateRequest {
        repo: &plan.repo,
        group_branch: &plan.group_branch,
        default_branch: &plan.default_branch,
        retries: plan.retries,
        run_directory: &plan.scratch,
    }));
    if matches!(
        outcome,
        UpdateOutcome::UpToDate | UpdateOutcome::Merged { .. }
    ) {
        let recorded = outcome.recorded();
        let at = now();
        futures::executor::block_on(plan.store.apply(&plan.group, |record| {
            groups::update_ended(record, &recorded, at)
        }))
        .map_err(|error| unreachable("recording the update on", error))?
        .map_err(|refusal| invalid(key, refusal.to_string()))?;
    }
    finish_value(key, &outcome)
}

impl BuiltinNode for GroupUpdateNode {
    fn start(&self, start: BuiltinStart<'_>) -> Result<(), Failure> {
        let plan = self.plan(&start)?;
        let now = self.now.clone();
        let key = start.key.clone();
        let id = (start.run.to_string(), key.clone(), start.try_number);
        self.tries.spawn(id, move |_, _| run(&plan, &now, &key))
    }

    fn poll(&self) -> Vec<Finish> {
        self.tries.poll()
    }

    fn stop(&self, tries: &[(String, NodeKey)]) {
        self.tries.stop(tries);
    }
}

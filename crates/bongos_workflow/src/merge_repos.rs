//! The shipped `merge` node in a task's several repositories. `with.repos` names the repositories
//! to merge, in order (default: the task's repositories, the primary first); a name the task does
//! not list fails validation at the start. A run in one repository merges as it always did.
//!
//! The repositories are merged one at a time in that order, each run branch into the task's
//! branch there: into the task's own tree of the repository when it has one, else (a branch-only
//! start, as a lane's) into the branch itself with no checkout ([`merge_project_run`], refused
//! while any worktree has the branch out). After each success the node records
//! `Event::RepoMerged`. Nothing merged is ever undone:
//! - a failure before any repository merged is the merge's own failure (a conflict or a refusal);
//! - a failure after at least one merged takes the node's `partial` route when its output declares
//!   the value and a route for it (`{ result = "partial", merged = [..], failed = "<repo>: <why>" }`,
//!   with `merged` and `failed` only when the output declares them), else fails the node
//!   `PartlyMerged` ("app merged, docs failed (conflict in x)");
//! - a retry step of the key reads this attempt's `RepoMerged` events of the key and skips those
//!   repositories, so only the failed one and the ones after it are merged.
//!
//! The git directory of a further repository's run tree is never read from that tree alone: it is
//! trusted only as a linked worktree of the repository's common git directory, read in the task's
//! own tree of the repository or else in the repository's primary checkout (`work.repositories`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use bongos_workflow_model::definition::{Definition, FieldType, Node, NodeKind};
use bongos_workflow_model::{Event, Failure, FailureReason, NodeKey};
use serde_json::{Value, json};

use crate::builtin_merge::{
    self, MergeRefusal, MergeRequest, MergeStyle, Merged, ProjectMergeRefusal, ProjectMergeRequest,
    ProjectMerged, merge_project_run,
};
use crate::builtin_nodes::BuiltinStart;
use crate::worktrees::{At, Git};

/// The `use` of the shipped merge node.
pub const MERGE_USE: &str = "merge";

/// The value of `result` that names the merge's compensation route.
pub const PARTIAL: &str = "partial";

/// The repositories `with.repos` names, in order; `None` when it names none.
pub fn declared_repos(with: &toml::Table) -> Result<Option<Vec<String>>, String> {
    let Some(value) = with.get("repos") else {
        return Ok(None);
    };
    let names = value
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .map(|item| item.as_str().map(str::to_string))
                .collect::<Option<Vec<_>>>()
        })
        .filter(|names| !names.is_empty() && names.iter().all(|name| !name.is_empty()))
        .ok_or_else(|| "`with.repos` must be a list of repository names".to_string())?;
    for (index, name) in names.iter().enumerate() {
        if names[..index].contains(name) {
            return Err(format!("`with.repos` names {name} twice"));
        }
    }
    Ok(Some(names))
}

/// What a merge key landed so far in a run that landed some of its repositories but not all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartlyLanded {
    pub key: NodeKey,
    /// The repositories merged, in the order of the merge.
    pub merged: Vec<String>,
    /// The repositories not merged yet, in the order of the merge; the first is the one that failed
    /// when `failed` is true.
    pub rest: Vec<String>,
    /// Whether the run stopped at the key (it failed, or the key is held).
    pub failed: bool,
}

impl PartlyLanded {
    /// "app merged, docs failed" (or "docs pending" while the merge still runs).
    pub fn text(&self) -> String {
        let next = self.rest.first().map(String::as_str).unwrap_or("");
        let verb = if self.failed { "failed" } else { "pending" };
        format!("{} merged, {next} {verb}", self.merged.join(", "))
    }
}

/// The last merge key of the run (in log order) that has some but not all of its repositories
/// merged. `task_repositories` is the task's list, the default of a merge without `with.repos`.
pub fn partly_landed(
    state: &bongos_workflow_model::RunState,
    definition: &Definition,
    task_repositories: &[String],
) -> Option<PartlyLanded> {
    let mut keys: Vec<&NodeKey> = state
        .finished
        .iter()
        .map(|finished| &finished.key)
        .filter(|key| state.repos_merged.contains_key(*key))
        .collect();
    keys.extend(
        state
            .repos_merged
            .keys()
            .filter(|key| !keys.contains(key))
            .collect::<Vec<_>>(),
    );
    let key = keys.last().copied()?;
    let done = state.repos_merged.get(key)?;
    let declared = definition
        .node(&key.node)
        .and_then(|node| declared_repos(&node.with).ok().flatten());
    let order = declared.unwrap_or_else(|| task_repositories.to_vec());
    let (merged, rest): (Vec<String>, Vec<String>) = order
        .into_iter()
        .partition(|name| done.iter().any(|merge| &merge.repo == name));
    if merged.is_empty() || rest.is_empty() {
        return None;
    }
    let failed = matches!(
        state.ended,
        Some((bongos_workflow_model::record::EndState::Failed, _))
    ) || state.held.contains_key(key);
    Some(PartlyLanded {
        key: key.clone(),
        merged,
        rest,
        failed,
    })
}

/// Refuses a `with.repos` that names a repository not in `repositories` (the task's).
pub fn check_declared(names: &[String], repositories: &[String]) -> Result<(), String> {
    match names.iter().find(|name| !repositories.contains(name)) {
        Some(name) if repositories.is_empty() => Err(format!(
            "`with.repos` names {name}, but the task names no repository"
        )),
        Some(name) => Err(format!(
            "`with.repos` names {name}, which is not one of the task's repositories ({})",
            repositories.join(", ")
        )),
        None => Ok(()),
    }
}

/// Checks the `with.repos` of every merge node of `definition` against the task's repositories.
pub fn check_definition(definition: &Definition, repositories: &[String]) -> Result<(), String> {
    for node in definition.nodes.iter().filter(|node| is_merge(node)) {
        if let Some(names) = declared_repos(&node.with)? {
            check_declared(&names, repositories)
                .map_err(|message| format!("node {}: {message}", node.name))?;
        }
    }
    Ok(())
}

fn is_merge(node: &Node) -> bool {
    node.kind.value == NodeKind::Program
        && node
            .use_node
            .as_ref()
            .is_some_and(|use_node| use_node.value == MERGE_USE)
}

/// The fields a partial result fills: set only when the node's output has `partial` among the
/// values of `result` and a route for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PartialRoute {
    merged: bool,
    failed: bool,
}

fn partial_route(node: &Node) -> Option<PartialRoute> {
    let declared = node.output.iter().any(|field| {
        field.name == "result"
            && matches!(&field.field_type, FieldType::Choice(values) if values.iter().any(|value| value == PARTIAL))
    });
    let routed = node.routes.iter().any(|route| {
        route
            .when
            .iter()
            .any(|condition| condition.field == "result" && condition.value == PARTIAL)
    });
    (declared && routed).then(|| PartialRoute {
        merged: node.output.iter().any(|field| field.name == "merged"),
        failed: node.output.iter().any(|field| field.name == "failed"),
    })
}

/// The merge of one repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RepoStep {
    pub repo: String,
    pub run_tree: PathBuf,
    pub run_branch: String,
    /// The run tree's git directory when the run's record names it (the primary's).
    pub run_git_dir: Option<PathBuf>,
    /// A trusted checkout of the repository its common git directory is read in, for a run tree
    /// whose git directory the record does not name.
    pub common_from: Option<PathBuf>,
    /// The task's own tree of the repository; `None` merges into the branch with no checkout.
    pub task_worktree: Option<PathBuf>,
    pub task_branch: String,
}

/// A merge in several repositories, planned at the start of a try.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MultiMerge {
    /// The repositories still to merge, in order.
    pub steps: Vec<RepoStep>,
    /// The repositories this attempt already merged for the key, in order: skipped.
    pub merged: Vec<String>,
    pub partial: Option<PartialRoute>,
    pub style: MergeStyle,
    pub run_id: String,
    pub workflow: String,
    pub todo: String,
}

/// The merge of `start`: `None` for a run in one repository, which merges as it always did (once
/// `with.repos` is checked), else each repository to merge.
pub(crate) fn plan(
    start: &BuiltinStart<'_>,
    style: MergeStyle,
    checkouts: &BTreeMap<String, PathBuf>,
) -> Result<Option<MultiMerge>, Failure> {
    let key = start.key;
    let invalid = |detail: String| {
        Failure::new(
            FailureReason::ProgramResultInvalid,
            Some(key.clone()),
            detail,
        )
    };
    let unavailable = |detail: String| {
        Failure::new(
            FailureReason::WorktreeUnavailable,
            Some(key.clone()),
            detail,
        )
    };
    let Some(binding) = start.binding else {
        return Ok(None);
    };
    let Some(node) = start.definition.node(&key.node) else {
        return Ok(None);
    };
    let setup = &binding.setup;
    let repositories: Vec<String> = if setup.repositories.is_empty() {
        setup.trees.iter().map(|tree| tree.repo.clone()).collect()
    } else {
        setup.repositories.clone()
    };
    let declared = declared_repos(&node.with).map_err(invalid)?;
    if let Some(names) = &declared {
        check_declared(names, &repositories).map_err(invalid)?;
    }
    if setup.trees.len() < 2 {
        return Ok(None);
    }
    let order = declared.unwrap_or(repositories);
    let done: Vec<&str> = start
        .state
        .repos_merged
        .get(key)
        .map(|merged| merged.iter().map(|merge| merge.repo.as_str()).collect())
        .unwrap_or_default();
    let primary = &setup.trees[0];
    let mut merged = Vec::new();
    let mut steps = Vec::new();
    for name in order {
        if done.contains(&name.as_str()) {
            merged.push(name);
            continue;
        }
        let tree = setup
            .trees
            .iter()
            .find(|tree| tree.repo == name)
            .ok_or_else(|| unavailable(format!("the run has no tree of {name}")))?;
        let step = if tree.repo == primary.repo {
            let task_branch = binding.checkout.branch.clone().ok_or_else(|| {
                unavailable(format!("the task has no branch in {name} to merge into"))
            })?;
            RepoStep {
                repo: name,
                run_tree: binding.worktree.path.clone(),
                run_branch: binding.worktree.branch.clone(),
                run_git_dir: Some(binding.worktree.git_dir.clone()),
                common_from: None,
                task_worktree: binding.checkout.worktree.clone(),
                task_branch,
            }
        } else {
            let source = setup.repos.iter().find(|source| source.repo == name);
            // A branch-only start names the task's branch alike in every repository.
            let task_branch = match source {
                Some(source) => source.branch.clone(),
                None => binding.checkout.branch.clone().ok_or_else(|| {
                    unavailable(format!("the task has no branch in {name} to merge into"))
                })?,
            };
            RepoStep {
                common_from: source
                    .map(|source| source.path.clone())
                    .or_else(|| checkouts.get(&name).cloned()),
                repo: name,
                run_tree: tree.path.clone(),
                run_branch: tree.branch.clone(),
                run_git_dir: None,
                task_worktree: source.map(|source| source.path.clone()),
                task_branch,
            }
        };
        steps.push(step);
    }
    Ok(Some(MultiMerge {
        steps,
        merged,
        partial: partial_route(node),
        style,
        run_id: start.run.to_string(),
        workflow: binding.workflow.clone(),
        todo: binding.task_id.clone(),
    }))
}

/// Why one repository's merge did not happen: the reason the node would fail with, and the text.
type StepFailure = (FailureReason, String);

/// Merges each repository of `merge` in order, calling `merged_one` (which records
/// `RepoMerged`) after each success and `merging` with each task worktree and git directory before
/// it is written, for a later recovery. `stopped` is checked before each repository.
pub(crate) async fn run(
    git: &Git,
    merge: &MultiMerge,
    key: &NodeKey,
    merged_one: &dyn Fn(Event),
    merging: &dyn Fn(&Path, &Path),
    stopped: &dyn Fn() -> bool,
) -> Result<Value, Failure> {
    let mut merged = merge.merged.clone();
    for step in &merge.steps {
        // A halt or cancel stops the repositories not started; what merged stays merged.
        if stopped() {
            return Ok(Value::Null);
        }
        match merge_one(git, merge, step, merging).await {
            Ok(head) => {
                merged_one(Event::RepoMerged {
                    key: key.clone(),
                    repo: step.repo.clone(),
                    head,
                });
                merged.push(step.repo.clone());
            }
            Err((reason, why)) => {
                let failed = format!("{}: {why}", step.repo);
                if merged.is_empty() {
                    return Err(Failure::new(reason, Some(key.clone()), failed));
                }
                if let Some(partial) = merge.partial {
                    let mut result = serde_json::Map::new();
                    result.insert("result".to_string(), json!(PARTIAL));
                    if partial.merged {
                        result.insert("merged".to_string(), json!(merged));
                    }
                    if partial.failed {
                        result.insert("failed".to_string(), json!(failed));
                    }
                    return Ok(Value::Object(result));
                }
                return Err(Failure::new(
                    FailureReason::PartlyMerged,
                    Some(key.clone()),
                    format!("{} merged, {} failed ({why})", merged.join(", "), step.repo),
                ));
            }
        }
    }
    Ok(json!({ "result": "merged" }))
}

/// Merges one repository; the task branch's new head.
async fn merge_one(
    git: &Git,
    merge: &MultiMerge,
    step: &RepoStep,
    merging: &dyn Fn(&Path, &Path),
) -> Result<String, StepFailure> {
    let unavailable = |why: String| (FailureReason::WorktreeUnavailable, why);
    let run_git_dir = match &step.run_git_dir {
        Some(git_dir) => git_dir.clone(),
        None => run_git_dir(git, step).await.map_err(unavailable)?,
    };
    match &step.task_worktree {
        Some(task_worktree) => {
            merging(task_worktree, &run_git_dir);
            let request = MergeRequest {
                task_worktree: task_worktree.clone(),
                run_git_dir,
                task_branch: step.task_branch.clone(),
                run_branch: step.run_branch.clone(),
                run_id: merge.run_id.clone(),
                workflow: merge.workflow.clone(),
                todo: merge.todo.clone(),
                style: merge.style,
                job: false,
            };
            match builtin_merge::merge(git, &request).await {
                Ok(Merged::FastForward { head } | Merged::MergeCommit { head }) => Ok(head),
                Err(refusal @ MergeRefusal::Conflict(_)) => {
                    Err((FailureReason::MergeConflict, refusal.to_string()))
                }
                Err(refusal) => Err(unavailable(refusal.to_string())),
            }
        }
        None => {
            // With no checkout the run branch is fast-forwarded when it can be, else merged with a
            // commit; `ff-only` refuses the commit before anything is written.
            let request = ProjectMergeRequest {
                run_tree: step.run_tree.clone(),
                run_git_dir,
                run_branch: step.run_branch.clone(),
                merge_into: step.task_branch.clone(),
                run_id: merge.run_id.clone(),
                workflow: merge.workflow.clone(),
            };
            let at = At {
                git_dir: &request.run_git_dir,
                directory: &request.run_tree,
                job: true,
            };
            if merge.style == MergeStyle::FfOnly {
                let task_ref = format!("refs/heads/{}", request.merge_into);
                let run_ref = format!("refs/heads/{}", request.run_branch);
                let fast_forward = is_ancestor(git, at, &task_ref, &run_ref)
                    .await
                    .map_err(unavailable)?;
                let already_in = is_ancestor(git, at, &run_ref, &task_ref)
                    .await
                    .map_err(unavailable)?;
                if !fast_forward && !already_in {
                    return Err(unavailable(MergeRefusal::NotFastForward.to_string()));
                }
            }
            match merge_project_run(git, &request).await {
                Ok(ProjectMerged::Merged { head }) => Ok(head),
                Ok(ProjectMerged::AlreadyIn) => {
                    let reference = format!("refs/heads/{}^{{commit}}", request.merge_into);
                    git.run_at(at, &["rev-parse", "--verify", "--quiet", &reference])
                        .await
                        .map_err(|error| unavailable(error.to_string()))
                }
                Err(refusal @ ProjectMergeRefusal::Conflict(_)) => {
                    Err((FailureReason::MergeConflict, refusal.to_string()))
                }
                Err(refusal) => Err(unavailable(refusal.to_string())),
            }
        }
    }
}

/// Whether `ancestor` is an ancestor of `of` (or the same commit).
async fn is_ancestor(git: &Git, at: At<'_>, ancestor: &str, of: &str) -> Result<bool, String> {
    let output = git
        .output_at(at, &["merge-base", "--is-ancestor", ancestor, of])
        .await
        .map_err(|error| error.to_string())?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(format!(
            "git merge-base --is-ancestor {ancestor} {of} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )),
    }
}

/// The git directory of a further repository's run tree: a linked worktree of the repository's
/// common git directory, read in a trusted checkout of it (the task's own tree there, else the
/// repository's primary checkout), never from the run tree alone.
async fn run_git_dir(git: &Git, step: &RepoStep) -> Result<PathBuf, String> {
    let from = step.common_from.as_ref().ok_or_else(|| {
        format!(
            "no trusted git directory is known for {}: the task has no tree there and \
             work.repositories does not list it",
            step.repo
        )
    })?;
    let common = git
        .run(
            from,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )
        .await
        .map_err(|error| error.to_string())?;
    let common = PathBuf::from(common)
        .canonicalize()
        .map_err(|error| format!("the git directory of {}: {error}", step.repo))?;
    bongos_confine::safe_git::linked_git_dir_from_record(&step.run_tree, &common)
        .map_err(|error| format!("{}: {error:#}", step.repo))
}

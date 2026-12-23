//! Results, edges and the stacked-branch commands: set and clear result, add and remove edge,
//! set unblock point, set merge ship, retarget and clear rebase.

use super::{Context, Outcome, edit_task, require_leaf};
use crate::deps::DepGraph;
use crate::rules::{self, EdgeKind, Place, Refusal};
use crate::store::WorkTree;
use crate::types::{
    Edge, EdgeScope, Extra, Kind, ResultKind, ResultState, StackedOn, TaskFile, TaskId, TaskResult,
    UnblockPoint,
};

/// Where `task: retarget` points a task whose stacked-on parent was cancelled.
#[derive(Clone, Debug, PartialEq)]
pub enum Retarget {
    /// Stacked on another sibling, by id.
    StackedOn(TaskId),
    /// After another sibling, by id.
    After(TaskId),
    /// Branched from main: no edge.
    Main,
}

pub fn unblock_name(point: UnblockPoint) -> &'static str {
    match point {
        UnblockPoint::Implemented => "implemented",
        UnblockPoint::Review => "review",
        UnblockPoint::Merged => "merged",
    }
}

/// Review for `stacked on`, Merged for `after`.
pub fn default_unblock(kind: EdgeKind) -> UnblockPoint {
    match kind {
        EdgeKind::After => UnblockPoint::Merged,
        EdgeKind::StackedOn => UnblockPoint::Review,
    }
}

fn result_kind_name(kind: ResultKind) -> &'static str {
    match kind {
        ResultKind::Pr => "pr",
        ResultKind::Prs => "prs",
        ResultKind::Document => "document",
        ResultKind::Link => "link",
        ResultKind::Findings => "findings",
        ResultKind::Branch => "branch",
    }
}

fn result_state_name(state: ResultState) -> &'static str {
    match state {
        ResultState::Open => "open",
        ResultState::Approved => "approved",
        ResultState::Merged => "merged",
        ResultState::Closed => "closed",
    }
}

fn describe(result: &TaskResult) -> String {
    let mut parts = vec![result_kind_name(result.kind).to_string()];
    parts.extend(result.url.clone());
    parts.extend(result.urls.iter().cloned());
    parts.extend(
        result
            .state
            .map(|state| result_state_name(state).to_string()),
    );
    parts.join(" ")
}

/// `task: set result`. A leaf holds one result: setting the same kind and URL again updates it
/// (its state, say), anything else is refused until `task: clear result`. A `babysit` leaf holds
/// a set of PRs; each set adds to it.
pub fn set_result(tree: &WorkTree, ctx: &Context, id: &str, result: TaskResult) -> Outcome {
    edit_task(tree, ctx, id, |place, file| {
        if !crate::groups::is_branch_group(place.task) {
            require_leaf(place, tree, "result")?;
        }
        rules::check_set_result(place.slug(), file, &result)?;
        let mut extra = file
            .result
            .as_ref()
            .map(|existing| existing.extra.clone())
            .unwrap_or_default();
        extra.extend(result.extra.clone());
        let new = if file.kind == Kind::Babysit {
            let mut urls: Vec<String> = Vec::new();
            let existing = file.result.as_ref();
            let all = existing
                .into_iter()
                .flat_map(|existing| existing.url.iter().chain(&existing.urls))
                .chain(result.url.iter().chain(&result.urls));
            for url in all {
                if !urls.contains(url) {
                    urls.push(url.clone());
                }
            }
            TaskResult {
                kind: ResultKind::Prs,
                url: None,
                state: result
                    .state
                    .or_else(|| existing.and_then(|existing| existing.state)),
                urls,
                extra,
            }
        } else {
            TaskResult { extra, ..result }
        };
        let detail = describe(&new);
        file.result = Some(new);
        Ok(("result set", Some(detail)))
    })
}

/// `task: clear result`.
pub fn clear_result(tree: &WorkTree, ctx: &Context, id: &str) -> Outcome {
    edit_task(tree, ctx, id, |place, file| {
        let Some(old) = file.result.take() else {
            return Err(format!("{} has no result", place.slug()));
        };
        Ok(("result cleared", Some(describe(&old))))
    })
}

/// Adds the edge to `target` on `file`, after the rules.
fn add_edge_to(
    place: &Place,
    tree: &WorkTree,
    file: &mut TaskFile,
    target: &str,
    kind: EdgeKind,
    unblock: Option<UnblockPoint>,
) -> Result<String, Refusal> {
    let target = Place::locate(tree, target)?.task;
    rules::check_edge(place, file, target, kind)?;
    let unblock = unblock.unwrap_or_else(|| default_unblock(kind));
    let name = match kind {
        EdgeKind::After => {
            file.after.push(Edge {
                task: target.slug.clone(),
                unblock,
                extra: Extra::new(),
            });
            "after"
        }
        EdgeKind::StackedOn => {
            file.stacked_on = Some(StackedOn {
                task: target.slug.clone(),
                unblock,
                extra: Extra::new(),
            });
            "stacked on"
        }
    };
    Ok(format!(
        "{name} {} ({})",
        target.slug,
        unblock_name(unblock)
    ))
}

/// Key of the cross-task edge list in a task file's `extra`.
const DEPENDS_ON: &str = "depends_on";

/// The id an entry of the raw `depends_on` list names, if it is a table with a string `id`.
fn entry_id(item: &toml::Value) -> Option<&str> {
    item.get("id")?.as_str()
}

/// The raw `depends_on` list of `file`, `None` when there is none. A value that is not a list is
/// refused: it is not ours to replace.
fn raw_depends_on<'a>(
    slug: &str,
    file: &'a mut TaskFile,
) -> Result<Option<&'a mut Vec<toml::Value>>, Refusal> {
    match file.extra.get_mut(DEPENDS_ON) {
        None => Ok(None),
        Some(toml::Value::Array(items)) => Ok(Some(items)),
        Some(_) => Err(format!(
            "depends_on in {slug} is not a list; fix the file first"
        )),
    }
}

/// Adds one table to the raw `depends_on` list, leaving every other entry as it is.
fn push_depends_on(
    slug: &str,
    file: &mut TaskFile,
    target: &str,
    unblock: UnblockPoint,
) -> Result<(), Refusal> {
    let mut entry = toml::Table::new();
    entry.insert("id".to_string(), toml::Value::String(target.to_string()));
    entry.insert(
        "unblock".to_string(),
        toml::Value::String(unblock_name(unblock).to_string()),
    );
    match raw_depends_on(slug, file)? {
        Some(items) => items.push(toml::Value::Table(entry)),
        None => {
            file.extra.insert(
                DEPENDS_ON.to_string(),
                toml::Value::Array(vec![toml::Value::Table(entry)]),
            );
        }
    }
    Ok(())
}

/// Removes the entries of the raw `depends_on` list that name `target`, leaving every other entry
/// as it is; an empty list removes the key. Returns whether one was removed.
fn pull_depends_on(slug: &str, file: &mut TaskFile, target: &str) -> Result<bool, Refusal> {
    let Some(items) = raw_depends_on(slug, file)? else {
        return Ok(false);
    };
    let before = items.len();
    items.retain(|item| entry_id(item) != Some(target));
    let removed = items.len() != before;
    if items.is_empty() {
        file.extra.remove(DEPENDS_ON);
    }
    Ok(removed)
}

/// Sets `unblock` on the entries of the raw `depends_on` list that name `target`, leaving every
/// other entry as it is. Returns whether the target has an entry, and whether one changed.
fn set_depends_on_unblock(
    slug: &str,
    file: &mut TaskFile,
    target: &str,
    point: UnblockPoint,
) -> Result<(bool, bool), Refusal> {
    let Some(items) = raw_depends_on(slug, file)? else {
        return Ok((false, false));
    };
    let name = unblock_name(point);
    let (mut found, mut changed) = (false, false);
    for item in items.iter_mut() {
        if entry_id(item) != Some(target) {
            continue;
        }
        let Some(table) = item.as_table_mut() else {
            continue;
        };
        found = true;
        let current = table.get("unblock").and_then(toml::Value::as_str);
        if current.unwrap_or("merged") != name {
            changed = true;
            table.insert("unblock".to_string(), toml::Value::String(name.to_string()));
        }
    }
    Ok((found, changed))
}

/// The task `target` names, for a command that takes any task of the project.
fn locate_target<'a>(tree: &'a WorkTree, target: &str) -> Result<Place<'a>, Refusal> {
    Place::locate(tree, target).map_err(|_| "unknown task".to_string())
}

/// Whether `target` is a sibling of the task at `place`.
fn is_sibling(place: &Place, target: &Place) -> bool {
    place
        .sibling(target.slug())
        .is_some_and(|task| task.dir == target.task.dir)
}

/// `task: add edge`: the task with `id` goes `after` or `stacked on` the sibling with `target`.
/// `unblock` defaults to Review for `stacked on` and Merged for `after`.
///
/// With [`EdgeScope::Project`], `target` is the id of any task in the project. A sibling gets the
/// slug-form edge of `kind`; any other task gets a `depends_on` entry with its id (kind `after`
/// only, unblock defaulting to Merged). Only that one entry is added to the file's raw list.
pub fn add_edge(
    tree: &WorkTree,
    ctx: &Context,
    id: &str,
    target: &str,
    kind: EdgeKind,
    unblock: Option<UnblockPoint>,
    scope: EdgeScope,
) -> Outcome {
    edit_task(tree, ctx, id, |place, file| {
        if scope == EdgeScope::Siblings {
            let detail = add_edge_to(place, tree, file, target, kind, unblock)?;
            return Ok(("edge added", Some(detail)));
        }
        let target_place = locate_target(tree, target)?;
        rules::check_cross_edge(place, file, &target_place, kind)?;
        if is_sibling(place, &target_place) {
            let detail = add_edge_to(place, tree, file, target, kind, unblock)?;
            return Ok(("edge added", Some(detail)));
        }
        let unblock = unblock.unwrap_or_else(|| default_unblock(EdgeKind::After));
        push_depends_on(place.slug(), file, target, unblock)?;
        let name = place
            .project
            .map(|project| DepGraph::from_project(&project.task).display_path(target))
            .unwrap_or_else(|| target_place.slug().to_string());
        Ok((
            "edge added",
            Some(format!("depends on {name} ({})", unblock_name(unblock))),
        ))
    })
}

/// `task: remove edge`: removes the edge naming the sibling `target_slug`, which may be a broken
/// edge naming no sibling at all. With [`EdgeScope::Project`] the target is an id: its
/// `depends_on` entry goes, and so does a slug-form edge to it when it is a sibling.
pub fn remove_edge(
    tree: &WorkTree,
    ctx: &Context,
    id: &str,
    target_slug: &str,
    scope: EdgeScope,
) -> Outcome {
    edit_task(tree, ctx, id, |place, file| {
        let mut removed = Vec::new();
        let mut slug = target_slug.to_string();
        if scope == EdgeScope::Project {
            if let Ok(target) = Place::locate(tree, target_slug) {
                if is_sibling(place, &target) {
                    slug = target.slug().to_string();
                }
            }
            if pull_depends_on(place.slug(), file, target_slug)? {
                removed.push(format!("depends on {target_slug}"));
            }
        }
        let target_slug = slug.as_str();
        let before = file.after.len();
        file.after.retain(|edge| edge.task != target_slug);
        if file.after.len() != before {
            removed.push(format!("after {target_slug}"));
        }
        if file
            .stacked_on
            .as_ref()
            .is_some_and(|edge| edge.task == target_slug)
        {
            file.stacked_on = None;
            removed.push(format!("stacked on {target_slug}"));
        }
        if removed.is_empty() {
            return Err(format!("{} has no edge to {target_slug}", place.slug()));
        }
        Ok(("edge removed", Some(removed.join(", "))))
    })
}

/// `task: set unblock point` on the edge naming `target_slug`; with [`EdgeScope::Project`] the
/// target is an id and a `depends_on` entry is changed too.
pub fn set_unblock_point(
    tree: &WorkTree,
    ctx: &Context,
    id: &str,
    target_slug: &str,
    point: UnblockPoint,
    scope: EdgeScope,
) -> Outcome {
    edit_task(tree, ctx, id, |place, file| {
        let mut found = false;
        let mut changed = false;
        let mut slug = target_slug.to_string();
        if scope == EdgeScope::Project {
            if let Ok(target) = Place::locate(tree, target_slug) {
                if is_sibling(place, &target) {
                    slug = target.slug().to_string();
                }
            }
            let (has, did) = set_depends_on_unblock(place.slug(), file, target_slug, point)?;
            found |= has;
            changed |= did;
        }
        let target_slug = slug.as_str();
        for edge in file
            .after
            .iter_mut()
            .filter(|edge| edge.task == target_slug)
        {
            found = true;
            changed |= edge.unblock != point;
            edge.unblock = point;
        }
        if let Some(edge) = file
            .stacked_on
            .as_mut()
            .filter(|edge| edge.task == target_slug)
        {
            found = true;
            changed |= edge.unblock != point;
            edge.unblock = point;
        }
        if !found {
            return Err(format!("{} has no edge to {target_slug}", place.slug()));
        }
        if !changed {
            return Err(format!(
                "the edge to {target_slug} already unblocks at {}",
                unblock_name(point)
            ));
        }
        Ok((
            "unblock point set",
            Some(format!("{target_slug}: {}", unblock_name(point))),
        ))
    })
}

/// `task: set merge ship`: whether a merged PR completes the ships todo of this task; `None`
/// follows the repository setting again.
pub fn set_merge_ship(tree: &WorkTree, ctx: &Context, id: &str, value: Option<bool>) -> Outcome {
    edit_task(tree, ctx, id, |place, file| {
        if file.merge_is_ship == value {
            return Err(format!("{} already has that setting", place.slug()));
        }
        file.merge_is_ship = value;
        let detail = match value {
            Some(true) => "on",
            Some(false) => "off",
            None => "repository default",
        };
        Ok(("merge ship set", Some(detail.to_string())))
    })
}

/// `task: retarget`: replace the `stacked on` edge (usually to a cancelled parent) with a new
/// `stacked on` or `after` edge, or none (main). The new edge follows the edge rules. The base
/// recorded for rebase detection no longer applies and is cleared.
pub fn retarget(tree: &WorkTree, ctx: &Context, id: &str, to: Retarget) -> Outcome {
    edit_task(tree, ctx, id, |place, file| {
        let Some(old) = file.stacked_on.take() else {
            return Err(format!("{} is not stacked on anything", place.slug()));
        };
        file.base_sha = None;
        file.rebase_ack_sha = None;
        let new = match &to {
            Retarget::StackedOn(target) => {
                add_edge_to(place, tree, file, target, EdgeKind::StackedOn, None)?
            }
            Retarget::After(target) => {
                add_edge_to(place, tree, file, target, EdgeKind::After, None)?
            }
            Retarget::Main => "main".to_string(),
        };
        Ok(("retargeted", Some(format!("from {} to {new}", old.task))))
    })
}

/// `task: clear rebase`: the owner has seen that the parent's branch moved to `parent_head`, so
/// "rebase needed" clears until it moves again.
pub fn clear_rebase(tree: &WorkTree, ctx: &Context, id: &str, parent_head: &str) -> Outcome {
    edit_task(tree, ctx, id, |place, file| {
        if file.stacked_on.is_none() {
            return Err(format!("{} is not stacked on anything", place.slug()));
        }
        if file.rebase_ack_sha.as_deref() == Some(parent_head) {
            return Err(format!("{} already cleared that rebase", place.slug()));
        }
        file.rebase_ack_sha = Some(parent_head.to_string());
        Ok(("rebase cleared", Some(parent_head.to_string())))
    })
}

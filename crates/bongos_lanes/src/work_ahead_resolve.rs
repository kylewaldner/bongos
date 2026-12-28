//! What a person chooses for a leaf worked ahead of a parent that changed under it (its record is
//! [`WorkAheadState::ParentChanged`], or [`WorkAheadState::Parked`] since), through `lanes: resolve
//! parent change`. Each choice is one [`StateWriter`] transaction on the record, which checks
//! again inside it that the record still waits on a person:
//!
//! - [`continue_on`]: the record is active again and forward merges resume. When the parent was
//!   split the person picks one of its leaves, which becomes the record's parent. A rewritten
//!   parent's tip is merged again from scratch (`merged_tip` cleared), so it may conflict, which
//!   goes to the usual forward merge conflict path. Any other change the person continued through
//!   is kept as [`WorkAheadRecord::accepted`], so the watcher does not raise it again while it
//!   lasts. A leaf continued from Parked accepts nothing: a change the parent still shows is
//!   raised again for the person to choose once more.
//! - [`rebase_onto_default`]: the leaf drops its parent's work. Refused while a run on the leaf
//!   is live. Git first keeps the old tip under `refs/bongos/kept/<child>/<n>`, then moves the
//!   leaf's own commits onto the default branch ([`forward_merge::rebase_onto_default`]); a
//!   conflict moves nothing and names the files. After the move the record is cleared: the leaf
//!   is an ordinary leaf with a branch of its own, which the picker treats as one a person
//!   started by hand. The record is checked before git runs and again in the transaction after;
//!   git and the store cannot move together, so a branch may have moved with its record left
//!   waiting. A rebase asked again then finds the branch no longer holds `merged_tip`, moves
//!   nothing and only clears the record.
//! - [`park`]: the record is Parked with who and when; the leaf keeps waiting, its branch and
//!   worktree as they are, until a person continues or rebases it.

use std::path::Path;

use anyhow::{Result, bail};
use bongos_confine::safe_git::SafeGit;
use bongos_lanes_model::{Author, ParentChange, TaskId, WorkAheadRecord, WorkAheadState};
use bongos_project_repo::{StateTx, StateWriter};
use bongos_work_engine::forward_merge::{self, RebaseOutcome, RebaseRequest};
use gpui::{App, AppContext as _, Task};
use serde::{Deserialize, Serialize};

use crate::dispatch_job::append_history_by;
use crate::store::{delete_work_ahead, put_work_ahead, read_work_ahead, read_work_ahead_in};
use crate::work_ahead_watch::{ChildPlaces as _, EnginePlaces};

/// What a person chose for a leaf whose parent changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParentChoice {
    Continue,
    RebaseOntoDefault,
    Park,
}

impl ParentChoice {
    /// The choices in the order the command offers them.
    pub const ALL: [ParentChoice; 3] = [
        ParentChoice::Continue,
        ParentChoice::RebaseOntoDefault,
        ParentChoice::Park,
    ];

    /// The label the command shows.
    pub fn label(self) -> &'static str {
        match self {
            ParentChoice::Continue => "Continue: keep working ahead of the parent",
            ParentChoice::RebaseOntoDefault => "Rebase onto the default branch: drop the parent",
            ParentChoice::Park => "Park: leave it waiting",
        }
    }
}

/// The record of `child` as the transaction sees it, when it waits on a person.
fn waiting(tx: &mut StateTx, child: &TaskId) -> Result<WorkAheadRecord> {
    let Some(record) = read_work_ahead_in(tx)?.remove(child) else {
        bail!("{child} is not worked ahead of a parent");
    };
    if record.state.is_active() {
        bail!("the parent of {child} did not change: nothing to resolve");
    }
    Ok(record)
}

/// Continues `child` after its parent changed (see the module documentation). `leaves` are the
/// leaves the parent holds now (empty unless it was split); with any, `new_parent` must be one of
/// them. `now` is an RFC 3339 time. The history line written.
pub fn continue_on(
    writer: &StateWriter,
    child: &TaskId,
    new_parent: Option<&TaskId>,
    leaves: &[TaskId],
    by: &str,
    now: &str,
) -> Result<String> {
    writer.transact(|tx| {
        let mut record = waiting(tx, child)?;
        let why = match &record.state {
            WorkAheadState::ParentChanged { why, .. } => Some(*why),
            _ => None,
        };
        let parent = record.parent.clone();
        let line = if leaves.is_empty() {
            if why == Some(ParentChange::Split) {
                bail!("{parent} was split but holds no leaf to continue on");
            }
            if let Some(new_parent) = new_parent {
                bail!("{new_parent} is not a leaf of {parent}");
            }
            if why == Some(ParentChange::Rewritten) {
                // The rewritten tip is merged again from the child's branch, as a new merge.
                record.merged_tip = None;
                record.pending_merge = None;
            }
            record.accepted = why.filter(|why| *why != ParentChange::Rewritten);
            format!("{by} continued {child} ahead of {parent} after it changed")
        } else {
            let names = leaves
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            let Some(new_parent) = new_parent else {
                bail!("{parent} was split: continue on one of its leaves ({names})");
            };
            if !leaves.contains(new_parent) {
                bail!("{new_parent} is not a leaf of {parent} ({names})");
            }
            record.parent = new_parent.clone();
            record.merged_tip = None;
            record.pending_merge = None;
            record.accepted = None;
            format!("{by} continued {child} ahead of {new_parent}, a leaf of the split {parent}")
        };
        record.state = WorkAheadState::Active;
        put_work_ahead(tx, &record)?;
        append_history_by(tx, child, &line, by, now)?;
        Ok(line)
    })
}

/// Parks `child`, whose parent changed: it waits until a person continues or rebases it. The
/// history line written.
pub fn park(writer: &StateWriter, child: &TaskId, by: &str, now: &str) -> Result<String> {
    writer.transact(|tx| {
        let mut record = waiting(tx, child)?;
        if let WorkAheadState::Parked { by, .. } = &record.state {
            bail!("{child} is already parked by {by}");
        }
        record.state = WorkAheadState::Parked {
            by: by.to_string(),
            since: now.to_string(),
        };
        put_work_ahead(tx, &record)?;
        crate::pipeline_counters::bump_current(tx, |counters| counters.parked += 1)?;
        let line = format!("{by} parked {child} after {} changed", record.parent);
        append_history_by(tx, child, &line, by, now)?;
        Ok(line)
    })
}

/// Where the branch of a leaf to rebase lives, and what runs on it.
#[derive(Debug, Clone, Copy)]
pub struct RebaseArgs<'a> {
    /// A checkout of the leaf's repository.
    pub repository: &'a Path,
    pub child_branch: &'a str,
    /// The branch (or revision) the leaf's work moves onto.
    pub default_branch: &'a str,
    /// A live run on the leaf, which refuses the rebase.
    pub live_run: Option<&'a str>,
}

/// Moves the work of `child`, whose parent changed, onto the default branch and clears its record
/// (see the module documentation). Blocking: it runs git. The history line written.
pub fn rebase_onto_default(
    writer: &StateWriter,
    git: &SafeGit,
    child: &TaskId,
    args: RebaseArgs<'_>,
    by: &str,
    now: &str,
) -> Result<String> {
    if let Some(run) = args.live_run {
        bail!(
            "run {run} on {child} is live; stop it before moving {child} onto {}",
            args.default_branch
        );
    }
    let record = writer.read(read_work_ahead)?.remove(child);
    let Some(record) = record.filter(|record| !record.state.is_active()) else {
        bail!("the parent of {child} did not change: nothing to resolve");
    };
    let Some(merged_tip) = record.merged_tip.as_deref() else {
        bail!(
            "the commit of {} that {child} was last based on is not known, so its own work \
             cannot be told apart",
            record.parent
        );
    };
    // A branch that no longer holds the parent commit it was based on was moved already (a rebase
    // whose record write failed, or a move by hand): moving it again would drop the parent's work
    // a second time, so only the record is cleared.
    let child_ref = format!("refs/heads/{}", args.child_branch);
    if !forward_merge::descends_blocking(git, args.repository, merged_tip, &child_ref)? {
        let line = format!(
            "{by} resolved {child}: its branch no longer holds the work of {}, so it was \
             already moved; nothing moved now",
            record.parent
        );
        clear_waiting(writer, child, &line, by, now)?;
        return Ok(line);
    }
    let request = RebaseRequest {
        repository: args.repository,
        child: &child.0,
        child_branch: args.child_branch,
        merged_tip,
        default_branch: args.default_branch,
    };
    let (kept, new) = match forward_merge::rebase_onto_default_blocking(git, &request)? {
        RebaseOutcome::Rebased { kept, new, .. } => (kept, new),
        RebaseOutcome::Conflicted { kept, paths } => bail!(
            "moving {child} onto {} conflicts on {}; its branch did not move (its tip is kept \
             at {kept})",
            args.default_branch,
            paths.join(", ")
        ),
    };
    let line = format!(
        "{by} moved {child} onto {} ({}), dropping {}; its old tip is kept at {kept}",
        args.default_branch,
        short(&new),
        record.parent
    );
    // Checked again: a person may have resolved it meanwhile. The branch moved all the same, and
    // the old tip is kept; a rebase asked again finds the branch moved and only clears the record.
    clear_waiting(writer, child, &line, by, now)?;
    Ok(line)
}

/// Clears the record of `child`, checking inside the transaction that it still waits on a person,
/// and writes `line` to its history.
fn clear_waiting(
    writer: &StateWriter,
    child: &TaskId,
    line: &str,
    by: &str,
    now: &str,
) -> Result<()> {
    writer.transact(|tx| {
        waiting(tx, child)?;
        delete_work_ahead(tx, child)?;
        append_history_by(tx, child, line, by, now)?;
        Ok(())
    })
}

fn short(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

/// `lanes: resolve parent change` for one leaf, as the writer runs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolveRequest {
    pub child: TaskId,
    pub choice: ParentChoice,
    /// For a continue after a split: the parent's leaf to continue on.
    pub new_parent: Option<TaskId>,
    pub by: Author,
}

/// The leaves under `parent` in the work tree now, in tree order; empty for a leaf or a task the
/// tree does not know.
pub fn split_leaves(tree: &bongos_work_model::store::WorkTree, parent: &TaskId) -> Vec<TaskId> {
    let Some(task) = tree.task_by_id(&parent.0) else {
        return Vec::new();
    };
    if task.children.is_empty() {
        return Vec::new();
    }
    task.walk()
        .into_iter()
        .filter(|task| task.children.is_empty())
        .filter_map(|task| task.id().map(TaskId::new))
        .collect()
}

/// The children worked ahead of a parent that changed, waiting on a person, in task order.
pub fn waiting_children(
    records: &std::collections::BTreeMap<TaskId, WorkAheadRecord>,
) -> Vec<TaskId> {
    records
        .values()
        .filter(|record| !record.state.is_active() && record.engine.is_none())
        .map(|record| record.child.clone())
        .collect()
}

impl crate::Lanes {
    /// Runs a person's choice for a leaf whose parent changed; its history line.
    pub fn resolve_parent_change(
        &self,
        request: ResolveRequest,
        cx: &mut App,
    ) -> Task<Result<String>> {
        let writer = self.parts.writer.clone();
        let by = request.by.to_string();
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let child = request.child.clone();
        let record = match writer.read(read_work_ahead) {
            Ok(mut records) => records.remove(&child),
            Err(error) => return Task::ready(Err(error)),
        };
        let Some(record) = record else {
            return Task::ready(Err(anyhow::anyhow!(
                "{child} is not worked ahead of a parent"
            )));
        };
        match request.choice {
            ParentChoice::Park => Task::ready(park(&writer, &child, &by, &now)),
            ParentChoice::Continue => {
                let leaves = bongos_work_engine::WorkStore::global(cx)
                    .and_then(|store| store.read(cx).snapshot())
                    .map(|tree| split_leaves(&tree, &record.parent))
                    .unwrap_or_default();
                Task::ready(continue_on(
                    &writer,
                    &child,
                    request.new_parent.as_ref(),
                    &leaves,
                    &by,
                    &now,
                ))
            }
            ParentChoice::RebaseOntoDefault => {
                let places = EnginePlaces {
                    parts: self.parts.clone(),
                };
                let Some(place) = places.place(&record, cx) else {
                    return Task::ready(Err(anyhow::anyhow!(
                        "the branch or repository of {child} is not known"
                    )));
                };
                let engine = &self.parts.engine;
                let live = record
                    .run_id
                    .filter(|run| {
                        engine
                            .run_status(run)
                            .is_some_and(|status| status.is_active())
                    })
                    .or_else(|| engine.active_run_of_task(&child.0));
                cx.background_spawn(async move {
                    let git = crate::work_ahead_watch::git();
                    let default = forward_merge::default_branch(&git, &place.repository).await?;
                    rebase_onto_default(
                        &writer,
                        &git,
                        &child,
                        RebaseArgs {
                            repository: &place.repository,
                            child_branch: &place.child_branch,
                            default_branch: &default,
                            live_run: live.as_deref(),
                        },
                        &by,
                        &now,
                    )
                })
            }
        }
    }
}

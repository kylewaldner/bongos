//! The done decider's half for groups. A group is marked only when its closing set is not
//! empty, and its marker names its last child. It is Done, and gets its done record
//! `{ tree_key, generation, at, evidence }`, when every live child owes nothing or has a valid
//! done record and every required closing check has a fresh pass on the last child's tree.
//!
//! That tree is named by a tree key: the last child's done record's key (an empty key is no
//! key), or, for a child that owes nothing, the key the decider adds to the group's
//! `checks.last` row when it sees the child recorded (the hook writes only `kv` rows, so it
//! cannot compute one). For a child that is itself a group, its own last child's tree, down to a
//! leaf. A key computed right when the child is recorded is the tree as it finished; one computed
//! later (the child was recorded before this decider followed the project: a crash, the setting
//! off) is the tree as found then, and the group's reason says so. With no tree found the key
//! stays empty and the group shows that the tree is gone.
//!
//! When the last child carried the closing checks, its done record already holds their passes,
//! and the group's record rests on it. Otherwise the decider starts the missing closing checks
//! itself, started by "group decision", at most once per (group, check, digest, tree key): after
//! that run a fail or no verdict on the key waits for a person's run or a new key, and
//! re-decisions start nothing. The run is on the recorded tree, not a live worktree: each
//! repository's tree object is checked out in the second tree the lane of the last child lends
//! (with that tree's environment, the lease released after the run), waiting for a busy one up
//! to the pool wait limit; with none it is written out cold under the scratch folder, with
//! bongos's own environment, and removed after the run.
//!
//! Every task under a group with closing checks whose done record or `checks.last` key the
//! decider writes gets a ref keeping its tree ([`crate::retained`]); refs no record backs any
//! more, or whose groups with closing checks are all Done, are deleted on the first decision and
//! after each change of the verified commit.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use bongos_checks_model::evidence::{
    CheckState, Current, EvidenceRecord, Satisfaction, StartedBy, satisfied,
};
use bongos_checks_model::{Row, effective_set};
use bongos_project_repo::{ProjectRepo, StateRead, StateTx, StateWriter};
use bongos_project_repo_model::DefinitionTree;
use futures::FutureExt as _;
use futures::channel::oneshot;
use gpui::{AsyncApp, Context, WeakEntity};
use settings::Settings as _;

use crate::base_tree::{LentTreeError, TempTree, check_out_tree_in_lent_tree};
use crate::decider::{
    Decision, GroupRunHold, Judgment, Pinned, TreeKeys, evidence_of, find_chain, leaf_set,
    missing_reason, still_deciding, write_done_if,
};
use crate::engine::{
    ChecksEngine, Leases, RecordedTree, RecordedTrees, RunChecksRequest, check_digest,
    recorded_key, repo_trees,
};
use crate::evidence_store::{
    DONE_NAMESPACE, DoneRecord, LAST_NAMESPACE, OWED_NAMESPACE, done_record_in, scan_records,
    scan_records_in, task_prefix,
};
use crate::live::HoldRow;
use crate::owed::{LastChild, LastRow, OwedMarker, last_row_in, put_last, uses_unknown_set};
use crate::retained::{KeptTree, delete_ref, has_tree, keep_trees, kept_tree, list_refs};
use crate::run::Now;
use crate::settings::TaskChecksSettings;
use crate::task_git::TaskGit;
use crate::task_source::{TREE_KEYS_FOLDER, TaskChecks};
use crate::trees::{EnvBase, SecondTree, SecondTreeLease, TaskTreesRegistry};
use bongos_core::cancel::CancelToken;

/// "not done: the tree of <child> is gone; reopen it".
pub fn tree_gone(child: &str) -> String {
    format!("not done: the tree of {child} is gone; reopen it")
}

/// "closing checks run on <child>'s tree as found at <time>, not as it finished".
pub fn as_found(child: &str, at: &str) -> String {
    format!("closing checks run on {child}'s tree as found at {at}, not as it finished")
}

/// The reason of a group whose live children are not all Done yet.
pub const CHILDREN_HELD: &str = "not done: waiting for the checks of its children";

/// The reason of a group whose marker names no last child.
pub const NO_LAST_CHILD: &str = "not done: no finished child to run its closing checks on";

/// The readable `checks.last` rows of a store, by group id.
pub(crate) fn last_rows(read: &StateRead) -> Result<Vec<(String, LastRow)>> {
    Ok(read
        .kv(LAST_NAMESPACE)
        .scan("")?
        .into_iter()
        .filter_map(|(group, value)| match value.try_into::<LastRow>() {
            Ok(row) => Some((group, row)),
            Err(error) => {
                log::error!("reading the last child of {group}: {error}");
                None
            }
        })
        .collect())
}

/// What a group decision reads of the store, once.
#[derive(Default)]
pub(crate) struct Snapshot {
    pub(crate) done: BTreeMap<String, DoneRecord>,
    pub(crate) owed: BTreeMap<String, OwedMarker>,
    pub(crate) last: BTreeMap<String, LastRow>,
}

fn read_snapshot(read: &StateRead) -> Result<Snapshot> {
    let mut snapshot = Snapshot::default();
    for (id, value) in read.kv(DONE_NAMESPACE).scan("")? {
        if let Ok(done) = value.try_into() {
            snapshot.done.insert(id, done);
        }
    }
    for (id, value) in read.kv(OWED_NAMESPACE).scan("")? {
        if let Ok(marker) = value.try_into() {
            snapshot.owed.insert(id, marker);
        }
    }
    snapshot.last = last_rows(read)?.into_iter().collect();
    Ok(snapshot)
}

fn is_group(tree: &DefinitionTree, id: &str) -> bool {
    tree.node(id)
        .is_some_and(|node| node.folder.is_empty() || !node.children.is_empty())
}

/// The groups above `task_id` with closing checks of their own, nearest last.
fn closing_ancestors(task_id: &str, pinned: &Pinned) -> Vec<String> {
    let mut chain = Vec::new();
    if let Some(top) = &pinned.tree.top {
        find_chain(top, task_id, &mut chain);
    }
    chain.pop();
    chain
        .into_iter()
        .map(|node| node.definition.id.clone())
        .filter(|id| {
            !effective_set(id, &pinned.tree, &pinned.sets, &|_| false)
                .closing
                .is_empty()
        })
        .collect()
}

/// Whether a group above `task_id` has closing checks: its tree is kept when it is decided.
pub(crate) fn has_closing_ancestor(task_id: &str, pinned: &Pinned) -> bool {
    !closing_ancestors(task_id, pinned).is_empty()
}

/// The repositories the required rows of `rows` run in, `own` for a check that names none, in
/// order of first use.
fn repos_of(rows: &[Row], own: &str) -> Vec<String> {
    let mut repos: Vec<String> = Vec::new();
    for row in rows.iter().filter(|row| row.decl.is_required()) {
        let named = row
            .decl
            .repos
            .clone()
            .filter(|repos| !repos.is_empty())
            .unwrap_or_else(|| vec![own.to_string()]);
        for repo in named {
            if !repos.contains(&repo) {
                repos.push(repo);
            }
        }
    }
    repos
}

/// A child's tree key computed now.
enum Computed {
    Key {
        key: String,
        /// Each repository's name, tree directory and tree id.
        trees: Vec<(String, PathBuf, String)>,
    },
    /// The task source does not know the child yet.
    Unknown,
    NoTree,
    Failed(String),
}

/// The key of `child`'s tree now, over the repositories `group`'s closing checks run in.
async fn compute_child_key(
    this: &WeakEntity<ChecksEngine>,
    project: &str,
    pinned: &Pinned,
    group: &str,
    child: &str,
    cx: &mut AsyncApp,
) -> Result<Computed> {
    let context = this.update(cx, |engine, cx| {
        let task = engine
            .task(child, cx)
            .filter(|task| task.project.location().id == project)?;
        let tree = engine.task_tree(&task, cx);
        Some((task, tree, TaskTreesRegistry::get(cx)))
    })?;
    let Some((task, tree, trees)) = context else {
        return Ok(Computed::Unknown);
    };
    let Some(tree) = tree else {
        return Ok(Computed::NoTree);
    };
    let rows = leaf_set(group, &pinned.tree, &pinned.sets, &[])
        .judged()
        .to_vec();
    let repos = repos_of(&rows, task.repo.as_deref().unwrap_or_default());
    if repos.is_empty() {
        return Ok(Computed::NoTree);
    }
    let Ok(repo_trees) = repo_trees(&task, &tree.path, trees.as_ref(), repos) else {
        return Ok(Computed::NoTree);
    };
    let mut keys = TreeKeys::default();
    let key = match keys
        .key(&TaskGit::of_task(&task), &task.index_dir, &repo_trees)
        .await
    {
        Ok(key) => key,
        Err(Judgment::Failed(why)) => return Ok(Computed::Failed(why)),
        Err(_) => return Ok(Computed::NoTree),
    };
    let trees = repo_trees
        .iter()
        .filter_map(|tree| {
            let id = keys.tree_of(&tree.repo)?;
            Some((
                tree.repo.clone(),
                tree.path.clone(),
                id.as_str().to_string(),
            ))
        })
        .collect();
    Ok(Computed::Key { key, trees })
}

async fn keep(git: &TaskGit, task_id: &str, trees: &[(String, PathBuf, String)]) {
    let kept: Vec<KeptTree> = trees
        .iter()
        .map(|(repo, directory, tree)| KeptTree {
            repo,
            directory,
            tree,
        })
        .collect();
    if let Err(error) = keep_trees(git, task_id, &kept).await {
        log::error!("keeping the tree of {task_id}: {error:#}");
    }
}

/// Writes `key` into the `checks.last` row of `group` in one transaction, if the row is still
/// `row` (none: still absent). Returns whether it wrote.
fn store_last_key(
    writer: &StateWriter,
    group: &str,
    row: Option<&LastRow>,
    filled: LastRow,
) -> Result<bool> {
    writer.transact(|tx| {
        if last_row_in(tx, group).ok().flatten().as_ref() != row {
            return Ok(false);
        }
        put_last(tx, group, &filled)?;
        Ok(true)
    })
}

/// Fills the tree key of every `checks.last` row without one whose child is a leaf that owes
/// nothing (a child that owes checks gets its key in its done record; a group's is its own last
/// child's). `fresh` holds the rows recorded since the last decision, whose key is the tree as
/// the child finished; any other is the tree as found now. A child with no tree keeps an empty
/// key.
pub(crate) async fn fill_last_keys(
    this: &WeakEntity<ChecksEngine>,
    project: &str,
    writer: &Arc<StateWriter>,
    pinned: &Pinned,
    rows: &[(String, LastRow)],
    fresh: &BTreeSet<(String, u64)>,
    cx: &mut AsyncApp,
) -> Result<()> {
    let owed: BTreeSet<String> = writer.read(|read| {
        Ok(read
            .kv(OWED_NAMESPACE)
            .scan("")?
            .into_iter()
            .map(|(id, _)| id)
            .collect())
    })?;
    for (group, row) in rows {
        if row.tree_key.is_some()
            || owed.contains(&row.id)
            || pinned.tree.node(&row.id).is_none()
            || is_group(&pinned.tree, &row.id)
        {
            continue;
        }
        match compute_child_key(this, project, pinned, group, &row.id, cx).await? {
            Computed::Key { key, trees } => {
                if !still_deciding(this, cx)? {
                    return Ok(());
                }
                let found_at = if fresh.contains(&(group.clone(), row.generation)) {
                    None
                } else {
                    Some(this.update(cx, |engine, _| (engine.now)())?)
                };
                let git = this.update(cx, |engine, cx| {
                    engine.task(&row.id, cx).map(|task| TaskGit::of_task(&task))
                })?;
                if let Some(git) = git {
                    keep(&git, &row.id, &trees).await;
                }
                let filled = LastRow {
                    tree_key: Some(key),
                    found_at,
                    ..row.clone()
                };
                store_last_key(writer, group, Some(row), filled)?;
            }
            Computed::Unknown => {
                this.update(cx, |engine, _| {
                    engine.decider.waiting.insert(project.to_string());
                })?;
            }
            Computed::NoTree => {}
            Computed::Failed(why) => {
                log::warn!("the tree key of {} could not be computed: {why}", row.id);
            }
        }
    }
    Ok(())
}

/// Where a group's last child's tree key comes from.
struct ChildKey {
    /// The leaf whose tree it is.
    leaf: String,
    /// The group whose `checks.last` row names `leaf`, and the generation it has there.
    parent: String,
    generation: u64,
    /// The key and, when it was computed on the tree as found, when.
    key: Option<(String, Option<String>)>,
}

/// The tree key of `child`, the last child of `group`: a leaf's done record key (empty is no
/// key), else its key in `group`'s `checks.last` row; a group's own last child's, down to a leaf.
fn child_key(
    snapshot: &Snapshot,
    tree: &DefinitionTree,
    group: &str,
    child: &LastChild,
    depth: usize,
) -> ChildKey {
    let none = || ChildKey {
        leaf: child.id.clone(),
        parent: group.to_string(),
        generation: child.generation,
        key: None,
    };
    if is_group(tree, &child.id) {
        if depth > 64 {
            return none();
        }
        let next = snapshot
            .owed
            .get(&child.id)
            .and_then(|marker| marker.last_child.clone())
            .or_else(|| {
                snapshot.last.get(&child.id).map(|row| LastChild {
                    id: row.id.clone(),
                    generation: row.generation,
                })
            });
        return match next {
            Some(next) => child_key(snapshot, tree, &child.id, &next, depth + 1),
            None => none(),
        };
    }
    if let Some(done) = snapshot.done.get(&child.id)
        && !done.tree_key.is_empty()
    {
        return ChildKey {
            key: Some((done.tree_key.clone(), None)),
            ..none()
        };
    }
    if let Some(row) = snapshot.last.get(group)
        && row.id == child.id
        && let Some(key) = row.tree_key.clone().filter(|key| !key.is_empty())
    {
        return ChildKey {
            key: Some((key, row.found_at.clone())),
            ..none()
        };
    }
    none()
}

/// The recorded trees of `key`, the key of `leaf`'s tree over `repos`: one tree's id is the key;
/// several are read from `leaf`'s refs. Each repository's object store must hold its tree. `None`
/// when the tree is gone.
async fn recorded_trees(
    git: &TaskGit,
    key: &str,
    leaf: &str,
    own: &str,
    repos: &[String],
    directories: &BTreeMap<String, PathBuf>,
) -> Option<RecordedTrees> {
    let mut trees = Vec::with_capacity(repos.len());
    for repo in repos {
        let directory = directories.get(repo)?;
        let tree = match repos {
            [_] => key.to_string(),
            _ => kept_tree(git, directory, leaf, Some(repo)).await?,
        };
        if !has_tree(git, directory, &tree).await {
            return None;
        }
        trees.push(RecordedTree {
            repo: repo.clone(),
            repository: directory.clone(),
            tree,
            path: PathBuf::new(),
            env: EnvBase::Own,
        });
    }
    let combined = recorded_key(
        trees
            .iter()
            .map(|tree| (tree.repo.as_str(), tree.tree.as_str())),
    );
    (combined == key).then(|| RecordedTrees {
        own: own.to_string(),
        trees,
    })
}

/// Decides the group `group_id` with `marker`: its done record when its closing checks pass on
/// its last child's tree (or that child carried them and is Done), else the reason it stays
/// held, starting the missing closing checks once per key.
pub(crate) async fn decide_group(
    this: &WeakEntity<ChecksEngine>,
    project: &str,
    writer: &Arc<StateWriter>,
    pinned: &Pinned,
    group_id: &str,
    marker: &OwedMarker,
    cx: &mut AsyncApp,
) -> Result<()> {
    let d = GroupDecision {
        this,
        project,
        writer,
        pinned,
        group_id,
        marker,
    };
    let Some(snapped) = snapshot(&d, cx)? else {
        return Ok(());
    };
    let Some(keyed) = compute_keys(&d, &snapped, cx).await? else {
        return Ok(());
    };
    let Some(unsatisfied) = write(&d, &snapped, &keyed, cx).await? else {
        return Ok(());
    };
    start_runs(&d, keyed, unsatisfied, cx)
}

/// What a group decision works on: the group, its marker and the store it writes.
struct GroupDecision<'a> {
    this: &'a WeakEntity<ChecksEngine>,
    project: &'a str,
    writer: &'a Arc<StateWriter>,
    pinned: &'a Pinned,
    group_id: &'a str,
    marker: &'a OwedMarker,
}

impl GroupDecision<'_> {
    /// Writes the group's `hold/` row `row`.
    fn write_hold(&self, row: HoldRow, cx: &mut AsyncApp) -> Result<()> {
        self.this.update(cx, |engine, cx| {
            engine.write_hold(self.project, self.writer, self.group_id, Some(row), cx)
        })
    }

    /// Holds the group with `reason`.
    fn hold(&self, reason: String, cx: &mut AsyncApp) -> Result<()> {
        self.write_hold(HoldRow::new(reason), cx)
    }

    /// Waits for the task source to know a task: the project is decided again then.
    fn wait(&self, cx: &mut AsyncApp) -> Result<()> {
        self.this.update(cx, |engine, _| {
            engine.decider.waiting.insert(self.project.to_string());
        })
    }

    /// The group's decision on `rows`, resting on `evidence` about the tree `tree_key`.
    fn decision<'b>(
        &'b self,
        rows: &'b [Row],
        current: &'b Current,
        evidence: &'b [String],
        tree_key: &'b str,
        at: String,
    ) -> Decision<'b> {
        Decision {
            task_id: self.group_id,
            marker: self.marker,
            verified: &self.pinned.verified,
            rows,
            current,
            evidence,
            tree_key,
            at,
        }
    }

    /// Writes `decision` when the engine still decides and `still_holds` in its transaction,
    /// and tells the engine it was written.
    fn write_done(
        &self,
        decision: &Decision,
        still_holds: impl FnOnce(&mut StateTx) -> Result<bool>,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        if still_deciding(self.this, cx)? && write_done_if(self.writer, decision, still_holds)? {
            self.this.update(cx, |engine, cx| {
                engine.done_written(self.project, self.group_id, cx)
            })?;
        }
        Ok(())
    }
}

/// What the snapshot phase found: the group's judged rows, the clock, the store and the last
/// child.
struct Snapped {
    rows: Vec<Row>,
    now: Now,
    snapshot: Snapshot,
    last: LastChild,
}

/// The snapshot phase: the group's rows and what the store holds. `None` when the decision is
/// over: the group is held, or Done with no required closing check or on the checks its last
/// child carried.
fn snapshot(d: &GroupDecision, cx: &mut AsyncApp) -> Result<Option<Snapped>> {
    if uses_unknown_set(d.group_id, &d.pinned.tree, &d.pinned.sets) {
        let reason = "not done: a check set it uses could not be read".to_string();
        d.hold(reason, cx)?;
        return Ok(None);
    }
    let rows = leaf_set(
        d.group_id,
        &d.pinned.tree,
        &d.pinned.sets,
        &d.marker.closing_from,
    )
    .judged()
    .to_vec();
    let now = d.this.update(cx, |engine, _| engine.now.clone())?;
    let current = Current::default();
    if !rows.iter().any(|row| row.decl.is_required()) {
        let decision = d.decision(&rows, &current, &[], "", now());
        d.write_done(&decision, |_| Ok(true), cx)?;
        return Ok(None);
    }
    let snapshot = d.writer.read(read_snapshot)?;
    if !children_done(&d.pinned.tree, d.group_id, &snapshot) {
        d.hold(CHILDREN_HELD.to_string(), cx)?;
        return Ok(None);
    }
    let Some(last) = d.marker.last_child.clone() else {
        d.hold(NO_LAST_CHILD.to_string(), cx)?;
        return Ok(None);
    };
    // The last child carried the closing checks: its done record holds their passes.
    if let Some(child_done) = carried_by(&snapshot, &last.id, d.group_id) {
        let (evidence, tree_key) = (&child_done.evidence, &child_done.tree_key);
        let decision = d.decision(&rows, &current, evidence, tree_key, now());
        let child = last.id.clone();
        let expected = child_done.clone();
        d.write_done(
            &decision,
            |tx| Ok(done_record_in(tx, &child).ok().flatten().as_ref() == Some(&expected)),
            cx,
        )?;
        return Ok(None);
    }
    Ok(Some(Snapped {
        rows,
        now,
        snapshot,
        last,
    }))
}

/// Whether every live child of `group` owes nothing or is Done. A cancelled child has no marker.
fn children_done(tree: &DefinitionTree, group: &str, snapshot: &Snapshot) -> bool {
    tree.node(group).is_some_and(|node| {
        node.children.iter().all(|child| {
            let id = &child.definition.id;
            !snapshot.owed.contains_key(id) || snapshot.done.contains_key(id)
        })
    })
}

/// The done record of `last`, the last child of `group`, when that child carried the group's
/// closing checks and is Done.
pub(crate) fn carried_by<'s>(
    snapshot: &'s Snapshot,
    last: &str,
    group: &str,
) -> Option<&'s DoneRecord> {
    let (Some(marker), Some(done)) = (snapshot.owed.get(last), snapshot.done.get(last)) else {
        return None;
    };
    marker
        .closing_from
        .iter()
        .any(|from| from == group)
        .then_some(done)
}

/// The note a reason carries when the closing checks run on the tree as found.
pub(crate) struct Note(pub(crate) Option<String>);

impl Note {
    /// `reason`, with the note after it.
    pub(crate) fn on(&self, reason: String) -> String {
        match &self.0 {
            Some(note) => format!("{reason}; {note}"),
            None => reason,
        }
    }
}

/// What the compute_keys phase found: the recorded tree of the group's last child and how each
/// closing check stands on it.
struct Keyed {
    group_task: TaskChecks,
    /// The group's git, with the primary checkouts the trees come from.
    git: TaskGit,
    leaf: String,
    leaf_name: String,
    key: String,
    note: Note,
    recorded: RecordedTrees,
    current: Current,
}

/// The compute_keys phase: the last child's tree key (computed now, on the tree as found, when
/// there is none), its recorded trees and each closing check's state on them. `None` when the
/// decision is over: waiting for the task source, or held.
async fn compute_keys(
    d: &GroupDecision<'_>,
    snapped: &Snapped,
    cx: &mut AsyncApp,
) -> Result<Option<Keyed>> {
    let group_task = d.this.update(cx, |engine, cx| {
        engine
            .task(d.group_id, cx)
            .filter(|task| task.project.location().id == d.project)
    })?;
    let Some(group_task) = group_task else {
        d.wait(cx)?;
        return Ok(None);
    };
    let git = TaskGit::of_task(&group_task);
    let mut found = child_key(
        &snapped.snapshot,
        &d.pinned.tree,
        d.group_id,
        &snapped.last,
        0,
    );
    let leaf_task = d
        .this
        .update(cx, |engine, cx| engine.task(&found.leaf, cx))?;
    let leaf_name = leaf_task
        .as_ref()
        .map_or_else(|| found.leaf.clone(), |task| task.name.clone());
    if found.key.is_none() && !fill_child_key(d, snapped, &git, &mut found, &leaf_name, cx).await? {
        return Ok(None);
    }
    let Some((key, found_at)) = found.key.clone() else {
        d.hold(tree_gone(&leaf_name), cx)?;
        return Ok(None);
    };
    let note = Note(found_at.as_deref().map(|at| as_found(&leaf_name, at)));
    // Each repository's tree, in the repository whose object store holds it.
    let own = leaf_task
        .as_ref()
        .and_then(|task| task.repo.clone())
        .unwrap_or_default();
    let repos = repos_of(&snapped.rows, &own);
    let (directories, primaries) = directories(d.this, leaf_task.as_ref(), &repos, &own, cx)?;
    let git = git.with_primaries(primaries);
    let Some(recorded) = recorded_trees(&git, &key, &found.leaf, &own, &repos, &directories).await
    else {
        d.hold(note.on(tree_gone(&leaf_name)), cx)?;
        return Ok(None);
    };
    let Some(current) = current_states(d, &snapped.rows, &recorded, &git, &own, &note, cx).await?
    else {
        return Ok(None);
    };
    Ok(Some(Keyed {
        group_task,
        git,
        leaf: found.leaf,
        leaf_name,
        key,
        note,
        recorded,
        current,
    }))
}

/// Computes the key of `found`'s leaf on its tree as found, keeps that tree and stores the key
/// in the `checks.last` row of the leaf's parent. `false` when the decision is over: waiting
/// for the task source, or held.
async fn fill_child_key(
    d: &GroupDecision<'_>,
    snapped: &Snapped,
    git: &TaskGit,
    found: &mut ChildKey,
    leaf_name: &str,
    cx: &mut AsyncApp,
) -> Result<bool> {
    match compute_child_key(d.this, d.project, d.pinned, &found.parent, &found.leaf, cx).await? {
        Computed::Key { key, trees } => {
            let at = (snapped.now)();
            keep(git, &found.leaf, &trees).await;
            let read = snapped.snapshot.last.get(&found.parent);
            let filled = LastRow {
                id: found.leaf.clone(),
                generation: found.generation,
                tree_key: Some(key.clone()),
                found_at: Some(at.clone()),
            };
            if still_deciding(d.this, cx)? {
                store_last_key(d.writer, &found.parent, read, filled)?;
            }
            found.key = Some((key, Some(at)));
            Ok(true)
        }
        Computed::Unknown => {
            d.wait(cx)?;
            Ok(false)
        }
        Computed::NoTree => {
            d.hold(tree_gone(leaf_name), cx)?;
            Ok(false)
        }
        Computed::Failed(why) => {
            d.hold(format!("not done: {why}"), cx)?;
            Ok(false)
        }
    }
}

/// The directory of each repository of `repos` whose object store holds its tree (its primary
/// checkout, else for `own` the leaf's tree), and the primary checkouts found.
fn directories(
    this: &WeakEntity<ChecksEngine>,
    leaf_task: Option<&TaskChecks>,
    repos: &[String],
    own: &str,
    cx: &mut AsyncApp,
) -> Result<(BTreeMap<String, PathBuf>, Vec<PathBuf>)> {
    this.update(cx, |engine, cx| {
        let mut directories = BTreeMap::new();
        let mut primaries = Vec::new();
        let leaf_tree = leaf_task.and_then(|task| engine.task_tree(task, cx));
        for repo in repos {
            let primary = engine.source.code_repository(repo, cx);
            primaries.extend(primary.clone());
            let directory = primary.or_else(|| {
                (repo == own)
                    .then(|| leaf_tree.as_ref().map(|tree| tree.path.clone()))
                    .flatten()
            });
            if let Some(directory) = directory {
                directories.insert(repo.clone(), directory);
            }
        }
        (directories, primaries)
    })
}

/// How each closing check of `rows` stands on `recorded`. `None` when the group is held because
/// a required one could not be read.
async fn current_states(
    d: &GroupDecision<'_>,
    rows: &[Row],
    recorded: &RecordedTrees,
    git: &TaskGit,
    own: &str,
    note: &Note,
    cx: &mut AsyncApp,
) -> Result<Option<Current>> {
    let mut current = Current::default();
    for row in rows {
        let repos = row
            .decl
            .repos
            .clone()
            .filter(|repos| !repos.is_empty())
            .unwrap_or_else(|| vec![own.to_string()]);
        let state = recorded
            .state(git, &repos, &row.decl.key_inputs)
            .await
            .map_err(|reason| reason.text())
            .and_then(|(_, key, inputs)| {
                let digest = check_digest(&row.decl, &d.pinned.pin).map_err(|reason| {
                    format!("{} could not be read ({})", row.decl.name, reason.text())
                })?;
                Ok(CheckState::new(&key, &inputs, &digest))
            });
        match state {
            Ok(state) => {
                current.checks.insert(row.decl.name.clone(), state);
            }
            Err(_) if !row.decl.is_required() => {}
            Err(why) => {
                d.hold(note.on(format!("not done: {why}")), cx)?;
                return Ok(None);
            }
        }
    }
    Ok(Some(current))
}

/// The records of a group whose closing checks are not all satisfied, and what is unsatisfied.
struct Unsatisfied {
    records: Vec<EvidenceRecord>,
    satisfaction: Satisfaction,
}

/// The write phase: the group's done record when its closing checks are satisfied on the
/// recorded tree (keeping that tree when a group above has closing checks); else what is
/// unsatisfied, with `None` when the decision is over.
async fn write(
    d: &GroupDecision<'_>,
    snapped: &Snapped,
    keyed: &Keyed,
    cx: &mut AsyncApp,
) -> Result<Option<Unsatisfied>> {
    let (group_id, rows, current) = (d.group_id, &snapped.rows, &keyed.current);
    let records = d
        .writer
        .read(|read| scan_records(read, &task_prefix(group_id)))?;
    let satisfaction = satisfied(rows, &records, current, group_id);
    if !satisfaction.is_satisfied() {
        return Ok(Some(Unsatisfied {
            records,
            satisfaction,
        }));
    }
    let evidence = evidence_of(rows, &records, current, group_id);
    if has_closing_ancestor(group_id, d.pinned) {
        let trees: Vec<(String, PathBuf, String)> = keyed
            .recorded
            .trees
            .iter()
            .map(|tree| {
                (
                    tree.repo.clone(),
                    tree.repository.clone(),
                    tree.tree.clone(),
                )
            })
            .collect();
        keep(&keyed.git, group_id, &trees).await;
    }
    let decision = d.decision(rows, current, &evidence, &keyed.key, (snapped.now)());
    d.write_done(
        &decision,
        |tx| {
            let records = scan_records_in(tx, &task_prefix(group_id))?;
            Ok(satisfied(rows, &records, current, group_id).is_satisfied()
                && evidence_of(rows, &records, current, group_id) == evidence)
        },
        cx,
    )?;
    Ok(None)
}

/// The `hold/` row of a group with `count` unsatisfied closing checks on the tree of
/// `leaf_name`, or whose tree could not be written out (`blocked`), carrying `note`.
pub(crate) fn hold_row(
    blocked: Option<String>,
    count: usize,
    leaf_name: &str,
    note: &Note,
) -> HoldRow {
    match blocked {
        Some(why) => HoldRow::new(note.on(format!(
            "not done: the tree of {leaf_name} could not be written out ({why})"
        ))),
        None => HoldRow {
            reason: note.on(missing_reason(count)),
            unsatisfied: Some(u32::try_from(count).unwrap_or(u32::MAX)),
        },
    }
}

/// The start_runs phase: holds the group with what is unsatisfied, and starts the missing
/// closing checks once per key; a fail or no verdict then waits.
fn start_runs(
    d: &GroupDecision<'_>,
    keyed: Keyed,
    unsatisfied: Unsatisfied,
    cx: &mut AsyncApp,
) -> Result<()> {
    let group_id = d.group_id;
    let names = unsatisfied_names(&unsatisfied.satisfaction);
    let (running, started, blocked) = d.this.update(cx, |engine, _| {
        (
            engine.is_running(group_id) || engine.decider.group_runs.contains_key(group_id),
            engine.decider.started.clone(),
            engine.decider.blocked.get(group_id).cloned(),
        )
    })?;
    let to_run = to_run(
        group_id,
        names,
        &keyed.current,
        &unsatisfied.records,
        &started,
    );
    let count = unsatisfied.satisfaction.unsatisfied_count();
    d.write_hold(hold_row(blocked, count, &keyed.leaf_name, &keyed.note), cx)?;
    if !to_run.is_empty() && !running && still_deciding(d.this, cx)? {
        let Keyed {
            group_task,
            leaf,
            recorded,
            ..
        } = keyed;
        d.this.update(cx, |engine, cx| {
            engine.start_group_run(d.project, group_task, &leaf, recorded, to_run, cx)
        })?;
    }
    Ok(())
}

/// The names of the checks `satisfaction` finds unsatisfied, in name order.
pub(crate) fn unsatisfied_names(satisfaction: &Satisfaction) -> BTreeSet<&String> {
    [
        &satisfaction.missing,
        &satisfaction.failing,
        &satisfaction.no_verdict,
        &satisfaction.stale,
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The (name, digest, tree key) of each check of `unsatisfied` with a state in `current` that
/// was not attempted there yet: no finished record of it on that key and digest among
/// `records`, and not in `started` for `group_id`.
pub(crate) fn to_run(
    group_id: &str,
    unsatisfied: BTreeSet<&String>,
    current: &Current,
    records: &[EvidenceRecord],
    started: &BTreeSet<(String, String, String, String)>,
) -> Vec<(String, String, String)> {
    let mut to_run = Vec::new();
    for name in unsatisfied {
        let Some(state) = current.checks.get(name) else {
            continue;
        };
        let attempted = records.iter().any(|record| {
            &record.check == name
                && record.is_finished()
                && record.tree_key == state.tree_key
                && record.digest == state.digest
        }) || started.contains(&(
            group_id.to_string(),
            name.clone(),
            state.digest.clone(),
            state.tree_key.clone(),
        ));
        if !attempted {
            to_run.push((name.clone(), state.digest.clone(), state.tree_key.clone()));
        }
    }
    to_run
}

/// Forgets that `started` were started, when their run never began: the group runs them again
/// once the decider decides it (after an undrain, say).
fn forget_started(engine: &mut ChecksEngine, started: &[(String, String, String, String)]) {
    for entry in started {
        engine.decider.started.remove(entry);
    }
}

/// How often a closing run waiting for a busy second tree asks for it again.
pub(crate) const SECOND_TREE_RETRY: Duration = Duration::from_secs(15);

/// The second tree each repository of `repos` lends for `leaf` now, in order: `None` runs that
/// repository cold. While any repository answers busy, every lease taken is given back and the
/// question is asked again every [`SECOND_TREE_RETRY`] on the engine's clock, so a lease is
/// taken only once the lane has released it; past `task_checks.pool_wait_limit_hours` a busy
/// repository runs cold. With no tree provider, every repository runs cold at once. `Err` when
/// the engine is drained, no longer deciding or gone while waiting: nothing runs.
async fn second_trees(
    this: &WeakEntity<ChecksEngine>,
    leaf: &str,
    repos: &[String],
    cx: &mut AsyncApp,
) -> Result<Vec<Option<Box<dyn SecondTreeLease>>>> {
    let mut deadline: Option<Instant> = None;
    loop {
        let (trees, clock, limit) = this.update(cx, |engine, cx| {
            // Asked on every retry: a drain or the setting going off while waiting starts nothing.
            if !engine.deciding(cx) {
                return Err(anyhow::anyhow!(
                    "the engine is drained or task checks are off"
                ));
            }
            let hours = TaskChecksSettings::get_global(cx).pool_wait_limit_hours;
            Ok((
                TaskTreesRegistry::get(cx),
                engine.clock.clone(),
                Duration::from_secs(u64::from(hours) * 3600),
            ))
        })??;
        let Some(trees) = trees else {
            return Ok(repos.iter().map(|_| None).collect());
        };
        let now = clock.now();
        let deadline = *deadline.get_or_insert(now + limit);
        let mut busy = false;
        let mut answers = Vec::with_capacity(repos.len());
        for repo in repos {
            answers.push(match trees.second_tree(leaf, repo) {
                SecondTree::Lease(lease) => Some(lease),
                SecondTree::Busy => {
                    busy = true;
                    None
                }
                SecondTree::Unavailable => None,
            });
        }
        if !busy || now >= deadline {
            return Ok(answers);
        }
        // Given back before the wait, so no lane tree is held while another is awaited.
        drop(answers);
        clock
            .sleep(SECOND_TREE_RETRY.min(deadline.saturating_duration_since(now)))
            .await;
    }
}

impl ChecksEngine {
    /// Starts `checks` (name, digest, tree key) of the group `group` on `recorded`, the tree of
    /// its last child `leaf`, as a run started by "group decision". Each repository's tree is
    /// checked out in the second tree a lane lends for `leaf` (run with that tree's
    /// environment, waiting for a busy one up to the pool wait limit), else written out cold
    /// under the scratch folder (run with bongos's own environment). When the run ends, however
    /// it ends, every lease is released and every scratch folder removed; a drain stops the run
    /// and releases its leases at the latest when it resolves. Each (group, check,
    /// digest, key) is started at most once here.
    pub(crate) fn start_group_run(
        &mut self,
        project: &str,
        group: TaskChecks,
        leaf: &str,
        recorded: RecordedTrees,
        checks: Vec<(String, String, String)>,
        cx: &mut Context<Self>,
    ) {
        let id = group.task_id.clone();
        let entries: Vec<(String, String, String, String)> = checks
            .iter()
            .map(|(name, digest, key)| (id.clone(), name.clone(), digest.clone(), key.clone()))
            .collect();
        self.decider.started.extend(entries.iter().cloned());
        self.decider.blocked.remove(&id);
        let names: Vec<String> = checks.into_iter().map(|(name, _, _)| name).collect();
        let scratch = TaskChecksSettings::get_global(cx).scratch_folder();
        let protected = self.protected_trees(&group, &recorded, leaf, cx);
        let (ended, ended_receiver) = oneshot::channel::<()>();
        self.decider
            .group_runs
            .insert(id.clone(), ended_receiver.shared());
        // Held until the run has ended, and released on every path out; a drain stops the run
        // and releases them at the latest when it resolves.
        let stop = CancelToken::default();
        let leases: Leases = Rc::default();
        self.decider.group_holds.insert(
            id.clone(),
            GroupRunHold {
                stop: stop.clone(),
                leases: leases.clone(),
            },
        );
        let run = GroupRun {
            id,
            project: project.to_string(),
            leaf: leaf.to_string(),
            entries,
            git: TaskGit::of_task(&group),
            index_dir: scratch.join(TREE_KEYS_FOLDER),
            scratch,
            protected,
            stop,
            leases,
        };
        cx.spawn(async move |this, cx| {
            run.run(&this, group, recorded, names, cx).await;
            drop(ended);
        })
        .detach();
    }

    /// The trees a lent tree is used only apart from, every tree a person or a lane works in:
    /// the trees of `group` and of its last child `leaf`, the project's repository and each
    /// code repository `recorded` comes from.
    fn protected_trees(
        &self,
        group: &TaskChecks,
        recorded: &RecordedTrees,
        leaf: &str,
        cx: &mut Context<Self>,
    ) -> Vec<PathBuf> {
        let mut protected: Vec<PathBuf> = vec![group.project.location().repository.clone()];
        protected.extend(recorded.trees.iter().map(|tree| tree.repository.clone()));
        if let Some(tree) = self.task_tree(group, cx) {
            protected.push(tree.path);
        }
        if let Some(tree) = self
            .task(leaf, cx)
            .and_then(|task| self.task_tree(&task, cx))
        {
            protected.push(tree.path);
        }
        protected
    }
}

/// A group's closing run, from taking second trees to cleaning up after it.
struct GroupRun {
    id: String,
    project: String,
    leaf: String,
    /// The (group, check, digest, key) entries the run marked started.
    entries: Vec<(String, String, String, String)>,
    git: TaskGit,
    scratch: PathBuf,
    index_dir: PathBuf,
    protected: Vec<PathBuf>,
    stop: CancelToken,
    leases: Leases,
}

/// What making the recorded trees ready left: the trees written out cold, to remove after the
/// run, why one could not be written out, and whether a stop cut it short.
#[derive(Default)]
struct Ready {
    temps: Vec<TempTree>,
    failure: Option<String>,
    stopped: bool,
}

/// How checking a recorded tree out in its lent tree went.
enum LentCheckout {
    Ready,
    Stopped,
    /// The lent tree is not usable: the tree is written out cold.
    Cold,
}

impl GroupRun {
    /// The run's spawned body: takes the second trees, makes each recorded tree ready, starts
    /// the recorded run, and cleans up once it ended.
    async fn run(
        &self,
        this: &WeakEntity<ChecksEngine>,
        group: TaskChecks,
        mut recorded: RecordedTrees,
        names: Vec<String>,
        cx: &mut AsyncApp,
    ) {
        let id = &self.id;
        let repos: Vec<String> = recorded
            .trees
            .iter()
            .map(|tree| tree.repo.clone())
            .collect();
        let lent = match second_trees(this, &self.leaf, &repos, cx).await {
            Ok(lent) => self.register(lent),
            Err(error) => {
                log::info!("the closing checks of {id} did not start: {error:#}");
                this.update(cx, |engine, _| {
                    engine.decider.group_runs.remove(id);
                    engine.decider.group_holds.remove(id);
                    forget_started(engine, &self.entries);
                })
                .ok();
                return;
            }
        };
        let ready = self.make_ready(&mut recorded, lent).await;
        let mut stopped = ready.stopped;
        if stopped || self.stop.is_cancelled() {
            log::info!("the closing checks of {id} did not start: the engine is drained");
            stopped = true;
        }
        self.start(this, group, recorded, names, stopped, ready.failure, cx)
            .await;
        self.clean_up(this, ready.temps, cx).await;
    }

    /// Registers every lease at once (no await since they were taken), so a drain releases
    /// each, and returns each repository's lent tree with its environment. Only the one whose
    /// tree git is checking out is taken out of the drain's reach, and only while git runs in
    /// it: registered again once its checkout returned, dropped on every other path out.
    fn register(
        &self,
        lent: Vec<Option<Box<dyn SecondTreeLease>>>,
    ) -> Vec<Option<(PathBuf, EnvBase)>> {
        lent.into_iter()
            .map(|lease| {
                lease.map(|lease| {
                    let found = (
                        lease.path().to_path_buf(),
                        EnvBase::for_lease(lease.as_ref()),
                    );
                    self.leases.borrow_mut().push(lease);
                    found
                })
            })
            .collect()
    }

    /// The one place a group's recorded trees are made ready: checked out in a lent tree, else
    /// written out cold under the scratch folder.
    async fn make_ready(
        &self,
        recorded: &mut RecordedTrees,
        lent: Vec<Option<(PathBuf, EnvBase)>>,
    ) -> Ready {
        let protected: Vec<&Path> = self.protected.iter().map(PathBuf::as_path).collect();
        let mut ready = Ready::default();
        for (tree, lent) in recorded.trees.iter_mut().zip(lent) {
            if self.stop.is_cancelled() {
                ready.stopped = true;
                break;
            }
            if let Some((path, env)) = lent {
                match self.check_out_lent(tree, path, env, &protected).await {
                    LentCheckout::Ready => continue,
                    LentCheckout::Stopped => {
                        ready.stopped = true;
                        break;
                    }
                    LentCheckout::Cold => {}
                }
            }
            tree.env = EnvBase::Own;
            match TempTree::materialize(
                &self.git,
                &tree.repository,
                &self.scratch,
                &tree.tree,
                &self.index_dir,
            )
            .await
            {
                Ok(temp) => {
                    tree.path = temp.path().to_path_buf();
                    ready.temps.push(temp);
                }
                Err(why) => {
                    ready.failure = Some(why);
                    break;
                }
            }
        }
        ready
    }

    /// Checks `tree` out in the lent tree at `path`, whose lease is taken out of the drain's
    /// reach while git runs in it.
    async fn check_out_lent(
        &self,
        tree: &mut RecordedTree,
        path: PathBuf,
        env: EnvBase,
        protected: &[&Path],
    ) -> LentCheckout {
        // Taken out with no await since the stop was asked: a drain that already cleared it
        // stopped the run too.
        let taken = {
            let mut held = self.leases.borrow_mut();
            held.iter()
                .position(|lease| lease.path() == path)
                .map(|index| held.remove(index))
        };
        let Some(lease) = taken else {
            return LentCheckout::Stopped;
        };
        match check_out_tree_in_lent_tree(&self.git, &path, &tree.tree, protected, &self.stop).await
        {
            Ok(()) if !self.stop.is_cancelled() => {
                self.leases.borrow_mut().push(lease);
                tree.path = path;
                tree.env = env;
                LentCheckout::Ready
            }
            Ok(()) | Err(LentTreeError::Stopped) => LentCheckout::Stopped,
            Err(LentTreeError::Failed(why)) => {
                let id = &self.id;
                log::warn!(
                    "the closing checks of {id} run cold: the lent tree is not usable ({why})"
                );
                drop(lease);
                if self.stop.is_cancelled() {
                    LentCheckout::Stopped
                } else {
                    LentCheckout::Cold
                }
            }
        }
    }

    /// Starts the recorded run on the ready trees and awaits it; a stop forgets the checks as
    /// started, and a tree that could not be written out blocks the group with `failure`.
    #[allow(clippy::too_many_arguments)]
    async fn start(
        &self,
        this: &WeakEntity<ChecksEngine>,
        group: TaskChecks,
        recorded: RecordedTrees,
        names: Vec<String>,
        stopped: bool,
        failure: Option<String>,
        cx: &mut AsyncApp,
    ) {
        let id = &self.id;
        match failure {
            _ if stopped => {
                this.update(cx, |engine, _| forget_started(engine, &self.entries))
                    .ok();
            }
            Some(why) => {
                log::error!("running the closing checks of {id}: {why}");
                this.update(cx, |engine, _| {
                    engine.decider.blocked.insert(id.clone(), why);
                })
                .ok();
            }
            None => self.run_recorded(this, group, recorded, names, cx).await,
        }
    }

    /// Starts the recorded run of `names` on `recorded` and awaits its report.
    async fn run_recorded(
        &self,
        this: &WeakEntity<ChecksEngine>,
        group: TaskChecks,
        recorded: RecordedTrees,
        names: Vec<String>,
        cx: &mut AsyncApp,
    ) {
        let id = &self.id;
        let request = RunChecksRequest {
            task_id: id.clone(),
            checks: Some(names),
            clean: false,
            started_by: StartedBy::GroupDecision,
            node: None,
            params: None,
        };
        let started = this.update(cx, |engine, cx| {
            engine.start_recorded(
                request,
                group,
                recorded,
                self.stop.clone(),
                self.leases.clone(),
                cx,
            )
        });
        match started {
            Ok(Ok(report)) => {
                report.await;
            }
            Ok(Err(refusal)) => {
                log::warn!("the closing checks of {id} did not start: {refusal}");
                this.update(cx, |engine, _| forget_started(engine, &self.entries))
                    .ok();
            }
            Err(_) => {}
        }
    }

    /// Releases every lease, removes the trees written out cold, and pokes the project.
    async fn clean_up(
        &self,
        this: &WeakEntity<ChecksEngine>,
        temps: Vec<TempTree>,
        cx: &mut AsyncApp,
    ) {
        self.leases.borrow_mut().clear();
        for temp in temps {
            temp.remove().await;
        }
        this.update(cx, |engine, _| {
            engine.decider.group_runs.remove(&self.id);
            engine.decider.group_holds.remove(&self.id);
            if let Some(followed) = engine.decider.followed_poke(&self.project) {
                followed.unbounded_send(()).ok();
            }
        })
        .ok();
    }
}

/// Deletes every ref of a kept tree, in each code repository of the project, whose task has no
/// done record and is no `checks.last` row's child any more, or whose groups with closing checks
/// all have their own done records.
pub(crate) async fn clean_refs(
    this: &WeakEntity<ChecksEngine>,
    writer: &Arc<StateWriter>,
    pinned: &Pinned,
    repo: &ProjectRepo,
    cx: &mut AsyncApp,
) -> Result<()> {
    let mut names: BTreeSet<String> = BTreeSet::new();
    fn collect(node: &bongos_project_repo_model::DefinitionNode, names: &mut BTreeSet<String>) {
        if let Some(repository) = &node.definition.repository {
            names.insert(repository.clone());
        }
        names.extend(node.definition.repositories.iter().cloned());
        for child in &node.children {
            collect(child, names);
        }
    }
    if let Some(top) = &pinned.tree.top {
        collect(top, &mut names);
    }
    let snapshot = writer.read(read_snapshot)?;
    let directories: BTreeSet<PathBuf> = this.update(cx, |engine, cx| {
        // The repositories the tasks with records name, too, when the definitions name none.
        let tasks = snapshot
            .done
            .keys()
            .chain(snapshot.owed.keys())
            .chain(snapshot.last.values().map(|row| &row.id));
        for id in tasks {
            if let Some(name) = engine.task(id, cx).and_then(|task| task.repo) {
                names.insert(name);
            }
        }
        names
            .iter()
            .filter_map(|name| engine.source.code_repository(name, cx))
            .collect()
    })?;
    let backed: BTreeSet<&String> = snapshot
        .done
        .keys()
        .chain(snapshot.last.values().map(|row| &row.id))
        .collect();
    let git = TaskGit::of(repo).with_primaries(directories.iter().cloned());
    let git = &git;
    for directory in directories {
        let refs = match list_refs(git, &directory).await {
            Ok(refs) => refs,
            Err(error) => {
                log::warn!(
                    "listing the kept trees of {}: {error:#}",
                    directory.display()
                );
                continue;
            }
        };
        for (name, task) in refs {
            let ancestors_done = closing_ancestors(&task, pinned)
                .iter()
                .all(|group| snapshot.done.contains_key(group));
            if (!backed.contains(&task) || ancestors_done)
                && let Err(error) = delete_ref(git, &directory, &name).await
            {
                log::warn!("deleting {name}: {error:#}");
            }
        }
    }
    Ok(())
}

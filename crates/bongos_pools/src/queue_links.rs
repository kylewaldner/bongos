//! The links a push or a `queue: link` gives a queue item, as the person typed them, and how they
//! become the item's [`Link`]s.
//!
//! - A reference is an item of the same queue (`#<seq>` or `<queue>#<seq>`), a task id, or a
//!   task's folder slug (such as `52-graph-edits`) when exactly one task has it. An unknown or
//!   ambiguous reference refuses with its text.
//! - Tasks resolve against a pick graph ([`LinkTasks`]); with none (no graph is open in this
//!   process) only items resolve.
//! - [`add_links`] adds the resolved links to an open or claimed item and runs the link check
//!   ([`check_links`]) against the other items of its queue. The callers run it inside the write
//!   that keeps the item (one transaction locally, one swap on a remote authority), so the check
//!   sees the version it writes over: two pushes at once can never make a cycle together.
//! - [`reconcile_links`] follows a new verified commit: ids never change on a rename, so a link
//!   keeps following its task and only its name is brought up to date; a link to a removed task
//!   and a `before` entry a graph edit made into a cycle are dropped, each with a note. Each queue
//!   is one write ([`reconcile_local`], one transaction; [`reconcile_remote`], one swap of its
//!   record), decided on the version it writes over, and nothing is written when nothing changes,
//!   so it is idempotent and two engines doing it at once agree.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use crate::fix_facts::GraphFacts;
use bongos_lanes_model::{LiveFacts, PickGraph, from_work_tree};
use bongos_pools_model::links::{TaskFacts, item_name};
use bongos_pools_model::{
    Item, ItemParts, ItemScrub, ItemState, Link, LinkKind, QUEUES_NAMESPACE, Stamp, check_links,
    scrub_item_parts,
};
use bongos_project_repo::StateWriter;
use bongos_project_repo_model::DefinitionTree;
use bongos_work_model::store::WorkTree;

use crate::queues::{put_item, read_items, state_name};
use crate::remote_queues::RemoteQueueStore;

/// The refusal of a push or a link with links while the setting `queues.links` is off.
pub const LINKS_OFF: &str = "fix links are off (queues.links)";

/// The links of a push or a `queue: link`, as typed: item references (`#3`, `fixes#3`), task ids
/// or task folder slugs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Links {
    /// What the item comes before: these may not start until it is done.
    pub before: Vec<String>,
    /// What the item comes after: these must be done before its job starts.
    pub after: Vec<String>,
    /// Marks every task in `before` as stopped: the item is the fix of that task's stop, so the
    /// task is held by it whether or not it has started. Set only by the fix-queue sink.
    pub stopped: bool,
    /// Area tags the item touches (`--areas`): it waits on a started task group with a leaf in
    /// one of them.
    pub areas: Vec<String>,
    /// Path globs the item touches (`--paths`): it waits on a started task group that changed a
    /// file one matches (checked only where the files are known).
    pub paths: Vec<String>,
    /// The scope note of the item (`queues.fix_scope`); an item keeps the first note it gets.
    pub scope: Option<bongos_pools_model::scope::ScopeSource>,
}

/// The scope note of a push that names its own lists: "areas given" when either list has an entry,
/// else unknown with the reason "none were given". The lists themselves are stored as given.
pub fn given_scope(
    areas: &[String],
    paths: &[String],
) -> Option<bongos_pools_model::scope::ScopeSource> {
    use bongos_pools_model::scope::{ScopeHint, scope};
    Some(
        scope(&ScopeHint {
            given_areas: areas.to_vec(),
            given_paths: paths.to_vec(),
            unknown: Some("none were given".to_string()),
            ..ScopeHint::default()
        })
        .source,
    )
}

impl Links {
    /// Adds `areas` and `paths` of these links to `item`, each once, and the scope note when the
    /// item has none.
    pub fn scope_onto(&self, item: &mut bongos_pools_model::Item) {
        for area in &self.areas {
            if !item.areas.contains(area) {
                item.areas.push(area.clone());
            }
        }
        for path in &self.paths {
            if !item.paths.contains(path) {
                item.paths.push(path.clone());
            }
        }
        if item.scope.is_none() {
            item.scope = self.scope.clone();
        }
    }

    /// These links with `scrub` applied to the texts they give an item: its areas, paths and
    /// scope note. What the links name (`before`, `after`) is a reference, not text.
    pub fn scrubbed(&self, scrub: &dyn ItemScrub) -> Links {
        let parts = scrub_item_parts(
            scrub,
            ItemParts {
                fields: BTreeMap::new(),
                areas: self.areas.clone(),
                paths: self.paths.clone(),
                scope: self.scope.clone(),
            },
        );
        Links {
            areas: parts.areas,
            paths: parts.paths,
            scope: parts.scope,
            ..self.clone()
        }
    }

    /// No link at all.
    pub fn is_empty(&self) -> bool {
        self.before.is_empty() && self.after.is_empty()
    }
}

/// Where the pick graph a push or link reads comes from: the graph of the project now, or `None`
/// when none is open in this process.
pub type TasksSource = Arc<dyn Fn() -> Option<Arc<PickGraph>> + Send + Sync>;

/// The tasks links resolve against and the link check reads: a pick graph for the facts, and
/// the task ids by folder slug. With no graph no task resolves and the check knows no task.
#[derive(Clone, Default)]
pub struct LinkTasks {
    graph: Option<Arc<PickGraph>>,
    /// Task ids by folder slug.
    slugs: BTreeMap<String, Vec<String>>,
}

impl LinkTasks {
    /// The tasks of `graph`, with their slugs from `definitions` (the master definitions).
    pub fn new(graph: Option<Arc<PickGraph>>, definitions: &DefinitionTree) -> LinkTasks {
        LinkTasks::with_slugs(
            graph,
            definitions
                .nodes()
                .into_iter()
                .map(|node| (node.slug.clone(), node.definition.id.clone())),
        )
    }

    /// The tasks of `graph`, with `slugs` as (slug, task id) pairs.
    pub fn with_slugs(
        graph: Option<Arc<PickGraph>>,
        slugs: impl IntoIterator<Item = (String, String)>,
    ) -> LinkTasks {
        let mut by_slug: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (slug, id) in slugs {
            if slug.is_empty() {
                continue;
            }
            let ids = by_slug.entry(slug).or_default();
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        LinkTasks {
            graph,
            slugs: by_slug,
        }
    }

    fn facts(&self) -> Option<GraphFacts<'_>> {
        self.graph.as_deref().map(GraphFacts::new)
    }

    /// The task `reference` names: its id, or the slug of exactly one task.
    fn task(&self, reference: &str) -> Result<String, String> {
        if self.graph.is_none() {
            return Err(format!(
                "`{reference}`: no task graph is open here, so only items (like #3) can be linked"
            ));
        }
        if self.exists(reference) {
            return Ok(reference.to_string());
        }
        let ids: Vec<&String> = self
            .slugs
            .get(reference)
            .into_iter()
            .flatten()
            .filter(|id| self.exists(id))
            .collect();
        match ids.as_slice() {
            [] => Err(format!("`{reference}` names no task or item")),
            [id] => Ok((*id).clone()),
            _ => Err(format!(
                "`{reference}` names {} tasks; use a task id",
                ids.len()
            )),
        }
    }
}

impl TaskFacts for LinkTasks {
    fn exists(&self, task: &str) -> bool {
        self.facts().is_some_and(|facts| facts.exists(task))
    }

    fn done(&self, task: &str) -> bool {
        self.facts().is_some_and(|facts| facts.done(task))
    }

    fn started(&self, task: &str) -> bool {
        self.facts().is_some_and(|facts| facts.started(task))
    }

    fn name(&self, task: &str) -> Option<String> {
        self.facts().and_then(|facts| facts.name(task))
    }

    fn waits_on(&self, task: &str) -> Vec<String> {
        self.facts()
            .map(|facts| facts.waits_on(task))
            .unwrap_or_default()
    }

    fn leaves(&self, task: &str) -> Vec<String> {
        self.facts()
            .map(|facts| facts.leaves(task))
            .unwrap_or_default()
    }
}

/// A push or link refused by its links; nothing was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkRefusal(pub String);

impl fmt::Display for LinkRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LinkRefusal {}

/// The refusal inside `error`, when its links refused the change.
pub(crate) fn link_refusal(error: &anyhow::Error) -> Option<String> {
    error
        .downcast_ref::<LinkRefusal>()
        .map(|refusal| refusal.0.clone())
}

/// The item `reference` names among `items` of `queue`: `#<seq>` or `<queue>#<seq>`. `None` when
/// the reference is no item reference.
fn item_reference(reference: &str, queue: &str, items: &[Item]) -> Option<Result<Link, String>> {
    let (named, seq) = reference.rsplit_once('#')?;
    let Ok(seq) = seq.parse::<u64>() else {
        return Some(Err(format!("`{reference}` names no item (like #3)")));
    };
    if !named.is_empty() && named != queue {
        return Some(Err(format!(
            "`{reference}`: an item of {queue} links only items of its own queue"
        )));
    }
    Some(
        items
            .iter()
            .find(|item| item.queue == queue && item.seq == seq)
            .map(|item| Link {
                kind: LinkKind::Item,
                id: item.id.clone(),
                name: format!("{queue}#{seq}"),
                started: false,
                stopped: false,
                added: Stamp {
                    by: String::new(),
                    at: String::new(),
                },
            })
            .ok_or_else(|| format!("`{reference}`: {queue} has no item {seq}")),
    )
}

fn resolve_one(
    reference: &str,
    queue: &str,
    items: &[Item],
    tasks: &LinkTasks,
    added: &Stamp,
) -> Result<Link, String> {
    let reference = reference.trim();
    if reference.is_empty() {
        return Err("an empty link names nothing".to_string());
    }
    let mut link = match item_reference(reference, queue, items) {
        Some(found) => found?,
        None => {
            let id = tasks.task(reference)?;
            Link {
                kind: LinkKind::Task,
                name: tasks.name(&id).unwrap_or_else(|| id.clone()),
                id,
                started: false,
                stopped: false,
                added: added.clone(),
            }
        }
    };
    link.added = added.clone();
    Ok(link)
}

/// Turns the references of `links` into [`Link`]s of an item of `queue`, `items` being that
/// queue's items: each names an item of the queue, a task id or a task's unique slug. Returns the
/// `before` and the `after` links, each target once. An unknown or ambiguous reference refuses
/// with its text.
pub fn resolve(
    links: &Links,
    queue: &str,
    items: &[Item],
    tasks: &LinkTasks,
    added: &Stamp,
) -> Result<(Vec<Link>, Vec<Link>), String> {
    let list = |references: &[String]| -> Result<Vec<Link>, String> {
        let mut out: Vec<Link> = Vec::new();
        for reference in references {
            let link = resolve_one(reference, queue, items, tasks, added)?;
            if !out
                .iter()
                .any(|other| other.kind == link.kind && other.id == link.id)
            {
                out.push(link);
            }
        }
        Ok(out)
    };
    let mut before = list(&links.before)?;
    if links.stopped {
        for link in before.iter_mut().filter(|link| link.kind == LinkKind::Task) {
            link.stopped = true;
        }
    }
    Ok((before, list(&links.after)?))
}

/// Adds `links` to `item`, an open or claimed item of its queue, `items` being every item of that
/// queue as read for the write (an entry with `item`'s id is skipped). A link the item already has
/// is kept as it is. The whole set is checked ([`check_links`]); a `before` task that had already
/// started is kept, marked `started`, with the note the check gives. On a refusal `item` is left
/// as it was and the reason is returned.
pub fn add_links(
    item: &mut Item,
    links: &Links,
    items: &[Item],
    tasks: &LinkTasks,
    added: &Stamp,
) -> Result<(), String> {
    if !matches!(item.state, ItemState::Open | ItemState::Claimed) {
        return Err(format!(
            "{}#{} is {}; only an open or claimed item takes links",
            item.queue,
            item.seq,
            state_name(item.state)
        ));
    }
    let (before, after) = resolve(links, &item.queue, items, tasks, added)?;
    let mut linked = item.clone();
    for (list, new) in [(&mut linked.before, before), (&mut linked.after, after)] {
        for link in new {
            if !list
                .iter()
                .any(|other| other.kind == link.kind && other.id == link.id)
            {
                list.push(link);
            }
        }
    }
    let notes = check_links(&linked, items, tasks)?;
    for link in &mut linked.before {
        if link.kind == LinkKind::Task
            && !link.started
            && tasks.exists(&link.id)
            && tasks.started(&link.id)
        {
            link.started = true;
        }
    }
    for note in notes {
        linked.push_note(note.text, note.at);
    }
    *item = linked;
    Ok(())
}

/// What reconciling the links of some queues came to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinksReconciled {
    /// The ids of the items whose links changed.
    pub changed: Vec<String>,
    /// For a person: one for each `before` entry dropped because a graph edit made it a cycle.
    pub notices: Vec<String>,
    /// Each queue that could not be read or written, with why; nothing of it changed, and the
    /// next verified commit tries again.
    pub failed: Vec<String>,
}

impl LinksReconciled {
    fn extend(&mut self, other: LinksReconciled) {
        self.changed.extend(other.changed);
        self.notices.extend(other.notices);
        self.failed.extend(other.failed);
    }
}

/// The pick graph of `project` in `tree` (the tree of one verified commit), only when the tree
/// can be trusted to name every task as that commit has it: a dropped link is never put back, so a
/// tree where some task's `task.toml` (or the project's `project.toml`) failed to parse is refused
/// with why, and the caller writes nothing. Such a task would be left out of the graph with
/// everything under it, so its links would look removed, or kept at a stale parse.
pub fn trusted_graph(
    tree: &WorkTree,
    project: &str,
    live: &LiveFacts,
) -> Result<PickGraph, String> {
    let missing = || format!("no project {project} in the task tree");
    let found = tree
        .projects
        .iter()
        .find(|candidate| candidate.task.id() == Some(project) || candidate.slug == project)
        .ok_or_else(missing)?;
    for task in found.task.walk() {
        let definition_error = task.errors.iter().find(|error| {
            error
                .path
                .file_name()
                .is_some_and(|name| name == "task.toml" || name == "project.toml")
        });
        if let Some(error) = definition_error {
            return Err(format!(
                "{} did not parse: {}",
                error.path.display(),
                error.reason
            ));
        }
        if task.file.is_none() {
            return Err(format!("the task at {} never parsed", task.dir.display()));
        }
    }
    from_work_tree(tree, project, live).ok_or_else(missing)
}

/// Brings the links of the open and claimed `items` of one queue up to date with `tasks` (the
/// pick graph of the new verified commit), noting each change at `at`, and answers what changed.
/// Items are taken in order, each checked against the others as they are by then:
///
/// - a task link whose task is no longer in the graph is dropped: "link to Parser rework
///   dropped: the task was removed";
/// - a task link whose task's goal changed takes the new name: "link renamed: Parser rework is
///   now Parser rewrite";
/// - when the links make a cycle ([`check_links`]), the task `before` entries are put back one
///   by one in order and each that closes a cycle is dropped: "link to Docs dropped: a graph edit
///   made it a cycle", with a notice. A cycle that no task `before` entry closes is left alone.
///
/// Done, exhausted and closed items are not touched, nor are item links (they name items of the
/// same queue, which keep their names). The result has no change on a second run with the same
/// graph.
pub fn reconcile_links(items: &mut [Item], tasks: &dyn TaskFacts, at: &str) -> LinksReconciled {
    let mut reconciled = LinksReconciled::default();
    for index in 0..items.len() {
        let item = &items[index];
        if !matches!(item.state, ItemState::Open | ItemState::Claimed)
            || (item.before.is_empty() && item.after.is_empty())
        {
            continue;
        }
        let mut next = item.clone();
        let mut notes: Vec<String> = Vec::new();
        for list in [&mut next.before, &mut next.after] {
            list.retain_mut(|link| {
                if link.kind != LinkKind::Task {
                    return true;
                }
                if !tasks.exists(&link.id) {
                    notes.push(format!(
                        "link to {} dropped: the task was removed",
                        link.name
                    ));
                    return false;
                }
                if let Some(name) = tasks.name(&link.id)
                    && name != link.name
                {
                    notes.push(format!("link renamed: {} is now {name}", link.name));
                    link.name = name;
                }
                true
            });
        }
        for dropped in drop_cycles(&mut next, items, tasks) {
            notes.push(format!(
                "link to {} dropped: a graph edit made it a cycle",
                dropped.name
            ));
            reconciled.notices.push(format!(
                "{}: link to {} dropped: a graph edit made it a cycle",
                item_name(&next),
                dropped.name
            ));
        }
        if notes.is_empty() {
            continue;
        }
        for note in notes {
            next.push_note(note, at);
        }
        reconciled.changed.push(next.id.clone());
        items[index] = next;
    }
    reconciled
}

/// Drops from `item` each task `before` entry that closes a cycle with the others of `items`,
/// putting them back one by one in order; answers the entries dropped. Nothing is dropped when
/// the links make no cycle, or when the cycle stays without any task `before` entry.
fn drop_cycles(item: &mut Item, items: &[Item], tasks: &dyn TaskFacts) -> Vec<Link> {
    if check_links(item, items, tasks).is_ok() {
        return Vec::new();
    }
    let is_task = |link: &Link| link.kind == LinkKind::Task;
    let mut trial = item.clone();
    trial.before.retain(|link| !is_task(link));
    if check_links(&trial, items, tasks).is_err() {
        return Vec::new();
    }
    let mut kept: Vec<Link> = Vec::new();
    let mut dropped = Vec::new();
    for (position, link) in item.before.iter().enumerate() {
        if !is_task(link) {
            kept.push(link.clone());
            continue;
        }
        trial.before = kept
            .iter()
            .cloned()
            .chain(std::iter::once(link.clone()))
            .chain(
                item.before[position + 1..]
                    .iter()
                    .filter(|later| !is_task(later))
                    .cloned(),
            )
            .collect();
        if check_links(&trial, items, tasks).is_ok() {
            kept.push(link.clone());
        } else {
            dropped.push(link.clone());
        }
    }
    item.before = kept;
    dropped
}

/// [`reconcile_links`] over the local `queues` in `writer`: each queue is read, and only when a
/// link changes is it reconciled again in one transaction that writes the changed items, so the
/// decision is made on the version written over. A queue that fails is left as it was.
pub fn reconcile_local(
    writer: &StateWriter,
    queues: &[String],
    tasks: &LinkTasks,
    at: &str,
) -> LinksReconciled {
    let mut all = LinksReconciled::default();
    for queue in queues {
        let reconciled = writer
            .read(|read| read_items(&read.kv(QUEUES_NAMESPACE), queue))
            .and_then(|mut items| {
                if reconcile_links(&mut items, tasks, at).changed.is_empty() {
                    return Ok(LinksReconciled::default());
                }
                writer.transact(|tx| {
                    let mut items = read_items(&tx.as_read().kv(QUEUES_NAMESPACE), queue)?;
                    let reconciled = reconcile_links(&mut items, tasks, at);
                    for item in &items {
                        if reconciled.changed.contains(&item.id) {
                            put_item(tx, item)?;
                        }
                    }
                    Ok(reconciled)
                })
            });
        all.extend(reconciled.unwrap_or_else(|error| LinksReconciled {
            failed: vec![format!("{queue}: {error:#}")],
            ..LinksReconciled::default()
        }));
    }
    all
}

/// [`reconcile_links`] over the remote `queues` of `store`: one swap of each queue's record at
/// the version read, none when nothing changes. A lost swap reads again and decides again, so of
/// two engines reconciling at once the second finds nothing left to change. A queue that fails is
/// left as it was.
pub async fn reconcile_remote(
    store: &RemoteQueueStore,
    queues: &[String],
    tasks: &LinkTasks,
    at: &str,
) -> LinksReconciled {
    let mut all = LinksReconciled::default();
    for queue in queues {
        let reconciled = store
            .change_items(queue, "reconciling the links of", |items| {
                let reconciled = reconcile_links(items, tasks, at);
                Ok((!reconciled.changed.is_empty()).then_some(reconciled))
            })
            .await;
        match reconciled {
            Ok(Some(reconciled)) => all.extend(reconciled),
            Ok(None) => {}
            Err(error) => all.failed.push(format!("{queue}: {error:#}")),
        }
    }
    all
}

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

use anyhow::Result;
use bongos_lanes::GraphFacts;
use bongos_lanes_model::PickGraph;
use bongos_pools_model::links::{TaskFacts, item_name};
use bongos_pools_model::{Item, ItemState, Link, LinkKind, QUEUES_NAMESPACE, Stamp, check_links};
use bongos_project_repo::StateWriter;
use bongos_project_repo_model::DefinitionTree;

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
}

impl Links {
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
    Ok((list(&links.before)?, list(&links.after)?))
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

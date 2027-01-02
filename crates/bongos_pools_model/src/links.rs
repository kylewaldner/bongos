//! Links between queue items and tasks: which items a pull may pick and which tasks live fixes
//! hold (`plan`), and the check of a change to an item's links (`check_links`), which refuses a
//! link to the item itself, a target in both lists and any link that would make a deadlock.
//!
//! An item's `after` entries must be done before the item's job starts; its `before` entries may
//! not start until the item is done. The facts about tasks come through `TaskFacts`, so this module
//! reads no store.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;

use crate::queue::{Item, ItemState, Link, LinkKind, LinkNote};
use crate::scope::ScopeSource;

/// What the links need to know about tasks.
pub trait TaskFacts {
    fn exists(&self, task: &str) -> bool;
    /// Finished.
    fn done(&self, task: &str) -> bool;
    /// It, or a leaf under it, started, ran or finished.
    fn started(&self, task: &str) -> bool;
    fn name(&self, task: &str) -> Option<String>;
    /// Every task that must be done before `task` may start: its own and its ancestors'
    /// after, stacked-on and depends_on targets.
    fn waits_on(&self, task: &str) -> Vec<String>;
    /// The leaves under `task`; the leaf itself for a leaf.
    fn leaves(&self, task: &str) -> Vec<String>;
    /// The task groups in flight, in the order a fix should meet them. Facts that know no
    /// groups keep this default.
    fn groups_in_flight(&self) -> Vec<GroupInFlight> {
        Vec::new()
    }
}

/// A task group that is running, as far as the area wait is concerned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupInFlight {
    /// The group's task id.
    pub task: String,
    pub name: String,
    /// The area tags the group touches.
    pub areas: BTreeSet<String>,
    /// The files the group changed so far; `None` when not known.
    pub changed: Option<Vec<String>>,
    /// Whether a record of `changed` dropped names past its cap: the group then meets every
    /// path glob, so an item waits more, never less.
    pub truncated: bool,
    /// A parked group holds no fix.
    pub parked: bool,
}

/// What met between a fix and a group in flight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AreaMeet {
    /// An area tag both name.
    Area(String),
    /// A path glob (or file) of the fix that matches a file the group changed.
    Path(String),
}

/// What the links say about every item and task. The plan never orders items: a pull takes the
/// oldest pickable item as it always did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FixPlan {
    /// The standing of each item, by item id.
    pub items: BTreeMap<String, ItemStanding>,
    /// The live fixes holding each task, by task id.
    pub holds: BTreeMap<String, Vec<FixHold>>,
}

/// Whether the links let a pull pick an item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemStanding {
    /// Open, and no link keeps it waiting.
    Pickable,
    /// Open, and kept waiting for each of these reasons.
    Waits(Vec<FixWait>),
    /// Not open: claimed, done, exhausted or closed.
    Ended,
}

/// Why an open item waits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FixWait {
    /// It comes after a task that is not done.
    AfterTask { name: String },
    /// It comes after a live fix.
    AfterItem { name: String, exhausted: bool },
    /// A live fix names it in its `before` list.
    ItemBefore { name: String },
    /// A group in flight, not parked, meets it by area or path.
    AreaGroup {
        task: String,
        name: String,
        by: AreaMeet,
    },
}

impl fmt::Display for FixWait {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FixWait::AfterTask { name } => write!(f, "after {name}"),
            FixWait::AfterItem {
                name,
                exhausted: false,
            } => write!(f, "after {name}"),
            FixWait::AfterItem {
                name,
                exhausted: true,
            } => write!(f, "after exhausted fix {name}"),
            FixWait::ItemBefore { name } => write!(f, "fix {name} comes before it"),
            FixWait::AreaGroup {
                name,
                by: AreaMeet::Area(tag),
                ..
            } => write!(f, "waits for task group {name} (area {tag})"),
            FixWait::AreaGroup {
                name,
                by: AreaMeet::Path(glob),
                ..
            } => write!(f, "waits for task group {name} (path {glob})"),
        }
    }
}

/// A live fix that keeps a task from starting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixHold {
    /// The fix's item id.
    pub item: String,
    /// The fix's display name, `<queue>#<seq>`.
    pub name: String,
    pub exhausted: bool,
    /// The fix's retry text ([`Item::retry_text`]), when its record has one.
    pub note: Option<String>,
}

/// The scheduled rounds a hold's retry text counts against: the settings' default.
const HOLD_NOTE_ROUNDS: u32 = 4;

impl fmt::Display for FixHold {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.exhausted {
            write!(f, "held by exhausted fix {}", self.name)
        } else {
            write!(f, "fix {} comes before it", self.name)
        }
    }
}

/// The display name of an item: `<queue>#<seq>`.
pub fn item_name(item: &Item) -> String {
    format!("{}#{}", item.queue, item.seq)
}

/// Whether an item still holds or keeps waiting what it links: open, claimed or exhausted.
/// Done and closed items release their links.
pub fn is_live(item: &Item) -> bool {
    matches!(
        item.state,
        ItemState::Open | ItemState::Claimed | ItemState::Exhausted
    )
}

fn task_name(facts: &dyn TaskFacts, link: &Link) -> String {
    facts.name(&link.id).unwrap_or_else(|| link.name.clone())
}

/// The standing of every item and the holds of the live fixes.
///
/// An open item is the candidate: whether a pull may take it otherwise (a claim or a refused
/// start) is `Item::is_takeable`'s business, so an open item that the links let go is `Pickable`
/// even if a refusal keeps the pull away. Every item that is not open is `Ended`.
///
/// An `after` entry is satisfied when its task is done or no longer exists, or when its item is
/// done, closed or missing from `items`. A live fix holds each `before` task that exists and has not
/// started or was not linked after it started; a stopped link holds whatever `started` says.
pub fn plan(items: &[Item], facts: &dyn TaskFacts) -> FixPlan {
    let by_id: BTreeMap<&str, &Item> = items.iter().map(|item| (item.id.as_str(), item)).collect();
    let mut fix_plan = FixPlan::default();
    let groups = if items
        .iter()
        .any(|item| !item.areas.is_empty() || !item.paths.is_empty())
    {
        facts.groups_in_flight()
    } else {
        Vec::new()
    };

    for item in items {
        let standing = if item.state != ItemState::Open {
            ItemStanding::Ended
        } else {
            let mut waits = Vec::new();
            for link in &item.after {
                match link.kind {
                    LinkKind::Task => {
                        if facts.exists(&link.id) && !facts.done(&link.id) {
                            waits.push(FixWait::AfterTask {
                                name: task_name(facts, link),
                            });
                        }
                    }
                    LinkKind::Item => {
                        if let Some(target) = by_id.get(link.id.as_str())
                            && is_live(target)
                        {
                            waits.push(FixWait::AfterItem {
                                name: item_name(target),
                                exhausted: target.state == ItemState::Exhausted,
                            });
                        }
                    }
                }
            }
            for other in items {
                if other.id != item.id
                    && is_live(other)
                    && other
                        .before
                        .iter()
                        .any(|link| link.kind == LinkKind::Item && link.id == item.id)
                {
                    waits.push(FixWait::ItemBefore {
                        name: item_name(other),
                    });
                }
            }
            if let Some(wait) = area_wait(item, &groups, facts) {
                waits.push(wait);
            }
            if waits.is_empty() {
                ItemStanding::Pickable
            } else {
                ItemStanding::Waits(waits)
            }
        };
        fix_plan.items.insert(item.id.clone(), standing);

        if !is_live(item) {
            continue;
        }
        for link in &item.before {
            // A stopped task has started by definition; the fix holds it all the same.
            let unstarted = link.stopped || (!link.started && !facts.started(&link.id));
            if link.kind == LinkKind::Task && facts.exists(&link.id) && unstarted {
                fix_plan
                    .holds
                    .entry(link.id.clone())
                    .or_default()
                    .push(FixHold {
                        item: item.id.clone(),
                        name: item_name(item),
                        exhausted: item.state == ItemState::Exhausted,
                        note: item.retry_text(&chrono::Utc, HOLD_NOTE_ROUNDS),
                    });
            }
        }
    }
    fix_plan
}

/// The groups of `groups`, in the order given, that may hold `item`: never a parked one, and,
/// for an item whose areas were derived from a task, never a group sharing a leaf with that task
/// (the item fixes its own subject's work). An item with given areas keeps every group.
pub fn holding_groups<'g>(
    item: &Item,
    groups: &'g [GroupInFlight],
    facts: &dyn TaskFacts,
) -> Vec<&'g GroupInFlight> {
    let subject_leaves: BTreeSet<String> = match &item.scope {
        Some(ScopeSource::Derived {
            task: Some(task), ..
        }) => facts.leaves(task).into_iter().collect(),
        _ => BTreeSet::new(),
    };
    groups
        .iter()
        .filter(|group| !group.parked)
        .filter(|group| {
            subject_leaves.is_empty()
                || !facts
                    .leaves(&group.task)
                    .iter()
                    .any(|leaf| subject_leaves.contains(leaf))
        })
        .collect()
}

/// The first group of [`holding_groups`] that meets the item.
fn area_wait(item: &Item, groups: &[GroupInFlight], facts: &dyn TaskFacts) -> Option<FixWait> {
    if item.areas.is_empty() && item.paths.is_empty() {
        return None;
    }
    holding_groups(item, groups, facts)
        .into_iter()
        .find_map(|group| {
            let by = item
                .areas
                .iter()
                .find(|area| group.areas.contains(*area))
                .map(|area| AreaMeet::Area(area.clone()))
                .or_else(|| {
                    let changed = group.changed.as_ref()?;
                    item.paths
                        .iter()
                        .find(|glob| {
                            group.truncated || changed.iter().any(|file| glob_matches(glob, file))
                        })
                        .map(|glob| AreaMeet::Path(glob.clone()))
                })?;
            Some(FixWait::AreaGroup {
                task: group.task.clone(),
                name: group.name.clone(),
                by,
            })
        })
}

/// Whether `glob` matches the whole of `path`: `*` matches within one path segment, `**` across
/// segments, `?` one character that is not `/`.
pub fn glob_matches(glob: &str, path: &str) -> bool {
    fn go(glob: &[u8], path: &[u8]) -> bool {
        match glob.split_first() {
            None => path.is_empty(),
            Some((b'*', rest)) => {
                if let Some(rest) = rest.strip_prefix(b"*") {
                    // `**/` also matches no directory at all.
                    let rest = rest.strip_prefix(b"/").unwrap_or(rest);
                    (0..=path.len()).any(|at| go(rest, &path[at..]))
                } else {
                    let end = path.iter().position(|b| *b == b'/').unwrap_or(path.len());
                    (0..=end).any(|at| go(rest, &path[at..]))
                }
            }
            Some((b'?', rest)) => path
                .split_first()
                .is_some_and(|(b, tail)| *b != b'/' && go(rest, tail)),
            Some((c, rest)) => path
                .split_first()
                .is_some_and(|(b, tail)| b == c && go(rest, tail)),
        }
    }
    go(glob.as_bytes(), path.as_bytes())
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Node {
    Task(String),
    Item(String),
}

/// Why an edge `from -> to` ("from is done before to starts") is in the graph.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Why {
    /// A link, or a task's own wait.
    Before,
    /// `from` is a fix before `group`, and `to` is a leaf under it.
    BeforeLeaf { group: String },
    /// `from` is a leaf under `to`.
    PartOf,
}

struct Graph<'a> {
    facts: &'a dyn TaskFacts,
    edges: BTreeMap<Node, BTreeMap<Node, Why>>,
    names: BTreeMap<Node, String>,
}

impl Graph<'_> {
    fn add(&mut self, from: Node, to: Node, why: Why) {
        self.edges.entry(from).or_default().entry(to).or_insert(why);
    }

    fn task_node(&mut self, id: &str, fallback: Option<&str>) -> Node {
        let node = Node::Task(id.to_string());
        if !self.names.contains_key(&node) {
            let name = self
                .facts
                .name(id)
                .or_else(|| fallback.map(str::to_string))
                .unwrap_or_else(|| id.to_string());
            self.names.insert(node.clone(), name);
        }
        node
    }

    fn name(&self, node: &Node) -> &str {
        self.names.get(node).map(String::as_str).unwrap_or_default()
    }

    /// The shortest path from `start` back to itself, nodes in order, `start` first.
    fn cycle_through(&self, start: &Node) -> Option<Vec<Node>> {
        let mut parent: BTreeMap<&Node, &Node> = BTreeMap::new();
        let mut queue = VecDeque::from([start]);
        while let Some(node) = queue.pop_front() {
            for next in self.edges.get(node).into_iter().flat_map(BTreeMap::keys) {
                if next == start {
                    let mut path = vec![node.clone()];
                    let mut at = node;
                    while at != start {
                        at = parent[at];
                        path.push(at.clone());
                    }
                    path.reverse();
                    return Some(path);
                }
                if !parent.contains_key(next) {
                    parent.insert(next, node);
                    queue.push_back(next);
                }
            }
        }
        None
    }

    fn clause(&self, from: &Node, to: &Node) -> String {
        let (from_name, to_name) = (self.name(from), self.name(to));
        match &self.edges[from][to] {
            Why::Before => format!("{from_name} comes before {to_name}"),
            Why::PartOf => format!("{from_name} is part of {to_name}"),
            Why::BeforeLeaf { group } => {
                let group = self.name(&Node::Task(group.clone()));
                format!("{from_name} comes before {group}, and {to_name} is part of {group}")
            }
        }
    }
}

/// Checks the links of `item` (a new item, or one with added links) against the other live items
/// of its queue, `items` (an entry with `item`'s id is skipped). Refuses an entry naming the item
/// itself, a target in both lists, and a link that closes a cycle of "done before start" through
/// the item, naming the cycle. The graph's nodes are tasks and items; its edges run from each
/// `after` entry to the fix, from the fix to each `before` entry and every leaf under a `before`
/// task, from each task a task waits on to it, and from each leaf under a group to the group.
/// Every live item's links are in the graph; tasks that no longer exist and items that are not
/// live are left out.
///
/// On success it returns a note `"<name> had already started"` for each `before` task that has
/// started and whose link is not yet marked `started`, stamped with the link's `added.at`. Marking
/// the link `started` and keeping the note are the caller's business.
pub fn check_links(
    item: &Item,
    items: &[Item],
    facts: &dyn TaskFacts,
) -> Result<Vec<LinkNote>, String> {
    let fix = item_name(item);
    for link in item.before.iter().chain(&item.after) {
        if link.kind == LinkKind::Item && link.id == item.id {
            return Err(format!("{fix} cannot be linked to itself"));
        }
    }
    for link in &item.before {
        if item
            .after
            .iter()
            .any(|other| other.kind == link.kind && other.id == link.id)
        {
            let name = match link.kind {
                LinkKind::Task => task_name(facts, link),
                LinkKind::Item => items
                    .iter()
                    .find(|other| other.id == link.id)
                    .map(item_name)
                    .unwrap_or_else(|| link.name.clone()),
            };
            return Err(format!("{fix} cannot come both before and after {name}"));
        }
    }

    let mut live: Vec<&Item> = vec![item];
    live.extend(
        items
            .iter()
            .filter(|other| other.id != item.id && is_live(other)),
    );
    let live_ids: BTreeSet<&str> = live.iter().map(|live| live.id.as_str()).collect();

    let mut graph = Graph {
        facts,
        edges: BTreeMap::new(),
        names: BTreeMap::new(),
    };
    for fix_item in &live {
        graph
            .names
            .insert(Node::Item(fix_item.id.clone()), item_name(fix_item));
    }
    let mut tasks: VecDeque<Node> = VecDeque::new();
    for fix_item in &live {
        let fix_node = Node::Item(fix_item.id.clone());
        for link in &fix_item.after {
            match link.kind {
                LinkKind::Task if facts.exists(&link.id) => {
                    let node = graph.task_node(&link.id, Some(&link.name));
                    tasks.push_back(node.clone());
                    graph.add(node, fix_node.clone(), Why::Before);
                }
                LinkKind::Item if live_ids.contains(link.id.as_str()) => {
                    graph.add(Node::Item(link.id.clone()), fix_node.clone(), Why::Before);
                }
                _ => {}
            }
        }
        for link in &fix_item.before {
            match link.kind {
                LinkKind::Task if facts.exists(&link.id) => {
                    let node = graph.task_node(&link.id, Some(&link.name));
                    tasks.push_back(node.clone());
                    graph.add(fix_node.clone(), node, Why::Before);
                }
                LinkKind::Item if live_ids.contains(link.id.as_str()) => {
                    graph.add(fix_node.clone(), Node::Item(link.id.clone()), Why::Before);
                }
                _ => {}
            }
        }
        for link in &fix_item.before {
            if link.kind != LinkKind::Task || !facts.exists(&link.id) {
                continue;
            }
            for leaf in facts.leaves(&link.id) {
                if leaf != link.id && facts.exists(&leaf) {
                    let node = graph.task_node(&leaf, None);
                    tasks.push_back(node.clone());
                    graph.add(
                        fix_node.clone(),
                        node,
                        Why::BeforeLeaf {
                            group: link.id.clone(),
                        },
                    );
                }
            }
        }
    }

    // Each task in the graph brings in what it waits on and the leaves under it, as edges into
    // it, until no new task appears. A cycle through the item only needs those incoming edges.
    let mut seen: BTreeSet<Node> = BTreeSet::new();
    while let Some(node) = tasks.pop_front() {
        if !seen.insert(node.clone()) {
            continue;
        }
        let Node::Task(task) = &node else {
            continue;
        };
        for waited in facts.waits_on(task) {
            if waited != *task && facts.exists(&waited) {
                let from = graph.task_node(&waited, None);
                tasks.push_back(from.clone());
                graph.add(from, node.clone(), Why::Before);
            }
        }
        for leaf in facts.leaves(task) {
            if leaf != *task && facts.exists(&leaf) {
                let from = graph.task_node(&leaf, None);
                tasks.push_back(from.clone());
                graph.add(from, node.clone(), Why::PartOf);
            }
        }
    }

    let start = Node::Item(item.id.clone());
    if let Some(cycle) = graph.cycle_through(&start) {
        return Err(describe_cycle(&graph, &cycle));
    }

    Ok(item
        .before
        .iter()
        .filter(|link| {
            link.kind == LinkKind::Task
                && !link.started
                && facts.exists(&link.id)
                && facts.started(&link.id)
        })
        .map(|link| LinkNote {
            text: format!("{} had already started", task_name(facts, link)),
            at: link.added.at.clone(),
        })
        .collect())
}

/// The refusal for `cycle` (the item first, the edges running in order and back to it).
fn describe_cycle(graph: &Graph, cycle: &[Node]) -> String {
    let fix = &cycle[0];
    let fix_name = graph.name(fix);
    let first = &cycle[1 % cycle.len()];
    let last = &cycle[cycle.len() - 1];
    let mut clauses = Vec::new();
    let before_name = match &graph.edges[fix][first] {
        Why::BeforeLeaf { group } => {
            let group = graph.name(&Node::Task(group.clone()));
            clauses.push(format!("{} is part of {group}", graph.name(first)));
            group.to_string()
        }
        _ => graph.name(first).to_string(),
    };
    for pair in cycle[1..].windows(2) {
        clauses.push(graph.clause(&pair[0], &pair[1]));
    }
    let after_name = graph.name(last);
    let head = if cycle.len() == 2 && before_name == after_name {
        format!("{fix_name} and {after_name} each come before the other")
    } else {
        format!("{fix_name} must come after {after_name} and before {before_name}")
    };
    if clauses.is_empty() {
        head
    } else {
        format!("{head}, and {}", clauses.join(", and "))
    }
}

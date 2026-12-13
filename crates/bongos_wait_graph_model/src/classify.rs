//! The classifier: will arrive, needs you or cannot arrive for every item, with the chain that
//! decided it, the cycles and their breakers.
//!
//! First a least fixpoint of "will arrive": an item arrives when every `All` edge reaches an
//! arriving item or a will-arrive terminal (`Running`, `Timer`, `OtherProject`) and, when it has
//! `Any` edges, one of them does. Then a least fixpoint of "needs you" over the rest, where a
//! needs-you item or a `Person` terminal counts as well. Whatever is left cannot arrive.
//!
//! An item's deciding edges are those whose value is the item's own: its `All` edges of that
//! value, and its `Any` edges of that value when the best `Any` edge has it (`All` edges combine
//! worst-first, `Any` edges best-first). The chain follows deciding edges, shortest first, ties
//! by [`ItemRef`] order, then edge kind and text. Among the cannot-arrive items, Tarjan's strongly
//! connected components over the deciding edges are the cycles: a component of two or more, or
//! one with a self-edge. Because an `Any` edge is deciding only when no alternative will arrive or
//! needs you, a `slots` waiter with one holder that will release, or one at a gate, is never part
//! of a cycle.

use std::collections::{HashMap, VecDeque};
use std::mem;

use crate::text::breakers;
use crate::{
    Chain, ChainEnd, Classified, Cycle, EdgeKind, Facts, GraphSnapshot, ItemRef, Link,
    MAX_CHAIN_LINKS, Mode, Target, WaitArrival,
};

/// The value of an item or terminal, ordered best to worst.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Val {
    Will,
    Needs,
    Cannot,
}

/// Where an edge points, by item index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum To<'a> {
    Item(usize),
    End(&'a Target),
}

/// An edge of [`Graph`], by item index.
#[derive(Clone, Copy, Debug)]
pub(crate) struct IEdge<'a> {
    pub from: usize,
    pub to: To<'a>,
    pub kind: EdgeKind,
    pub mode: Mode,
    pub why: &'a str,
}

/// The facts indexed: items sorted by [`ItemRef`] (so an index order is the item order), edges
/// sorted and without duplicates, whatever order the facts came in.
pub(crate) struct Graph<'a> {
    pub items: Vec<&'a ItemRef>,
    pub labels: Vec<String>,
    pub edges: Vec<IEdge<'a>>,
    /// Edge ids leaving each item, in edge order.
    pub out: Vec<Vec<usize>>,
    /// Edge ids reaching each item.
    pub incoming: Vec<Vec<usize>>,
}

impl<'a> Graph<'a> {
    pub fn new(facts: &'a Facts) -> Self {
        let mut items: Vec<&ItemRef> = facts.items.iter().map(|(item, _)| item).collect();
        for edge in &facts.edges {
            items.push(&edge.from);
            if let Target::Item(to) = &edge.to {
                items.push(to);
            }
        }
        items.sort();
        items.dedup();
        // The smallest label wins when an item is named twice, so input order does not matter.
        let mut labels: Vec<Option<&str>> = vec![None; items.len()];
        for (item, label) in &facts.items {
            let at = index_of(&items, item);
            if labels[at].is_none_or(|old| label.as_str() < old) {
                labels[at] = Some(label);
            }
        }
        let labels = labels
            .into_iter()
            .zip(&items)
            .map(|(label, item)| match label {
                Some(label) if !label.is_empty() => label.to_string(),
                _ => item.key(),
            })
            .collect();
        let mut sorted: Vec<_> = facts.edges.iter().collect();
        sorted.sort_by(|a, b| {
            (&a.from, &a.to, a.kind, a.mode, &a.why).cmp(&(&b.from, &b.to, b.kind, b.mode, &b.why))
        });
        sorted.dedup();
        let edges: Vec<IEdge> = sorted
            .into_iter()
            .map(|edge| IEdge {
                from: index_of(&items, &edge.from),
                to: match &edge.to {
                    Target::Item(to) => To::Item(index_of(&items, to)),
                    other => To::End(other),
                },
                kind: edge.kind,
                mode: edge.mode,
                why: &edge.why,
            })
            .collect();
        let mut out = vec![Vec::new(); items.len()];
        let mut incoming = vec![Vec::new(); items.len()];
        for (id, edge) in edges.iter().enumerate() {
            out[edge.from].push(id);
            if let To::Item(to) = edge.to {
                incoming[to].push(id);
            }
        }
        Graph {
            items,
            labels,
            edges,
            out,
            incoming,
        }
    }

    pub fn index(&self, item: &ItemRef) -> Option<usize> {
        self.items.binary_search(&item).ok()
    }

    pub fn link(&self, item: usize, edge: Option<usize>) -> Link {
        let (kind, why) = edge.map_or((EdgeKind::Dependency, ""), |id| {
            (self.edges[id].kind, self.edges[id].why)
        });
        Link {
            item: self.items[item].clone(),
            kind,
            why: why.to_string(),
            label: self.labels[item].clone(),
        }
    }
}

fn index_of(items: &[&ItemRef], item: &ItemRef) -> usize {
    items
        .binary_search(&item)
        .expect("every item of the facts is indexed")
}

fn terminal_val(target: &Target) -> Val {
    match target {
        Target::Running { .. } | Target::Timer { .. } | Target::OtherProject { .. } => Val::Will,
        Target::Person { .. } => Val::Needs,
        Target::Never { .. } | Target::Item(_) => Val::Cannot,
    }
}

/// Sets `assign` on every unvalued item that the least fixpoint of `good` reaches.
fn fixpoint(graph: &Graph, vals: &mut [Option<Val>], good: fn(Val) -> bool, assign: Val) {
    let count = graph.items.len();
    let mut pending = vec![0usize; count];
    let mut has_any = vec![false; count];
    let mut any_good = vec![false; count];
    for item in 0..count {
        if vals[item].is_some() {
            continue;
        }
        for &id in &graph.out[item] {
            let edge = &graph.edges[id];
            let ok = match edge.to {
                To::End(target) => good(terminal_val(target)),
                To::Item(to) => vals[to].is_some_and(good),
            };
            match edge.mode {
                Mode::All if !ok => pending[item] += 1,
                Mode::All => {}
                Mode::Any => {
                    has_any[item] = true;
                    any_good[item] |= ok;
                }
            }
        }
    }
    let ready = |item: usize, pending: &[usize], any_good: &[bool]| {
        pending[item] == 0 && (!has_any[item] || any_good[item])
    };
    let mut queue: VecDeque<usize> = (0..count)
        .filter(|&item| vals[item].is_none() && ready(item, &pending, &any_good))
        .collect();
    for &item in &queue {
        vals[item] = Some(assign);
    }
    while let Some(done) = queue.pop_front() {
        for &id in &graph.incoming[done] {
            let edge = &graph.edges[id];
            let item = edge.from;
            if vals[item].is_some() {
                continue;
            }
            match edge.mode {
                Mode::All => pending[item] -= 1,
                Mode::Any => any_good[item] = true,
            }
            if ready(item, &pending, &any_good) {
                vals[item] = Some(assign);
                queue.push_back(item);
            }
        }
    }
}

/// Where a chain stops, by index.
#[derive(Clone, Copy, Debug)]
enum EndAt {
    /// `last`'s edge `edge` reaches a terminal.
    Terminal { last: usize, edge: usize },
    /// The chain enters the cycle of `member` and goes around it back to `member`.
    Cycle { member: usize },
    /// The chain's last item waits on nothing recorded.
    Nothing,
}

/// Classify every item of `facts` (the named items, every edge's source and every item an edge
/// points at). `previous` carries `since` forward for every item whose kind of arrival (will
/// arrive, needs you, cannot arrive) is unchanged; any other item's `since` is `now`.
pub fn classify(facts: &Facts, now: i64, previous: Option<&GraphSnapshot>) -> GraphSnapshot {
    let graph = Graph::new(facts);
    let count = graph.items.len();
    let mut vals: Vec<Option<Val>> = vec![None; count];
    fixpoint(&graph, &mut vals, |val| val == Val::Will, Val::Will);
    fixpoint(&graph, &mut vals, |val| val != Val::Cannot, Val::Needs);
    let vals: Vec<Val> = vals
        .into_iter()
        .map(|val| val.unwrap_or(Val::Cannot))
        .collect();
    let val_of = |to: To| match to {
        To::Item(item) => vals[item],
        To::End(target) => terminal_val(target),
    };

    // The deciding edges of every item.
    let deciding: Vec<Vec<usize>> = (0..count)
        .map(|item| {
            let best_any = graph.out[item]
                .iter()
                .filter(|&&id| graph.edges[id].mode == Mode::Any)
                .map(|&id| val_of(graph.edges[id].to))
                .min();
            graph.out[item]
                .iter()
                .copied()
                .filter(|&id| {
                    let edge = &graph.edges[id];
                    val_of(edge.to) == vals[item]
                        && (edge.mode == Mode::All || best_any == Some(vals[item]))
                })
                .collect()
        })
        .collect();
    // Successors by deciding item edges, one edge per target (the smallest kind and text).
    let successors: Vec<Vec<(usize, usize)>> = deciding
        .iter()
        .map(|ids| {
            let mut next: Vec<(usize, EdgeKind, &str, usize)> = ids
                .iter()
                .filter_map(|&id| match graph.edges[id].to {
                    To::Item(to) => Some((to, graph.edges[id].kind, graph.edges[id].why, id)),
                    To::End(_) => None,
                })
                .collect();
            next.sort();
            next.dedup_by_key(|entry| entry.0);
            next.into_iter().map(|(to, _, _, id)| (to, id)).collect()
        })
        .collect();

    // Cycles among the cannot-arrive items.
    let components = tarjan(count, |item| {
        if vals[item] == Val::Cannot {
            successors[item].as_slice()
        } else {
            &[]
        }
    });
    let mut member_of: Vec<Option<usize>> = vec![None; count];
    let mut cycle_members: Vec<Vec<usize>> = Vec::new();
    for component in components {
        let first = component[0];
        let cyclic = vals[first] == Val::Cannot
            && (component.len() > 1 || successors[first].iter().any(|&(to, _)| to == first));
        if cyclic {
            for &item in &component {
                member_of[item] = Some(cycle_members.len());
            }
            cycle_members.push(component);
        }
    }
    // Each component's one shortest way around, from its smallest member back to it, as (item,
    // edge) steps: one search per component, so a dense component stays near linear. A member on
    // that way goes around it from itself (capped, with the length); any other member's chain
    // enters it inside the component, like an item outside that waits into the cycle.
    let ways: Vec<Vec<(usize, usize)>> = cycle_members
        .iter()
        .enumerate()
        .map(|(cycle, members)| {
            shortest_cycle(members[0], &successors, |item| {
                member_of[item] == Some(cycle)
            })
        })
        .collect();
    let mut around: Vec<Option<(Vec<(usize, usize)>, usize)>> = vec![None; count];
    for way in &ways {
        for (at, &(member, _)) in way.iter().enumerate() {
            let steps = way[at..]
                .iter()
                .chain(&way[..at])
                .take(MAX_CHAIN_LINKS)
                .copied()
                .collect();
            around[member] = Some((steps, way.len()));
        }
    }
    // A member off its component's way may only step to another member of the component.
    let stays_in =
        |item: usize, to: usize| member_of[item].is_none_or(|c| member_of[to] == Some(c));

    // Links from each item to its chain end along deciding edges, by reverse breadth-first search
    // from the ends: a terminal or an item with nothing recorded is one link, a member on its
    // component's way the length of the way. The ends are taken in order of their links, merged
    // with the search's queue, so every item is reached first by its fewest links.
    let mut dist: Vec<Option<usize>> = vec![None; count];
    let mut ends: Vec<(usize, usize)> = Vec::new();
    for item in 0..count {
        let to_terminal = deciding[item]
            .iter()
            .any(|&id| matches!(graph.edges[id].to, To::End(_)));
        let links = match &around[item] {
            Some((_, len)) => Some(*len),
            None if member_of[item].is_some() => None,
            None if graph.out[item].is_empty() || to_terminal => Some(1),
            None => None,
        };
        if let Some(links) = links {
            dist[item] = Some(links);
            ends.push((links, item));
        }
    }
    ends.sort_unstable();
    let mut predecessors: Vec<Vec<usize>> = vec![Vec::new(); count];
    for (item, next) in successors.iter().enumerate() {
        for &(to, _) in next {
            predecessors[to].push(item);
        }
    }
    let mut ends = ends.into_iter().map(|(_, item)| item).peekable();
    let mut order: VecDeque<usize> = VecDeque::new();
    let mut visited = Vec::with_capacity(count);
    loop {
        let from_ends = match (ends.peek(), order.front()) {
            (Some(&end), Some(&queued)) => dist[end] <= dist[queued],
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => break,
        };
        let item = if from_ends {
            ends.next()
        } else {
            order.pop_front()
        }
        .expect("the chosen side is not empty");
        visited.push(item);
        let reached = dist[item].unwrap_or(0) + 1;
        for &before in &predecessors[item] {
            if dist[before].is_none() && stays_in(before, item) {
                dist[before] = Some(reached);
                order.push_back(before);
            }
        }
    }

    // Each item's next step and where its chain ends, nearest ends first.
    let mut step: Vec<Option<usize>> = vec![None; count];
    let mut end_at: Vec<Option<EndAt>> = vec![None; count];
    let mut total: Vec<usize> = vec![0; count];
    for &item in &visited {
        if let Some((_, len)) = &around[item] {
            end_at[item] = Some(EndAt::Cycle { member: item });
            total[item] = *len;
            continue;
        }
        if graph.out[item].is_empty() {
            end_at[item] = Some(EndAt::Nothing);
            total[item] = 1;
            continue;
        }
        let best = deciding[item]
            .iter()
            .copied()
            .filter_map(|id| {
                let edge = &graph.edges[id];
                // The links past this one: none after a terminal, the next item's after an item.
                let (cost, rank) = match edge.to {
                    To::End(_) if member_of[item].is_some() => return None,
                    To::End(target) => (0, (0, 0, Some(target))),
                    To::Item(to) if !stays_in(item, to) => return None,
                    To::Item(to) => (dist[to]?, (1, to, None)),
                };
                Some(((cost, rank, edge.kind, edge.why), id))
            })
            .min()
            .map(|(_, id)| id);
        let Some(id) = best else { continue };
        step[item] = Some(id);
        match graph.edges[id].to {
            To::End(_) => {
                end_at[item] = Some(EndAt::Terminal {
                    last: item,
                    edge: id,
                });
                total[item] = 1;
            }
            To::Item(to) => {
                end_at[item] = end_at[to];
                total[item] = total[to] + 1;
            }
        }
    }

    let mut items = Vec::with_capacity(count);
    for item in 0..count {
        let (chain, arrival) = match end_at[item] {
            Some(end) => {
                let chain = chain_of(&graph, item, end, total[item], &step, &around);
                (chain, arrival_of(&graph, end))
            }
            // Unreachable for consistent values; say nothing rather than something wrong.
            None => (
                Chain {
                    links: Vec::new(),
                    end: ChainEnd::Nothing,
                    more: 0,
                },
                WaitArrival::WillArrive {
                    next: "nothing recorded".to_string(),
                },
            ),
        };
        let since = previous
            .and_then(|snapshot| snapshot.get(graph.items[item]))
            .filter(|before| mem::discriminant(&before.arrival) == mem::discriminant(&arrival))
            .map_or(now, |before| before.since);
        items.push((
            graph.items[item].clone(),
            Classified {
                arrival,
                chain,
                since,
            },
        ));
    }

    let mut cycles: Vec<Cycle> = cycle_members
        .iter()
        .zip(&ways)
        .map(|(members, way)| {
            let mut keys: Vec<String> = members.iter().map(|&m| graph.items[m].key()).collect();
            keys.sort();
            let mut links: Vec<Link> = way
                .iter()
                .map(|&(item, id)| graph.link(item, Some(id)))
                .collect();
            // A run is blocked when it is on this cycle or waits for a person or for never.
            let blocked = |run: usize| {
                members.contains(&run)
                    || graph.out[run].iter().any(|&id| {
                        matches!(
                            graph.edges[id].to,
                            To::End(Target::Person { .. } | Target::Never { .. })
                        )
                    })
            };
            // The halted or blocked job run an owner link's unit holds, by label.
            let holder = |link: &Link| {
                let unit = graph.index(&link.item)?;
                graph.out[unit].iter().find_map(|&id| {
                    let edge = &graph.edges[id];
                    match edge.to {
                        To::Item(run)
                            if edge.kind == EdgeKind::Owner
                                && matches!(graph.items[run], ItemRef::Run(_))
                                && blocked(run) =>
                        {
                            Some(graph.labels[run].clone())
                        }
                        _ => None,
                    }
                })
            };
            let breakers = breakers(
                &links,
                |item| {
                    graph
                        .index(item)
                        .map_or_else(|| item.key(), |at| graph.labels[at].clone())
                },
                holder,
            );
            let more = links.len().saturating_sub(MAX_CHAIN_LINKS);
            links.truncate(MAX_CHAIN_LINKS);
            Cycle {
                key: keys.join(">"),
                links,
                more,
                breakers,
            }
        })
        .collect();
    cycles.sort_by(|a, b| a.key.cmp(&b.key));

    GraphSnapshot {
        at: now,
        items,
        cycles,
        owner_edges: crate::owner_edges::owner_edges(&graph),
        ..GraphSnapshot::default()
    }
}

fn arrival_of(graph: &Graph, end: EndAt) -> WaitArrival {
    match end {
        EndAt::Nothing => WaitArrival::WillArrive {
            next: "nothing recorded".to_string(),
        },
        EndAt::Cycle { member } => WaitArrival::CannotArrive {
            reason: format!("waits in a cycle back to {}", graph.labels[member]),
        },
        EndAt::Terminal { last, edge } => match graph.edges[edge].to {
            To::End(Target::Running { what }) => WaitArrival::WillArrive { next: what.clone() },
            To::End(Target::Timer { at }) => WaitArrival::WillArrive {
                next: format!("a timer at {at}"),
            },
            To::End(Target::OtherProject { name }) => WaitArrival::WillArrive {
                next: format!("waits on another project `{name}`"),
            },
            To::End(Target::Person { what }) => WaitArrival::NeedsYou {
                who: graph.labels[last].clone(),
                what: what.clone(),
            },
            To::End(Target::Never { reason }) => WaitArrival::CannotArrive {
                reason: reason.clone(),
            },
            To::End(Target::Item(_)) | To::Item(_) => WaitArrival::CannotArrive {
                reason: "an edge to an item ended a chain".to_string(),
            },
        },
    }
}

fn chain_end(graph: &Graph, end: EndAt) -> ChainEnd {
    match end {
        EndAt::Nothing => ChainEnd::Nothing,
        EndAt::Cycle { member } => ChainEnd::Cycle {
            back_to: graph.items[member].clone(),
        },
        EndAt::Terminal { edge, .. } => match graph.edges[edge].to {
            To::End(Target::Running { .. }) => ChainEnd::Running,
            To::End(Target::Timer { .. }) => ChainEnd::Timer,
            To::End(Target::Person { .. }) => ChainEnd::Person,
            To::End(Target::OtherProject { .. }) => ChainEnd::OtherProject,
            To::End(Target::Never { .. } | Target::Item(_)) | To::Item(_) => ChainEnd::Never,
        },
    }
}

/// The chain of `item`, at most [`MAX_CHAIN_LINKS`] links of its `total`.
fn chain_of(
    graph: &Graph,
    item: usize,
    end: EndAt,
    total: usize,
    step: &[Option<usize>],
    around: &[Option<(Vec<(usize, usize)>, usize)>],
) -> Chain {
    let mut links = Vec::new();
    let mut at = item;
    while links.len() < MAX_CHAIN_LINKS {
        if let Some((steps, _)) = &around[at] {
            for &(member, id) in steps.iter().take(MAX_CHAIN_LINKS - links.len()) {
                links.push(graph.link(member, Some(id)));
            }
            break;
        }
        match step[at] {
            None => {
                links.push(graph.link(at, None));
                break;
            }
            Some(id) => {
                links.push(graph.link(at, Some(id)));
                match graph.edges[id].to {
                    To::Item(to) => at = to,
                    To::End(_) => break,
                }
            }
        }
    }
    Chain {
        more: total.saturating_sub(links.len()),
        links,
        end: chain_end(graph, end),
    }
}

/// The steps of a shortest cycle from `start` back to it inside `inside`, as (item, edge) pairs,
/// in order. Successors are tried in item order, so ties go to the smaller items.
fn shortest_cycle(
    start: usize,
    successors: &[Vec<(usize, usize)>],
    inside: impl Fn(usize) -> bool,
) -> Vec<(usize, usize)> {
    let mut parent: HashMap<usize, (usize, usize)> = HashMap::new();
    let mut queue = VecDeque::from([start]);
    let mut closing = None;
    'search: while let Some(item) = queue.pop_front() {
        for &(to, id) in &successors[item] {
            if to == start {
                closing = Some((item, id));
                break 'search;
            }
            if inside(to) && !parent.contains_key(&to) {
                parent.insert(to, (item, id));
                queue.push_back(to);
            }
        }
    }
    let mut steps = Vec::new();
    if let Some((mut item, id)) = closing {
        steps.push((item, id));
        while item != start {
            let (before, id) = parent[&item];
            steps.push((before, id));
            item = before;
        }
    }
    steps.reverse();
    steps
}

/// Tarjan's strongly connected components without recursion, so a long line of waits cannot
/// overflow the stack. Components come out in reverse topological order; each lists its members
/// in index order.
fn tarjan<'s>(count: usize, successors: impl Fn(usize) -> &'s [(usize, usize)]) -> Vec<Vec<usize>> {
    const UNSEEN: usize = usize::MAX;
    let mut index = vec![UNSEEN; count];
    let mut low = vec![0; count];
    let mut on_stack = vec![false; count];
    let mut stack = Vec::new();
    let mut components = Vec::new();
    let mut next = 0;
    for root in 0..count {
        if index[root] != UNSEEN {
            continue;
        }
        let mut calls = vec![(root, 0usize)];
        index[root] = next;
        low[root] = next;
        next += 1;
        stack.push(root);
        on_stack[root] = true;
        while let Some(top) = calls.last_mut() {
            let item = top.0;
            let next_edges = successors(item);
            if top.1 < next_edges.len() {
                let (to, _) = next_edges[top.1];
                top.1 += 1;
                if index[to] == UNSEEN {
                    index[to] = next;
                    low[to] = next;
                    next += 1;
                    stack.push(to);
                    on_stack[to] = true;
                    calls.push((to, 0));
                } else if on_stack[to] {
                    low[item] = low[item].min(index[to]);
                }
                continue;
            }
            calls.pop();
            if low[item] == index[item] {
                let mut component = Vec::new();
                while let Some(member) = stack.pop() {
                    on_stack[member] = false;
                    component.push(member);
                    if member == item {
                        break;
                    }
                }
                component.sort_unstable();
                components.push(component);
            }
            if let Some(&(parent, _)) = calls.last() {
                low[parent] = low[parent].min(low[item]);
            }
        }
    }
    components
}

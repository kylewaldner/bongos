//! The wait graph: the facts about what waits on what, and the classified snapshot of it.
//! Pure: no clock and no I/O; every time is an argument.

use std::collections::BTreeSet;

pub use bongos_pools_model::OwnerEdge;
use bongos_pools_model::{HolderPath, HostRef, RequestId};
use serde::{Deserialize, Serialize};

/// The schema tag of a [`GraphSnapshot`].
pub const SCHEMA: &str = "wait-graph 1";

/// One thing that can wait or be waited on.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ItemRef {
    Task(String),
    Run(String),
    Lane(String),
    PoolPath { project: String, path: HolderPath },
    PoolRequest { host: HostRef, id: RequestId },
    QueueItem { queue: String, item: String },
}

/// What an edge points at.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Target {
    Item(ItemRef),
    Person { what: String },
    Running { what: String },
    Timer { at: i64 },
    Never { reason: String },
    OtherProject { name: String },
}

/// Why an edge exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum EdgeKind {
    Pool,
    Holder,
    Dependency,
    Area,
    Owner,
    Gate,
    Question,
    Stop,
    Prerequisite,
    Claim,
    Pin,
    Capacity,
    Environment,
}

/// Whether one target or all of an item's targets of a kind must arrive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Mode {
    All,
    Any,
}

/// `from` waits on `to`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edge {
    pub from: ItemRef,
    pub to: Target,
    pub kind: EdgeKind,
    pub mode: Mode,
    pub why: String,
}

/// Everything the classifier reads: the named items and the edges between them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Facts {
    pub items: Vec<(ItemRef, String)>,
    pub edges: Vec<Edge>,
}

/// Whether, and from whom, what an item waits for will arrive.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WaitArrival {
    WillArrive { next: String },
    NeedsYou { who: String, what: String },
    CannotArrive { reason: String },
}

/// One step of a chain.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    pub item: ItemRef,
    pub kind: EdgeKind,
    pub why: String,
}

/// Where a chain of waits stops.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChainEnd {
    Running,
    Timer,
    Person,
    Cycle { back_to: ItemRef },
    Never,
    OtherProject,
}

/// The chain of waits from an item to where it ends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chain {
    pub links: Vec<Link>,
    pub end: ChainEnd,
}

/// One item's verdict.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Classified {
    pub arrival: WaitArrival,
    pub chain: Chain,
    /// Since when the arrival has been this one (ms).
    pub since: i64,
}

/// A cycle of waits and the ways to break it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Cycle {
    pub key: String,
    pub links: Vec<Link>,
    pub breakers: Vec<String>,
}

impl Default for Link {
    fn default() -> Self {
        Link {
            item: ItemRef::Task(String::new()),
            kind: EdgeKind::Dependency,
            why: String::new(),
        }
    }
}

/// The classified graph at one moment. JSON cannot key a map by an enum, so `items` is a list
/// kept sorted by [`ItemRef`]; read it through [`GraphSnapshot::get`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GraphSnapshot {
    pub schema: String,
    pub at: i64,
    pub items: Vec<(ItemRef, Classified)>,
    pub cycles: Vec<Cycle>,
    pub owner_edges: Vec<OwnerEdge>,
    pub partial: Vec<String>,
}

impl Default for GraphSnapshot {
    fn default() -> Self {
        GraphSnapshot {
            schema: SCHEMA.to_string(),
            at: 0,
            items: Vec::new(),
            cycles: Vec::new(),
            owner_edges: Vec::new(),
            partial: Vec::new(),
        }
    }
}

impl GraphSnapshot {
    /// The verdict on `item`, if it is in the snapshot.
    pub fn get(&self, item: &ItemRef) -> Option<&Classified> {
        self.items
            .binary_search_by(|(key, _)| key.cmp(item))
            .ok()
            .map(|at| &self.items[at].1)
    }
}

/// Classify every item of `facts`; `previous` lets an unchanged verdict keep its `since`.
/// For now every item will arrive.
pub fn classify(facts: &Facts, now: i64, previous: Option<&GraphSnapshot>) -> GraphSnapshot {
    let mut named: BTreeSet<&ItemRef> = facts.items.iter().map(|(item, _)| item).collect();
    named.extend(facts.edges.iter().map(|edge| &edge.from));
    let items = named
        .into_iter()
        .map(|item| {
            let arrival = WaitArrival::WillArrive {
                next: "nothing recorded".to_string(),
            };
            let since = previous
                .and_then(|snapshot| snapshot.get(item))
                .filter(|before| before.arrival == arrival)
                .map_or(now, |before| before.since);
            let chain = Chain {
                links: Vec::new(),
                end: ChainEnd::Running,
            };
            (
                item.clone(),
                Classified {
                    arrival,
                    chain,
                    since,
                },
            )
        })
        .collect();
    GraphSnapshot {
        at: now,
        items,
        ..GraphSnapshot::default()
    }
}

#[cfg(test)]
mod tests;

//! The wait graph: the facts about what waits on what, and the classified snapshot of it.
//! Pure: no clock and no I/O; every time is an argument.

mod classify;
mod owner_edges;
mod text;

pub use bongos_pools_model::OwnerEdge;
use bongos_pools_model::{HolderPath, HostRef, Level, RequestId};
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

impl ItemRef {
    /// A stable text id for the item (`task:<id>`, `run:<id>`, `pool:<project>/<owner>/<level>`,
    /// ...): the default label and the parts of a [`Cycle::key`].
    pub fn key(&self) -> String {
        match self {
            ItemRef::Task(id) => format!("task:{id}"),
            ItemRef::Run(id) => format!("run:{id}"),
            ItemRef::Lane(id) => format!("lane:{id}"),
            ItemRef::PoolPath { project, path } => {
                let level = match &path.level {
                    Level::Job => "job".to_string(),
                    Level::Run => "run".to_string(),
                    Level::Step { key } => format!("step:{key}"),
                    Level::Part { key, part } => format!("part:{key}:{part}"),
                    Level::Hook { point } => format!("hook:{point}"),
                };
                format!("pool:{project}/{}/{level}", path.owner.0)
            }
            ItemRef::PoolRequest { host, id } => {
                format!("request:{}.{}/{}", host.pid, host.start, id.0)
            }
            ItemRef::QueueItem { queue, item } => format!("queue:{queue}/{item}"),
        }
    }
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

/// One step of a chain: `item` waits through an edge of `kind` (with `why`) for the next link's
/// item, or for the chain's end after the last link. The last link of a chain that ends at
/// [`ChainEnd::Nothing`] is the item with nothing recorded; its `kind` and `why` say nothing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    pub item: ItemRef,
    pub kind: EdgeKind,
    pub why: String,
    /// The item's label from [`Facts::items`] (its [`ItemRef::key`] when it has none).
    #[serde(default)]
    pub label: String,
}

/// Where a chain of waits stops.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChainEnd {
    Running,
    Timer,
    Person,
    Cycle {
        back_to: ItemRef,
    },
    Never,
    OtherProject,
    /// An item that waits on nothing recorded: will arrive, since a wrong "cannot arrive" is
    /// worse than none.
    Nothing,
}

/// The chain of waits from an item to where it ends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chain {
    pub links: Vec<Link>,
    pub end: ChainEnd,
    /// How many links past the last shown one the chain goes on before its end; a chain keeps
    /// at most [`MAX_CHAIN_LINKS`] links so a long line of waits stays linear in size.
    #[serde(default)]
    pub more: usize,
}

/// The most links a [`Chain`] keeps.
pub const MAX_CHAIN_LINKS: usize = 32;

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
    /// The sorted [`ItemRef::key`]s of every item of the cycle's component, joined by `>`, so a
    /// rebuild of the same cycle has the same key.
    pub key: String,
    /// A shortest way around the cycle from its smallest item back to it, at most
    /// [`MAX_CHAIN_LINKS`] links of it.
    pub links: Vec<Link>,
    /// How many links past the last shown one the way around goes on, as [`Chain::more`].
    pub more: usize,
    /// The ways to break the cycle (from every link, shown or not), raised and never run.
    pub breakers: Vec<String>,
}

impl Default for Link {
    fn default() -> Self {
        Link {
            item: ItemRef::Task(String::new()),
            kind: EdgeKind::Dependency,
            why: String::new(),
            label: String::new(),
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

pub use classify::classify;

#[cfg(test)]
mod classify_tests;
#[cfg(test)]
mod tests;

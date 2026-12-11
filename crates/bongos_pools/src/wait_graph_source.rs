//! The wait graph's source of pool facts: who waits for which hold, who holds what and what that
//! holder is itself waiting on, and which run keeps each claimed queue item. Everything is behind
//! `wait_graph.enabled`: with it off nothing is registered, collected or poked.
//!
//! [`facts_of`] is pure (plain tables and claims in, [`Facts`] out); [`PoolsSource`] is the gpui
//! glue over the brokers' tables and the queue claims.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::{Arc, RwLock};

use anyhow::Result;
use bongos_pools_model::{Blockers, Hold, OwnerEdge, PoolTable, blocking_holds};
use bongos_wait_graph::{EdgeSource, WaitGraph, WaitGraphSettings};
use bongos_wait_graph_model::{Edge, EdgeKind, Facts, ItemRef, Mode, Target};
use gpui::{App, Task};
use settings::{Settings as _, SettingsStore};

use crate::queues::ClaimedItem;

/// The item a hold is, by its holder's path.
fn path_ref(hold: &Hold) -> ItemRef {
    ItemRef::PoolPath {
        project: hold.holder.project.clone(),
        path: hold.holder.path.clone(),
    }
}

/// Where a holder's path leads, by its owner key: a `check/..` owner is a running check, a
/// `tree/<lane>` owner a lane, a holder of another project ends there, any other owner is the
/// run that holds.
fn holder_target(project: &str, hold: &Hold) -> (Target, String) {
    let owner = hold.holder.path.owner.0.as_str();
    if hold.holder.project != project {
        let name = hold.holder.project.clone();
        let why = format!("held by a holder of project {name}");
        return (Target::OtherProject { name }, why);
    }
    if owner.starts_with("check/") {
        let what = hold.holder.label.0.clone();
        return (Target::Running { what }, format!("held by {owner}"));
    }
    if let Some(lane) = owner.strip_prefix("tree/") {
        return (
            Target::Item(ItemRef::Lane(lane.to_string())),
            format!("held by lane {lane}"),
        );
    }
    (
        Target::Item(ItemRef::Run(owner.to_string())),
        format!("held by run {owner}"),
    )
}

fn push_edge(edges: &mut Vec<Edge>, edge: Edge) {
    if !edges.contains(&edge) {
        edges.push(edge);
    }
}

/// The facts of `project` from its pool `tables` (the project's and the machine's) and its
/// claimed queue items.
pub fn facts_of(project: &str, tables: &[&PoolTable], claims: &[ClaimedItem]) -> Facts {
    let mut labels: BTreeMap<ItemRef, String> = BTreeMap::new();
    let mut edges: Vec<Edge> = Vec::new();
    for table in tables {
        for (name, pool) in &table.pools {
            for hold in &pool.holds {
                let from = path_ref(hold);
                labels
                    .entry(from.clone())
                    .or_insert_with(|| hold.holder.label.0.clone());
                let (to, why) = holder_target(project, hold);
                push_edge(
                    &mut edges,
                    Edge {
                        from,
                        to,
                        kind: EdgeKind::Holder,
                        mode: Mode::All,
                        why,
                    },
                );
            }
            for waiter in pool
                .waiters
                .iter()
                .filter(|waiter| waiter.holder.project == project)
            {
                let from = ItemRef::PoolRequest {
                    host: waiter.holder.host,
                    id: waiter.request,
                };
                labels
                    .entry(from.clone())
                    .or_insert_with(|| waiter.holder.label.0.clone());
                let (holds, mode) = match blocking_holds(pool, &waiter.need, &waiter.holder) {
                    Blockers::All(holds) => (holds, Mode::All),
                    Blockers::Enough { holds, .. } => (holds, Mode::Any),
                };
                for hold in holds {
                    push_edge(
                        &mut edges,
                        Edge {
                            from: from.clone(),
                            to: Target::Item(path_ref(hold)),
                            kind: EdgeKind::Pool,
                            mode,
                            why: format!("waits for `{name}`, held by {}", hold.holder.label.0),
                        },
                    );
                }
                for older in pool
                    .waiters
                    .iter()
                    .filter(|other| other.ticket < waiter.ticket && other.request != waiter.request)
                {
                    let to = ItemRef::PoolRequest {
                        host: older.holder.host,
                        id: older.request,
                    };
                    labels
                        .entry(to.clone())
                        .or_insert_with(|| older.holder.label.0.clone());
                    push_edge(
                        &mut edges,
                        Edge {
                            from: from.clone(),
                            to: Target::Item(to),
                            kind: EdgeKind::Pool,
                            mode: Mode::All,
                            why: format!("queued behind {} in `{name}`", older.holder.label.0),
                        },
                    );
                }
            }
        }
    }
    for claim in claims {
        let from = ItemRef::QueueItem {
            queue: claim.queue.clone(),
            item: claim.item.clone(),
        };
        let label = if claim.text.is_empty() {
            format!("queue {} item {}", claim.queue, claim.item)
        } else {
            claim.text.clone()
        };
        labels.entry(from.clone()).or_insert(label);
        push_edge(
            &mut edges,
            Edge {
                from,
                to: Target::Item(ItemRef::Run(claim.run.clone())),
                kind: EdgeKind::Claim,
                mode: Mode::All,
                why: format!("kept by run {}", claim.run),
            },
        );
    }
    Facts {
        items: labels.into_iter().collect(),
        edges,
    }
}

/// Whether `wait_graph.enabled` is on.
fn enabled(cx: &App) -> bool {
    cx.has_global::<SettingsStore>() && WaitGraphSettings::get_global(cx).enabled
}

/// The wait graph's source of pool facts, over this process's brokers.
pub struct PoolsSource;

impl EdgeSource for PoolsSource {
    fn name(&self) -> String {
        "pools".to_string()
    }

    fn collect(&self, project: &str, cx: &mut App) -> Task<Result<Facts>> {
        if !enabled(cx) {
            return Task::ready(Ok(Facts::default()));
        }
        let tables = crate::pools_for_checks(cx)
            .and_then(|brokers| brokers.broker(project))
            .map(|broker| broker.tables());
        let claims = crate::queue_claims(cx)
            .map(|claims| claims.claimed_items(project))
            .unwrap_or_default();
        let facts = match &tables {
            Some((project_table, machine_table)) => {
                facts_of(project, &[project_table, machine_table], &claims)
            }
            None => facts_of(project, &[], &claims),
        };
        Task::ready(Ok(facts))
    }
}

/// What this module remembers of the app: whether the source is registered and the brokers whose
/// events poke the graph are watched.
#[derive(Default)]
struct Registered {
    source: bool,
}

impl gpui::Global for Registered {}

/// Makes the broker's deadlock check count the owner edges in `cell` (the wait graph's latest
/// snapshot; empty with the wait graph off). A poisoned lock still yields its edges.
pub fn wire_owner_edges(broker: &crate::broker::PoolBroker, cell: Arc<RwLock<Vec<OwnerEdge>>>) {
    broker.set_extra_edges(Arc::new(move || {
        cell.read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }));
}

/// Registers the pool source once `pools.enabled` registered the pools, the setting is on and the
/// wait graph is installed. Each broker's events poke the graph about its project.
pub(crate) fn sync(cx: &mut App) {
    if cx.default_global::<Registered>().source
        || !enabled(cx)
        || !crate::is_registered(cx)
        || cx.try_global::<WaitGraph>().is_none()
    {
        return;
    }
    let Some(brokers) = crate::pools_for_checks(cx) else {
        return;
    };
    cx.default_global::<Registered>().source = true;
    WaitGraph::register_source(Rc::new(PoolsSource), cx);
    let async_cx = cx.to_async();
    let edges = WaitGraph::owner_edges_cell(cx);
    brokers.on_insert(move |broker| {
        if let Some(cell) = &edges {
            wire_owner_edges(broker, cell.clone());
        }
        let project = broker.project().id.clone();
        let async_cx = async_cx.clone();
        broker.subscribe(move |_event| {
            // Never inside the broker's own call: on the next foreground turn.
            let project = project.clone();
            let update_cx = async_cx.clone();
            async_cx
                .foreground_executor()
                .spawn(async move {
                    update_cx.update(|cx| {
                        if enabled(cx) {
                            WaitGraph::poke(&project, cx);
                        }
                    });
                })
                .detach();
        });
    });
}

/// Registers the source now and again whenever a setting changes.
pub(crate) fn register(cx: &mut App) {
    sync(cx);
    cx.observe_global::<SettingsStore>(sync).detach();
}

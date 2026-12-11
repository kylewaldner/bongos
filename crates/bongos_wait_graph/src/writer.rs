//! The writer: collects facts from every registered [`EdgeSource`] when a project is poked,
//! classifies them and publishes one [`GraphSnapshot`] per project for readers.
//!
//! A poke marks the project dirty and schedules one rebuild on the next foreground turn; pokes
//! while a rebuild is scheduled or running are coalesced into exactly one more rebuild after it.
//! Nothing rebuilds on a timer. With `wait_graph.enabled` off, or no source registered, nothing is
//! collected, every reader returns `None` and the owner-edge cell is empty.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use bongos_wait_graph_model::{Facts, GraphSnapshot, ItemRef, OwnerEdge, WaitArrival, classify};
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, Global, Subscription, Task, WeakEntity,
};
use settings::{Settings as _, SettingsStore};

use crate::WaitGraphSettings;

/// The current time in milliseconds since the Unix epoch. Injected so tests never read the wall
/// clock.
pub type Clock = Arc<dyn Fn() -> i64>;

/// The real clock.
pub fn system_clock() -> Clock {
    Arc::new(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as i64)
    })
}

/// One producer of facts about a project's waits.
pub trait EdgeSource {
    /// The source's name, as a partial snapshot lists it.
    fn name(&self) -> String;
    /// The facts this source knows about `project` now.
    fn collect(&self, project: &str, cx: &mut App) -> Task<Result<Facts>>;
}

/// The wait graph of every project: a gpui global.
pub struct WaitGraph {
    state: Entity<State>,
    owner_edges: Arc<RwLock<Vec<OwnerEdge>>>,
}

impl Global for WaitGraph {}

struct State {
    clock: Clock,
    sources: Vec<Rc<dyn EdgeSource>>,
    projects: HashMap<String, Project>,
    owner_edges: Arc<RwLock<Vec<OwnerEdge>>>,
    _settings: Subscription,
}

#[derive(Default)]
struct Project {
    /// A poke arrived that no rebuild has started on yet.
    dirty: bool,
    /// A rebuild is scheduled or running.
    rebuilding: bool,
    snapshot: Option<Arc<GraphSnapshot>>,
    /// Each source's last successful facts (by registration index), kept for a rebuild in which
    /// it fails.
    last_facts: HashMap<usize, Facts>,
    #[cfg(test)]
    rebuilds: usize,
}

fn enabled(cx: &App) -> bool {
    cx.has_global::<SettingsStore>() && WaitGraphSettings::get_global(cx).enabled
}

impl WaitGraph {
    /// Installs the wait graph with the real clock.
    pub fn init(cx: &mut App) {
        Self::init_with_clock(system_clock(), cx);
    }

    /// Installs the wait graph with `clock` as its source of `now`.
    pub fn init_with_clock(clock: Clock, cx: &mut App) {
        let owner_edges = Arc::new(RwLock::new(Vec::new()));
        let cell = owner_edges.clone();
        let state = cx.new(|cx: &mut Context<State>| {
            let settings = cx.observe_global::<SettingsStore>(|state: &mut State, cx| {
                if !enabled(cx) {
                    state.clear(cx);
                }
            });
            State {
                clock,
                sources: Vec::new(),
                projects: HashMap::new(),
                owner_edges: cell,
                _settings: settings,
            }
        });
        cx.set_global(WaitGraph { state, owner_edges });
    }

    /// Adds a source of facts; the next rebuild of every project collects it too.
    pub fn register_source(source: Rc<dyn EdgeSource>, cx: &mut App) {
        let Some(state) = Self::state(cx) else {
            return;
        };
        state.update(cx, |state, _| state.sources.push(source));
    }

    /// The cell the pools' deadlock check reads: the owner edges of the latest published
    /// snapshot, empty with the wait graph off.
    pub fn owner_edges_cell(cx: &App) -> Option<Arc<RwLock<Vec<OwnerEdge>>>> {
        cx.try_global::<WaitGraph>()
            .map(|graph| graph.owner_edges.clone())
    }

    /// Marks `project` dirty and schedules one rebuild of it on the next foreground turn, unless
    /// one is already scheduled or running (that one then rebuilds once more after it finishes).
    pub fn poke(project: &str, cx: &mut App) {
        let Some(state) = Self::state(cx) else {
            return;
        };
        let start = state.update(cx, |state, cx| {
            if !enabled(cx) || state.sources.is_empty() {
                state.clear(cx);
                return false;
            }
            let entry = state.projects.entry(project.to_string()).or_default();
            entry.dirty = true;
            !std::mem::replace(&mut entry.rebuilding, true)
        });
        if start {
            let weak = state.downgrade();
            let project = project.to_string();
            cx.spawn(async move |cx| rebuild_loop(weak, project, cx).await)
                .detach();
        }
    }

    /// Calls `f` after every publish (and after the graph is cleared).
    pub fn observe(cx: &mut App, mut f: impl FnMut(&mut App) + 'static) -> Option<Subscription> {
        let state = Self::state(cx)?;
        Some(cx.observe(&state, move |_, cx| f(cx)))
    }

    /// The latest snapshot of `project`.
    pub fn snapshot(project: &str, cx: &App) -> Option<Arc<GraphSnapshot>> {
        if !enabled(cx) {
            return None;
        }
        let state = cx.try_global::<WaitGraph>()?.state.read(cx);
        if state.sources.is_empty() {
            return None;
        }
        state.projects.get(project)?.snapshot.clone()
    }

    /// Whether, and from whom, what `item` waits for will arrive.
    pub fn arrival(project: &str, item: &ItemRef, cx: &App) -> Option<WaitArrival> {
        Some(Self::snapshot(project, cx)?.get(item)?.arrival.clone())
    }

    /// `item`'s arrival as one line with the snapshot's age at `now` (ms): "will arrive: next
    /// ... (as of 4 s ago)", with "(partial)" when a source failed.
    pub fn arrival_text(project: &str, item: &ItemRef, now: i64, cx: &App) -> Option<String> {
        let snapshot = Self::snapshot(project, cx)?;
        let arrival = &snapshot.get(item)?.arrival;
        Some(arrival_line(arrival, &snapshot, now))
    }

    fn state(cx: &App) -> Option<Entity<State>> {
        cx.try_global::<WaitGraph>()
            .map(|graph| graph.state.clone())
    }

    #[cfg(test)]
    fn rebuilds(project: &str, cx: &App) -> usize {
        Self::state(cx)
            .and_then(|state| state.read(cx).projects.get(project).map(|p| p.rebuilds))
            .unwrap_or(0)
    }
}

/// The text form of `arrival` from `snapshot`, aged at `now`.
pub fn arrival_line(arrival: &WaitArrival, snapshot: &GraphSnapshot, now: i64) -> String {
    let verdict = match arrival {
        WaitArrival::WillArrive { next } => format!("will arrive: next {next}"),
        WaitArrival::NeedsYou { who, what } if who.is_empty() => format!("needs you: {what}"),
        WaitArrival::NeedsYou { who, what } => format!("needs you: {what} for {who}"),
        WaitArrival::CannotArrive { reason } => format!("cannot arrive: {reason}"),
    };
    let partial = if snapshot.partial.is_empty() {
        ""
    } else {
        " (partial)"
    };
    format!("{verdict} (as of {} ago){partial}", age(now - snapshot.at))
}

pub(crate) fn age(ms: i64) -> String {
    let seconds = ms.max(0) / 1000;
    if seconds < 60 {
        format!("{seconds} s")
    } else if seconds < 3600 {
        format!("{} min", seconds / 60)
    } else {
        format!("{} h", seconds / 3600)
    }
}

impl State {
    /// Drops every snapshot and empties the owner-edge cell.
    fn clear(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        for project in self.projects.values_mut() {
            changed |= project.snapshot.take().is_some();
            project.last_facts.clear();
        }
        let mut cell = self
            .owner_edges
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        changed |= !cell.is_empty();
        cell.clear();
        drop(cell);
        if changed {
            cx.notify();
        }
    }

    /// Sets the owner-edge cell to every project's current owner edges, projects in name order.
    fn publish_owner_edges(&self) {
        let mut names: Vec<&String> = self.projects.keys().collect();
        names.sort();
        let all: Vec<OwnerEdge> = names
            .into_iter()
            .filter_map(|name| self.projects[name].snapshot.as_ref())
            .flat_map(|snapshot| snapshot.owner_edges.iter().cloned())
            .collect();
        *self
            .owner_edges
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = all;
    }

    /// Starts a rebuild of `project`: clears its dirty flag and asks every source for facts.
    /// `None` (and the rebuild ends) with the wait graph off or no source registered.
    fn begin(
        &mut self,
        project: &str,
        cx: &mut Context<Self>,
    ) -> Option<Vec<(String, Task<Result<Facts>>)>> {
        if !enabled(cx) || self.sources.is_empty() {
            if let Some(entry) = self.projects.get_mut(project) {
                entry.dirty = false;
                entry.rebuilding = false;
            }
            self.clear(cx);
            return None;
        }
        self.projects.entry(project.to_string()).or_default().dirty = false;
        let sources = self.sources.clone();
        Some(
            sources
                .iter()
                .map(|source| (source.name(), source.collect(project, cx)))
                .collect(),
        )
    }

    /// Classifies the collected facts and publishes the snapshot. Returns whether to rebuild
    /// once more (a poke arrived meanwhile).
    fn finish(
        &mut self,
        project: &str,
        results: Vec<(String, Result<Facts>)>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !enabled(cx) || self.sources.is_empty() {
            if let Some(entry) = self.projects.get_mut(project) {
                entry.dirty = false;
                entry.rebuilding = false;
            }
            self.clear(cx);
            return false;
        }
        let now = (self.clock)();
        let entry = self.projects.entry(project.to_string()).or_default();
        let mut merged = Facts::default();
        let mut partial = Vec::new();
        for (index, (name, result)) in results.into_iter().enumerate() {
            match result {
                Ok(facts) => {
                    entry.last_facts.insert(index, facts);
                }
                Err(error) => {
                    log::warn!("wait graph source {name} failed for {project}: {error:#}");
                    partial.push(name.clone());
                }
            }
            if let Some(facts) = entry.last_facts.get(&index) {
                merged.items.extend(facts.items.iter().cloned());
                merged.edges.extend(facts.edges.iter().cloned());
            }
        }
        let mut snapshot = classify(&merged, now, entry.snapshot.as_deref());
        snapshot.partial = partial;
        for edge in &mut snapshot.owner_edges {
            if edge.project.is_empty() {
                edge.project = project.to_string();
            }
        }
        entry.snapshot = Some(Arc::new(snapshot));
        #[cfg(test)]
        {
            entry.rebuilds += 1;
        }
        let again = entry.dirty;
        if !again {
            entry.rebuilding = false;
        }
        self.publish_owner_edges();
        cx.notify();
        again
    }
}

async fn rebuild_loop(state: WeakEntity<State>, project: String, cx: &mut AsyncApp) {
    loop {
        let Ok(Some(tasks)) = state.update(cx, |state, cx| state.begin(&project, cx)) else {
            return;
        };
        let mut results = Vec::with_capacity(tasks.len());
        for (name, task) in tasks {
            results.push((name, task.await));
        }
        match state.update(cx, |state, cx| state.finish(&project, results, cx)) {
            Ok(true) => continue,
            _ => return,
        }
    }
}

#[cfg(test)]
#[path = "writer_tests.rs"]
mod tests;

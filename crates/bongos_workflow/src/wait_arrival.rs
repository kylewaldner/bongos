//! What the wait graph says of a run that waits, shown beside the run's attention text in the
//! Runs panel and the run view. Everything is behind `wait_graph.enabled`: with it off the graph
//! is not consulted and the text is the attention text alone, byte for byte.
//!
//! [`run_arrival`] and [`with_arrival`] are pure (a snapshot and an explicit `now` in, text out);
//! [`read`] is the gpui glue that finds the snapshot of the run's project.

use bongos_wait_graph::{
    GraphSnapshot, ItemRef, WaitArrival, WaitGraph, arrival_line, system_clock,
};
use gpui::App;

use crate::engine::WorkflowEngine;

/// The graph's verdict on one run, as text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunArrival {
    /// The arrival as one line with the snapshot's age: "needs you: ... (as of 4 s ago)".
    pub arrival: String,
    /// For a run that cannot arrive, the chain of waits that says why.
    pub chain: Option<String>,
}

/// The verdict of `snapshot` on `run` at `now` (ms); `None` when the snapshot has no entry.
pub fn run_arrival(snapshot: &GraphSnapshot, run: &str, now: i64) -> Option<RunArrival> {
    let classified = snapshot.get(&ItemRef::Run(run.to_string()))?;
    let chain = matches!(classified.arrival, WaitArrival::CannotArrive { .. })
        .then(|| classified.chain.text());
    Some(RunArrival {
        arrival: arrival_line(&classified.arrival, snapshot, now),
        chain,
    })
}

/// `wait` with the arrival appended on the same line and, for a run that cannot arrive, the
/// chain on a second line. A run with no wait text, or no verdict, keeps `wait` as it is.
pub fn with_arrival(wait: Option<String>, arrival: Option<&RunArrival>) -> Option<String> {
    let wait = wait?;
    let Some(arrival) = arrival else {
        return Some(wait);
    };
    let mut text = format!("{wait} - {}", arrival.arrival);
    if let Some(chain) = &arrival.chain {
        text.push('\n');
        text.push_str(chain);
    }
    Some(text)
}

/// The verdict on `run` from the wait graph of its project, read now. `None` with the graph off
/// (it is then not consulted), without a graph, or for a run with no entry.
pub fn read(engine: &WorkflowEngine, run: &str, cx: &App) -> Option<RunArrival> {
    cx.has_global::<WaitGraph>().then_some(())?;
    let project = engine.run_project_id(run)?;
    let snapshot = WaitGraph::snapshot(&project, cx)?;
    run_arrival(&snapshot, run, system_clock()())
}

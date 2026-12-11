//! What the wait graph says of one task that waits, shown beside the task's own wait text in the
//! blockers buffer, the Lanes view and `bongos lanes status`. Everything is behind
//! `wait_graph.enabled`: with it off the graph is not consulted and the text is the wait text
//! alone, byte for byte.
//!
//! [`item_arrival`] and [`ItemArrival::appended_to`] are pure (a snapshot and an explicit `now`
//! in, text out); [`task_arrival`] is the gpui glue that reads the snapshot of a project.

use bongos_wait_graph::{
    GraphSnapshot, ItemRef, WaitArrival, WaitGraph, arrival_line, system_clock,
};
use gpui::App;
use serde_json::{Value, json};

/// The graph's verdict on one item, as text and as data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemArrival {
    /// `will_arrive`, `needs_you` or `cannot_arrive`.
    pub value: &'static str,
    /// The verdict as one line with the snapshot's age: "needs you: ... (as of 4 s ago)".
    pub text: String,
    /// For an item that cannot arrive, the chain of waits that says why.
    pub chain: Option<String>,
    /// Since when the verdict has been this one (ms).
    pub since: i64,
    /// When the snapshot was taken (ms).
    pub as_of: i64,
}

impl ItemArrival {
    /// How bad the verdict is, best to worst: will arrive 0, needs you 1, cannot arrive 2.
    pub fn severity(&self) -> u8 {
        match self.value {
            "cannot_arrive" => 2,
            "needs_you" => 1,
            _ => 0,
        }
    }

    /// `wait` with the arrival appended on the same line and, for an item that cannot arrive, the
    /// chain on a second line.
    pub fn appended_to(&self, wait: &str) -> String {
        let mut out = format!("{wait} - {}", self.text);
        if let Some(chain) = &self.chain {
            out.push('\n');
            out.push_str(chain);
        }
        out
    }

    /// The `arrival` object of `bongos lanes status --json`: `value`, `text`, `chain` (`null`
    /// unless the item cannot arrive), `since` and `as_of`.
    pub fn json(&self) -> Value {
        json!({
            "value": self.value,
            "text": self.text,
            "chain": self.chain,
            "since": self.since,
            "as_of": self.as_of,
        })
    }
}

/// The verdict of `snapshot` on `item` at `now` (ms); `None` when the snapshot has no entry.
pub fn item_arrival(snapshot: &GraphSnapshot, item: &ItemRef, now: i64) -> Option<ItemArrival> {
    let classified = snapshot.get(item)?;
    let (value, chain) = match classified.arrival {
        WaitArrival::WillArrive { .. } => ("will_arrive", None),
        WaitArrival::NeedsYou { .. } => ("needs_you", None),
        WaitArrival::CannotArrive { .. } => ("cannot_arrive", Some(classified.chain.text())),
    };
    Some(ItemArrival {
        value,
        text: arrival_line(&classified.arrival, snapshot, now),
        chain,
        since: classified.since,
        as_of: snapshot.at,
    })
}

/// The verdict on `task` from the wait graph of `project`, read now. `None` with the graph off
/// (it is then not consulted), without a graph, or for a task with no entry.
pub fn task_arrival(project: &str, task: &str, cx: &App) -> Option<ItemArrival> {
    let snapshot = WaitGraph::snapshot(project, cx)?;
    item_arrival(
        &snapshot,
        &ItemRef::Task(task.to_string()),
        system_clock()(),
    )
}

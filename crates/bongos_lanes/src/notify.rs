//! Desktop notifications of the lanes, all sent through `bongos_notify`. A gate notifies exactly
//! once: [`record_gate`] records `notified/<run id>/<node key>` in the lanes namespace with the
//! first notification, so repeated events and a restarted host stay quiet. [`lane_notice`] is the
//! way for other lane-adjacent senders (queues, unattended waits) to tell a person something.

use anyhow::Result;
use bongos_notify::{Event, Source, Target};
use bongos_project_repo::StateTx;
use gpui::App;

use crate::store::LANES_NAMESPACE;

/// The key prefix of the gate notification records, followed by `<run id>/<node key>`.
pub const NOTIFIED_PREFIX: &str = "notified/";

/// The event of a notice for a person that is not a gate: the lane gates source, so it obeys the
/// master switch and `notifications.lane_gates`. `key` says which notice it is, for repeats.
pub fn notice_event(key: &str, title: &str, body: &str) -> Event {
    Event {
        source: Source::LaneGates,
        kind: None,
        title: title.to_string(),
        body: body.to_string(),
        target: Some(Target::Lanes),
        key: format!("notice:{key}"),
    }
}

/// Tells a person `title` and `body` through `bongos_notify` as a lane gate event (`key` names the
/// notice, so a repeat within the dedupe window is dropped). Nothing is sent while the master
/// switch or the lane gates switch is off; returns whether the notice was handed on.
pub fn lane_notice(key: &str, title: &str, body: &str, cx: &mut App) -> bool {
    if !bongos_notify::enabled(Source::LaneGates, cx) {
        return false;
    }
    bongos_notify::notify(notice_event(key, title, body), cx);
    true
}

/// Records that the gate `node_key` of run `run_id` waits on a person, unless it did before, and
/// returns the event to hand to [`bongos_notify::notify`] once the transaction has committed, or
/// `None` when the gate was recorded before. The record (the time `now`) commits with the
/// transaction; nothing is sent from inside it, so a rolled-back record never leaves a
/// notification behind. A crash after the commit and before the send loses the notifications
/// still waiting in the burst window, and never repeats one.
pub fn record_gate(
    tx: &mut StateTx,
    run_id: &str,
    node_key: &str,
    title: &str,
    body: &str,
    now: &str,
) -> Result<Option<Event>> {
    let key = format!("{NOTIFIED_PREFIX}{run_id}/{node_key}");
    let mut kv = tx.kv(LANES_NAMESPACE);
    if kv.get(&key)?.is_some() {
        return Ok(None);
    }
    kv.put(&key, toml::Value::String(now.to_string()))?;
    Ok(Some(gate_event(run_id, node_key, title, body)))
}

/// The notification event of the gate `node_key` of run `run_id`.
pub fn gate_event(run_id: &str, node_key: &str, title: &str, body: &str) -> Event {
    Event {
        source: Source::LaneGates,
        kind: None,
        title: title.to_string(),
        body: body.to_string(),
        target: Some(Target::Gate {
            run: run_id.to_string(),
            node: node_key.to_string(),
        }),
        key: format!("gate:{run_id}/{node_key}"),
    }
}

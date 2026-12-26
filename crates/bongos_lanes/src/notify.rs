//! Desktop notifications. [`desktop`] sends one through the process's sink: `notify-send` on
//! Linux and `osascript` on macOS when found on `PATH`, otherwise a log line. A gate notifies
//! exactly once, through `bongos_notify`: [`record_gate`] records `notified/<run id>/<node key>`
//! in the lanes namespace with the first notification, so repeated events and a restarted host
//! stay quiet.

use std::path::PathBuf;

use anyhow::Result;
use bongos_notify::{Event, Source, Target};
use bongos_project_repo::StateTx;
use smol::process::Command;

use crate::store::LANES_NAMESPACE;

/// The key prefix of the gate notification records, followed by `<run id>/<node key>`.
pub const NOTIFIED_PREFIX: &str = "notified/";

/// Where a notification goes.
pub trait DesktopSink: Send + Sync {
    fn notify(&self, title: &str, body: &str);
}

/// The system sink: the platform's notifier when found on `PATH`, else a log line.
pub struct SystemSink;

fn on_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
}

impl DesktopSink for SystemSink {
    fn notify(&self, title: &str, body: &str) {
        let command = if cfg!(target_os = "macos") {
            on_path("osascript").map(|program| {
                let escape = |text: &str| text.replace('\\', "\\\\").replace('"', "\\\"");
                let mut command = Command::new(program);
                command.arg("-e").arg(format!(
                    "display notification \"{}\" with title \"{}\"",
                    escape(body),
                    escape(title)
                ));
                command
            })
        } else {
            on_path("notify-send").map(|program| {
                let mut command = Command::new(program);
                command.arg(title).arg(body);
                command
            })
        };
        match command {
            Some(mut command) => {
                if let Err(error) = command.spawn() {
                    log::warn!("lanes: the desktop notification failed: {error}: {title}: {body}");
                }
            }
            None => log::info!("lanes: {title}: {body}"),
        }
    }
}

/// Sends a desktop notification through the system sink.
pub fn desktop(title: &str, body: &str) {
    SystemSink.notify(title, body);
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

//! The alert router: reads the lines the watcher host appended to `alerts.jsonl`, decides who
//! each one goes to and what row records it. Pure data and functions; the caller owns the
//! files, the state transactions and the delivery itself.
//!
//! Rows live in the project state namespace `supervision`:
//!
//! - `supervision/router/offset`: bytes of `alerts.jsonl` already routed ([`router_offset_key`]).
//! - `supervision/alert/<seq>`: the [`AlertRow`] of a line the watcher host wrote
//!   ([`alert_key`]). The router's own synthetic alerts (a run that halted) use
//!   `supervision/alert/router-<n>` ([`synthetic_alert_key`]), a separate namespace: a
//!   watcher-host seq is a number, so `router-<n>` can never equal one. The `seq` field of a
//!   synthetic [`AlertLine`] is `n` as well, and only the row key tells the two apart.
//! - `supervision/wake`: the [`WakeMode`] ([`wake_key`]).
//! - `supervision/mute/<run id>`: a [`MuteRow`] ([`mute_key`]).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::alert::{ALERT_SCHEMA, AlertLine};
use crate::key::normalize_key;
use crate::snapshot::Timestamp;
use crate::watchers::{Severity, Target, To};

pub const ROUTER_OFFSET_KEY: &str = "supervision/router/offset";
pub const WAKE_KEY: &str = "supervision/wake";
const ALERT_PREFIX: &str = "supervision/alert/";
const MUTE_PREFIX: &str = "supervision/mute/";
const SYNTHETIC_PREFIX: &str = "router-";

/// The watcher name on a synthetic halt alert.
pub const HALT_WATCHER: &str = "halt";
/// The watcher name on a finished-job notice.
pub const JOBS_WATCHER: &str = "jobs";
/// The key prefix of a finished-job notice; the job id follows.
pub const JOB_KEY_PREFIX: &str = "job:";

pub fn router_offset_key() -> &'static str {
    ROUTER_OFFSET_KEY
}

pub fn wake_key() -> &'static str {
    WAKE_KEY
}

pub fn alert_key(seq: u64) -> String {
    format!("{ALERT_PREFIX}{seq}")
}

pub fn synthetic_alert_key(n: u64) -> String {
    format!("{ALERT_PREFIX}{SYNTHETIC_PREFIX}{n}")
}

pub fn mute_key(run_id: &str) -> String {
    format!("{MUTE_PREFIX}{run_id}")
}

/// The run id of a `supervision/mute/<run id>` key.
pub fn parse_mute_key(key: &str) -> Option<&str> {
    key.strip_prefix(MUTE_PREFIX).filter(|id| !id.is_empty())
}

/// Which row an alert key names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AlertKey {
    /// `supervision/alert/<seq>`: a line of the alert log.
    File(u64),
    /// `supervision/alert/router-<n>`: an alert the router made.
    Synthetic(u64),
}

pub fn parse_alert_key(key: &str) -> Option<AlertKey> {
    let rest = key.strip_prefix(ALERT_PREFIX)?;
    match rest.strip_prefix(SYNTHETIC_PREFIX) {
        Some(n) => n.parse().ok().map(AlertKey::Synthetic),
        None => rest.parse().ok().map(AlertKey::File),
    }
}

/// What woke (or did not wake) someone for one alert.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertState {
    Woke,
    /// A repeat inside the repeat window; never wakes anyone.
    Again,
    Muted {
        heal_id: Option<String>,
    },
    /// Recorded for the inbox only.
    Shown,
}

/// Where the router sent an alert.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutedTo {
    Healer,
    Environment,
    Person,
    /// Recorded only, nothing delivered.
    Shown,
    /// The watcher host already notified the person.
    Notified,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlertRow {
    pub line: AlertLine,
    pub state: AlertState,
    pub routed_to: RoutedTo,
    /// When the router routed it.
    pub at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MuteRow {
    pub by: String,
    pub at: Timestamp,
}

impl AlertRow {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn from_json(text: &str) -> Result<AlertRow, String> {
        serde_json::from_str(text).map_err(|error| error.to_string())
    }
}

impl MuteRow {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn from_json(text: &str) -> Result<MuteRow, String> {
        serde_json::from_str(text).map_err(|error| error.to_string())
    }
}

/// `supervision/wake`: who the router wakes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeMode {
    /// Every alert to the person wakes them.
    Alerts,
    /// The person is told once per finished job ([`job_notices`]); alerts to them are only
    /// recorded.
    Jobs,
}

impl WakeMode {
    /// The initial mode from the `watch.wake` setting: `jobs` is `Jobs`, anything else `Alerts`.
    pub fn from_setting(text: &str) -> Self {
        if text.trim().eq_ignore_ascii_case("jobs") {
            WakeMode::Jobs
        } else {
            WakeMode::Alerts
        }
    }

    pub fn to_json(self) -> String {
        serde_json::to_string(&self).unwrap_or_default()
    }

    pub fn from_json(text: &str) -> Result<WakeMode, String> {
        serde_json::from_str(text).map_err(|error| error.to_string())
    }
}

/// One thing to do for an alert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Hand the failure to the healer.
    Healer,
    /// Wait on the environment (nobody is woken).
    Environment,
    /// Toast, desktop notification when no client is open, notices file and inbox.
    Person,
}

/// A line the router reads from the log and so no row exists for yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Incoming {
    /// `Some(n)` for a synthetic alert; the row key is then `router-<n>`.
    pub synthetic: Option<u64>,
    pub line: AlertLine,
}

impl Incoming {
    pub fn file(line: AlertLine) -> Self {
        Self {
            synthetic: None,
            line,
        }
    }

    pub fn synthetic(n: u64, line: AlertLine) -> Self {
        Self {
            synthetic: Some(n),
            line,
        }
    }

    pub fn row_key(&self) -> String {
        match self.synthetic {
            Some(n) => synthetic_alert_key(n),
            None => alert_key(self.line.seq),
        }
    }
}

/// The router's decision for one line: the row to store and what to deliver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Routed {
    /// The state key to store `row` under.
    pub key: String,
    pub row: AlertRow,
    pub deliveries: Vec<Delivery>,
}

pub struct RouteInput<'a> {
    pub lines: &'a [Incoming],
    pub now: Timestamp,
    /// Run ids with a `supervision/mute/<run id>` row.
    pub mutes: &'a BTreeSet<String>,
    pub wake: WakeMode,
    /// Whether healing is on for the run with this id.
    pub healing_on: &'a dyn Fn(&str) -> bool,
}

/// Decides every line, in order. The first rule that applies wins:
///
/// 1. already notified by the watcher host: `Shown`, `Notified`, nothing to deliver;
/// 2. `again`: `Again`, never delivered;
/// 3. a muted run: `Muted { heal_id: None }`, nothing delivered;
/// 4. a report: `Shown`, nothing delivered;
/// 5. otherwise by `to`: the healer when healing is on for the run (else the row is only shown),
///    the environment (never the healer), the person; a healer alert that is not about a run
///    goes to the person. In [`WakeMode::Jobs`] a person delivery becomes `Shown` and is not
///    delivered; healer and environment deliveries are unchanged.
pub fn route(input: &RouteInput) -> Vec<Routed> {
    input
        .lines
        .iter()
        .map(|item| route_one(input, item))
        .collect()
}

fn route_one(input: &RouteInput, item: &Incoming) -> Routed {
    let line = &item.line;
    let (state, routed_to, deliveries) = decide(input, line);
    Routed {
        key: item.row_key(),
        row: AlertRow {
            line: line.clone(),
            state,
            routed_to,
            at: input.now,
        },
        deliveries,
    }
}

fn decide(input: &RouteInput, line: &AlertLine) -> (AlertState, RoutedTo, Vec<Delivery>) {
    let shown = (AlertState::Shown, RoutedTo::Shown, Vec::new());
    if line.notified {
        return (AlertState::Shown, RoutedTo::Notified, Vec::new());
    }
    if line.again {
        return (AlertState::Again, RoutedTo::Shown, Vec::new());
    }
    let run = match &line.target {
        Target::Run(id) => Some(id.as_str()),
        _ => None,
    };
    if run.is_some_and(|id| input.mutes.contains(id)) {
        return (
            AlertState::Muted { heal_id: None },
            RoutedTo::Shown,
            Vec::new(),
        );
    }
    if line.kind == Severity::Report {
        return shown;
    }
    match (line.to, run) {
        (To::Healer, Some(id)) => {
            if (input.healing_on)(id) {
                (AlertState::Woke, RoutedTo::Healer, vec![Delivery::Healer])
            } else {
                shown
            }
        }
        (To::Environment, _) => (
            AlertState::Woke,
            RoutedTo::Environment,
            vec![Delivery::Environment],
        ),
        _ => match input.wake {
            WakeMode::Alerts => (AlertState::Woke, RoutedTo::Person, vec![Delivery::Person]),
            WakeMode::Jobs => shown,
        },
    }
}

/// A line the log gave up on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Malformed {
    /// Byte offset of the start of the line.
    pub at: u64,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReadLines {
    pub lines: Vec<AlertLine>,
    /// Where to read next time: just after the last complete line.
    pub offset: u64,
    /// Complete lines that did not parse; they are consumed, not retried.
    pub malformed: Vec<Malformed>,
    /// The stored offset was past the end of the file (it was truncated), so reading restarted
    /// at 0.
    pub reset: bool,
}

/// Parses the complete lines of `bytes` from byte `offset` on. A last line without its newline
/// may still be growing, so it is left for the next read. A blank line is skipped, a malformed
/// one is recorded in `malformed`; neither stalls the offset.
pub fn read_new_lines(bytes: &[u8], offset: u64) -> ReadLines {
    let len = bytes.len() as u64;
    let reset = offset > len;
    let mut position = if reset { 0 } else { offset } as usize;
    let mut out = ReadLines {
        offset: position as u64,
        reset,
        ..ReadLines::default()
    };
    while let Some(end) = bytes[position..].iter().position(|byte| *byte == b'\n') {
        let raw = &bytes[position..position + end];
        match std::str::from_utf8(raw) {
            Ok(text) if text.trim().is_empty() => {}
            Ok(text) => match AlertLine::from_json(text) {
                Ok(line) => out.lines.push(line),
                Err(error) => out.malformed.push(Malformed {
                    at: position as u64,
                    error,
                }),
            },
            Err(error) => out.malformed.push(Malformed {
                at: position as u64,
                error: error.to_string(),
            }),
        }
        position += end + 1;
        out.offset = position as u64;
    }
    out
}

/// The synthetic alert for a workflow run that changed to Failed: from `halt`, to the healer,
/// about the run. `key` is the failure's key, normalized so the same failure in another run has
/// the same key; `n` is the router's own sequence number (see [`synthetic_alert_key`]).
pub fn halt_alert(run_id: &str, key: &str, text: &str, now: Timestamp, n: u64) -> Incoming {
    Incoming::synthetic(
        n,
        AlertLine {
            schema: ALERT_SCHEMA.into(),
            seq: n,
            at: now,
            watcher: HALT_WATCHER.into(),
            kind: Severity::Alert,
            key: normalize_key(key),
            target: Target::Run(run_id.into()),
            severity: Severity::Alert,
            to: To::Healer,
            text: text.into(),
            late: false,
            again: false,
            notified: false,
        },
    )
}

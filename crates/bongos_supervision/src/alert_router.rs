//! The alert router of a project's writer: one [`Router::pass`] reads the lines the watcher host
//! appended to `alerts.jsonl` since the stored offset, routes them (and the synthetic alerts of
//! the pass), writes every resulting row and the new offset in ONE state transaction, and only
//! then delivers.
//!
//! # Exactly once
//!
//! The offset row and the alert rows commit together, so a crash before the commit leaves the
//! offset where it was and the next pass (of this writer or of the one that takes over) routes
//! the same lines again, and a crash after it routes nothing twice. A line whose row exists is
//! never routed again whatever the offset says. Delivery follows the commit, so a crash between
//! the two loses a delivery (the row and `notices.md` still show the alert) and never repeats
//! one.
//!
//! # The fix queue
//!
//! With self-healing on (the [`FixQueueFiler`] names a fix queue for the project), the router
//! routes the person alerts of the six watchers of D13 and untaken halts to the fix queue (see
//! [`route`]). Such a row commits owed (`Shown`, `FixQueue`) with the rest; after the commit the
//! pass files it ([`file_alert`]) and only then marks it filed in a second transaction, so a crash
//! or a failed filing in between leaves it owed and the next pass files it again, folding into
//! the item already filed. Every pass also files the owed rows of earlier passes. A person-only
//! item also gets today's person row and delivery (see [`crate::notices`]). While self-healing is
//! off, owed rows wait and nothing is filed.
//!
//! # Truncation
//!
//! The watcher host cuts the routed prefix off `alerts.jsonl` once a day (see
//! `WatcherHost::truncate_routed`): it rewrites the file with the tail after the snapshot's
//! `alerts_offset`. The router finds out without any rebase: the offset row also keeps the
//! `seq` of the last line routed, and a stored offset that is past the end of the file, does not
//! end a line, or whose last line has another `seq` means the file was cut, so reading restarts
//! at 0. Lines already routed are skipped by their rows. Only the host appends to or rewrites the
//! file, so no line can be lost to a rewrite.
//!
//! # Retention
//!
//! Once a day a pass deletes the alert rows routed more than `watch.alert_retention_days` ago
//! (0 keeps them all), in the same transaction.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bongos_supervision_model::alert::{AlertLine, RepeatState};
use bongos_supervision_model::router::{
    AlertKey, AlertRow, Delivery, HALT_WATCHER, Incoming, RouteInput, Routed, WakeMode, alert_key,
    fix_queue_owed, halt_alert, parse_alert_key, read_new_lines, route,
};
use bongos_supervision_model::router_delivery::{
    FinishedJob, SILENCE_KEY, delivered_job_ids, expired_alert_rows, job_notices, render_notices,
    silence_alert,
};
use bongos_supervision_model::snapshot::Timestamp;
use bongos_supervision_model::watchers::Target;

use crate::notices::{FixQueueOutcome, file_alert, row_after_filing};
use crate::router_seams::{
    ClientPresence, DesktopNotifier, EnvironmentSink, FixQueueFiler, HealAlertSink, HealingPolicy,
    INBOX_KIND, InboxAlert, InboxSink,
};
use crate::router_store::{RouterCommit, RouterRows, RouterStore, StoredOffset};
use crate::watcher_host::{HostPaths, HostRecord, write_atomic};

const DAY_MS: Timestamp = 86_400_000;
/// The watcher whose report lines are the host's heartbeat.
const HEARTBEAT_WATCHER: &str = "heartbeat";

/// The settings a router runs by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouterConfig {
    pub project: String,
    pub heartbeat_minutes: u64,
    pub debounce_seconds: u64,
    pub repeat_minutes: u64,
    /// `watch.alert_retention_days`; 0 keeps every row.
    pub retention_days: u64,
    /// The mode written to `supervision/wake` when the row is absent.
    pub initial_wake: WakeMode,
}

/// What the router calls out to.
#[derive(Clone)]
pub struct RouterSeams {
    pub healing: Arc<dyn HealingPolicy>,
    pub healer: Arc<dyn HealAlertSink>,
    pub environment: Arc<dyn EnvironmentSink>,
    pub presence: Arc<dyn ClientPresence>,
    pub desktop: Arc<dyn DesktopNotifier>,
    pub inbox: Arc<dyn InboxSink>,
    /// The fix queue watcher stops are filed in; [`crate::router_seams::FixQueueOff`] while
    /// self-healing is off.
    pub fix_queue: Arc<dyn FixQueueFiler>,
}

struct PendingHalt {
    run_id: String,
    key: String,
    text: String,
    /// When the run failed.
    at: Timestamp,
}

pub struct Router {
    alerts_path: PathBuf,
    host_json: PathBuf,
    notices_path: PathBuf,
    config: RouterConfig,
    seams: RouterSeams,
    store: Option<Arc<dyn RouterStore>>,
    pending_halts: Vec<PendingHalt>,
    pending_jobs: Vec<FinishedJob>,
    last_retention: Option<Timestamp>,
    offset_cell: Option<Arc<AtomicU64>>,
    seq_cell: Option<Arc<AtomicU64>>,
    sealed: bool,
    epoch: u64,
}

/// `<state dir>/supervision/notices.md`.
pub fn notices_path(state_dir: &Path) -> PathBuf {
    state_dir.join("supervision").join("notices.md")
}

impl Router {
    /// The router of the project whose state folder is `state_dir`. It does nothing until
    /// [`Self::set_store`] gives it the project's state store.
    pub fn new(state_dir: &Path, config: RouterConfig, seams: RouterSeams) -> Self {
        let paths = HostPaths::new(state_dir);
        Self {
            alerts_path: paths.alerts(),
            host_json: paths.host_json(),
            notices_path: notices_path(state_dir),
            config,
            seams,
            store: None,
            pending_halts: Vec::new(),
            pending_jobs: Vec::new(),
            last_retention: None,
            offset_cell: None,
            seq_cell: None,
            sealed: false,
            epoch: 0,
        }
    }

    pub fn set_store(&mut self, store: Option<Arc<dyn RouterStore>>) {
        self.store = store;
    }

    /// A cell the router writes the offset of each pass into (the snapshot carries it).
    pub fn set_offset_cell(&mut self, cell: Arc<AtomicU64>) {
        self.offset_cell = Some(cell);
    }

    /// A cell the router writes the `seq` of its offset row into: the line ending at the offset.
    pub fn set_seq_cell(&mut self, cell: Arc<AtomicU64>) {
        self.seq_cell = Some(cell);
    }

    fn publish_offset(&self, offset: StoredOffset) {
        // The seq first: a reader that sees the new offset also sees its seq or a newer one, and
        // the host's check against the file then fails safe (no cut).
        if let Some(cell) = &self.seq_cell {
            cell.store(offset.seq, Ordering::Relaxed);
        }
        if let Some(cell) = &self.offset_cell {
            cell.store(offset.offset, Ordering::Relaxed);
        }
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// A new timer starts; the passes of every earlier timer go stale.
    pub fn open(&mut self) -> u64 {
        self.sealed = false;
        self.epoch += 1;
        self.epoch
    }

    /// The writer drains or quits: passes route nothing until `open`.
    pub fn seal(&mut self) {
        self.sealed = true;
        self.epoch += 1;
    }

    /// A run changed to Failed at `at`: a halt alert for the healer in the next pass, unless a
    /// halt alert for that run was already made at or after `at` (a replay of the same failure).
    pub fn run_failed(&mut self, run_id: &str, key: &str, text: &str, at: Timestamp) {
        self.pending_halts.push(PendingHalt {
            run_id: run_id.into(),
            key: key.into(),
            text: text.into(),
            at,
        });
    }

    /// A job ended: a notice in the next pass when the wake mode is `jobs`.
    pub fn job_ended(&mut self, job_id: &str, text: &str, at: Timestamp) {
        self.pending_jobs.push(FinishedJob {
            id: job_id.into(),
            text: text.into(),
            at,
        });
    }

    /// One pass of the timer whose epoch is `epoch`, at `now`; `live`: work of the project is
    /// live. Returns what was routed (and delivered).
    pub fn pass(&mut self, epoch: u64, now: Timestamp, live: bool) -> Result<Vec<Routed>, String> {
        if self.sealed || epoch != self.epoch {
            return Ok(Vec::new());
        }
        let Some(store) = self.store.clone() else {
            return Ok(Vec::new());
        };
        let rows = store.load()?;
        let bytes = match std::fs::read(&self.alerts_path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(format!("{}: {error}", self.alerts_path.display())),
        };
        let stored = rows.offset.unwrap_or_default();
        let start = if was_cut(&bytes, stored) {
            0
        } else {
            stored.offset
        };
        let read = read_new_lines(&bytes, start);
        for malformed in &read.malformed {
            log::warn!(
                "supervision: skipping a malformed alert line at byte {} of {}: {}",
                malformed.at,
                self.config.project,
                malformed.error
            );
        }
        let known: BTreeSet<&str> = rows.alerts.iter().map(|(key, _)| key.as_str()).collect();
        let file_lines: Vec<AlertLine> = read
            .lines
            .iter()
            .filter(|line| {
                !known.contains(alert_key(line.seq).as_str())
                    && (stored.seq == 0 || line.seq > stored.seq)
            })
            .cloned()
            .collect();
        let mut incoming: Vec<Incoming> = file_lines.iter().cloned().map(Incoming::file).collect();
        let mut next_n = rows
            .alerts
            .iter()
            .filter_map(|(key, _)| match parse_alert_key(key) {
                Some(AlertKey::Synthetic(n)) => Some(n),
                _ => None,
            })
            .max()
            .unwrap_or(0)
            + 1;
        for halt in &self.pending_halts {
            let target = Target::Run(halt.run_id.clone());
            let seen = rows
                .alerts
                .iter()
                .map(|(_, row)| &row.line)
                .chain(incoming.iter().map(|item| &item.line))
                .any(|line| {
                    line.watcher == HALT_WATCHER && line.target == target && line.at >= halt.at
                });
            if !seen {
                incoming.push(halt_alert(&halt.run_id, &halt.key, &halt.text, now, next_n));
                next_n += 1;
            }
        }
        let heartbeat = rows
            .alerts
            .iter()
            .map(|(_, row)| &row.line)
            .chain(file_lines.iter())
            .filter(|line| line.watcher == HEARTBEAT_WATCHER)
            .map(|line| line.at)
            .max();
        let host_last_pass = std::fs::read_to_string(&self.host_json)
            .ok()
            .and_then(|text| serde_json::from_str::<HostRecord>(&text).ok())
            .and_then(|record| record.last_pass);
        if let Some(draft) = silence_alert(
            now,
            heartbeat,
            host_last_pass,
            self.config.heartbeat_minutes,
            self.config.debounce_seconds,
            live,
        ) {
            let mut repeat = RepeatState::default();
            for (_, row) in rows
                .alerts
                .iter()
                .filter(|(_, row)| row.line.key == SILENCE_KEY && !row.line.again)
            {
                let woke_key = format!("{}@{}", row.line.key, row.line.target.id());
                let at = repeat.last_woke.entry(woke_key).or_insert(row.line.at);
                *at = (*at).max(row.line.at);
            }
            let line = draft.finalize(&mut repeat, self.config.repeat_minutes, now, next_n);
            // A repeat inside the window is not recorded: a silent host would otherwise add a
            // row every pass.
            if !line.again {
                incoming.push(Incoming::synthetic(next_n, line));
                next_n += 1;
            }
        }

        let wake = rows.wake.unwrap_or(self.config.initial_wake);
        let project = self.config.project.clone();
        let healing = |run: &str| self.seams.healing.healing_on(&project, run);
        let fix_queue = self.seams.fix_queue.fix_queue(&project);
        let mut routed = route(&RouteInput {
            lines: &incoming,
            now,
            mutes: &rows.mutes,
            wake,
            healing_on: &healing,
            self_healing: fix_queue.is_some(),
            fix_queue: fix_queue.as_deref(),
        });
        if wake == WakeMode::Jobs {
            let delivered_rows: Vec<AlertRow> =
                rows.alerts.iter().map(|(_, row)| row.clone()).collect();
            routed.extend(job_notices(
                &self.pending_jobs,
                &delivered_job_ids(&delivered_rows),
                now,
                next_n,
            ));
        }

        let seq = read.lines.last().map_or(
            if start == stored.offset {
                stored.seq
            } else {
                0
            },
            |line| line.seq,
        );
        let new_offset = StoredOffset {
            offset: read.offset,
            seq,
        };
        let retention_due = self.config.retention_days > 0
            && self.last_retention.is_none_or(|last| now - last >= DAY_MS);
        let deletes = if retention_due {
            expired_alert_rows(&rows.alerts, now, self.config.retention_days)
        } else {
            Vec::new()
        };
        let commit = RouterCommit {
            offset: (rows.offset != Some(new_offset)).then_some(new_offset),
            puts: routed
                .iter()
                .map(|item| (item.key.clone(), item.row.clone()))
                .collect(),
            wake: rows.wake.is_none().then_some(self.config.initial_wake),
            deletes,
        };
        // The fix-queue rows of earlier passes still owed a filing, filed again in this one.
        let owed: Vec<(String, AlertRow)> = if fix_queue.is_some() {
            rows.alerts
                .iter()
                .filter(|(key, row)| {
                    fix_queue_owed(row)
                        && !commit.deletes.contains(key)
                        && !commit.puts.iter().any(|(put, _)| put == key)
                })
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let notices_missing = !self.notices_path.exists();
        if commit.is_empty() && owed.is_empty() && !notices_missing {
            self.publish_offset(commit.offset.unwrap_or(stored));
            self.pending_halts.clear();
            self.pending_jobs.clear();
            return Ok(Vec::new());
        }
        if !commit.is_empty() {
            store.commit(&commit)?;
        }
        self.pending_halts.clear();
        self.pending_jobs.clear();
        self.publish_offset(commit.offset.unwrap_or(stored));
        if retention_due {
            self.last_retention = Some(now);
        }
        for item in &routed {
            self.deliver(item, now);
        }
        let marks = self.file_owed(&mut routed, &owed, wake, now);
        self.write_notices(&rows, &commit, &marks);
        Ok(routed)
    }

    /// Files the fix-queue rows of this pass (`routed`) and the rows still `owed` from earlier
    /// ones, then marks the filed ones in one transaction, and only then gives a person-only item
    /// today's person delivery. A row whose filing failed is not marked and stays owed; when the
    /// marking itself fails every row stays owed, and the next pass files them again (folding).
    /// Returns the marked rows.
    fn file_owed(
        &self,
        routed: &mut [Routed],
        owed: &[(String, AlertRow)],
        wake: WakeMode,
        now: Timestamp,
    ) -> Vec<(String, AlertRow)> {
        let project = &self.config.project;
        let mut marks: Vec<(String, AlertRow)> = Vec::new();
        let mut people: Vec<AlertRow> = Vec::new();
        let to_file = routed
            .iter()
            .filter(|item| item.deliveries.contains(&Delivery::FixQueue))
            .map(|item| (&item.key, &item.row))
            .chain(owed.iter().map(|(key, row)| (key, row)));
        for (key, row) in to_file {
            let outcome = file_alert(&*self.seams.fix_queue, project, row);
            if let FixQueueOutcome::Owed(error) = &outcome {
                log::warn!(
                    "supervision: filing {} ({}) of {project} in the fix queue: {error}; it is filed again next pass",
                    row.line.text,
                    row.line.key
                );
            }
            if let Some((marked, person)) = row_after_filing(row, &outcome, wake) {
                if person {
                    people.push(marked.clone());
                }
                marks.push((key.clone(), marked));
            }
        }
        if marks.is_empty() {
            return marks;
        }
        let Some(store) = &self.store else {
            return Vec::new();
        };
        if let Err(error) = store.commit(&RouterCommit {
            puts: marks.clone(),
            ..RouterCommit::default()
        }) {
            log::error!(
                "supervision: marking the fix-queue alerts of {project} filed: {error}; they are filed again next pass"
            );
            return Vec::new();
        }
        for item in routed.iter_mut() {
            if let Some((_, marked)) = marks.iter().find(|(key, _)| *key == item.key) {
                item.row = marked.clone();
            }
        }
        for row in &people {
            self.deliver_person(&row.line, now);
        }
        marks
    }

    fn deliver(&self, item: &Routed, now: Timestamp) {
        let project = &self.config.project;
        for delivery in &item.deliveries {
            match delivery {
                Delivery::Healer => self.seams.healer.alert(project, &item.row),
                Delivery::Environment => self.seams.environment.alert(project, &item.row),
                Delivery::Person => self.deliver_person(&item.row.line, now),
                // Filed after the commit, by `file_owed`.
                Delivery::FixQueue => {}
            }
        }
    }

    /// Today's person delivery: a desktop notification when no client is attached, and an inbox
    /// item.
    fn deliver_person(&self, line: &AlertLine, now: Timestamp) {
        let project = &self.config.project;
        if !self.seams.presence.client_attached(project) {
            self.seams.desktop.notify("bongos", &line.text);
        }
        let target = match &line.target {
            Target::Run(id) => format!("run:{id}"),
            _ => format!("project:{project}"),
        };
        let inbox = InboxAlert {
            kind: INBOX_KIND,
            target,
            summary: line.text.clone(),
            body: format!("{} ({})", line.text, line.key),
            at: now,
        };
        if let Err(error) = self.seams.inbox.deliver(project, &inbox) {
            log::error!("supervision: inbox item for {project}: {error}");
        }
    }

    /// Rewrites `notices.md` from the rows as the commit and then the fix-queue `marks` left
    /// them.
    fn write_notices(
        &self,
        before: &RouterRows,
        commit: &RouterCommit,
        marks: &[(String, AlertRow)],
    ) {
        let written = |key: &String| {
            commit.puts.iter().any(|(put, _)| put == key) || marks.iter().any(|(put, _)| put == key)
        };
        let mut rows: Vec<AlertRow> = before
            .alerts
            .iter()
            .filter(|(key, _)| !commit.deletes.contains(key) && !written(key))
            .map(|(_, row)| row.clone())
            .collect();
        rows.extend(
            commit
                .puts
                .iter()
                .filter(|(key, _)| !marks.iter().any(|(put, _)| put == key))
                .map(|(_, row)| row.clone()),
        );
        rows.extend(marks.iter().map(|(_, row)| row.clone()));
        if let Err(error) = write_atomic(&self.notices_path, render_notices(&rows).as_bytes()) {
            log::error!(
                "supervision: writing the notices of {}: {error}",
                self.config.project
            );
        }
    }
}

/// Whether `alerts.jsonl` was cut since the offset `stored` was written: the offset is past the
/// end, is not at a line start, or the last line before it has another `seq`.
fn was_cut(bytes: &[u8], stored: StoredOffset) -> bool {
    if stored.offset == 0 {
        return false;
    }
    let end = stored.offset as usize;
    if end > bytes.len() || bytes[end - 1] != b'\n' {
        return true;
    }
    let last = bytes[..end]
        .split(|byte| *byte == b'\n')
        .rev()
        .filter_map(|raw| std::str::from_utf8(raw).ok())
        .find_map(|text| AlertLine::from_json(text).ok());
    match last {
        Some(line) => line.seq != stored.seq,
        None => stored.seq != 0,
    }
}

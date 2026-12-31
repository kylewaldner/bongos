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
//! the item already filed. Filing blocks, so [`run_pass`] files with the router lock released
//! and takes it again to mark, marking only rows still owed as filed (a concurrent pass that
//! marked a row first wins; its double filing folds). Every pass also files the owed rows of
//! earlier passes. A person-only
//! item also gets today's person row and delivery (see [`crate::router::notices`]). While self-healing is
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
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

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

use crate::core::ports::ProjectPort;
use crate::router::notices::{FixQueueOutcome, file_alert, fire_alert_triggers, row_after_filing};
use crate::router::router_seams::{
    ClientPresence, DesktopNotifier, FixQueueFiler, INBOX_KIND, InboxAlert, InboxSink,
};
use crate::router::router_store::{RouterCommit, RouterRows, RouterStore, StoredOffset};
use crate::watch::watcher_host::{HostPaths, HostRecord, write_atomic};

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
pub(crate) struct RouterSeams {
    /// Whether healing is on for a run, and where the alerts for the healer and about the
    /// environment go.
    pub project: Arc<dyn ProjectPort>,
    pub presence: Arc<dyn ClientPresence>,
    pub desktop: Arc<dyn DesktopNotifier>,
    pub inbox: Arc<dyn InboxSink>,
    /// The fix queue watcher stops are filed in; [`crate::router::router_seams::FixQueueOff`] while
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

pub(crate) struct Router {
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
pub(crate) fn notices_path(state_dir: &Path) -> PathBuf {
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

    /// One whole pass of the timer whose epoch is `epoch`, at `now`; `live`: work of the project
    /// is live. Returns what was routed (and delivered). It files in the fix queue while `self`
    /// is borrowed, so a router shared behind a mutex runs its passes through [`run_pass`]
    /// instead, which files with the lock released.
    #[cfg(test)]
    pub fn pass(&mut self, epoch: u64, now: Timestamp, live: bool) -> Result<Vec<Routed>, String> {
        Ok(match self.route_pass(epoch, now, live)? {
            PassStep::Done(routed) => routed,
            PassStep::File(pending) => self.finish_pass(pending.file()),
        })
    }

    /// The first step of a pass: routes, commits the rows (fix-queue rows owed) and the offset,
    /// and delivers. When rows are to be filed in the fix queue it returns them, to be filed by
    /// [`PendingFilings::file`] (with no router lock held) and finished by
    /// [`Self::finish_pass`].
    pub fn route_pass(
        &mut self,
        epoch: u64,
        now: Timestamp,
        live: bool,
    ) -> Result<PassStep, String> {
        if self.sealed || epoch != self.epoch {
            return Ok(PassStep::Done(Vec::new()));
        }
        let Some(store) = self.store.clone() else {
            return Ok(PassStep::Done(Vec::new()));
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
        let healing = |run: &str| self.seams.project.healing_on(&project, run);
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
            return Ok(PassStep::Done(Vec::new()));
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
        // This pass's fix-queue rows, then the owed rows of earlier passes (never the same key:
        // `owed` leaves out every key the commit wrote).
        let to_file: Vec<(String, AlertRow)> = routed
            .iter()
            .filter(|item| item.deliveries.contains(&Delivery::FixQueue))
            .map(|item| (item.key.clone(), item.row.clone()))
            .chain(owed)
            .collect();
        let pending = PendingFilings {
            epoch,
            project,
            wake,
            now,
            filer: self.seams.fix_queue.clone(),
            to_file,
            routed,
        };
        if pending.to_file.is_empty() {
            return Ok(PassStep::Done(self.finish_pass(pending.file())));
        }
        Ok(PassStep::File(pending))
    }

    /// The last step of a pass, with the router lock held again after [`PendingFilings::file`]:
    /// marks the filed rows in one transaction, and only then gives a person-only item today's
    /// person delivery, then rewrites `notices.md`. A row is marked only while its stored row is
    /// still the owed row that was filed: a concurrent pass that marked it first (or retention
    /// that deleted it) wins, so nothing is marked or delivered twice. A row whose filing failed
    /// is not marked and stays owed; when the marking itself fails, or the pass went stale while
    /// filing, every row stays owed, and a later pass files them again (folding). `notices.md` is
    /// rewritten from the rows read again here, never from the pass's own earlier read, and not
    /// at all by a stale or sealed pass. Returns what was routed.
    pub fn finish_pass(&mut self, filed: FiledRows) -> Vec<Routed> {
        let FiledRows { pending, marks } = filed;
        let PendingFilings {
            epoch,
            project,
            now,
            mut routed,
            ..
        } = pending;
        // A stale or sealed pass writes nothing: the pass that took over owns `notices.md`.
        if self.sealed || epoch != self.epoch {
            log::info!(
                "supervision: the pass of {project} went stale while filing; its filed alerts are marked by a later pass"
            );
            return routed;
        }
        let Some(store) = self.store.clone() else {
            return routed;
        };
        // Read again under the lock: a concurrent pass may have marked rows (and rewritten
        // `notices.md`) since this pass read its rows, and `notices.md` must keep them.
        let current = match store.load() {
            Ok(current) => current,
            Err(error) => {
                log::error!(
                    "supervision: reading the alerts of {project} to mark them filed: {error}; they are filed again next pass"
                );
                return routed;
            }
        };
        if marks.is_empty() {
            self.write_notices(&current, &RouterCommit::default(), &[]);
            return routed;
        }
        let marks: Vec<Mark> = marks
            .into_iter()
            .filter(|mark| {
                current
                    .alerts
                    .iter()
                    .any(|(key, row)| *key == mark.key && *row == mark.filed)
            })
            .collect();
        let puts: Vec<(String, AlertRow)> = marks
            .iter()
            .map(|mark| (mark.key.clone(), mark.marked.clone()))
            .collect();
        if puts.is_empty() {
            self.write_notices(&current, &RouterCommit::default(), &[]);
            return routed;
        }
        if let Err(error) = store.commit(&RouterCommit {
            puts: puts.clone(),
            ..RouterCommit::default()
        }) {
            log::error!(
                "supervision: marking the fix-queue alerts of {project} filed: {error}; they are filed again next pass"
            );
            self.write_notices(&current, &RouterCommit::default(), &[]);
            return routed;
        }
        for item in routed.iter_mut() {
            if let Some((_, marked)) = puts.iter().find(|(key, _)| *key == item.key) {
                item.row = marked.clone();
            }
        }
        for mark in marks.iter().filter(|mark| mark.person) {
            self.deliver_person(&mark.marked.line, now);
        }
        self.write_notices(&current, &RouterCommit::default(), &puts);
        routed
    }

    fn deliver(&self, item: &Routed, now: Timestamp) {
        let project = &self.config.project;
        for delivery in &item.deliveries {
            match delivery {
                Delivery::Healer => self.seams.project.alert_healer(project, &item.row),
                Delivery::Environment => self.seams.project.alert_environment(project, &item.row),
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
            self.seams
                .desktop
                .notify(INBOX_KIND, &line.key, "bongos", &line.text);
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

/// What [`Router::route_pass`] leaves to do.
pub(crate) enum PassStep {
    /// The pass is over; what was routed.
    Done(Vec<Routed>),
    /// Rows to file in the fix queue before the pass finishes.
    File(PendingFilings),
}

/// The fix-queue filings of a pass whose rows are committed (owed). Filing blocks (it may reach
/// a remote queue), so [`Self::file`] runs with no router lock held: the UI thread takes that
/// lock and must never wait on a filing.
pub struct PendingFilings {
    epoch: u64,
    project: String,
    wake: WakeMode,
    now: Timestamp,
    filer: Arc<dyn FixQueueFiler>,
    /// This pass's fix-queue rows and the owed rows of earlier passes, each key once.
    to_file: Vec<(String, AlertRow)>,
    routed: Vec<Routed>,
}

/// One filed row: the owed row filed, the row it becomes and whether it gets today's person
/// delivery.
struct Mark {
    key: String,
    filed: AlertRow,
    marked: AlertRow,
    person: bool,
}

/// The filings of a pass done, for [`Router::finish_pass`].
pub struct FiledRows {
    pending: PendingFilings,
    marks: Vec<Mark>,
}

impl PendingFilings {
    /// Files every row, in order. A row whose filing failed gets no mark and stays owed.
    pub fn file(self) -> FiledRows {
        let project = &self.project;
        let mut marks = Vec::new();
        // Each alert this pass routed fires the project's own triggers once, before its route is
        // filed; the owed rows of earlier passes fired theirs then.
        for item in &self.routed {
            fire_alert_triggers(&*self.filer, project, &item.row);
        }
        for (key, row) in &self.to_file {
            let outcome = file_alert(&*self.filer, project, row);
            if let FixQueueOutcome::Owed(error) = &outcome {
                log::warn!(
                    "supervision: filing {} ({}) of {project} in the fix queue: {error}; it is filed again next pass",
                    row.line.text,
                    row.line.key
                );
            }
            if let Some((marked, person)) = row_after_filing(row, &outcome, self.wake) {
                marks.push(Mark {
                    key: key.clone(),
                    filed: row.clone(),
                    marked,
                    person,
                });
            }
        }
        FiledRows {
            pending: self,
            marks,
        }
    }
}

/// One pass of the router behind `router`, as [`Router::pass`], but filing in the fix queue with
/// the lock released: routing and committing under the lock, filing without it, and marking
/// under it again.
pub(crate) fn run_pass(
    router: &Mutex<Router>,
    epoch: u64,
    now: Timestamp,
    live: bool,
) -> Result<Vec<Routed>, String> {
    let step = lock_router(router).route_pass(epoch, now, live)?;
    Ok(match step {
        PassStep::Done(routed) => routed,
        PassStep::File(pending) => {
            let filed = pending.file();
            lock_router(router).finish_pass(filed)
        }
    })
}

/// Locks `router`, also after a pass panicked under the lock.
pub(crate) fn lock_router(router: &Mutex<Router>) -> MutexGuard<'_, Router> {
    router.lock().unwrap_or_else(|error| error.into_inner())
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

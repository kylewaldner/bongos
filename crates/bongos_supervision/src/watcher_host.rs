//! The watcher host: one process per project that runs the watchers over the snapshot the writer
//! leaves in `state/watchers/snapshot.json` and appends what they raise to
//! `state/watchers/alerts.jsonl`. It only reads the project (the declarations at master's verified
//! commit, the snapshot) and never writes run state.
//!
//! Everything outside the pass (the declarations, the live probes, the scripts, the desktop and
//! the clock) comes in through a seam, so the host runs in a test with no process of its own.
//!
//! Each pass: the declarations in force, the snapshot, each due watcher in turn, its lines appended
//! with `sync_data`, then its state saved atomically to `state/watchers/state/<name>.json`. A
//! watcher's state is saved only once its lines are durable, so a crash between the two repeats a
//! line (marked `again`) and never loses one. After the pass `host.json` is rewritten and
//! [`host_exit::decide`] says whether the host stays.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead as _, BufReader, Write as _};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::time::Duration;

use bongos_supervision_model::alert::AlertLine;
use bongos_supervision_model::host_exit::{self, Decision};
use bongos_supervision_model::pass::{self, Inputs, Line, Thresholds, WatcherState};
use bongos_supervision_model::snapshot::{Snapshot, Timestamp, Writer};
use bongos_supervision_model::watchers::{Builtin, Declaration, Severity, Target, To};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::watcher_folder;
use crate::watcher_scripts::{self, ScriptJob, ScriptRunner};

/// The files of the watcher host, under `<project folder>/state/watchers`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostPaths {
    pub dir: PathBuf,
}

impl HostPaths {
    /// The paths under the project's state folder `state_dir`.
    pub fn new(state_dir: &Path) -> Self {
        Self {
            dir: state_dir.join("watchers"),
        }
    }

    pub fn lock(&self) -> PathBuf {
        self.dir.join("host.lock")
    }

    pub fn host_json(&self) -> PathBuf {
        self.dir.join("host.json")
    }

    pub fn snapshot(&self) -> PathBuf {
        self.dir.join("snapshot.json")
    }

    pub fn alerts(&self) -> PathBuf {
        self.dir.join("alerts.jsonl")
    }

    pub fn states(&self) -> PathBuf {
        self.dir.join("state")
    }

    pub fn state(&self, watcher: &str) -> PathBuf {
        self.states().join(format!("{watcher}.json"))
    }

    /// The private scratch directory of a script, deleted after each pass.
    pub fn scratch(&self, watcher: &str) -> PathBuf {
        self.dir.join("scratch").join(watcher)
    }
}

/// Why the host did not start.
#[derive(Debug)]
pub enum StartError {
    /// Another watcher host holds `host.lock`.
    Held,
    Io(String),
}

impl std::fmt::Display for StartError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StartError::Held => formatter.write_str("another watcher host holds the lock"),
            StartError::Io(message) => formatter.write_str(message),
        }
    }
}

/// The exclusive lock of the one watcher host of a project: `flock(LOCK_EX | LOCK_NB)` on
/// `host.lock`, released when the file is closed or the process dies.
pub struct HostLock {
    _file: File,
}

impl HostLock {
    pub fn acquire(path: &Path) -> Result<HostLock, StartError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| io_error(parent, error))?;
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .map_err(|error| io_error(path, error))?;
        lock_exclusive(&file).map_err(|error| match error {
            Some(error) => io_error(path, error),
            None => StartError::Held,
        })?;
        Ok(HostLock { _file: file })
    }
}

#[cfg(unix)]
fn lock_exclusive(file: &File) -> Result<(), Option<io::Error>> {
    use std::os::unix::io::AsRawFd as _;
    // SAFETY: `flock` only reads the descriptor, which `file` keeps open for the call.
    let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if result == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::EWOULDBLOCK) {
        Err(None)
    } else {
        Err(Some(error))
    }
}

#[cfg(not(unix))]
fn lock_exclusive(_file: &File) -> Result<(), Option<io::Error>> {
    Err(Some(io::Error::new(
        io::ErrorKind::Unsupported,
        "the watcher host runs on Unix only",
    )))
}

fn io_error(path: &Path, error: io::Error) -> StartError {
    StartError::Io(format!("{}: {error}", path.display()))
}

/// `host.json`: who the host is and when it last passed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostRecord {
    pub pid: u32,
    pub start_time: u64,
    pub last_pass: Option<Timestamp>,
    pub bongos_version: String,
}

/// What the host saves for one watcher: the built-in state, and a script's own state.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WatcherRecord {
    pub state: WatcherState,
    pub script: Value,
}

/// Reads the project's watcher files at master's verified commit.
pub trait DefinitionReader {
    /// Every file under `watchers/` (declarations and scripts), text by path relative to the
    /// definitions folder. Empty when no commit is verified yet.
    fn watcher_files(&mut self) -> Result<BTreeMap<String, String>, String>;
}

/// What the host reads live.
pub trait Probe {
    /// Whether the snapshot's writer process still exists.
    fn writer_alive(&self, writer: &Writer) -> bool;
    /// The free space and the mounts the snapshot's locations and drives need.
    fn inputs(&self, snapshot: &Snapshot) -> Inputs;
}

/// Shows one desktop notification (`title`, `body`).
pub type Notify = Box<dyn FnMut(&str, &str)>;

/// Runs one built-in watcher; [`pass::pass`] unless a test replaces it.
pub type BuiltinPass = Box<
    dyn Fn(Builtin, &Snapshot, &mut WatcherState, &Thresholds, &Inputs, Timestamp) -> Vec<Line>,
>;

/// Called once a watcher's lines are durable and before its state is saved; `true` stops the
/// pass there, as a crash would.
pub type FaultPoint = Box<dyn FnMut(&str) -> bool>;

/// What the host is told at start.
#[derive(Debug, Clone, PartialEq)]
pub struct HostConfig {
    pub thresholds: Thresholds,
    /// `watch.script_seconds`.
    pub script_timeout: Duration,
    pub pid: u32,
    pub start_time: u64,
    pub bongos_version: String,
}

/// The seams of a host.
pub struct Seams {
    pub reader: Box<dyn DefinitionReader>,
    pub probe: Box<dyn Probe>,
    pub scripts: Box<dyn ScriptRunner>,
    pub notify: Notify,
}

/// What one pass did.
#[derive(Debug, Clone, PartialEq)]
pub struct PassReport {
    /// The lines appended, in order.
    pub lines: Vec<AlertLine>,
    /// The watchers that ran (or failed), in order.
    pub ran: Vec<String>,
    pub decision: Decision,
}

/// Why a pass stopped early.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PassError {
    /// The fault point stopped it after the lines of this watcher.
    Fault(String),
    Io(String),
}

impl std::fmt::Display for PassError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PassError::Fault(watcher) => write!(formatter, "stopped after the lines of {watcher}"),
            PassError::Io(message) => formatter.write_str(message),
        }
    }
}

/// The built-ins that probe the machine themselves; they keep running on a stale snapshot.
fn probes_live(builtin: Builtin) -> bool {
    matches!(
        builtin,
        Builtin::DeadProcess | Builtin::LowDisk | Builtin::MissingDrive
    )
}

pub struct WatcherHost {
    paths: HostPaths,
    config: HostConfig,
    _lock: HostLock,
    seams: Seams,
    builtin_pass: BuiltinPass,
    fault: Option<FaultPoint>,
    records: BTreeMap<String, WatcherRecord>,
    /// The project's last `seq`, from the alert log.
    seq: u64,
    /// The repeat state of the host's own lines ("watcher <name> failed").
    failures: WatcherState,
    last_run: BTreeMap<String, Timestamp>,
    /// Each declared watcher's interval in milliseconds, as of the last pass.
    intervals: BTreeMap<String, Timestamp>,
    /// The last watcher files read, kept when a later read fails.
    last_files: Option<BTreeMap<String, String>>,
    /// When the routed prefix of the alert log was last considered for cutting (the first pass
    /// counts).
    last_truncated: Option<Timestamp>,
    /// The snapshot offset the last cut used; the same offset again is stale, not new.
    last_cut_offset: Option<u64>,
}

impl WatcherHost {
    /// Takes the lock (a second host gets [`StartError::Held`]), loads every saved watcher state
    /// and the alert log: the log's last `seq` continues, and a line a watcher appended after its
    /// state was last saved is replayed into that state, so the line repeats as `again`.
    pub fn start(paths: HostPaths, config: HostConfig, seams: Seams) -> Result<Self, StartError> {
        let lock = HostLock::acquire(&paths.lock())?;
        fs::create_dir_all(paths.states()).map_err(|error| io_error(&paths.states(), error))?;
        let mut records = BTreeMap::new();
        if let Ok(entries) = fs::read_dir(paths.states()) {
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(name) = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| name.strip_suffix(".json"))
                else {
                    continue;
                };
                if let Some(record) = fs::read_to_string(&path)
                    .ok()
                    .and_then(|text| serde_json::from_str::<WatcherRecord>(&text).ok())
                {
                    records.insert(name.to_string(), record);
                }
            }
        }
        trim_torn_line(&paths.alerts())?;
        let mut seq = 0;
        let mut failures = WatcherState::default();
        if let Ok(file) = File::open(paths.alerts()) {
            for text in BufReader::new(file).lines().map_while(Result::ok) {
                // A line cut short by a crash is not a line.
                let Ok(line) = AlertLine::from_json(&text) else {
                    continue;
                };
                seq = seq.max(line.seq);
                if line.key == format!("watcher:{}", line.watcher) {
                    // The host's own "watcher <name> failed" line repeats from its own state.
                    replay(&mut failures, &line);
                    continue;
                }
                let record: &mut WatcherRecord = records.entry(line.watcher.clone()).or_default();
                if line.seq > record.state.seq {
                    replay(&mut record.state, &line);
                }
            }
        }
        Ok(Self {
            paths,
            config,
            _lock: lock,
            seams,
            builtin_pass: Box::new(pass::pass),
            fault: None,
            records,
            seq,
            failures,
            last_run: BTreeMap::new(),
            intervals: BTreeMap::new(),
            last_files: None,
            last_truncated: None,
            last_cut_offset: None,
        })
    }

    /// Replaces how a built-in runs (tests).
    pub fn with_builtin_pass(mut self, builtin_pass: BuiltinPass) -> Self {
        self.builtin_pass = builtin_pass;
        self
    }

    /// Sets the fault point (tests).
    pub fn with_fault(mut self, fault: FaultPoint) -> Self {
        self.fault = Some(fault);
        self
    }

    pub fn paths(&self) -> &HostPaths {
        &self.paths
    }

    /// The declarations in force now: the shipped ones under the project's at the verified commit.
    /// A read that fails keeps the last files read (the shipped ones before any).
    fn declarations(&mut self) -> (BTreeMap<String, Declaration>, BTreeMap<String, String>) {
        match self.seams.reader.watcher_files() {
            Ok(files) => self.last_files = Some(files),
            Err(error) => log::warn!("watchers: could not read the declarations: {error}"),
        }
        let files = self.last_files.clone().unwrap_or_default();
        let (declarations, problems) = watcher_folder::effective(&files);
        for (name, problem) in problems {
            log::warn!("watchers: the declaration {name} is not used: {problem}");
        }
        (declarations, files)
    }

    fn read_snapshot(&self) -> Option<Snapshot> {
        let text = fs::read_to_string(self.paths.snapshot()).ok()?;
        match Snapshot::from_json(&text) {
            Ok(snapshot) => Some(snapshot),
            Err(error) => {
                log::warn!("watchers: the snapshot cannot be read: {error}");
                None
            }
        }
    }

    fn interval_ms(&self, declaration: &Declaration) -> Timestamp {
        declaration
            .interval_seconds
            .unwrap_or(self.config.thresholds.interval_seconds) as Timestamp
            * 1000
    }

    /// How long to wait after a pass at `now` before the next: until the first watcher is due,
    /// never below `floor` and never above the default interval (so the definitions are re-read).
    pub fn next_wait(&self, now: Timestamp, floor: Duration) -> Duration {
        let cap = Duration::from_secs(self.config.thresholds.interval_seconds).max(floor);
        self.intervals
            .iter()
            .map(|(name, interval)| {
                let due = self.last_run.get(name).map_or(now, |last| last + interval);
                Duration::from_millis((due - now).max(0) as u64)
            })
            .min()
            .map_or(cap, |wait| wait.clamp(floor, cap))
    }

    /// One pass at `now`.
    pub fn pass(&mut self, now: Timestamp) -> Result<PassReport, PassError> {
        let (declarations, files) = self.declarations();
        let mut snapshot = self.read_snapshot();
        let writer_alive = snapshot
            .as_ref()
            .is_some_and(|snapshot| self.seams.probe.writer_alive(&snapshot.writer));
        if let Some(snapshot) = snapshot.as_mut() {
            snapshot.writer.gone = !writer_alive;
        }
        let stale = snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.live && !writer_alive);
        // Only a watcher that can run this pass sets the wait: with no snapshot, or a stale one,
        // the others are skipped and never get a run time, so they must not pull the wait down.
        self.intervals = declarations
            .iter()
            .filter(|(_, declaration)| {
                snapshot.is_some() && !(stale && !declaration.builtin().is_some_and(probes_live))
            })
            .map(|(name, declaration)| (name.clone(), self.interval_ms(declaration)))
            .collect();
        // The enabled `stall` declaration, which the overrun pass defers to.
        let stall = declarations
            .values()
            .find(|declaration| declaration.builtin() == Some(Builtin::Stall))
            .cloned();
        let mut inputs: Option<Inputs> = None;
        let mut report = PassReport {
            lines: Vec::new(),
            ran: Vec::new(),
            decision: Decision::Stay,
        };
        if let Some(snapshot) = &snapshot {
            for (name, declaration) in &declarations {
                let interval = self.interval_ms(declaration);
                if self
                    .last_run
                    .get(name)
                    .is_some_and(|last| now - last < interval)
                {
                    continue;
                }
                let builtin = declaration.builtin();
                if stale && !builtin.is_some_and(probes_live) {
                    continue;
                }
                self.last_run.insert(name.clone(), now);
                report.ran.push(name.clone());
                let record = self.records.get(name).cloned().unwrap_or_default();
                let outcome = match builtin {
                    Some(builtin) => {
                        let inputs =
                            inputs.get_or_insert_with(|| self.seams.probe.inputs(snapshot));
                        self.run_builtin(
                            builtin,
                            declaration,
                            stall.as_ref(),
                            snapshot,
                            record,
                            inputs,
                            now,
                        )
                    }
                    None => self.run_script(name, declaration, snapshot, record, &files, now),
                };
                match outcome {
                    Ok((lines, mut record)) => {
                        record.state.seq = self.seq;
                        let mut alerts =
                            pass::finalize(lines, &mut record.state, &self.config.thresholds, now);
                        self.seq = record.state.seq;
                        mark_notified(&mut alerts, writer_alive);
                        self.append(&alerts)?;
                        self.notify(&alerts);
                        if let Some(fault) = self.fault.as_mut()
                            && fault(name)
                        {
                            return Err(PassError::Fault(name.clone()));
                        }
                        // Kept before the save, so a failed save still leaves the next pass
                        // seeing the line as a repeat, not a new one to announce again.
                        let saved = self.save_state(name, &record);
                        self.records.insert(name.clone(), record);
                        report.lines.extend(alerts);
                        saved?;
                    }
                    Err(reason) => {
                        log::warn!("watchers: {name} failed: {reason}");
                        let mut alerts = self.failure_line(name, &reason, now);
                        mark_notified(&mut alerts, writer_alive);
                        self.append(&alerts)?;
                        self.notify(&alerts);
                        report.lines.extend(alerts);
                    }
                }
            }
        }
        report.decision = host_exit::decide(
            snapshot.as_ref(),
            writer_alive,
            now,
            self.config.thresholds.linger_minutes,
            self.config.thresholds.handover_timeout_seconds,
        );
        if let Some(snapshot) = &snapshot
            && writer_alive
        {
            self.truncate_routed(snapshot.alerts_offset, snapshot.alerts_seq, now);
        }
        self.write_host_json(now)?;
        Ok(report)
    }

    fn run_builtin(
        &self,
        builtin: Builtin,
        declaration: &Declaration,
        stall: Option<&Declaration>,
        snapshot: &Snapshot,
        mut record: WatcherRecord,
        inputs: &Inputs,
        now: Timestamp,
    ) -> Result<(Vec<Line>, WatcherRecord), String> {
        let mut thresholds = self.config.thresholds.for_declaration(declaration);
        if builtin == Builtin::Overrun {
            // The overrun pass leaves a stalled run to the stall key, with the stall watcher's
            // own bound, while that watcher is enabled.
            thresholds.stall_enabled = stall.is_some();
            if let Some(stall) = stall {
                thresholds.stall_minutes = self
                    .config
                    .thresholds
                    .for_declaration(stall)
                    .stall_minutes;
            }
        }
        let filtered = pass::filtered(snapshot, &declaration.filter());
        let builtin_pass = &self.builtin_pass;
        let lines = catch_unwind(AssertUnwindSafe(|| {
            builtin_pass(
                builtin,
                &filtered,
                &mut record.state,
                &thresholds,
                inputs,
                now,
            )
        }))
        .map_err(|panic| format!("it panicked: {}", panic_text(panic.as_ref())))?;
        Ok((lines, record))
    }

    fn run_script(
        &mut self,
        name: &str,
        declaration: &Declaration,
        snapshot: &Snapshot,
        mut record: WatcherRecord,
        files: &BTreeMap<String, String>,
        now: Timestamp,
    ) -> Result<(Vec<Line>, WatcherRecord), String> {
        let program = declaration.program.clone().unwrap_or_default();
        let Some(text) = files.get(&program) else {
            return Err(format!(
                "its script {program} is not in the verified definitions"
            ));
        };
        let filtered = pass::filtered(snapshot, &declaration.filter());
        let input = json!({
            "snapshot": filtered,
            "state": record.script,
            "now": now,
            "thresholds": declaration.thresholds,
        });
        let dir = self.paths.scratch(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).map_err(|error| format!("{}: {error}", dir.display()))?;
        let job = ScriptJob {
            watcher: name.to_string(),
            program,
            script: text.clone(),
            input,
            dir: dir.clone(),
            timeout: self.config.script_timeout,
        };
        let scripts = &mut self.seams.scripts;
        let result = catch_unwind(AssertUnwindSafe(|| scripts.run(&job)))
            .unwrap_or_else(|panic| Err(format!("it panicked: {}", panic_text(panic.as_ref()))));
        if let Err(error) = fs::remove_dir_all(&dir) {
            log::warn!("watchers: could not delete {}: {error}", dir.display());
        }
        let result = watcher_scripts::read_result(&result?)?;
        let to = declaration.to.unwrap_or(To::Person);
        // `watcher:<name>` is the host's own key for "watcher failed"; a script's line may not use
        // it, or a restart could not tell the two apart.
        if let Some(line) = result
            .lines
            .iter()
            .find(|line| line.key.starts_with("watcher:"))
        {
            return Err(format!(
                "its result has a line with the reserved key {}",
                line.key
            ));
        }
        let lines = result
            .lines
            .into_iter()
            .map(|line| Line {
                watcher: name.to_string(),
                kind: line.kind,
                key: line.key,
                target: line.target,
                severity: line.kind,
                to,
                text: line.text,
                at: now,
                late: false,
            })
            .collect();
        record.script = result.state;
        Ok((lines, record))
    }

    /// The host's own alert that watcher `name` failed this pass.
    fn failure_line(&mut self, name: &str, reason: &str, now: Timestamp) -> Vec<AlertLine> {
        let line = Line {
            watcher: name.to_string(),
            kind: Severity::Alert,
            key: format!("watcher:{name}"),
            target: Target::Project,
            severity: Severity::Alert,
            to: To::Person,
            text: format!("watcher {name} failed: {reason}"),
            at: now,
            late: false,
        };
        self.failures.seq = self.seq;
        let alerts = pass::finalize(vec![line], &mut self.failures, &self.config.thresholds, now);
        self.seq = self.failures.seq;
        alerts
    }

    /// Appends `lines` to the alert log and makes them durable.
    fn append(&self, lines: &[AlertLine]) -> Result<(), PassError> {
        append_lines(&self.paths.alerts(), lines)
    }

    fn save_state(&self, name: &str, record: &WatcherRecord) -> Result<(), PassError> {
        let text =
            serde_json::to_string(record).map_err(|error| PassError::Io(error.to_string()))?;
        write_atomic(&self.paths.state(name), text.as_bytes())
    }

    fn write_host_json(&self, now: Timestamp) -> Result<(), PassError> {
        let record = HostRecord {
            pid: self.config.pid,
            start_time: self.config.start_time,
            last_pass: Some(now),
            bongos_version: self.config.bongos_version.clone(),
        };
        let text =
            serde_json::to_string(&record).map_err(|error| PassError::Io(error.to_string()))?;
        write_atomic(&self.paths.host_json(), text.as_bytes())
    }

    /// Shows one desktop notification for each line [`mark_notified`] marked.
    fn notify(&mut self, lines: &[AlertLine]) {
        for line in lines.iter().filter(|line| line.notified) {
            (self.seams.notify)(&format!("bongos watcher {}", line.watcher), &line.text);
        }
    }

    /// Once a day cuts the part of the alert log the router has routed (the snapshot's
    /// `alerts_offset`), keeping the last routed line so the log's last `seq` survives. The
    /// router sees the cut by itself (see [`crate::alert_router`]). Only this host appends to
    /// the log while it runs, so no line of its own is lost to the rewrite. The offset counts
    /// only if the line ending at it in the file now has `seq` (the offset may have been measured
    /// in an earlier generation of the file); the caller cuts only while the writer is alive.
    fn truncate_routed(&mut self, offset: u64, seq: u64, now: Timestamp) {
        const DAY: Timestamp = 86_400_000;
        let last = *self.last_truncated.get_or_insert(now);
        if now - last < DAY {
            return;
        }
        self.last_truncated = Some(now);
        if offset == 0 || self.last_cut_offset == Some(offset) {
            return;
        }
        let path = self.paths.alerts();
        let Ok(bytes) = fs::read(&path) else {
            return;
        };
        let end = offset as usize;
        if end > bytes.len() || bytes[end - 1] != b'\n' {
            return;
        }
        let cut = bytes[..end - 1]
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |index| index + 1);
        let last = std::str::from_utf8(&bytes[cut..end - 1])
            .ok()
            .and_then(|text| AlertLine::from_json(text).ok());
        if last.is_none_or(|line| line.seq != seq) {
            return;
        }
        if cut == 0 {
            return;
        }
        self.last_cut_offset = Some(offset);
        if let Err(error) = write_atomic(&path, &bytes[cut..]) {
            log::warn!("watchers: cutting the routed alerts: {error}");
        }
    }
}

/// With no writer live nobody routes the alerts, so each new alert to the person is shown as one
/// desktop notification, and its line says so (`notified`) for the router that reads it later. A
/// repeat (`again`) and a report are not.
fn mark_notified(lines: &mut [AlertLine], writer_alive: bool) {
    if writer_alive {
        return;
    }
    for line in lines
        .iter_mut()
        .filter(|line| line.to == To::Person && line.severity == Severity::Alert && !line.again)
    {
        line.notified = true;
    }
}

/// Appends `lines` to the alert log at `path` and makes them durable.
pub(crate) fn append_lines(path: &Path, lines: &[AlertLine]) -> Result<(), PassError> {
    if lines.is_empty() {
        return Ok(());
    }
    let io = |error: io::Error| PassError::Io(format!("{}: {error}", path.display()));
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(io)?;
    }
    let mut text = String::new();
    for line in lines {
        text.push_str(&line.to_json());
        text.push('\n');
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(io)?;
    file.write_all(text.as_bytes()).map_err(io)?;
    file.sync_data().map_err(io)
}

/// The last `seq` of the alert log at `path`, 0 when it has no line.
pub(crate) fn last_seq(path: &Path) -> u64 {
    let Ok(file) = File::open(path) else {
        return 0;
    };
    BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .filter_map(|text| AlertLine::from_json(&text).ok())
        .map(|line| line.seq)
        .max()
        .unwrap_or(0)
}

/// Cuts a last line a crash left without its newline, so the next append starts a fresh line
/// instead of gluing onto it.
pub(crate) fn trim_torn_line(path: &Path) -> Result<(), StartError> {
    let Ok(bytes) = fs::read(path) else {
        return Ok(());
    };
    if bytes.is_empty() || bytes.ends_with(b"\n") {
        return Ok(());
    }
    let keep = bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |index| index + 1);
    let file = OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(|error| io_error(path, error))?;
    file.set_len(keep as u64)
        .and_then(|()| file.sync_data())
        .map_err(|error| io_error(path, error))
}

/// Records in `state` a line appended after the state was saved, so the same wake within the
/// repeat window is `again`.
fn replay(state: &mut WatcherState, line: &AlertLine) {
    if !line.again {
        state
            .last_woke
            .insert(format!("{}@{}", line.key, line.target.id()), line.at);
    }
    state.seq = line.seq;
}

fn panic_text(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|text| text.to_string())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "no message".to_string())
}

/// Writes `bytes` to `path` through a temporary file in the same directory, synced, then renamed
/// over it.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), PassError> {
    let io = |error: io::Error| PassError::Io(format!("{}: {error}", path.display()));
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(io)?;
    }
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temporary = path.with_file_name(format!(".{file_name}.tmp"));
    let mut file = File::create(&temporary).map_err(io)?;
    file.write_all(bytes).map_err(io)?;
    file.sync_all().map_err(io)?;
    drop(file);
    fs::rename(&temporary, path).map_err(io)
}

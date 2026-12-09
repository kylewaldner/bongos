//! The call log of the IDE MCP server.
//!
//! [`McpLog`] is a plain thread-safe store rather than a gpui entity, because connections record
//! their calls from background tasks. Clones share one log. Its events ([`McpLogEvent`]) go out on
//! the channel returned by [`McpLog::open`], the way [`crate::McpServer`] reports connection
//! events, so the server and the log view can follow it from anywhere.
//!
//! Every entry of this session stays in memory. On disk the log is `<data dir>/mcp/log.jsonl`
//! (directory 0700, file 0600), one JSON entry per line. The first instance on a data dir takes an
//! exclusive `flock` on `mcp/log.lock`, held until its last clone is dropped. At open it loads the
//! file, skipping lines that do not parse (a line torn by a crash mid-append), keeps the last
//! [`KEPT_ENTRIES`], and rewrites the file atomically when it trimmed or skipped anything. Another
//! instance on the same data dir cannot take the lock and stays memory-only: it never reads or
//! writes the file.
//!
//! [`McpLog::record`] assigns `seq` (one more than the last, ignoring the caller's), stamps `at`
//! from the injected [`Clock`], and truncates an `arguments`, `result` or `error` field whose JSON
//! is over [`LogEntry::MAX_FIELD_BYTES`] to a string ending in a visible marker. One lock covers
//! numbering, the memory list and the append, so memory order, file order and `seq` order agree.
//! A failed append keeps the entry in memory, remembers the first error for the log view and
//! sends [`McpLogEvent::AppendFailed`] once; later entries still try to append.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write as _};
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_mcp_model::{Clock, LogEntry, LogFlags, LogSession};
use parking_lot::Mutex;
use serde_json::{Value, json};
use smol::channel::{Receiver, Sender};

use crate::PeerInfo;

/// The directory, under the data dir, that holds the log.
pub const LOG_DIR: &str = "mcp";
/// The log file inside [`LOG_DIR`].
pub const LOG_FILE: &str = "log.jsonl";
const LOCK_FILE: &str = "log.lock";
const TEMP_FILE: &str = "log.jsonl.tmp";
/// How many entries the file keeps across sessions.
pub const KEPT_ENTRIES: usize = 1000;
/// Undelivered events beyond this many are dropped.
pub const EVENT_CAPACITY: usize = 1024;

const TRUNCATION_MARKER: &str = "… [truncated, ";
const TRUNCATION_MARKER_END: &str = " bytes]";

/// What happened to the log.
#[derive(Clone, Debug, PartialEq)]
pub enum McpLogEvent {
    /// An entry was stored, as stored.
    Recorded(LogEntry),
    /// The first failed append of this session, with its error.
    AppendFailed(String),
}

/// Where appended lines go; a seam so tests can make appends fail.
trait AppendSink: Send {
    fn append(&mut self, bytes: &[u8]) -> io::Result<()>;
}

impl AppendSink for File {
    fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.write_all(bytes)?;
        self.flush()
    }
}

struct State {
    entries: Vec<LogEntry>,
    next_seq: u64,
    sink: Option<Box<dyn AppendSink>>,
    /// The file may end in a partial line, so the next append starts on a new line.
    torn: bool,
    append_error: Option<String>,
}

struct Inner {
    state: Mutex<State>,
    clock: Arc<dyn Clock + Send + Sync>,
    events: Sender<McpLogEvent>,
    path: PathBuf,
    memory_only: bool,
    /// Holds the `flock`; closing it on drop releases the lock.
    _lock: Option<File>,
}

/// The call log store. Clones share the same log.
#[derive(Clone)]
pub struct McpLog {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for McpLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpLog")
            .field("path", &self.inner.path)
            .field("memory_only", &self.inner.memory_only)
            .field("entries", &self.inner.state.lock().entries.len())
            .finish()
    }
}

struct Opened {
    lock: File,
    entries: Vec<LogEntry>,
    sink: File,
    torn: bool,
}

impl McpLog {
    /// Opens the log of `data_dir`. It never fails: when the file cannot be used the log is
    /// memory-only, with the reason in [`Self::append_error`] unless another instance holds the
    /// lock. Returns the event stream, which drops events while it holds [`EVENT_CAPACITY`]
    /// undelivered ones.
    pub fn open(
        data_dir: &Path,
        clock: Arc<dyn Clock + Send + Sync>,
    ) -> (Self, Receiver<McpLogEvent>) {
        let directory = data_dir.join(LOG_DIR);
        let path = directory.join(LOG_FILE);
        let (opened, append_error) = match open_file(&directory) {
            Ok(opened) => (opened, None),
            Err(error) => {
                log::error!("mcp log: cannot use {}: {error:#}", path.display());
                (None, Some(error.to_string()))
            }
        };
        let memory_only = opened.is_none();
        let (lock, entries, sink, torn) = match opened {
            Some(opened) => (
                Some(opened.lock),
                opened.entries,
                Some(Box::new(opened.sink) as Box<dyn AppendSink>),
                opened.torn,
            ),
            None => (None, Vec::new(), None, false),
        };
        let next_seq = entries.iter().map(|entry| entry.seq).max().unwrap_or(0) + 1;
        let (events, receiver) = smol::channel::bounded(EVENT_CAPACITY);
        let log = Self {
            inner: Arc::new(Inner {
                state: Mutex::new(State {
                    entries,
                    next_seq,
                    sink,
                    torn,
                    append_error,
                }),
                clock,
                events,
                path,
                memory_only,
                _lock: lock,
            }),
        };
        (log, receiver)
    }

    /// A log kept in memory only, which never touches a file: the engine host's, whose window
    /// keeps the file.
    pub fn memory_only(clock: Arc<dyn Clock + Send + Sync>) -> (Self, Receiver<McpLogEvent>) {
        let (events, receiver) = smol::channel::bounded(EVENT_CAPACITY);
        let log = Self {
            inner: Arc::new(Inner {
                state: Mutex::new(State {
                    entries: Vec::new(),
                    next_seq: 1,
                    sink: None,
                    torn: false,
                    append_error: None,
                }),
                clock,
                events,
                path: PathBuf::new(),
                memory_only: true,
                _lock: None,
            }),
        };
        (log, receiver)
    }

    /// Stores `entry` and appends it to the file. The caller's `seq` and `at` are replaced; see
    /// the module documentation. Returns the entry as stored.
    pub fn record(&self, mut entry: LogEntry) -> LogEntry {
        let mut state = self.inner.state.lock();
        entry.seq = state.next_seq;
        state.next_seq += 1;
        entry.at = self.inner.clock.now_millis();
        truncate_fields(&mut entry);

        let first_error = match append(&mut state, &entry) {
            Ok(()) => None,
            Err(error) => {
                log::warn!("mcp log: cannot append entry {}: {error}", entry.seq);
                match state.append_error {
                    Some(_) => None,
                    None => {
                        let message = error.to_string();
                        state.append_error = Some(message.clone());
                        Some(message)
                    }
                }
            }
        };
        state.entries.push(entry.clone());
        // Sent under the lock so events arrive in `seq` order.
        self.emit(McpLogEvent::Recorded(entry.clone()));
        if let Some(message) = first_error {
            self.emit(McpLogEvent::AppendFailed(message));
        }
        entry
    }

    /// Every entry of this session (and those loaded at open), oldest first.
    pub fn entries(&self) -> Vec<LogEntry> {
        self.inner.state.lock().entries.clone()
    }

    /// The first append or open error of this session, for the log view's header.
    pub fn append_error(&self) -> Option<String> {
        self.inner.state.lock().append_error.clone()
    }

    /// Whether the log never touches the file (another instance holds it, or it could not be
    /// opened).
    pub fn is_memory_only(&self) -> bool {
        self.inner.memory_only
    }

    /// The log file's path.
    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    /// The injected clock's time, for callers timing a call into `duration_ms`.
    pub fn now_millis(&self) -> i64 {
        self.inner.clock.now_millis()
    }

    /// Milliseconds on the injected clock since `started_at` (from [`Self::now_millis`]).
    pub fn millis_since(&self, started_at: i64) -> u64 {
        u64::try_from(self.now_millis().saturating_sub(started_at)).unwrap_or(0)
    }

    fn emit(&self, event: McpLogEvent) {
        if let Err(error) = self.inner.events.try_send(event) {
            log::debug!("mcp log: event dropped: {error}");
        }
    }

    #[cfg(test)]
    fn replace_sink(&self, sink: Box<dyn AppendSink>) {
        self.inner.state.lock().sink = Some(sink);
    }
}

fn append(state: &mut State, entry: &LogEntry) -> io::Result<()> {
    let Some(sink) = state.sink.as_mut() else {
        return Ok(());
    };
    let mut line = Vec::new();
    if state.torn {
        line.push(b'\n');
    }
    serde_json::to_writer(&mut line, entry)?;
    line.push(b'\n');
    match sink.append(&line) {
        Ok(()) => {
            state.torn = false;
            Ok(())
        }
        Err(error) => {
            state.torn = true;
            Err(error)
        }
    }
}

/// Takes the lock and loads the file. `Ok(None)` means another instance holds the lock.
fn open_file(directory: &Path) -> io::Result<Option<Opened>> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)?;
    fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;

    // The lock is on a sibling file because the trim rewrite renames a new file over the log,
    // which would leave a lock on the log itself behind on the old inode.
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(directory.join(LOCK_FILE))?;
    // SAFETY: the descriptor belongs to `lock`, which is open for this call.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::WouldBlock {
            return Ok(None);
        }
        return Err(error);
    }

    let path = directory.join(LOG_FILE);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error),
    };
    let (entries, needs_rewrite) = load(&bytes);
    let mut torn = !bytes.is_empty() && !bytes.ends_with(b"\n");
    if needs_rewrite {
        match rewrite(directory, &entries) {
            Ok(()) => torn = false,
            Err(error) => log::error!("mcp log: cannot trim {}: {error}", path.display()),
        }
    }

    let sink = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(&path)?;
    sink.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(Some(Opened {
        lock,
        entries,
        sink,
        torn,
    }))
}

/// The last [`KEPT_ENTRIES`] entries that parse, and whether the file should be rewritten.
fn load(bytes: &[u8]) -> (Vec<LogEntry>, bool) {
    let mut entries = Vec::new();
    let mut skipped = false;
    for line in bytes.split(|byte| *byte == b'\n') {
        if line.is_empty() {
            continue;
        }
        match serde_json::from_slice::<LogEntry>(line) {
            Ok(entry) => entries.push(entry),
            Err(_) => skipped = true,
        }
    }
    let trimmed = entries.len() > KEPT_ENTRIES;
    if trimmed {
        entries.drain(..entries.len() - KEPT_ENTRIES);
    }
    let unterminated = !bytes.is_empty() && !bytes.ends_with(b"\n");
    (entries, skipped || trimmed || unterminated)
}

/// Replaces the log with `entries`: a temporary file in the same directory, synced, then renamed.
fn rewrite(directory: &Path, entries: &[LogEntry]) -> io::Result<()> {
    let temp = directory.join(TEMP_FILE);
    match fs::remove_file(&temp) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let result = write_and_rename(&temp, &directory.join(LOG_FILE), entries);
    if result.is_err() {
        if let Err(error) = fs::remove_file(&temp) {
            log::warn!("mcp log: cannot remove {}: {error}", temp.display());
        }
    }
    result?;
    // Make the rename itself durable.
    if let Err(error) = File::open(directory).and_then(|handle| handle.sync_all()) {
        log::warn!("mcp log: cannot sync {}: {error}", directory.display());
    }
    Ok(())
}

fn write_and_rename(temp: &Path, path: &Path, entries: &[LogEntry]) -> io::Result<()> {
    let mut bytes = Vec::new();
    for entry in entries {
        serde_json::to_writer(&mut bytes, entry)?;
        bytes.push(b'\n');
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(temp)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    fs::rename(temp, path)
}

/// The log entry for a refused connection. It is built from what the listener reports, which
/// never includes the token the client sent.
pub fn refused_entry(reason: &str, peer: &PeerInfo) -> LogEntry {
    LogEntry {
        seq: 0,
        at: 0,
        session: LogSession {
            id: String::new(),
            label: "refused connection".to_string(),
            kind: "unknown".to_string(),
        },
        tool: None,
        arguments: json!({ "peer_uid": peer.uid }),
        result: None,
        error: Some(reason.to_string()),
        duration_ms: 0,
        flags: LogFlags {
            override_: false,
            refused: true,
        },
    }
}

/// Whether a stored field was cut by [`McpLog::record`].
pub fn is_truncated(value: &Value) -> bool {
    value.as_str().is_some_and(is_truncated_text)
}

/// Whether any field of a stored entry was cut by [`McpLog::record`].
pub fn entry_is_truncated(entry: &LogEntry) -> bool {
    is_truncated(&entry.arguments)
        || entry.result.as_ref().is_some_and(is_truncated)
        || entry.error.as_deref().is_some_and(is_truncated_text)
}

fn is_truncated_text(text: &str) -> bool {
    text.ends_with(TRUNCATION_MARKER_END) && text.contains(TRUNCATION_MARKER)
}

fn truncate_fields(entry: &mut LogEntry) {
    truncate_value(&mut entry.arguments);
    if let Some(result) = entry.result.as_mut() {
        truncate_value(result);
    }
    if let Some(error) = entry.error.as_mut() {
        let size = serialized_size(error);
        if size > LogEntry::MAX_FIELD_BYTES {
            *error = truncated_text(error, size);
        }
    }
}

fn truncate_value(value: &mut Value) {
    let Ok(text) = serde_json::to_string(value) else {
        return;
    };
    if text.len() > LogEntry::MAX_FIELD_BYTES {
        *value = Value::String(truncated_text(&text, text.len()));
    }
}

fn serialized_size(text: &str) -> usize {
    2 + text.chars().map(escaped_width).sum::<usize>()
}

/// The bytes `character` takes inside a JSON string written by serde_json.
fn escaped_width(character: char) -> usize {
    match character {
        '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
        character if character < ' ' => 6,
        character => character.len_utf8(),
    }
}

/// The longest prefix of `text` that, with the marker, serializes as a JSON string within
/// [`LogEntry::MAX_FIELD_BYTES`].
fn truncated_text(text: &str, original_bytes: usize) -> String {
    let marker = format!("{TRUNCATION_MARKER}{original_bytes}{TRUNCATION_MARKER_END}");
    let budget = LogEntry::MAX_FIELD_BYTES.saturating_sub(serialized_size(&marker));
    let mut used = 0;
    let mut end = 0;
    for (index, character) in text.char_indices() {
        let width = escaped_width(character);
        if used + width > budget {
            break;
        }
        used += width;
        end = index + character.len_utf8();
    }
    format!("{}{marker}", text.get(..end).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ConnectionEvent;
    use std::os::unix::fs::MetadataExt as _;
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

    struct FakeClock {
        next: AtomicI64,
        step: i64,
    }

    fn clock(start: i64, step: i64) -> Arc<FakeClock> {
        Arc::new(FakeClock {
            next: AtomicI64::new(start),
            step,
        })
    }

    impl Clock for FakeClock {
        fn now_millis(&self) -> i64 {
            self.next.fetch_add(self.step, Ordering::SeqCst)
        }
    }

    fn entry(tool: &str) -> LogEntry {
        LogEntry {
            seq: 999,
            at: 0,
            session: LogSession {
                id: "s1".to_string(),
                label: "chat".to_string(),
                kind: "chat".to_string(),
            },
            tool: Some(tool.to_string()),
            arguments: json!({ "path": "src/main.kt" }),
            result: Some(json!({ "ok": true })),
            error: None,
            duration_ms: 3,
            flags: LogFlags::default(),
        }
    }

    fn file_entries(path: &Path) -> Vec<LogEntry> {
        let bytes = fs::read(path).unwrap();
        bytes
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice(line).unwrap())
            .collect()
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn drain(receiver: &Receiver<McpLogEvent>) -> Vec<McpLogEvent> {
        std::iter::from_fn(|| receiver.try_recv().ok()).collect()
    }

    fn write_lines(path: &Path, entries: impl IntoIterator<Item = LogEntry>, tail: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut bytes = Vec::new();
        for entry in entries {
            serde_json::to_writer(&mut bytes, &entry).unwrap();
            bytes.push(b'\n');
        }
        bytes.extend_from_slice(tail.as_bytes());
        fs::write(path, bytes).unwrap();
    }

    fn numbered(seq: u64) -> LogEntry {
        LogEntry {
            seq,
            at: seq as i64,
            ..entry("read_file")
        }
    }

    #[test]
    fn first_use_creates_private_dir_and_file() {
        let temp = tempfile::tempdir().unwrap();
        let data_dir = temp.path().join("data");
        let (log, _events) = McpLog::open(&data_dir, clock(1_000, 1));
        assert!(!log.is_memory_only());
        assert_eq!(log.append_error(), None);
        assert_eq!(mode(&data_dir.join(LOG_DIR)), 0o700);
        assert_eq!(mode(log.path()), 0o600);
        log.record(entry("read_file"));
        assert_eq!(mode(log.path()), 0o600);
        assert_eq!(file_entries(log.path()).len(), 1);
    }

    #[test]
    fn failed_append_keeps_entry_and_reports_once() {
        struct FailingSink(Arc<AtomicUsize>);
        impl AppendSink for FailingSink {
            fn append(&mut self, _bytes: &[u8]) -> io::Result<()> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Err(io::Error::other("disk full"))
            }
        }

        let temp = tempfile::tempdir().unwrap();
        let (log, events) = McpLog::open(temp.path(), clock(1_000, 1));
        let attempts = Arc::new(AtomicUsize::new(0));
        log.replace_sink(Box::new(FailingSink(attempts.clone())));
        let first = log.record(entry("read_file"));
        let second = log.record(entry("write_file"));

        assert_eq!(log.entries(), vec![first.clone(), second.clone()]);
        assert_eq!(log.append_error(), Some("disk full".to_string()));
        assert_eq!(attempts.load(Ordering::SeqCst), 2, "later appends retry");
        assert_eq!(
            drain(&events),
            vec![
                McpLogEvent::Recorded(first),
                McpLogEvent::AppendFailed("disk full".to_string()),
                McpLogEvent::Recorded(second),
            ]
        );
        assert!(fs::read(log.path()).unwrap().is_empty());
    }

    #[test]
    fn torn_last_line_is_skipped_on_load() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(LOG_DIR).join(LOG_FILE);
        write_lines(&path, (1..=3).map(numbered), r#"{"seq":4,"at":12"#);

        let (log, _events) = McpLog::open(temp.path(), clock(1_000, 1));
        assert_eq!(
            log.entries().iter().map(|e| e.seq).collect::<Vec<_>>(),
            [1, 2, 3]
        );
        assert_eq!(log.record(entry("read_file")).seq, 4);
        drop(log);

        assert!(fs::read(&path).unwrap().ends_with(b"\n"));
        let (reopened, _events) = McpLog::open(temp.path(), clock(1_000, 1));
        assert_eq!(
            reopened.entries().iter().map(|e| e.seq).collect::<Vec<_>>(),
            [1, 2, 3, 4]
        );
    }

    #[test]
    fn trims_to_last_entries_with_atomic_rewrite() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join(LOG_DIR);
        let path = directory.join(LOG_FILE);
        write_lines(&path, (1..=1100).map(numbered), "");
        let inode_before = fs::metadata(&path).unwrap().ino();

        let (log, _events) = McpLog::open(temp.path(), clock(1_000, 1));
        let seqs: Vec<u64> = log.entries().iter().map(|e| e.seq).collect();
        assert_eq!(seqs, (101..=1100).collect::<Vec<_>>());
        assert_eq!(file_entries(&path), log.entries());
        assert_ne!(fs::metadata(&path).unwrap().ino(), inode_before, "renamed");
        assert_eq!(mode(&path), 0o600);
        assert!(!directory.join(TEMP_FILE).exists());

        assert_eq!(log.record(entry("read_file")).seq, 1101);
        assert_eq!(file_entries(&path).len(), 1001);
        assert_eq!(file_entries(&path), log.entries());
    }

    #[test]
    fn second_instance_is_memory_only_until_lock_released() {
        let temp = tempfile::tempdir().unwrap();
        let (first, _events) = McpLog::open(temp.path(), clock(1_000, 1));
        first.record(entry("read_file"));
        let bytes = fs::read(first.path()).unwrap();

        let (second, _second_events) = McpLog::open(temp.path(), clock(5_000, 1));
        assert!(second.is_memory_only());
        assert_eq!(second.append_error(), None);
        assert!(second.entries().is_empty(), "it does not load the file");
        for _ in 0..5 {
            second.record(entry("write_file"));
        }
        assert_eq!(second.entries().len(), 5);
        assert_eq!(fs::read(first.path()).unwrap(), bytes);

        drop(first);
        let (third, _third_events) = McpLog::open(temp.path(), clock(9_000, 1));
        assert!(!third.is_memory_only());
        assert_eq!(third.entries().len(), 1);
        assert_eq!(third.record(entry("read_file")).seq, 2);
    }

    #[test]
    fn refused_connections_never_log_the_token() {
        let token = "tok-5f3a9c1e7b2d4f60";
        let temp = tempfile::tempdir().unwrap();
        let (log, _events) = McpLog::open(temp.path(), clock(1_000, 1));

        // The hello a client sent; the listener checks it and reports only a fixed reason.
        let hello = format!(r#"{{"bongos_mcp":1,"token":"{token}"}}"#);
        assert!(hello.contains(token));
        let reported = [
            ConnectionEvent::Refused {
                reason: "unknown token".to_string(),
                peer: PeerInfo { uid: Some(1000) },
            },
            ConnectionEvent::Refused {
                reason: "peer uid mismatch".to_string(),
                peer: PeerInfo { uid: None },
            },
        ];
        for event in &reported {
            if let ConnectionEvent::Refused { reason, peer } = event {
                log.record(refused_entry(reason, peer));
            }
        }

        let entries = log.entries();
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().all(|entry| entry.flags.refused));
        let memory = serde_json::to_string(&entries).unwrap();
        assert!(!memory.contains(token));
        let file = String::from_utf8(fs::read(log.path()).unwrap()).unwrap();
        assert_eq!(file.lines().count(), 2);
        assert!(!file.contains(token));
    }

    #[test]
    fn concurrent_callers_keep_seq_and_file_order() {
        let temp = tempfile::tempdir().unwrap();
        let (log, events) = McpLog::open(temp.path(), clock(1_000, 1));
        let threads: Vec<_> = (0..8)
            .map(|thread| {
                let log = log.clone();
                std::thread::spawn(move || {
                    for call in 0..50 {
                        log.record(entry(&format!("tool_{thread}_{call}")));
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }

        let memory = log.entries();
        let seqs: Vec<u64> = memory.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, (1..=400).collect::<Vec<_>>());
        assert_eq!(file_entries(log.path()), memory);
        let recorded: Vec<LogEntry> = drain(&events)
            .into_iter()
            .filter_map(|event| match event {
                McpLogEvent::Recorded(entry) => Some(entry),
                McpLogEvent::AppendFailed(_) => None,
            })
            .collect();
        assert_eq!(recorded, memory);
    }

    #[test]
    fn oversized_fields_are_truncated_with_marker() {
        let temp = tempfile::tempdir().unwrap();
        let (log, _events) = McpLog::open(temp.path(), clock(1_000, 10));

        let started = log.now_millis();
        let mut big = entry("read_file");
        big.arguments = json!({ "text": "x".repeat(100_000) });
        big.result = Some(json!("\"".repeat(70_000)));
        big.error = Some("é".repeat(40_000));
        big.duration_ms = log.millis_since(started);
        let stored = log.record(big);

        assert_eq!(stored.duration_ms, 10);
        assert_eq!(stored.at, 1_020);
        assert!(entry_is_truncated(&stored));
        let fields = [
            stored.arguments.clone(),
            stored.result.clone().unwrap(),
            Value::String(stored.error.clone().unwrap()),
        ];
        for field in &fields {
            assert!(is_truncated(field));
            let size = serde_json::to_string(field).unwrap().len();
            assert!(size <= LogEntry::MAX_FIELD_BYTES, "{size}");
            assert!(size > LogEntry::MAX_FIELD_BYTES - 64, "{size}");
        }
        assert!(
            stored
                .arguments
                .as_str()
                .unwrap()
                .ends_with("… [truncated, 100011 bytes]")
        );
        assert!(
            stored
                .error
                .as_ref()
                .unwrap()
                .ends_with("[truncated, 80002 bytes]")
        );
        assert_eq!(file_entries(log.path()), vec![stored]);

        let small = entry("write_file");
        let stored_small = log.record(small.clone());
        assert!(!entry_is_truncated(&stored_small));
        assert_eq!(stored_small.arguments, small.arguments);
        assert_eq!(stored_small.result, small.result);
        assert_eq!(stored_small.at, 1_030);
        assert_eq!(stored_small.seq, 2);
    }
}

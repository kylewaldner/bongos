use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;

use parking_lot::Mutex;

use crate::clock::{Clock, LocalTime, SystemClock};
use crate::mark::{Mark, Stream};
use crate::record::CommandRecord;

/// Output kept from the start of one command.
pub const HEAD_BYTES: usize = 5 * 1024 * 1024;
/// Output kept from the end of one command.
pub const TAIL_BYTES: usize = 5 * 1024 * 1024;
/// The most output one command keeps (head plus tail).
pub const COMMAND_LIMIT_BYTES: usize = HEAD_BYTES + TAIL_BYTES;
/// The most retained output across all records.
pub const TOTAL_LIMIT_BYTES: usize = 100 * 1024 * 1024;
/// The most records the store holds.
pub const MAX_RECORDS: usize = 200;
/// The most standard error held for windows whose record has not announced
/// them yet (see the crate docs); more is not recorded.
pub const MAX_HELD_STDERR_BYTES: usize = 1024 * 1024;

/// The size limits of a store. [`Limits::default`] holds the real constants;
/// other values exist so tests do not allocate megabytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub head_bytes: usize,
    pub tail_bytes: usize,
    pub total_bytes: usize,
    pub max_records: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            head_bytes: HEAD_BYTES,
            tail_bytes: TAIL_BYTES,
            total_bytes: TOTAL_LIMIT_BYTES,
            max_records: MAX_RECORDS,
        }
    }
}

/// The shared form of a store: one mutex, held for one chunk or one copy.
pub type CaptureHandle = Arc<Mutex<CaptureStore>>;

/// A handle to an empty store that reads the given clock.
pub fn new_handle(clock: Arc<dyn Clock>) -> CaptureHandle {
    Arc::new(Mutex::new(CaptureStore::new(clock)))
}

/// A handle to an empty store that reads the real local time.
pub fn system_handle() -> CaptureHandle {
    new_handle(Arc::new(SystemClock))
}

pub struct CaptureStore {
    clock: Arc<dyn Clock>,
    limits: Limits,
    records: VecDeque<CommandRecord>,
    retained_bytes: usize,
    next_id: u64,
    prompt_seen: bool,
    streams_separable: bool,
    stderr: StderrWindows,
}

/// Where standard error goes: the windows of the standard error stream and the
/// records they belong to (see the crate docs).
#[derive(Default)]
struct StderrWindows {
    /// [`Mark::StderrApart`] marks applied: window `announced` is the newest
    /// one a record claimed.
    announced: u64,
    /// The record that claimed window `announced`.
    owner: Option<u64>,
    /// Start markers seen: the stream is in or after window `started`.
    started: u64,
    /// True between a start marker and its end marker.
    inside: bool,
    /// Bytes of windows after `announced`, oldest first.
    held: VecDeque<(u64, Vec<u8>)>,
    held_bytes: usize,
    /// The end time and exit status of the owner, whose end mark came before
    /// its window ended.
    closing: Option<(LocalTime, Option<i32>)>,
}

impl StderrWindows {
    fn ended(&self, window: u64) -> bool {
        self.started > window || (self.started == window && !self.inside)
    }

    /// True until the first marker or announcement: standard error then goes
    /// to the running record.
    fn unused(&self) -> bool {
        self.started == 0 && self.announced == 0
    }
}

impl CaptureStore {
    /// An empty store with the real limits.
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self::with_limits(clock, Limits::default())
    }

    /// An empty store with other limits (for tests).
    pub fn with_limits(clock: Arc<dyn Clock>, limits: Limits) -> Self {
        Self {
            clock,
            limits,
            records: VecDeque::new(),
            retained_bytes: 0,
            next_id: 1,
            prompt_seen: false,
            streams_separable: true,
            stderr: StderrWindows::default(),
        }
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// Applies a shell integration mark. See the crate docs for what each does.
    pub fn push_mark(&mut self, mark: Mark) {
        match mark {
            Mark::PromptStart => self.prompt_seen = true,
            Mark::CommandStart { cwd, command } => {
                self.close_running(None);
                self.open_record(command, cwd);
            }
            Mark::OutputStart => {
                if self.running().is_none() {
                    self.open_record(String::new(), Default::default());
                }
            }
            Mark::StderrApart => self.announce_stderr(),
            Mark::CommandEnd { exit } => {
                let windows = &self.stderr;
                let waits = windows.owner.is_some()
                    && windows.owner == self.running().map(|record| record.id())
                    && !windows.ended(windows.announced);
                if waits {
                    self.stderr.closing = Some((self.clock.now(), exit));
                } else {
                    self.close_running(exit);
                }
            }
        }
    }

    /// The running record's end mark was applied, and it waits for the end
    /// marker of its standard error window.
    pub fn stderr_end_pending(&self) -> bool {
        self.stderr.closing.is_some()
    }

    /// Closes a record that waits for its standard error end marker (see
    /// [`CaptureStore::stderr_end_pending`]) without it.
    pub fn finish_stderr_end(&mut self) {
        if self.stderr.closing.is_some() {
            self.close_running(None);
        }
    }

    /// A start marker on the standard error stream: a window begins, ending
    /// one that was still open.
    pub fn stderr_window_start(&mut self) {
        self.stderr.started += 1;
        self.stderr.inside = true;
        self.close_if_window_ended();
    }

    /// An end marker on the standard error stream.
    pub fn stderr_window_end(&mut self) {
        self.stderr.inside = false;
        self.close_if_window_ended();
    }

    fn close_if_window_ended(&mut self) {
        if self.stderr.closing.is_some() && self.stderr.ended(self.stderr.announced) {
            self.close_running(None);
        }
    }

    fn announce_stderr(&mut self) {
        let windows = &mut self.stderr;
        windows.announced += 1;
        let window = windows.announced;
        let mut bytes = Vec::new();
        while let Some((held, _)) = windows.held.front()
            && *held <= window
        {
            let (held, chunk) = windows.held.pop_front().unwrap_or_default();
            windows.held_bytes -= chunk.len();
            if held == window {
                bytes = chunk;
            }
        }
        let Some(id) = self.running().map(|record| record.id()) else {
            self.stderr.owner = None;
            return;
        };
        self.stderr.owner = Some(id);
        self.set_separable(true);
        if !bytes.is_empty() {
            self.append_to_running(Stream::Stderr, &bytes);
        }
    }

    /// Standard error, to the record whose window it is in.
    fn push_stderr(&mut self, bytes: &[u8]) {
        let windows = &mut self.stderr;
        if windows.unused() {
            self.append_to_running(Stream::Stderr, bytes);
            return;
        }
        if !windows.inside {
            return;
        }
        let window = windows.started;
        if window > windows.announced {
            let room = MAX_HELD_STDERR_BYTES.saturating_sub(windows.held_bytes);
            let bytes = &bytes[..bytes.len().min(room)];
            if bytes.is_empty() {
                return;
            }
            windows.held_bytes += bytes.len();
            match windows.held.back_mut() {
                Some((held, chunk)) if *held == window => chunk.extend_from_slice(bytes),
                _ => windows.held.push_back((window, bytes.to_vec())),
            }
            return;
        }
        let owns = window == windows.announced && windows.owner.is_some();
        if owns && self.stderr.owner == self.running().map(|record| record.id()) {
            self.append_to_running(Stream::Stderr, bytes);
        }
    }

    /// Appends output to the running record. Output pushed while no record is
    /// open is not recorded.
    /// Standard error goes by its window once the stream has markers (see the
    /// crate docs).
    pub fn push_output(&mut self, stream: Stream, bytes: &[u8]) {
        match stream {
            Stream::Stderr => self.push_stderr(bytes),
            // A record waiting for its standard error has ended its output.
            Stream::Stdout if self.stderr.closing.is_some() => {}
            Stream::Stdout => self.append_to_running(stream, bytes),
        }
    }

    fn append_to_running(&mut self, stream: Stream, bytes: &[u8]) {
        let (head_limit, tail_limit) = (self.limits.head_bytes, self.limits.tail_bytes);
        let Some(record) = self.records.back_mut().filter(|record| record.is_running()) else {
            return;
        };
        let delta = record.append(stream, bytes, head_limit, tail_limit);
        self.retained_bytes = self.retained_bytes.saturating_add_signed(delta);
        self.enforce_total();
    }

    /// Marks the running record as a full-screen command (or not). Returns false
    /// when no command is running.
    pub fn set_full_screen(&mut self, full_screen: bool) -> bool {
        match self.running_mut() {
            Some(record) => {
                record.set_full_screen(full_screen);
                true
            }
            None => false,
        }
    }

    /// Marks whether the running record's output is separable. Returns false
    /// when no command is running.
    pub fn set_separable(&mut self, separable: bool) -> bool {
        match self.running_mut() {
            Some(record) => {
                record.set_separable(separable);
                true
            }
            None => false,
        }
    }

    /// Sets whether records opened from now on can have their streams told
    /// apart (true for a new store). A terminal sets false: a record it opens
    /// is separable only once it announces a standard error window
    /// ([`Mark::StderrApart`]).
    pub fn set_streams_separable(&mut self, separable: bool) {
        self.streams_separable = separable;
    }

    /// The records, oldest first.
    pub fn records(&self) -> impl ExactSizeIterator<Item = &CommandRecord> + DoubleEndedIterator {
        self.records.iter()
    }

    pub fn record(&self, id: u64) -> Option<&CommandRecord> {
        self.records.iter().find(|record| record.id() == id)
    }

    /// The newest record, running or finished.
    pub fn last(&self) -> Option<&CommandRecord> {
        self.records.back()
    }

    /// The command that has not ended yet, if any.
    pub fn running(&self) -> Option<&CommandRecord> {
        self.records.back().filter(|record| record.is_running())
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// True once a prompt start mark was applied: the shell's integration
    /// scripts are running. Never reset, not even by [`CaptureStore::clear`].
    pub fn integration_active(&self) -> bool {
        self.prompt_seen
    }

    /// Retained output bytes across all records.
    pub fn output_bytes(&self) -> usize {
        self.retained_bytes
    }

    /// Removes every record and its output. Ids continue where they were. Output
    /// of a command still running is not recorded after this until the next mark
    /// opens a record.
    pub fn clear(&mut self) {
        self.records.clear();
        self.stderr.closing = None;
        self.stderr.owner = None;
        self.retained_bytes = 0;
    }

    fn running_mut(&mut self) -> Option<&mut CommandRecord> {
        self.records.back_mut().filter(|record| record.is_running())
    }

    /// Closes the running record, with the time and status of its end mark
    /// when it was waiting for its standard error.
    fn close_running(&mut self, exit: Option<i32>) {
        let (ended, exit) = self
            .stderr
            .closing
            .take()
            .unwrap_or_else(|| (self.clock.now(), exit));
        self.stderr.owner = None;
        if let Some(record) = self.running_mut() {
            record.close(ended, exit);
        }
    }

    fn open_record(&mut self, command: String, directory: std::path::PathBuf) {
        let id = self.next_id;
        self.next_id += 1;
        let mut record = CommandRecord::open(id, command, directory, self.clock.now());
        if !self.streams_separable {
            record.set_separable(false);
        }
        self.records.push_back(record);
        while self.records.len() > self.limits.max_records {
            self.drop_oldest();
        }
    }

    fn enforce_total(&mut self) {
        while self.retained_bytes > self.limits.total_bytes && self.records.len() > 1 {
            self.drop_oldest();
        }
    }

    fn drop_oldest(&mut self) {
        if let Some(record) = self.records.pop_front() {
            self.retained_bytes = self.retained_bytes.saturating_sub(record.output_len());
        }
    }
}

/// Prints counts only, never records, output, commands or directories.
impl fmt::Debug for CaptureStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CaptureStore")
            .field("records", &self.records.len())
            .field("output_bytes", &self.retained_bytes)
            .field("next_id", &self.next_id)
            .field("integration_active", &self.prompt_seen)
            .field("limits", &self.limits)
            .finish()
    }
}

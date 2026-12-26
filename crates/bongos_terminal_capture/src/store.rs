use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;

use parking_lot::Mutex;

use crate::clock::{Clock, SystemClock};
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
            Mark::CommandEnd { exit } => self.close_running(exit),
        }
    }

    /// Appends output to the running record. Output pushed while no record is
    /// open is not recorded.
    pub fn push_output(&mut self, stream: Stream, bytes: &[u8]) {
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
    /// apart (true for a new store). A terminal without a separate standard
    /// error stream sets false, so every record it opens is not separable.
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
        self.retained_bytes = 0;
    }

    fn running_mut(&mut self) -> Option<&mut CommandRecord> {
        self.records.back_mut().filter(|record| record.is_running())
    }

    fn close_running(&mut self, exit: Option<i32>) {
        let now = self.clock.now();
        if let Some(record) = self.running_mut() {
            record.close(now, exit);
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

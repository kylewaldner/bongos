use std::collections::VecDeque;
use std::fmt;
use std::path::{Path, PathBuf};

use crate::clock::LocalTime;
use crate::mark::Stream;

/// A run of output bytes from one stream. Adjacent chunks of the same stream are
/// merged, so chunk boundaries do not mirror how the output was pushed.
#[derive(Clone, PartialEq, Eq)]
pub struct OutputChunk {
    stream: Stream,
    bytes: Vec<u8>,
}

impl OutputChunk {
    pub fn stream(&self) -> Stream {
        self.stream
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

/// Prints the stream and the size only, never the bytes.
impl fmt::Debug for OutputChunk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OutputChunk")
            .field("stream", &self.stream)
            .field("len", &self.bytes.len())
            .finish()
    }
}

/// One command and the output it produced. The output is bounded: the first
/// bytes (head) and the most recent bytes (tail) are kept, and what was dropped
/// between them is counted.
#[derive(Clone)]
pub struct CommandRecord {
    id: u64,
    command: String,
    directory: PathBuf,
    started: LocalTime,
    ended: Option<LocalTime>,
    exit: Option<i32>,
    full_screen: bool,
    separable: bool,
    head: VecDeque<OutputChunk>,
    head_len: usize,
    tail: VecDeque<OutputChunk>,
    tail_len: usize,
    dropped_bytes: u64,
    dropped_lines: u64,
}

impl CommandRecord {
    pub(crate) fn open(id: u64, command: String, directory: PathBuf, started: LocalTime) -> Self {
        Self {
            id,
            command,
            directory,
            started,
            ended: None,
            exit: None,
            full_screen: false,
            separable: true,
            head: VecDeque::new(),
            head_len: 0,
            tail: VecDeque::new(),
            tail_len: 0,
            dropped_bytes: 0,
            dropped_lines: 0,
        }
    }

    pub(crate) fn close(&mut self, ended: LocalTime, exit: Option<i32>) {
        self.ended = Some(ended);
        self.exit = exit;
    }

    pub(crate) fn set_full_screen(&mut self, full_screen: bool) {
        self.full_screen = full_screen;
    }

    pub(crate) fn set_separable(&mut self, separable: bool) {
        self.separable = separable;
    }

    /// Appends output, keeping the head and tail within their limits. Returns
    /// the change in retained bytes (positive or negative).
    pub(crate) fn append(
        &mut self,
        stream: Stream,
        mut bytes: &[u8],
        head_limit: usize,
        tail_limit: usize,
    ) -> isize {
        let before = self.output_len();
        let room = head_limit.saturating_sub(self.head_len);
        if room > 0 && !bytes.is_empty() {
            let (take, rest) = bytes.split_at(room.min(bytes.len()));
            push_chunk(&mut self.head, stream, take);
            self.head_len += take.len();
            bytes = rest;
        }
        if !bytes.is_empty() {
            if bytes.len() > tail_limit {
                // Everything already in the tail, and the front of this chunk, is dropped.
                let (skipped, kept) = bytes.split_at(bytes.len() - tail_limit);
                self.count_dropped(skipped);
                while let Some(chunk) = self.tail.pop_front() {
                    self.count_dropped(&chunk.bytes);
                }
                self.tail_len = 0;
                bytes = kept;
            }
            if !bytes.is_empty() {
                push_chunk(&mut self.tail, stream, bytes);
                self.tail_len += bytes.len();
            }
            self.trim_tail(tail_limit);
        }
        self.output_len() as isize - before as isize
    }

    fn trim_tail(&mut self, tail_limit: usize) {
        while self.tail_len > tail_limit {
            let excess = self.tail_len - tail_limit;
            let Some(front) = self.tail.front_mut() else {
                break;
            };
            if front.bytes.len() <= excess {
                let chunk = self.tail.pop_front();
                if let Some(chunk) = chunk {
                    self.tail_len -= chunk.bytes.len();
                    self.count_dropped(&chunk.bytes);
                }
            } else {
                let removed: Vec<u8> = front.bytes.drain(..excess).collect();
                self.tail_len -= removed.len();
                self.count_dropped(&removed);
            }
        }
    }

    fn count_dropped(&mut self, bytes: &[u8]) {
        self.dropped_bytes += bytes.len() as u64;
        self.dropped_lines += bytes.iter().filter(|byte| **byte == b'\n').count() as u64;
    }

    /// The id, increasing from 1 across the store and never reused, even after
    /// `clear`.
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn command(&self) -> &str {
        &self.command
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn started(&self) -> LocalTime {
        self.started
    }

    /// `None` while the command is running.
    pub fn ended(&self) -> Option<LocalTime> {
        self.ended
    }

    /// True until the record is closed.
    pub fn is_running(&self) -> bool {
        self.ended.is_none()
    }

    /// The exit status, or `None` while running or when none was reported.
    pub fn exit(&self) -> Option<i32> {
        self.exit
    }

    /// True when the command drew a full-screen interface (set by the terminal).
    pub fn full_screen(&self) -> bool {
        self.full_screen
    }

    /// True when the output can be taken apart from the prompt and the command
    /// echo and used on its own. Starts true; the terminal clears it.
    pub fn separable(&self) -> bool {
        self.separable
    }

    /// The retained output in order: the head, then the tail. When
    /// [`dropped_bytes`](Self::dropped_bytes) is not zero, the dropped output sat
    /// between the two.
    pub fn chunks(&self) -> impl Iterator<Item = &OutputChunk> {
        self.head.iter().chain(self.tail.iter())
    }

    /// The first part of the output.
    pub fn head_chunks(&self) -> impl Iterator<Item = &OutputChunk> {
        self.head.iter()
    }

    /// The most recent part of the output.
    pub fn tail_chunks(&self) -> impl Iterator<Item = &OutputChunk> {
        self.tail.iter()
    }

    /// Bytes of output currently retained (head plus tail).
    pub fn output_len(&self) -> usize {
        self.head_len + self.tail_len
    }

    /// Bytes dropped between the head and the tail.
    pub fn dropped_bytes(&self) -> u64 {
        self.dropped_bytes
    }

    /// Newline bytes among the dropped bytes.
    pub fn dropped_lines(&self) -> u64 {
        self.dropped_lines
    }

    /// Every byte the command wrote: retained plus dropped.
    pub fn total_output_bytes(&self) -> u64 {
        self.output_len() as u64 + self.dropped_bytes
    }
}

fn push_chunk(chunks: &mut VecDeque<OutputChunk>, stream: Stream, bytes: &[u8]) {
    match chunks.back_mut() {
        Some(last) if last.stream == stream => last.bytes.extend_from_slice(bytes),
        _ => chunks.push_back(OutputChunk {
            stream,
            bytes: bytes.to_vec(),
        }),
    }
}

/// Prints sizes and counts only, never the command line, directory or output.
impl fmt::Debug for CommandRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommandRecord")
            .field("id", &self.id)
            .field("command_len", &self.command.len())
            .field("directory_len", &self.directory.as_os_str().len())
            .field("started", &self.started)
            .field("ended", &self.ended)
            .field("exit", &self.exit)
            .field("full_screen", &self.full_screen)
            .field("separable", &self.separable)
            .field("head_chunks", &self.head.len())
            .field("tail_chunks", &self.tail.len())
            .field("output_len", &self.output_len())
            .field("dropped_bytes", &self.dropped_bytes)
            .field("dropped_lines", &self.dropped_lines)
            .finish()
    }
}

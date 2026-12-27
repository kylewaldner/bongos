//! Finds shell integration marks in terminal output and feeds a
//! [`CaptureStore`].
//!
//! # Wire format
//!
//! A mark is an operating system command:
//!
//! ```text
//! ESC ] 7417 ; bongos ; <nonce> ; <kind> [; <argument>...] <terminator>
//! ```
//!
//! The terminator is BEL (`0x07`) or ST (`ESC \`). The nonce is a per-terminal
//! secret the shell scripts receive from the environment; it must not contain
//! `;`. The kinds are:
//!
//! * `A`: prompt start ([`Mark::PromptStart`]).
//! * `B;<cwd>;<command>`: command start ([`Mark::CommandStart`]). Both
//!   arguments are standard base64 (RFC 4648 alphabet, padded; missing padding
//!   is tolerated) of the raw bytes. The directory is taken as raw bytes, the
//!   command is decoded as UTF-8 with invalid sequences replaced.
//! * `C`: output start ([`Mark::OutputStart`]).
//! * `D[;<status>]`: command end ([`Mark::CommandEnd`]). A missing or
//!   non-numeric status gives `exit: None`.
//! * `E`: the running command's standard error is on the standard error stream
//!   ([`Mark::StderrApart`]).
//!
//! # Standard error markers
//!
//! A shell that moves a command's fd 2 to a terminal of its own writes
//! `ESC ] 7417 ; bongos ; <nonce> ; S BEL` there right after it moves fd 2, and
//! `... ; F BEL` right before it gives fd 2 back (and before the `D` mark).
//! [`StderrScanner`] finds them in the standard error stream; only these two
//! exact byte strings, with the right nonce and BEL, are markers. Everything
//! else, a wrong nonce included, is output. On standard output `S` and `F` are
//! unknown kinds, so plain output.
//!
//! # Trust
//!
//! OSC 133 is never trusted: it is not a mark. A mark with the wrong nonce, an
//! unknown kind, the wrong number of fields, bad base64 or a payload over
//! [`MAX_PAYLOAD_BYTES`] is ignored, and its bytes are passed on as ordinary
//! output, exactly like any other bytes. Marks are only read from
//! [`Stream::Stdout`]; the same bytes on [`Stream::Stderr`] are plain output.
//!
//! # Streaming
//!
//! State persists across [`Scanner::feed`] calls, so a mark may be split at any
//! byte offset. Bytes that could still turn out to be the start of a mark are
//! held back (at most the prefix plus [`MAX_PAYLOAD_BYTES`]) and released in
//! their original order once they are proven not to be a mark. Plain bytes are
//! pushed to the store before any mark that follows them is applied. The store
//! itself drops output while no command is running.
//!
//! # Full-screen programs
//!
//! In either stream, `CSI ? 1049 h`, `CSI ? 1047 h` or `CSI ? 47 h` (alone or in
//! a parameter list such as `CSI ? 25;1049 h`) marks the running command as
//! full-screen. The bytes are still passed on as output.

use std::path::PathBuf;

use base64::{
    Engine as _,
    alphabet::STANDARD as STANDARD_ALPHABET,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig, general_purpose::STANDARD},
};

use crate::{CaptureStore, Mark, Stream};

/// The largest mark payload (after the fixed prefix) that is parsed.
pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024;

const PREFIX: &[u8] = b"\x1b]7417;bongos;";
const ESC: u8 = 0x1b;
const BEL: u8 = 0x07;

const LENIENT: GeneralPurpose = GeneralPurpose::new(
    &STANDARD_ALPHABET,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

#[derive(Clone, Copy)]
enum Fs {
    Ground,
    Esc,
    Csi,
    Params { current: u32, hit: bool },
}

impl Fs {
    /// Advances over one byte; true when a full-screen switch just completed.
    fn step(&mut self, byte: u8) -> bool {
        fn is_full_screen(n: u32) -> bool {
            matches!(n, 1049 | 1047 | 47)
        }
        let mut found = false;
        *self = match (*self, byte) {
            (_, ESC) => Fs::Esc,
            (Fs::Esc, b'[') => Fs::Csi,
            (Fs::Csi, b'?') => Fs::Params {
                current: 0,
                hit: false,
            },
            (Fs::Params { current, hit }, b'0'..=b'9') => Fs::Params {
                current: current
                    .saturating_mul(10)
                    .saturating_add(u32::from(byte - b'0')),
                hit,
            },
            (Fs::Params { current, hit }, b';') => Fs::Params {
                current: 0,
                hit: hit || is_full_screen(current),
            },
            (Fs::Params { current, hit }, b'h') => {
                found = hit || is_full_screen(current);
                Fs::Ground
            }
            _ => Fs::Ground,
        };
        found
    }
}

/// Scans output for marks. One scanner per terminal.
pub struct Scanner {
    nonce: Vec<u8>,
    /// Held-back stdout bytes that may still become a mark; starts with ESC.
    pending: Vec<u8>,
    /// True once `pending` starts with the full prefix.
    in_payload: bool,
    stdout_fs: Fs,
    stderr_fs: Fs,
}

impl Scanner {
    pub fn new(nonce: impl Into<String>) -> Self {
        Self {
            nonce: nonce.into().into_bytes(),
            pending: Vec::new(),
            in_payload: false,
            stdout_fs: Fs::Ground,
            stderr_fs: Fs::Ground,
        }
    }

    /// Scans one chunk. Marks are applied to the store in order, plain bytes are
    /// pushed as output.
    pub fn feed(&mut self, stream: Stream, bytes: &[u8], store: &mut CaptureStore) {
        match stream {
            Stream::Stderr => {
                for &byte in bytes {
                    if self.stderr_fs.step(byte) {
                        store.set_full_screen(true);
                    }
                }
                store.push_output(Stream::Stderr, bytes);
            }
            Stream::Stdout => {
                let mut plain = Vec::with_capacity(bytes.len());
                for &byte in bytes {
                    if self.stdout_fs.step(byte) {
                        store.set_full_screen(true);
                    }
                    self.step(byte, &mut plain, store);
                }
                flush(&mut plain, store);
            }
        }
    }

    fn step(&mut self, byte: u8, plain: &mut Vec<u8>, store: &mut CaptureStore) {
        if self.pending.is_empty() {
            if byte == ESC {
                self.pending.push(byte);
            } else {
                plain.push(byte);
            }
            return;
        }
        if !self.in_payload {
            let matched = self.pending.len();
            if PREFIX.get(matched) == Some(&byte) {
                self.pending.push(byte);
                self.in_payload = self.pending.len() == PREFIX.len();
            } else {
                self.release_first(plain, store, byte);
            }
            return;
        }
        let payload_len = self.pending.len() - PREFIX.len();
        let after_esc = self.pending.last() == Some(&ESC) && payload_len > 0;
        if byte == BEL || (byte == b'\\' && after_esc) {
            let end = if byte == BEL {
                self.pending.len()
            } else {
                self.pending.len() - 1
            };
            let mark = self.parse(&self.pending[PREFIX.len()..end]);
            match mark {
                Some(mark) => {
                    flush(plain, store);
                    store.push_mark(mark);
                    self.reset();
                }
                None => {
                    self.pending.push(byte);
                    self.release_all(plain);
                }
            }
        } else if after_esc || payload_len >= MAX_PAYLOAD_BYTES {
            // A stray ESC aborts the mark; an over-long payload is not one.
            self.release_first(plain, store, byte);
        } else {
            self.pending.push(byte);
        }
    }

    fn reset(&mut self) {
        self.pending.clear();
        self.in_payload = false;
    }

    fn release_all(&mut self, plain: &mut Vec<u8>) {
        plain.extend_from_slice(&self.pending);
        self.reset();
    }

    /// The held bytes plus `byte` are not a mark: release them as plain bytes,
    /// except that a trailing ESC (in `pending` or `byte`) may begin a new mark.
    fn release_first(&mut self, plain: &mut Vec<u8>, store: &mut CaptureStore, byte: u8) {
        let mut held = std::mem::take(&mut self.pending);
        self.in_payload = false;
        held.push(byte);
        // The first byte is an ESC that did not start a mark. Rescan the rest.
        plain.push(held[0]);
        for &next in &held[1..] {
            self.step(next, plain, store);
        }
    }

    fn parse(&self, payload: &[u8]) -> Option<Mark> {
        let mut fields = payload.split(|&b| b == b';');
        if fields.next()? != self.nonce.as_slice() {
            return None;
        }
        let kind = fields.next()?;
        let mark = match kind {
            b"A" => Mark::PromptStart,
            b"C" => Mark::OutputStart,
            b"E" => Mark::StderrApart,
            b"D" => {
                let exit = fields
                    .next()
                    .and_then(|status| std::str::from_utf8(status).ok())
                    .and_then(|status| status.trim().parse::<i32>().ok());
                Mark::CommandEnd { exit }
            }
            b"B" => {
                let cwd = LENIENT.decode(fields.next()?).ok()?;
                let command = LENIENT.decode(fields.next()?).ok()?;
                Mark::CommandStart {
                    cwd: path_from_bytes(&cwd),
                    command: String::from_utf8_lossy(&command).into_owned(),
                }
            }
            _ => return None,
        };
        // Any field left over means the mark is malformed.
        (fields.next().is_none()).then_some(mark)
    }
}

fn flush(plain: &mut Vec<u8>, store: &mut CaptureStore) {
    if !plain.is_empty() {
        store.push_output(Stream::Stdout, plain);
        plain.clear();
    }
}

#[cfg(unix)]
fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt as _;
    PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
}

#[cfg(not(unix))]
fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
}

#[cfg(unix)]
fn path_bytes(path: &std::path::Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt as _;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(not(unix))]
fn path_bytes(path: &std::path::Path) -> Vec<u8> {
    path.to_string_lossy().into_owned().into_bytes()
}

/// Encodes a mark in its BEL-terminated wire form.
pub fn encode_mark(nonce: &str, mark: &Mark) -> Vec<u8> {
    let mut out = PREFIX.to_vec();
    out.extend_from_slice(nonce.as_bytes());
    match mark {
        Mark::PromptStart => out.extend_from_slice(b";A"),
        Mark::OutputStart => out.extend_from_slice(b";C"),
        Mark::StderrApart => out.extend_from_slice(b";E"),
        Mark::CommandEnd { exit } => {
            out.extend_from_slice(b";D");
            if let Some(exit) = exit {
                out.push(b';');
                out.extend_from_slice(exit.to_string().as_bytes());
            }
        }
        Mark::CommandStart { cwd, command } => {
            out.extend_from_slice(b";B;");
            out.extend_from_slice(STANDARD.encode(path_bytes(cwd)).as_bytes());
            out.push(b';');
            out.extend_from_slice(STANDARD.encode(command.as_bytes()).as_bytes());
        }
    }
    out.push(BEL);
    out
}

/// A piece of the standard error stream: output, or one of the markers that
/// bound a command's standard error (see the module docs).
#[derive(Clone, PartialEq, Eq)]
pub enum StderrPiece {
    Output(Vec<u8>),
    Start,
    End,
}

/// Prints the variant and the output length only, never the output.
impl std::fmt::Debug for StderrPiece {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StderrPiece::Output(bytes) => write!(f, "Output({} bytes)", bytes.len()),
            StderrPiece::Start => f.write_str("Start"),
            StderrPiece::End => f.write_str("End"),
        }
    }
}

/// Splits the standard error stream into output and markers. State persists
/// across [`StderrScanner::split`] calls, so a marker may be split at any byte
/// offset; bytes that may still turn out to be a marker are held back (at most
/// one marker's length) and released in order once they are not one.
pub struct StderrScanner {
    start: Vec<u8>,
    end: Vec<u8>,
    pending: Vec<u8>,
}

impl StderrScanner {
    pub fn new(nonce: &str) -> Self {
        Self {
            start: encode_stderr_marker(nonce, &StderrPiece::Start),
            end: encode_stderr_marker(nonce, &StderrPiece::End),
            pending: Vec::new(),
        }
    }

    /// The pieces of one chunk, in order. Output pieces are never empty.
    pub fn split(&mut self, bytes: &[u8]) -> Vec<StderrPiece> {
        let mut pieces = Vec::new();
        let mut output = Vec::new();
        for &byte in bytes {
            self.step(byte, &mut output, &mut pieces);
        }
        if !output.is_empty() {
            pieces.push(StderrPiece::Output(output));
        }
        pieces
    }

    fn step(&mut self, byte: u8, output: &mut Vec<u8>, pieces: &mut Vec<StderrPiece>) {
        if self.pending.is_empty() && byte != ESC {
            output.push(byte);
            return;
        }
        self.pending.push(byte);
        let marker = if self.pending == self.start {
            Some(StderrPiece::Start)
        } else if self.pending == self.end {
            Some(StderrPiece::End)
        } else {
            None
        };
        if let Some(marker) = marker {
            if !output.is_empty() {
                pieces.push(StderrPiece::Output(std::mem::take(output)));
            }
            pieces.push(marker);
            self.pending.clear();
        } else if !self.start.starts_with(&self.pending) && !self.end.starts_with(&self.pending) {
            // Not a marker: the first byte is output, and the rest may hold the
            // ESC of a new one.
            let held = std::mem::take(&mut self.pending);
            output.push(held[0]);
            for &next in &held[1..] {
                self.step(next, output, pieces);
            }
        }
    }
}

/// Encodes a standard error marker; [`StderrPiece::Output`] encodes as its bytes.
pub fn encode_stderr_marker(nonce: &str, piece: &StderrPiece) -> Vec<u8> {
    let kind: &[u8] = match piece {
        StderrPiece::Output(bytes) => return bytes.clone(),
        StderrPiece::Start => b";S",
        StderrPiece::End => b";F",
    };
    let mut out = PREFIX.to_vec();
    out.extend_from_slice(nonce.as_bytes());
    out.extend_from_slice(kind);
    out.push(BEL);
    out
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::{FixedOffset, TimeZone};

    use super::*;
    use crate::{CommandRecord, FakeClock};

    const NONCE: &str = "n0nce";

    fn new_store() -> CaptureStore {
        let at = FixedOffset::west_opt(5 * 3600)
            .unwrap()
            .with_ymd_and_hms(2031, 3, 4, 9, 0, 0)
            .unwrap();
        CaptureStore::new(Arc::new(FakeClock::new(at)))
    }

    fn mark(m: &Mark) -> Vec<u8> {
        encode_mark(NONCE, m)
    }

    fn command_start() -> Mark {
        Mark::CommandStart {
            cwd: PathBuf::from("/work/project"),
            command: "ls -la".to_string(),
        }
    }

    fn session(exit: Option<i32>) -> Vec<u8> {
        let mut bytes = mark(&Mark::PromptStart);
        bytes.extend(mark(&command_start()));
        bytes.extend(mark(&Mark::OutputStart));
        bytes.extend_from_slice(b"hello\x1b[1m world\r\n");
        bytes.extend(mark(&Mark::CommandEnd { exit }));
        bytes
    }

    fn output(record: &CommandRecord) -> Vec<u8> {
        record
            .chunks()
            .flat_map(|chunk| chunk.bytes().iter().copied())
            .collect()
    }

    fn only(store: &CaptureStore) -> &CommandRecord {
        assert_eq!(store.len(), 1);
        store.last().unwrap()
    }

    #[test]
    fn a_mark_split_at_every_byte_offset_parses() {
        let bytes = session(Some(0));
        for split in 0..=bytes.len() {
            let mut store = new_store();
            let mut scanner = Scanner::new(NONCE);
            scanner.feed(Stream::Stdout, &bytes[..split], &mut store);
            scanner.feed(Stream::Stdout, &bytes[split..], &mut store);
            let record = only(&store);
            assert_eq!(record.command(), "ls -la", "split {split}");
            assert_eq!(record.directory(), std::path::Path::new("/work/project"));
            assert_eq!(record.exit(), Some(0), "split {split}");
            assert_eq!(output(record), b"hello\x1b[1m world\r\n", "split {split}");
        }
    }

    #[test]
    fn a_wrong_nonce_mark_is_ignored_and_counts_as_output() {
        let mut store = new_store();
        let mut scanner = Scanner::new(NONCE);
        let fake = encode_mark("other", &Mark::PromptStart);
        let mut bytes = mark(&Mark::OutputStart);
        bytes.extend_from_slice(b"a");
        bytes.extend_from_slice(&fake);
        bytes.extend_from_slice(b"b");
        scanner.feed(Stream::Stdout, &bytes, &mut store);
        let mut expected = b"a".to_vec();
        expected.extend_from_slice(&fake);
        expected.push(b'b');
        let record = store.running().unwrap();
        assert_eq!(output(record), expected);
    }

    #[test]
    fn an_osc_133_mark_is_ignored() {
        let mut store = new_store();
        let mut scanner = Scanner::new(NONCE);
        scanner.feed(Stream::Stdout, &mark(&Mark::OutputStart), &mut store);
        scanner.feed(Stream::Stdout, b"\x1b]133;D;0\x07x", &mut store);
        let record = store.running().unwrap();
        assert_eq!(output(record), b"\x1b]133;D;0\x07x");
    }

    #[test]
    fn d_with_status_two_gives_exit_two() {
        let mut store = new_store();
        let mut scanner = Scanner::new(NONCE);
        scanner.feed(Stream::Stdout, &session(Some(2)), &mut store);
        assert_eq!(only(&store).exit(), Some(2));
        let mut second = new_store();
        scanner.feed(Stream::Stdout, &session(None), &mut second);
        assert_eq!(only(&second).exit(), None);
    }

    #[test]
    fn full_screen_switch_split_across_chunks_sets_full_screen() {
        let mut store = new_store();
        let mut scanner = Scanner::new(NONCE);
        scanner.feed(Stream::Stdout, &mark(&Mark::OutputStart), &mut store);
        scanner.feed(Stream::Stdout, b"\x1b[?10", &mut store);
        assert!(!store.running().unwrap().full_screen());
        scanner.feed(Stream::Stdout, b"49h", &mut store);
        let record = store.running().unwrap();
        assert!(record.full_screen());
        assert_eq!(output(record), b"\x1b[?1049h");
    }

    #[test]
    fn bytes_between_d_and_the_next_c_are_not_output() {
        let mut store = new_store();
        let mut scanner = Scanner::new(NONCE);
        scanner.feed(Stream::Stdout, &session(Some(0)), &mut store);
        scanner.feed(Stream::Stdout, b"prompt text", &mut store);
        scanner.feed(Stream::Stdout, &mark(&Mark::PromptStart), &mut store);
        scanner.feed(Stream::Stdout, b"more", &mut store);
        assert_eq!(output(only(&store)), b"hello\x1b[1m world\r\n");
        scanner.feed(Stream::Stdout, &mark(&Mark::OutputStart), &mut store);
        scanner.feed(Stream::Stdout, b"next", &mut store);
        assert_eq!(output(store.running().unwrap()), b"next");
    }

    /// Joins adjacent output pieces, so splits at different offsets compare equal.
    fn joined(pieces: Vec<StderrPiece>) -> Vec<StderrPiece> {
        let mut out: Vec<StderrPiece> = Vec::new();
        for piece in pieces {
            match (out.last_mut(), piece) {
                (Some(StderrPiece::Output(last)), StderrPiece::Output(bytes)) => last.extend(bytes),
                (_, piece) => out.push(piece),
            }
        }
        out
    }

    #[test]
    fn stderr_markers_split_at_every_byte_offset_are_found() {
        let start = encode_stderr_marker(NONCE, &StderrPiece::Start);
        let end = encode_stderr_marker(NONCE, &StderrPiece::End);
        let wrong = encode_stderr_marker("other", &StderrPiece::Start);
        let mut bytes = b"\x1bx".to_vec();
        bytes.extend(&start);
        bytes.extend_from_slice(b"err\x1b");
        bytes.extend(&wrong);
        bytes.extend(&end);
        bytes.extend_from_slice(b"after");
        let mut middle = b"err\x1b".to_vec();
        middle.extend(&wrong);
        let expected = vec![
            StderrPiece::Output(b"\x1bx".to_vec()),
            StderrPiece::Start,
            StderrPiece::Output(middle),
            StderrPiece::End,
            StderrPiece::Output(b"after".to_vec()),
        ];
        for split in 0..=bytes.len() {
            let mut scanner = StderrScanner::new(NONCE);
            let mut pieces = scanner.split(&bytes[..split]);
            pieces.extend(scanner.split(&bytes[split..]));
            assert_eq!(joined(pieces), expected, "split {split}");
        }
    }

    #[test]
    fn a_truncated_mark_waits_for_the_rest() {
        let mut store = new_store();
        let mut scanner = Scanner::new(NONCE);
        scanner.feed(Stream::Stdout, &mark(&Mark::OutputStart), &mut store);
        let end = mark(&Mark::CommandEnd { exit: Some(1) });
        scanner.feed(Stream::Stdout, b"out", &mut store);
        scanner.feed(Stream::Stdout, &end[..end.len() - 1], &mut store);
        let record = store.running().unwrap();
        assert_eq!(output(record), b"out");
        scanner.feed(Stream::Stdout, &end[end.len() - 1..], &mut store);
        assert!(store.running().is_none());
        assert_eq!(only(&store).exit(), Some(1));
        assert_eq!(output(only(&store)), b"out");
    }
}

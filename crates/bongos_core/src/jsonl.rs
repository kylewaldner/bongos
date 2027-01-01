//! JSON lines files: append and read records.
//!
//! - [`append_all`] writes already-encoded lines in one write (with an optional `sync_data`), so
//!   a crash leaves at most one torn last line; [`append`] is its one-record serde form.
//! - [`read_all_with`] reads a whole file and [`read_from_with`] reads the bytes after an offset
//!   (the tail form), each line through a parse closure; [`read_all`] and [`read_from`] parse
//!   with serde.
//! - Default policy: blank lines are skipped, an unparsable or unterminated last line is skipped,
//!   an unparsable middle line is an error. [`ReadOptions`] changes the last two.
//! - [`torn_tail_len`] measures a last line a crash left without its newline.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

use serde::Serialize;
use serde::de::DeserializeOwned;

/// How [`append_all`] writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AppendOptions {
    /// Make the lines durable (`sync_data`) before returning.
    pub sync: bool,
}

/// Appends each of `lines` (already encoded, without its newline) plus `\n` to the file at
/// `path`, creating it and its parent directories, in one write. No lines: nothing is written and
/// no file is made.
pub fn append_all(
    path: &Path,
    lines: impl IntoIterator<Item = impl AsRef<str>>,
    options: AppendOptions,
) -> io::Result<()> {
    let written = write_joined(lines, || {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        OpenOptions::new().create(true).append(true).open(path)
    })?;
    match written {
        Some(file) if options.sync => file.sync_data(),
        _ => Ok(()),
    }
}

/// Appends `record` as one JSON line to the file at `path` (see [`append_all`]).
pub fn append<T: Serialize>(path: &Path, record: &T, options: AppendOptions) -> io::Result<()> {
    let line = serde_json::to_string(record).map_err(io::Error::other)?;
    append_all(path, [line], options)
}

/// Joins `lines` into one buffer and, when it is not empty, opens the writer and writes the
/// buffer with one `write_all`. Returns the writer it opened, `None` when there was nothing to
/// write.
fn write_joined<W: Write>(
    lines: impl IntoIterator<Item = impl AsRef<str>>,
    open: impl FnOnce() -> io::Result<W>,
) -> io::Result<Option<W>> {
    let mut buffer = String::new();
    for line in lines {
        buffer.push_str(line.as_ref());
        buffer.push('\n');
    }
    if buffer.is_empty() {
        return Ok(None);
    }
    let mut writer = open()?;
    writer.write_all(buffer.as_bytes())?;
    Ok(Some(writer))
}

/// What a reader does with a complete line that does not parse (invalid UTF-8, or rejected by
/// the parse closure).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Invalid {
    /// The read fails, unless the line is the last non-blank one (a torn write), which is
    /// skipped.
    #[default]
    Error,
    /// The line is skipped.
    Skip,
    /// The line is recorded in [`Read::malformed`] and consumed.
    Collect,
}

/// What a reader does with a last line that has no newline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TornLast {
    /// The line is kept when it parses and skipped when it does not; the offset moves past it.
    #[default]
    Skip,
    /// The line may still be growing: it is left unread and the offset stays before it.
    Leave,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReadOptions {
    pub invalid: Invalid,
    pub torn_last: TornLast,
}

/// A line that did not parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Malformed {
    /// Byte offset of the start of the line.
    pub at: u64,
    pub error: String,
}

/// What a read found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Read<T> {
    pub items: Vec<T>,
    /// The bad lines, under [`Invalid::Collect`].
    pub malformed: Vec<Malformed>,
    /// Where to read next time: just after the last line consumed.
    pub offset: u64,
    /// The offset asked for was past the end of the bytes (the file was truncated), so the read
    /// restarted at 0.
    pub reset: bool,
}

impl<T> Default for Read<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            malformed: Vec::new(),
            offset: 0,
            reset: false,
        }
    }
}

/// Reads every line of the file at `path` through `parse`. A missing file reads as empty; a bad
/// line under [`Invalid::Error`] is an [`io::ErrorKind::InvalidData`] error.
pub fn read_all_with<T>(
    path: &Path,
    options: ReadOptions,
    parse: impl FnMut(&str) -> Result<T, String>,
) -> io::Result<Read<T>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Read::default()),
        Err(error) => return Err(error),
    };
    read_from_with(&bytes, 0, options, parse).map_err(|bad| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{}: line at byte {}: {}", path.display(), bad.at, bad.error),
        )
    })
}

/// Reads the file at `path` as JSON lines of `T` (see [`read_all_with`]).
pub fn read_all<T: DeserializeOwned>(path: &Path, options: ReadOptions) -> io::Result<Read<T>> {
    read_all_with(path, options, from_json)
}

/// Reads the lines of `bytes` from byte `offset` on through `parse`. An offset past the end
/// restarts at 0 (`reset`). The error is the first bad line under [`Invalid::Error`].
pub fn read_from_with<T>(
    bytes: &[u8],
    offset: u64,
    options: ReadOptions,
    mut parse: impl FnMut(&str) -> Result<T, String>,
) -> Result<Read<T>, Malformed> {
    let start = usize::try_from(offset)
        .ok()
        .filter(|start| *start <= bytes.len());
    let reset = start.is_none();
    let mut position = start.unwrap_or(0);
    let mut out = Read {
        offset: position as u64,
        reset,
        ..Read::default()
    };
    let mut parse_line = |raw: &[u8]| -> Option<Result<T, String>> {
        match std::str::from_utf8(raw) {
            Ok(text) if text.trim().is_empty() => None,
            Ok(text) => Some(parse(text)),
            Err(error) => Some(Err(error.to_string())),
        }
    };
    while position < bytes.len() {
        let rest = &bytes[position..];
        let Some(end) = rest.iter().position(|byte| *byte == b'\n') else {
            if options.torn_last == TornLast::Leave {
                break;
            }
            if let Some(Ok(item)) = parse_line(rest) {
                out.items.push(item);
            }
            out.offset = bytes.len() as u64;
            break;
        };
        match parse_line(&rest[..end]) {
            None => {}
            Some(Ok(item)) => out.items.push(item),
            Some(Err(error)) => {
                let bad = Malformed {
                    at: position as u64,
                    error,
                };
                match options.invalid {
                    Invalid::Skip => {}
                    Invalid::Collect => out.malformed.push(bad),
                    Invalid::Error => {
                        let last = rest[end + 1..].iter().all(u8::is_ascii_whitespace);
                        if !last {
                            return Err(bad);
                        }
                    }
                }
            }
        }
        position += end + 1;
        out.offset = position as u64;
    }
    Ok(out)
}

/// Reads `bytes` from `offset` on as JSON lines of `T` (see [`read_from_with`]).
pub fn read_from<T: DeserializeOwned>(
    bytes: &[u8],
    offset: u64,
    options: ReadOptions,
) -> Result<Read<T>, Malformed> {
    read_from_with(bytes, offset, options, from_json)
}

fn from_json<T: DeserializeOwned>(text: &str) -> Result<T, String> {
    serde_json::from_str(text).map_err(|error| error.to_string())
}

/// The length of the last line of `bytes` when it has no newline (a write a crash cut short); 0
/// when `bytes` is empty or ends with `\n`.
pub fn torn_tail_len(bytes: &[u8]) -> usize {
    match bytes.iter().rposition(|byte| *byte == b'\n') {
        Some(index) => bytes.len() - index - 1,
        None => bytes.len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::{Value, json};

    fn options(invalid: Invalid, torn_last: TornLast) -> ReadOptions {
        ReadOptions { invalid, torn_last }
    }

    fn numbers(bytes: &[u8], offset: u64, options: ReadOptions) -> Result<Read<u64>, Malformed> {
        read_from(bytes, offset, options)
    }

    #[test]
    fn blank_lines_are_skipped() {
        let read = numbers(b"1\n\n  \n2\n", 0, ReadOptions::default()).unwrap();
        assert_eq!(read.items, vec![1, 2]);
        assert_eq!(read.offset, 8);
        assert!(read.malformed.is_empty());
    }

    #[test]
    fn torn_last_line_is_skipped_or_kept_by_default() {
        let read = numbers(b"1\n2\n{\"torn", 0, ReadOptions::default()).unwrap();
        assert_eq!(read.items, vec![1, 2]);
        assert_eq!(read.offset, 10);
        assert!(read.malformed.is_empty());

        let read = numbers(b"1\n2", 0, ReadOptions::default()).unwrap();
        assert_eq!(read.items, vec![1, 2]);
        assert_eq!(read.offset, 3);
    }

    #[test]
    fn torn_last_line_left_for_the_next_read() {
        let leave = options(Invalid::Error, TornLast::Leave);
        let read = numbers(b"1\n2", 0, leave).unwrap();
        assert_eq!(read.items, vec![1]);
        assert_eq!(read.offset, 2);

        let read = numbers(b"1\n23\n", read.offset, leave).unwrap();
        assert_eq!(read.items, vec![23]);
        assert_eq!(read.offset, 5);
    }

    #[test]
    fn bad_middle_line_is_an_error_and_bad_last_line_is_not() {
        let error = numbers(b"1\nnope\n2\n", 0, ReadOptions::default()).unwrap_err();
        assert_eq!(error.at, 2);
        assert!(!error.error.is_empty());

        let read = numbers(b"1\nnope\n\n", 0, ReadOptions::default()).unwrap();
        assert_eq!(read.items, vec![1]);
        assert_eq!(read.offset, 8);
    }

    #[test]
    fn invalid_skip_drops_bad_lines() {
        let bytes = b"1\nnope\n\xff\xfe\n2\n";
        let read = numbers(bytes, 0, options(Invalid::Skip, TornLast::Skip)).unwrap();
        assert_eq!(read.items, vec![1, 2]);
        assert!(read.malformed.is_empty());
        assert_eq!(read.offset, bytes.len() as u64);
    }

    #[test]
    fn invalid_collect_records_offsets_and_moves_on() {
        let bytes = b"1\nnope\n\xff\xfe\n2\nbad\n";
        let read = numbers(bytes, 0, options(Invalid::Collect, TornLast::Leave)).unwrap();
        assert_eq!(read.items, vec![1, 2]);
        let at: Vec<u64> = read.malformed.iter().map(|bad| bad.at).collect();
        assert_eq!(at, vec![2, 7, 12]);
        assert_eq!(read.offset, bytes.len() as u64);
    }

    #[test]
    fn empty_and_missing_files_read_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.jsonl");
        let read: Read<Value> = read_all(&missing, ReadOptions::default()).unwrap();
        assert_eq!(read, Read::default());

        let empty = dir.path().join("empty.jsonl");
        fs::write(&empty, "").unwrap();
        let read: Read<Value> = read_all(&empty, ReadOptions::default()).unwrap();
        assert_eq!(read, Read::default());

        let read = numbers(b"", 0, ReadOptions::default()).unwrap();
        assert_eq!(read, Read::default());
    }

    #[test]
    fn read_all_reports_a_bad_middle_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.jsonl");
        fs::write(&path, "1\nnope\n2\n").unwrap();
        let error = read_all::<u64>(&path, ReadOptions::default()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn offset_past_the_end_resets_to_zero() {
        let read = numbers(b"1\n2\n", 40, ReadOptions::default()).unwrap();
        assert!(read.reset);
        assert_eq!(read.items, vec![1, 2]);
        assert_eq!(read.offset, 4);

        let read = numbers(b"1\n2\n", 4, ReadOptions::default()).unwrap();
        assert!(!read.reset);
        assert!(read.items.is_empty());
        assert_eq!(read.offset, 4);
    }

    #[test]
    fn closure_rejected_line_follows_the_invalid_option() {
        let bytes = b"1\n7\n2\n";
        let parse = |text: &str| match text.parse::<u64>() {
            Ok(7) => Err("seven is not allowed".to_string()),
            Ok(n) => Ok(n),
            Err(error) => Err(error.to_string()),
        };
        let rejected = Malformed {
            at: 2,
            error: "seven is not allowed".into(),
        };

        let error = read_from_with(bytes, 0, ReadOptions::default(), parse).unwrap_err();
        assert_eq!(error, rejected);

        let skip = options(Invalid::Skip, TornLast::Skip);
        let read = read_from_with(bytes, 0, skip, parse).unwrap();
        assert_eq!(read.items, vec![1, 2]);
        assert!(read.malformed.is_empty());

        let collect = options(Invalid::Collect, TornLast::Skip);
        let read = read_from_with(bytes, 0, collect, parse).unwrap();
        assert_eq!(read.items, vec![1, 2]);
        assert_eq!(read.malformed, vec![rejected]);
    }

    #[test]
    fn torn_tail_len_measures_the_unterminated_line() {
        assert_eq!(torn_tail_len(b""), 0);
        assert_eq!(torn_tail_len(b"a\n"), 0);
        assert_eq!(torn_tail_len(b"a\nbcd"), 3);
        assert_eq!(torn_tail_len(b"abc"), 3);
    }

    #[derive(Default)]
    struct CountingWriter {
        writes: usize,
        bytes: Vec<u8>,
    }

    impl Write for CountingWriter {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            self.writes += 1;
            self.bytes.extend_from_slice(buffer);
            Ok(buffer.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn append_all_issues_one_write() {
        let writer = write_joined(["a", "b", "c"], || Ok(CountingWriter::default()))
            .unwrap()
            .unwrap();
        assert_eq!(writer.writes, 1);
        assert_eq!(writer.bytes, b"a\nb\nc\n");

        let opened = write_joined(Vec::<String>::new(), || -> io::Result<CountingWriter> {
            panic!("nothing to write, so nothing is opened")
        })
        .unwrap();
        assert!(opened.is_none());
    }

    #[test]
    fn append_all_and_append_write_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("log.jsonl");
        append_all(&path, Vec::<String>::new(), AppendOptions::default()).unwrap();
        assert!(!path.exists());

        append_all(&path, ["1", "2"], AppendOptions { sync: true }).unwrap();
        append(&path, &json!({"n": 3}), AppendOptions::default()).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "1\n2\n{\"n\":3}\n");

        let read: Read<Value> = read_all(&path, ReadOptions::default()).unwrap();
        assert_eq!(read.items, vec![json!(1), json!(2), json!({"n": 3})]);
    }
}

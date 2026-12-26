//! Plain text from captured output, for handing to a reader that wants words and
//! not terminal escapes.
//!
//! [`deliver`] strips the escape sequences from the chosen records and joins them
//! in run order. Stripping uses a `vte` parser: printable characters, `\n` and
//! `\t` are kept; `\r` moves back to the line start so later text overwrites the
//! earlier text (a progress bar gives its last state); `\b` deletes the previous
//! character on the line; every CSI, OSC (shell integration marks included), DCS
//! and other escape is dropped. Invalid UTF-8 becomes U+FFFD. Parser state carries
//! across the chunks of one record, which are processed in arrival order as one
//! sequence, whichever streams were chosen.
//!
//! Layout choices: the text of one record has its trailing newlines removed, so
//! a record ends on its last line of text with no final newline. When output was
//! dropped between the head and the tail, the line
//! `... output cut here, N lines omitted ...` sits on its own line between them
//! (the head and the tail are stripped separately, each with a fresh parser).
//! With two or more records each one is headed by `$ <command line>` and records
//! are separated by one blank line; a single record has no heading.

use vte::{Params, Parser, Perform};

use crate::mark::Stream;
use crate::record::{CommandRecord, OutputChunk};

/// Which stream's output to deliver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamChoice {
    Stdout,
    Stderr,
    Both,
}

impl StreamChoice {
    fn includes(self, stream: Stream) -> bool {
        match self {
            StreamChoice::Both => true,
            StreamChoice::Stdout => stream == Stream::Stdout,
            StreamChoice::Stderr => stream == Stream::Stderr,
        }
    }
}

/// Something the reader should know about the text it got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Note {
    /// A record was still running, so its output may be incomplete.
    Running,
    /// A record drew a full-screen interface and contributes no text.
    FullScreen,
    /// A record's streams cannot be told apart, so it contributes no text for a
    /// single stream.
    NotSeparable,
}

/// The text of the chosen records and the notes about it.
#[derive(Clone, PartialEq, Eq)]
pub struct Delivery {
    pub text: String,
    /// One entry per kind, in the order Running, FullScreen, NotSeparable.
    pub notes: Vec<Note>,
}

/// Prints sizes only, never the text.
impl std::fmt::Debug for Delivery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Delivery")
            .field("text_len", &self.text.len())
            .field("notes", &self.notes)
            .finish()
    }
}

/// Plain text of `records` in run order (by id) for the chosen stream.
pub fn deliver(records: &[CommandRecord], choice: StreamChoice) -> Delivery {
    let mut ordered: Vec<&CommandRecord> = records.iter().collect();
    ordered.sort_by_key(|record| record.id());
    let multiple = ordered.len() >= 2;
    let (mut running, mut full_screen, mut not_separable) = (false, false, false);
    let mut sections = Vec::with_capacity(ordered.len());
    for record in ordered {
        running |= record.is_running();
        let body = if record.full_screen() {
            full_screen = true;
            String::new()
        } else if !record.separable() && choice != StreamChoice::Both {
            not_separable = true;
            String::new()
        } else {
            record_text(record, choice)
        };
        if multiple {
            let mut section = format!("$ {}", record.command());
            if !body.is_empty() {
                section.push('\n');
                section.push_str(&body);
            }
            sections.push(section);
        } else {
            sections.push(body);
        }
    }
    let mut notes = Vec::new();
    if running {
        notes.push(Note::Running);
    }
    if full_screen {
        notes.push(Note::FullScreen);
    }
    if not_separable {
        notes.push(Note::NotSeparable);
    }
    Delivery {
        text: sections.join("\n\n"),
        notes,
    }
}

fn record_text(record: &CommandRecord, choice: StreamChoice) -> String {
    let mut text = strip(record.head_chunks(), choice);
    if record.dropped_bytes() > 0 {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&format!(
            "... output cut here, {} lines omitted ...\n",
            record.dropped_lines()
        ));
    }
    text.push_str(&strip(record.tail_chunks(), choice));
    text.truncate(text.trim_end_matches('\n').len());
    text
}

fn strip<'a>(chunks: impl Iterator<Item = &'a OutputChunk>, choice: StreamChoice) -> String {
    let mut parser = Parser::new();
    let mut lines = Lines::default();
    for chunk in chunks.filter(|chunk| choice.includes(chunk.stream())) {
        parser.advance(&mut lines, chunk.bytes());
    }
    lines.finish()
}

/// Collects finished lines and the line being written.
#[derive(Default)]
struct Lines {
    done: String,
    line: Vec<char>,
    column: usize,
}

impl Lines {
    fn finish(mut self) -> String {
        self.done.extend(self.line.iter());
        self.done
    }
}

impl Perform for Lines {
    fn print(&mut self, c: char) {
        if self.column < self.line.len() {
            self.line[self.column] = c;
        } else {
            self.line.push(c);
        }
        self.column += 1;
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            b'\n' => {
                self.done.extend(self.line.drain(..));
                self.done.push('\n');
                self.column = 0;
            }
            b'\t' => self.print('\t'),
            b'\r' => self.column = 0,
            0x08 => {
                if self.column > 0 {
                    self.column -= 1;
                    self.line.remove(self.column);
                }
            }
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, _: &Params, _: &[u8], _: bool, _: char) {}
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use chrono::{FixedOffset, TimeZone};

    use super::*;
    use crate::{CaptureStore, FakeClock, Limits, Mark};

    fn store(limits: Limits) -> CaptureStore {
        let start = FixedOffset::west_opt(5 * 3600)
            .unwrap()
            .with_ymd_and_hms(2031, 3, 4, 9, 0, 0)
            .unwrap();
        CaptureStore::with_limits(Arc::new(FakeClock::new(start)), limits)
    }

    fn roomy() -> Limits {
        Limits {
            head_bytes: 1000,
            tail_bytes: 1000,
            total_bytes: 100_000,
            max_records: 200,
        }
    }

    fn run(store: &mut CaptureStore, command: &str, output: &[u8]) {
        store.push_mark(Mark::CommandStart {
            cwd: PathBuf::from("/work"),
            command: command.to_string(),
        });
        store.push_mark(Mark::OutputStart);
        store.push_output(Stream::Stdout, output);
    }

    fn finish(store: &mut CaptureStore) {
        store.push_mark(Mark::CommandEnd { exit: Some(0) });
    }

    fn records(store: &CaptureStore) -> Vec<CommandRecord> {
        store.records().cloned().collect()
    }

    fn one(output: &[u8]) -> String {
        let mut store = store(roomy());
        run(&mut store, "cmd", output);
        finish(&mut store);
        deliver(&records(&store), StreamChoice::Both).text
    }

    #[test]
    fn colors_and_cursor_moves_are_removed() {
        let text = one(b"\x1b[31mred\x1b[0m \x1b[2Kok\x1b[1;1H\x1b]0;title\x07 end\n");
        assert_eq!(text, "red ok end");
    }

    #[test]
    fn progress_bar_with_carriage_return_gives_last_state() {
        assert_eq!(one(b"10%\r50%\r100%\ndone\n"), "100%\ndone");
    }

    #[test]
    fn backspace_deletes_previous_and_stops_at_line_start() {
        assert_eq!(one(b"abc\x08\x08x\n\x08y\n"), "ax\ny");
    }

    #[test]
    fn invalid_utf8_becomes_replacement_character() {
        assert_eq!(one(b"a\xffb\xc3\x28c\n"), "a\u{fffd}b\u{fffd}(c");
    }

    #[test]
    fn two_records_are_in_run_order_with_headings() {
        let mut store = store(roomy());
        run(&mut store, "echo one", b"one\n");
        finish(&mut store);
        run(&mut store, "echo two", b"two\n");
        finish(&mut store);
        let mut records = records(&store);
        records.reverse();
        let delivery = deliver(&records, StreamChoice::Both);
        assert_eq!(delivery.text, "$ echo one\none\n\n$ echo two\ntwo");
        assert!(delivery.notes.is_empty());
    }

    #[test]
    fn cut_mark_shows_the_omitted_line_count() {
        let mut store = store(Limits {
            head_bytes: 8,
            tail_bytes: 8,
            total_bytes: 1000,
            max_records: 200,
        });
        run(&mut store, "cmd", b"one\ntwo\nm1\nm2\ntail-end");
        finish(&mut store);
        let text = deliver(&records(&store), StreamChoice::Both).text;
        assert_eq!(
            text,
            "one\ntwo\n... output cut here, 2 lines omitted ...\ntail-end"
        );
    }

    #[test]
    fn full_screen_record_gives_no_text_and_a_note() {
        let mut store = store(roomy());
        run(&mut store, "vim", b"\x1b[?1049hscreen");
        assert!(store.set_full_screen(true));
        finish(&mut store);
        let delivery = deliver(&records(&store), StreamChoice::Both);
        assert_eq!(delivery.text, "");
        assert_eq!(delivery.notes, vec![Note::FullScreen]);
    }

    #[test]
    fn stdout_only_on_a_non_separable_record_gives_a_note_and_no_text() {
        let mut store = store(roomy());
        run(&mut store, "cmd", b"mixed\n");
        assert!(store.set_separable(false));
        finish(&mut store);
        let records = records(&store);
        let delivery = deliver(&records, StreamChoice::Stdout);
        assert_eq!(delivery.text, "");
        assert_eq!(delivery.notes, vec![Note::NotSeparable]);
        assert_eq!(deliver(&records, StreamChoice::Both).text, "mixed");
    }
}

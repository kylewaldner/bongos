//! Command capture wiring: the PTY tee, the per-terminal store and the display-only capture
//! path. Every test runs without a real PTY and reads a fake clock.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use alacritty_terminal::event::{OnResize, WindowSize};
use alacritty_terminal::tty::{ChildEvent, EventedPty, EventedReadWrite};
use bongos_terminal_capture::{
    CaptureHandle, Clock as _, CommandRecord, FakeClock, LocalTime, Mark, encode_mark, new_handle,
};
use chrono::TimeDelta;
use gpui::{AppContext as _, Context, Entity, IntoElement, Render, TestAppContext, Window, div};
use polling::{Event as PollEvent, PollMode, Poller};
use task::SpawnInTerminal;
use util::paths::PathStyle;

use crate::alacritty::{CaptureTap, TeePty};
use crate::terminal_settings::{AlternateScroll, CursorShape};
use crate::{Terminal, TerminalBuilder, capture_parts};

const NONCE: &str = "0123456789abcdef0123456789abcdef";

fn mark(mark: Mark) -> Vec<u8> {
    encode_mark(NONCE, &mark)
}

/// One prompt and one command (`echo <text>` in `cwd`) that prints `text` and exits 0.
fn marked_command(cwd: &str, text: &str) -> Vec<u8> {
    let mut bytes = mark(Mark::PromptStart);
    bytes.extend_from_slice(b"$ ");
    bytes.extend(mark(Mark::CommandStart {
        cwd: PathBuf::from(cwd),
        command: format!("echo {text}"),
    }));
    bytes.extend(mark(Mark::OutputStart));
    bytes.extend_from_slice(format!("{text}\r\n").as_bytes());
    bytes.extend(mark(Mark::CommandEnd { exit: Some(0) }));
    bytes
}

fn output_text(record: &CommandRecord) -> String {
    let bytes: Vec<u8> = record
        .chunks()
        .flat_map(|chunk| chunk.bytes().iter().copied())
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn fake_clock() -> FakeClock {
    FakeClock::new(LocalTime::default())
}

fn builder(cx: &mut Context<Terminal>) -> TerminalBuilder {
    TerminalBuilder::new_display_only(
        CursorShape::default(),
        AlternateScroll::On,
        None,
        0,
        cx.background_executor(),
        PathStyle::local(),
    )
}

fn capturing_terminal(cx: &mut TestAppContext, clock: &FakeClock) -> Entity<Terminal> {
    let clock = Arc::new(clock.clone());
    cx.new(|cx| builder(cx).with_capture(NONCE, clock).subscribe(cx))
}

/// Reads `data` back `chunk` bytes at a time, then reports end of file or an error.
struct ChunkReader {
    data: Vec<u8>,
    position: usize,
    chunk: usize,
    error_at_end: bool,
}

impl Read for ChunkReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = self.data.len() - self.position;
        if remaining == 0 {
            return if self.error_at_end {
                Err(io::Error::other("pty gone"))
            } else {
                Ok(0)
            };
        }
        let count = remaining.min(self.chunk).min(buf.len());
        buf[..count].copy_from_slice(&self.data[self.position..self.position + count]);
        self.position += count;
        Ok(count)
    }
}

/// A PTY with no process behind it.
struct FakePty {
    reader: ChunkReader,
    writer: Vec<u8>,
}

impl FakePty {
    fn new(data: &[u8], chunk: usize) -> Self {
        Self {
            reader: ChunkReader {
                data: data.to_vec(),
                position: 0,
                chunk,
                error_at_end: false,
            },
            writer: Vec::new(),
        }
    }
}

impl EventedReadWrite for FakePty {
    type Reader = ChunkReader;
    type Writer = Vec<u8>;

    unsafe fn register(&mut self, _: &Arc<Poller>, _: PollEvent, _: PollMode) -> io::Result<()> {
        Ok(())
    }

    fn reregister(&mut self, _: &Arc<Poller>, _: PollEvent, _: PollMode) -> io::Result<()> {
        Ok(())
    }

    fn deregister(&mut self, _: &Arc<Poller>) -> io::Result<()> {
        Ok(())
    }

    fn reader(&mut self) -> &mut Self::Reader {
        &mut self.reader
    }

    fn writer(&mut self) -> &mut Self::Writer {
        &mut self.writer
    }
}

impl EventedPty for FakePty {
    fn next_child_event(&mut self) -> Option<ChildEvent> {
        None
    }
}

impl OnResize for FakePty {
    fn on_resize(&mut self, _: WindowSize) {}
}

/// Everything alacritty's reader would get from `pty`, read with a buffer of `buffer` bytes.
fn read_to_end<P: EventedReadWrite>(pty: &mut P, buffer: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = vec![0; buffer];
    loop {
        match pty.reader().read(&mut buf)? {
            0 => return Ok(out),
            read => out.extend_from_slice(&buf[..read]),
        }
    }
}

fn tap(store: &CaptureHandle) -> CaptureTap {
    CaptureTap::new(NONCE.to_string(), store.clone(), Arc::default())
}

/// The reader thread takes a tee by type, like the plain PTY.
fn assert_spawnable<P: EventedPty + OnResize + Send + 'static>() {}

#[test]
fn tee_pty_can_drive_the_event_loop() {
    assert_spawnable::<TeePty<FakePty>>();
    assert_spawnable::<TeePty<alacritty_terminal::tty::Pty>>();
}

#[test]
fn tee_passes_every_byte_unchanged_and_in_order() {
    let mut data = b"before\r\n".to_vec();
    data.extend(marked_command("/work", "teed"));
    data.extend_from_slice(b"\x1b]133;A\x07after");
    let store = new_handle(Arc::new(fake_clock()));

    for (chunk, buffer) in [(1, 4096), (5, 3), (7, 4096), (4096, 4096)] {
        let plain = read_to_end(&mut FakePty::new(&data, chunk), buffer).unwrap();
        let mut tee = TeePty::new(FakePty::new(&data, chunk), tap(&store));
        let teed = read_to_end(&mut tee, buffer).unwrap();
        assert_eq!(plain, data, "chunk {chunk}, buffer {buffer}");
        assert_eq!(teed, plain, "chunk {chunk}, buffer {buffer}");
    }

    let store = store.lock();
    assert_eq!(
        store.len(),
        4,
        "one record per pass, marks split at every offset"
    );
    assert!(
        store
            .records()
            .all(|record| record.command() == "echo teed" && output_text(record) == "teed\r\n")
    );
}

#[test]
fn tee_writes_go_to_the_inner_pty_untouched() {
    let store = new_handle(Arc::new(fake_clock()));
    let mut tee = TeePty::new(FakePty::new(b"", 1), tap(&store));
    io::Write::write_all(tee.writer(), b"ls\r").unwrap();
    assert_eq!(tee.writer().as_slice(), b"ls\r");
    assert!(store.lock().is_empty());
}

#[test]
fn tee_passes_a_read_error_through() {
    let store = new_handle(Arc::new(fake_clock()));
    let mut inner = FakePty::new(b"partial", 4096);
    inner.reader.error_at_end = true;
    let mut tee = TeePty::new(inner, tap(&store));
    let mut buf = [0; 64];
    assert_eq!(tee.reader().read(&mut buf).unwrap(), 7);
    let error = tee.reader().read(&mut buf).unwrap_err();
    assert_eq!(
        error.kind(),
        io::ErrorKind::Other,
        "the reader ends as it does untapped"
    );
}

#[test]
fn tee_scanner_panic_disables_capture_not_the_bytes() {
    let store = new_handle(Arc::new(fake_clock()));
    let disabled = Arc::default();
    let mut tap = CaptureTap::new(NONCE.to_string(), store.clone(), Arc::clone(&disabled));
    tap.panic_on_feed = true;
    let data = marked_command("/work", "still shown");
    let mut tee = TeePty::new(FakePty::new(&data, 4096), tap);

    assert_eq!(read_to_end(&mut tee, 4096).unwrap(), data);
    assert!(disabled.load(std::sync::atomic::Ordering::Acquire));
    assert!(store.try_lock().is_some(), "the panic released the lock");
    assert!(store.lock().is_empty());
}

#[gpui::test]
async fn marked_output_gives_a_record(cx: &mut TestAppContext) {
    let clock = fake_clock();
    let terminal = capturing_terminal(cx, &clock);
    let started = clock.now();

    terminal.update(cx, |terminal, cx| {
        assert!(
            terminal.capture().unwrap().lock().is_empty(),
            "first use: empty"
        );
        assert!(
            !terminal.integration_active(),
            "inactive before the first prompt"
        );
        let bytes = marked_command("/work/project", "hello");
        let (first, rest) = bytes.split_at(bytes.len() - 5);
        terminal.write_output(first, cx);
        clock.advance(TimeDelta::seconds(2));
        terminal.write_output(rest, cx);
    });

    terminal.read_with(cx, |terminal, _| {
        assert!(terminal.integration_active());
        assert_eq!(terminal.shell_integration_nonce(), Some(NONCE));
        let store = terminal.capture().unwrap();
        let store = store.lock();
        assert_eq!(store.len(), 1);
        let record = store.last().unwrap();
        assert_eq!(record.command(), "echo hello");
        assert_eq!(record.directory(), Path::new("/work/project"));
        assert_eq!(record.exit(), Some(0));
        assert_eq!(output_text(record), "hello\r\n");
        assert_eq!(record.started(), started);
        assert_eq!(record.ended(), Some(started + TimeDelta::seconds(2)));
        assert!(
            !terminal.get_content().contains(NONCE),
            "marks are not shown as text"
        );
    });
}

#[gpui::test]
async fn display_output_is_identical_with_and_without_capture(cx: &mut TestAppContext) {
    let clock = fake_clock();
    let captured = capturing_terminal(cx, &clock);
    let plain = cx.new(|cx| builder(cx).subscribe(cx));
    let mut bytes = b"line one\nline two\r\n".to_vec();
    bytes.extend(marked_command("/work", "shown"));
    bytes.extend_from_slice(b"\x1b[31mred\x1b[0m \x1b]133;A\x07tail");

    for terminal in [&captured, &plain] {
        terminal.update(cx, |terminal, cx| {
            for chunk in bytes.chunks(3) {
                terminal.write_output(chunk, cx);
            }
        });
    }
    cx.run_until_parked();

    let captured_text = captured.read_with(cx, |terminal, _| terminal.get_content());
    let plain_text = plain.read_with(cx, |terminal, _| terminal.get_content());
    assert_eq!(captured_text, plain_text);
    assert!(plain_text.contains("shown"));
    assert!(plain.read_with(cx, |terminal, _| terminal.capture().is_none()));
    assert_eq!(
        captured.read_with(cx, |terminal, _| terminal.capture().unwrap().lock().len()),
        1
    );
}

#[gpui::test]
async fn killing_the_terminal_drops_the_store(cx: &mut TestAppContext) {
    let terminal = capturing_terminal(cx, &fake_clock());
    terminal.update(cx, |terminal, cx| {
        terminal.write_output(&marked_command("/work", "gone"), cx);
    });
    let store = terminal.read_with(cx, |terminal, _| {
        Arc::downgrade(&terminal.capture().unwrap())
    });
    assert!(store.upgrade().is_some());

    drop(terminal);
    // Effects are flushed after an update; that is when gpui releases dropped entities.
    cx.update(|_| {});
    cx.run_until_parked();

    assert!(
        store.upgrade().is_none(),
        "the store went with its terminal"
    );
}

struct TerminalHolder {
    _terminal: Entity<Terminal>,
}

impl Render for TerminalHolder {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

#[gpui::test]
async fn closing_its_window_keeps_the_store(cx: &mut TestAppContext) {
    let terminal = capturing_terminal(cx, &fake_clock());
    terminal.update(cx, |terminal, cx| {
        terminal.write_output(&marked_command("/work", "kept"), cx);
    });
    let window = cx.add_window({
        let terminal = terminal.clone();
        move |_, _| TerminalHolder {
            _terminal: terminal,
        }
    });
    let store = terminal.read_with(cx, |terminal, _| {
        Arc::downgrade(&terminal.capture().unwrap())
    });

    window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();

    let store = store.upgrade().expect("the terminal outlives its window");
    assert_eq!(output_text(store.lock().last().unwrap()), "kept\r\n");
}

#[gpui::test]
async fn restore_record_holds_no_output_text(cx: &mut TestAppContext) {
    const SECRET: &str = "secret-output-7417";
    let terminal = capturing_terminal(cx, &fake_clock());
    terminal.update(cx, |terminal, cx| {
        terminal.write_output(&marked_command("/work/dir", SECRET), cx);
    });

    terminal.read_with(cx, |terminal, _| {
        // A terminal's restore record is its working directory (and the view's title); the
        // directory never comes from captured output or mark text.
        let directory = terminal.working_directory();
        assert!(!format!("{directory:?}").contains(SECRET));
        assert_ne!(directory, Some(PathBuf::from("/work/dir")));
        let store = terminal.capture().unwrap();
        assert_eq!(
            output_text(store.lock().last().unwrap()),
            format!("{SECRET}\r\n")
        );
        let debug = format!("{:?}", store.lock());
        assert!(!debug.contains(SECRET), "debug prints sizes only: {debug}");
        assert!(!debug.contains("/work/dir"));
    });
}

#[gpui::test]
async fn task_terminal_has_no_store(cx: &mut TestAppContext) {
    let clock: Arc<FakeClock> = Arc::new(fake_clock());
    let terminal = cx.new(|cx| {
        let mut builder = builder(cx);
        builder.terminal.simulate_task(SpawnInTerminal::default());
        builder.with_capture(NONCE, clock).subscribe(cx)
    });
    terminal.update(cx, |terminal, cx| {
        terminal.write_output(&marked_command("/work", "task"), cx);
        assert!(terminal.capture().is_none());
        assert!(!terminal.integration_active());
        assert!(terminal.display_capture.is_none(), "no tap");
        assert!(terminal.get_content().contains("task"));
    });

    let disabled = Arc::default();
    assert!(capture_parts(true, Some(NONCE), Arc::new(fake_clock()), &disabled).is_none());
    assert!(capture_parts(false, None, Arc::new(fake_clock()), &disabled).is_none());
    assert!(capture_parts(false, Some(NONCE), Arc::new(fake_clock()), &disabled).is_some());
}

#[gpui::test]
async fn unmarked_output_leaves_integration_inactive(cx: &mut TestAppContext) {
    let terminal = capturing_terminal(cx, &fake_clock());
    terminal.update(cx, |terminal, cx| {
        terminal.write_output(b"plain output\r\n", cx);
        terminal.write_output(b"\x1b]133;A\x07\x1b]133;C\x07", cx);
        terminal.write_output(&encode_mark("not-the-nonce", &Mark::PromptStart), cx);
    });

    terminal.read_with(cx, |terminal, _| {
        assert!(!terminal.integration_active());
        let store = terminal.capture().expect("a store, still empty");
        assert!(store.lock().is_empty());
    });
}

#[gpui::test]
async fn scanner_panic_disables_capture_not_display(cx: &mut TestAppContext) {
    let clock: Arc<FakeClock> = Arc::new(fake_clock());
    let terminal = cx.new(|cx| {
        let mut builder = builder(cx).with_capture(NONCE, clock);
        builder
            .terminal
            .display_capture
            .as_mut()
            .unwrap()
            .panic_on_feed = true;
        builder.subscribe(cx)
    });

    terminal.update(cx, |terminal, cx| {
        terminal.write_output(&marked_command("/work", "visible"), cx);
        terminal.write_output(b"more text\r\n", cx);
    });

    terminal.read_with(cx, |terminal, _| {
        assert!(terminal.capture().is_none(), "capture is off");
        assert!(!terminal.integration_active());
        let content = terminal.get_content();
        assert!(content.contains("visible"), "{content}");
        assert!(content.contains("more text"), "{content}");
    });
}

/// The standard error PTY of a capturing terminal: its reader thread, the drain at the command
/// end mark, resizing and the fallback. Display-only terminals, with a real standard error PTY.
#[cfg(unix)]
mod stderr {
    use std::fs::{File, OpenOptions};
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    use bongos_terminal_capture::{StderrPiece, Stream, encode_stderr_marker};
    use gpui::{Bounds, Pixels, Point as GpuiPoint, Size, VisualContext as _, VisualTestContext};

    use super::*;
    use crate::TerminalBounds;
    use crate::alacritty::window_size_from_terminal_bounds;
    use crate::shell_integration::{
        BASH_SEPARATE_STDERR_SINCE, IntegratedShell, ZSH_SEPARATE_STDERR, parse_bash_version,
        separate_stderr,
    };
    use crate::stderr_pty::{StderrPty, StderrStream};

    const DEADLINE: Duration = Duration::from_secs(60);

    fn stderr_terminal(cx: &mut TestAppContext, clock: &FakeClock) -> Entity<Terminal> {
        let clock = Arc::new(clock.clone());
        cx.new(|cx| {
            builder(cx)
                .with_capture(NONCE, clock)
                .with_stderr_pty()
                .with_stderr_end_deadline(DEADLINE)
                .subscribe(cx)
        })
    }

    fn open_slave(pty: &StderrPty) -> File {
        OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NOCTTY)
            .open(pty.slave_path())
            .expect("open the stderr slave")
    }

    fn command_start(text: &str) -> Vec<u8> {
        let mut bytes = mark(Mark::PromptStart);
        bytes.extend(mark(Mark::CommandStart {
            cwd: PathBuf::from("/work"),
            command: text.to_string(),
        }));
        bytes.extend(mark(Mark::OutputStart));
        bytes.extend(mark(Mark::StderrApart));
        bytes
    }

    /// What a command writes to the standard error PTY, between the shell's markers.
    fn stderr_window(text: &[u8]) -> Vec<u8> {
        let mut bytes = encode_stderr_marker(NONCE, &StderrPiece::Start);
        bytes.extend_from_slice(text);
        bytes.extend(encode_stderr_marker(NONCE, &StderrPiece::End));
        bytes
    }

    fn open_stream(store: &CaptureHandle) -> Arc<StderrStream> {
        open_counting_stream(store).0
    }

    /// What a stream's sink has been given so far.
    #[derive(Default)]
    struct Seen {
        ends: AtomicUsize,
        output_bytes: AtomicUsize,
    }

    fn open_counting_stream(store: &CaptureHandle) -> (Arc<StderrStream>, Arc<Seen>) {
        let seen = Arc::new(Seen::default());
        let counted = seen.clone();
        let mut stderr_tap = CaptureTap::new(NONCE.to_string(), store.clone(), Arc::default());
        let stream = StderrStream::open(
            window_size_from_terminal_bounds(TerminalBounds::default()),
            NONCE,
            Box::new(move |pieces| {
                for piece in pieces {
                    match piece {
                        StderrPiece::End => {
                            counted.ends.fetch_add(1, Ordering::SeqCst);
                        }
                        StderrPiece::Output(bytes) => {
                            counted
                                .output_bytes
                                .fetch_add(bytes.len(), Ordering::SeqCst);
                        }
                        StderrPiece::Start => {}
                    }
                }
                stderr_tap.feed_stderr(pieces)
            }),
        )
        .expect("open");
        (stream, seen)
    }

    /// Pumps as the master turns readable until `done` holds. Waits on the master's readiness,
    /// never a fixed time; the deadline only fails a test that would hang.
    fn pump_until_seen(stream: &StderrStream, done: impl Fn() -> bool) {
        use std::os::fd::AsRawFd as _;
        let deadline = std::time::Instant::now() + DEADLINE;
        stream.pump().expect("pump");
        while !done() {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            assert!(
                !remaining.is_zero(),
                "the standard error bytes never arrived"
            );
            let mut fd = libc::pollfd {
                fd: stream.pty().master_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let timeout = remaining.as_millis().clamp(1, libc::c_int::MAX as u128) as libc::c_int;
            unsafe { libc::poll(&mut fd, 1, timeout) };
            stream.pump().expect("pump");
        }
    }

    fn stream_text(record: &CommandRecord, stream: Stream) -> String {
        let bytes: Vec<u8> = record
            .chunks()
            .filter(|chunk| chunk.stream() == stream)
            .flat_map(|chunk| chunk.bytes().iter().copied())
            .collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// Standard error written just before the command exits is in the record its end mark
    /// closes, whichever reader read it.
    #[gpui::test]
    async fn stderr_written_before_exit_is_in_the_closed_record(cx: &mut TestAppContext) {
        let terminal = stderr_terminal(cx, &fake_clock());
        terminal.update(cx, |terminal, cx| {
            terminal.write_output(&command_start("make"), cx);
            let mut slave = open_slave(terminal.stderr_reader.as_ref().unwrap().stream().pty());
            slave
                .write_all(&stderr_window(b"late error\n"))
                .expect("write");
            drop(slave);
            terminal.write_output(b"out\r\n", cx);
            terminal.write_output(&mark(Mark::CommandEnd { exit: Some(2) }), cx);
        });
        terminal.read_with(cx, |terminal, _| {
            let store = terminal.capture().unwrap();
            let store = store.lock();
            let record = store.last().unwrap();
            assert!(!record.is_running());
            assert_eq!(record.exit(), Some(2));
            assert!(record.separable());
            assert_eq!(stream_text(record, Stream::Stdout), "out\r\n");
            assert_eq!(stream_text(record, Stream::Stderr), "late error\r\n");
        });
    }

    /// With no reader thread, the main reader's tap reads the standard error master itself after
    /// an end mark that came before the end marker.
    #[test]
    fn main_tap_reads_stderr_to_the_end_marker_after_the_end_mark() {
        let store = new_handle(Arc::new(fake_clock()));
        let stream = open_stream(&store);
        let mut tap = tap(&store)
            .with_stderr(stream.clone())
            .with_stderr_end_deadline(DEADLINE);
        tap.feed(&command_start("cc"));
        let mut slave = open_slave(stream.pty());
        slave
            .write_all(&stderr_window(b"warning\n"))
            .expect("write");
        drop(slave);
        tap.feed(&mark(Mark::CommandEnd { exit: Some(0) }));

        let store = store.lock();
        let record = store.last().unwrap();
        assert!(!record.is_running());
        assert_eq!(stream_text(record, Stream::Stderr), "warning\r\n");
        assert_eq!(stream.pty().drain_nonblocking().unwrap(), b"", "all read");
    }

    /// The race the markers exist for: the shell already ran the next command (typed ahead)
    /// while the main reader had not scanned the first command's end mark, and the reader thread
    /// read the next command's standard error. It lands in the next command's record, read
    /// before that record even started.
    #[test]
    fn stderr_of_the_next_command_read_before_the_end_mark_joins_its_own_record() {
        let store = new_handle(Arc::new(fake_clock()));
        let (stream, seen) = open_counting_stream(&store);
        let mut tap = tap(&store).with_stderr(stream.clone());
        tap.feed(&command_start("cat bigfile"));
        tap.feed(b"lots\r\n");

        let mut slave = open_slave(stream.pty());
        slave.write_all(&stderr_window(b"first\n")).expect("write");
        slave.write_all(&stderr_window(b"second\n")).expect("write");
        drop(slave);
        // What the reader thread does when the master turns readable.
        pump_until_seen(&stream, || seen.ends.load(Ordering::SeqCst) == 2);
        assert_eq!(stream.pty().drain_nonblocking().unwrap(), b"", "all read");

        let mut chunk = mark(Mark::CommandEnd { exit: Some(0) });
        chunk.extend(command_start("cmd2"));
        chunk.extend_from_slice(b"out\r\n");
        chunk.extend(mark(Mark::CommandEnd { exit: Some(1) }));
        tap.feed(&chunk);

        let store = store.lock();
        let records: Vec<_> = store.records().collect();
        assert_eq!(records.len(), 2);
        assert_eq!(stream_text(records[0], Stream::Stdout), "lots\r\n");
        assert_eq!(stream_text(records[0], Stream::Stderr), "first\r\n");
        assert_eq!(stream_text(records[1], Stream::Stdout), "out\r\n");
        assert_eq!(stream_text(records[1], Stream::Stderr), "second\r\n");
        assert!(records.iter().all(|record| !record.is_running()));
        assert!(records.iter().all(|record| record.separable()));
    }

    /// An end marker that never comes holds the main reader only until the deadline (zero here),
    /// and the record closes with its end mark's status; the next command still works.
    #[test]
    fn a_missing_end_marker_closes_the_record_at_the_deadline() {
        let store = new_handle(Arc::new(fake_clock()));
        let (stream, seen) = open_counting_stream(&store);
        let mut tap = tap(&store)
            .with_stderr(stream.clone())
            .with_stderr_end_deadline(Duration::ZERO);
        tap.feed(&command_start("hangs"));
        let mut slave = open_slave(stream.pty());
        slave
            .write_all(&encode_stderr_marker(NONCE, &StderrPiece::Start))
            .expect("write");
        slave.write_all(b"partial\n").expect("write");
        // The bytes have reached the master before the zero deadline can matter.
        pump_until_seen(&stream, || {
            seen.output_bytes.load(Ordering::SeqCst) >= "partial\r\n".len()
        });
        tap.feed(&mark(Mark::CommandEnd { exit: Some(4) }));
        {
            let store = store.lock();
            let record = store.last().unwrap();
            assert!(!record.is_running());
            assert_eq!(record.exit(), Some(4));
            assert_eq!(stream_text(record, Stream::Stderr), "partial\r\n");
        }

        tap.feed(&command_start("next"));
        slave.write_all(&stderr_window(b"fine\n")).expect("write");
        drop(slave);
        pump_until_seen(&stream, || seen.ends.load(Ordering::SeqCst) >= 1);
        tap.feed(&mark(Mark::CommandEnd { exit: Some(0) }));
        let store = store.lock();
        let record = store.last().unwrap();
        assert_eq!(store.len(), 2);
        assert!(!record.is_running());
        assert_eq!(stream_text(record, Stream::Stderr), "fine\r\n");
    }

    /// The reader thread and the main reader's pumps share the stream: the standard error
    /// bytes reach the store, and the display without the markers, once each and in order.
    #[test]
    fn concurrent_readers_keep_order_within_a_stream() {
        let store = new_handle(Arc::new(fake_clock()));
        let stream = open_stream(&store);
        let (shown_tx, shown_rx) = mpsc::channel::<Vec<u8>>();
        let _reader = crate::stderr_pty::StderrReader::spawn(
            stream.clone(),
            Arc::new(shown_tx),
            |shown_tx, bytes| {
                shown_tx.send(bytes.to_vec()).ok();
            },
        )
        .expect("spawn");
        let mut tap = tap(&store).with_stderr(stream.clone());
        tap.feed(&command_start("both"));

        let mut slave = open_slave(stream.pty());
        let writer = std::thread::spawn(move || {
            slave
                .write_all(&encode_stderr_marker(NONCE, &StderrPiece::Start))
                .expect("write");
            for line in 0..2000 {
                slave
                    .write_all(format!("e{line:04}\n").as_bytes())
                    .expect("write");
            }
            slave
                .write_all(&encode_stderr_marker(NONCE, &StderrPiece::End))
                .expect("write");
        });
        let mut expected_stdout = String::new();
        for line in 0..2000 {
            let text = format!("o{line:04}\r\n");
            tap.feed(text.as_bytes());
            expected_stdout.push_str(&text);
        }
        writer.join().expect("writer");
        tap.feed(&mark(Mark::CommandEnd { exit: Some(0) }));

        let expected_stderr: String = (0..2000).map(|line| format!("e{line:04}\r\n")).collect();
        {
            let store = store.lock();
            let record = store.last().unwrap();
            assert!(!record.is_running());
            assert_eq!(stream_text(record, Stream::Stdout), expected_stdout);
            assert!(
                stream_text(record, Stream::Stderr) == expected_stderr,
                "standard error out of order or incomplete"
            );
        }

        let mut shown = Vec::new();
        while shown.len() < expected_stderr.len() {
            shown.extend(
                shown_rx
                    .recv_timeout(DEADLINE)
                    .expect("shown before the deadline"),
            );
        }
        assert!(shown == expected_stderr.as_bytes(), "display out of order");
    }

    #[gpui::test]
    async fn resize_reaches_both_ptys(cx: &mut TestAppContext) {
        let clock = Arc::new(fake_clock());
        let window = cx.add_empty_window();
        let terminal = window.new(|cx| {
            builder(cx)
                .with_capture(NONCE, clock)
                .with_stderr_pty()
                .subscribe(cx)
        });
        let new_bounds = TerminalBounds {
            cell_width: Pixels::from(10.),
            line_height: Pixels::from(20.),
            bounds: Bounds::new(
                GpuiPoint::default(),
                Size::new(Pixels::from(1010.), Pixels::from(660.)),
            ),
        };
        resize_and_sync(window, &terminal, new_bounds);
        terminal.read_with(window, |terminal, _| {
            let size = terminal
                .stderr_reader
                .as_ref()
                .unwrap()
                .stream()
                .pty()
                .window_size()
                .expect("window size");
            let expected = window_size_from_terminal_bounds(new_bounds);
            assert_eq!(
                (
                    size.num_lines,
                    size.num_cols,
                    size.cell_width,
                    size.cell_height
                ),
                (
                    expected.num_lines,
                    expected.num_cols,
                    expected.cell_width,
                    expected.cell_height
                )
            );
            assert_eq!((size.num_lines, size.num_cols), (33, 101));
        });
    }

    fn resize_and_sync(
        window: &mut VisualTestContext,
        terminal: &Entity<Terminal>,
        bounds: TerminalBounds,
    ) {
        window.update_window_entity(terminal, |terminal, window, cx| {
            terminal.set_size(bounds);
            terminal.sync(window, cx);
        });
    }

    #[gpui::test]
    async fn dropping_the_terminal_ends_the_reader_thread(cx: &mut TestAppContext) {
        let terminal = stderr_terminal(cx, &fake_clock());
        let thread = terminal.update(cx, |terminal, _| {
            terminal
                .stderr_reader
                .as_mut()
                .unwrap()
                .take_thread()
                .expect("a reader thread")
        });
        let (ended_tx, ended_rx) = mpsc::channel();
        std::thread::spawn(move || {
            ended_tx.send(thread.join().is_ok()).ok();
        });

        drop(terminal);
        cx.update(|_| {});
        cx.run_until_parked();

        assert_eq!(
            ended_rx.recv_timeout(DEADLINE),
            Ok(true),
            "the reader thread ended cleanly"
        );
    }

    /// A terminal without a standard error PTY (fish, bash before 4.1, zsh for now, or a PTY
    /// that failed to open) makes records that are not separable.
    #[gpui::test]
    async fn fallback_records_are_not_separable(cx: &mut TestAppContext) {
        let terminal = capturing_terminal(cx, &fake_clock());
        terminal.update(cx, |terminal, cx| {
            terminal.write_output(&marked_command("/work", "one"), cx);
            assert!(terminal.stderr_reader.is_none());
        });
        terminal.read_with(cx, |terminal, _| {
            let store = terminal.capture().unwrap();
            let record = store.lock().last().unwrap().separable();
            assert!(!record);
        });

        assert!(!separate_stderr(IntegratedShell::Fish, None));
        assert!(!separate_stderr(IntegratedShell::Fish, Some((5, 2))));
        assert_eq!(
            separate_stderr(IntegratedShell::Zsh, None),
            ZSH_SEPARATE_STDERR
        );
        assert!(!separate_stderr(IntegratedShell::Bash, Some((3, 2))));
        assert!(!separate_stderr(IntegratedShell::Bash, Some((4, 0))));
        assert!(!separate_stderr(IntegratedShell::Bash, None));
        assert!(separate_stderr(
            IntegratedShell::Bash,
            Some(BASH_SEPARATE_STDERR_SINCE)
        ));
        assert!(separate_stderr(IntegratedShell::Bash, Some((5, 2))));
        assert_eq!(
            parse_bash_version("GNU bash, version 5.2.21(1)-release (x86_64-pc-linux-gnu)\n"),
            Some((5, 2))
        );
        assert_eq!(
            parse_bash_version("GNU bash, version 3.2.57(1)-release (arm64-apple-darwin23)"),
            Some((3, 2))
        );
        assert_eq!(parse_bash_version("zsh 5.9"), None);
    }

    /// A standard error PTY that fails to open gives no reader, so the terminal falls back.
    #[test]
    fn open_failure_falls_back() {
        assert!(crate::stderr_or_fallback(Err(io::Error::other("no ptys left"))).is_none());
    }
}

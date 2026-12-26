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

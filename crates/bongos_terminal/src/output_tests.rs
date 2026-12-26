//! Tests of the output commands over a capture store with a fake clock; no terminal and no pty.

use std::path::PathBuf;
use std::sync::Arc;

use bongos_terminal_capture::{
    CaptureHandle, FakeClock, LocalTime, Mark, Stream, StreamChoice, new_handle,
};
use chrono::{FixedOffset, TimeZone};
use gpui::TestAppContext;

use super::*;

fn time() -> LocalTime {
    FixedOffset::west_opt(5 * 3600)
        .unwrap()
        .with_ymd_and_hms(2031, 3, 4, 9, 0, 0)
        .unwrap()
}

fn handle() -> CaptureHandle {
    new_handle(Arc::new(FakeClock::new(time())))
}

fn begin(handle: &CaptureHandle, command: &str) {
    let mut store = handle.lock();
    store.push_mark(Mark::PromptStart);
    store.push_mark(Mark::CommandStart {
        cwd: PathBuf::from("/work"),
        command: command.to_string(),
    });
    store.push_mark(Mark::OutputStart);
}

fn finish(handle: &CaptureHandle) {
    handle.lock().push_mark(Mark::CommandEnd { exit: Some(0) });
}

fn run(handle: &CaptureHandle, command: &str, stdout: &[u8], stderr: &[u8]) {
    begin(handle, command);
    {
        let mut store = handle.lock();
        store.push_output(Stream::Stdout, stdout);
        store.push_output(Stream::Stderr, stderr);
    }
    finish(handle);
}

fn planned(handle: &CaptureHandle, choice: StreamChoice) -> Result<Plan, String> {
    let snapshot = snapshot_last(handle);
    plan(&snapshot.records, snapshot.integration_active, choice)
}

fn ring_json(cx: &mut TestAppContext) -> String {
    cx.update(|cx| {
        editor::kill_ring::read(cx)
            .map(|ring| ring.to_json())
            .unwrap_or_default()
    })
}

fn newest(cx: &mut TestAppContext) -> Option<bongos_emacs_model::kill_ring::Entry> {
    cx.update(|cx| editor::kill_ring::read(cx).and_then(|ring| ring.newest().cloned()))
}

#[gpui::test]
fn both_streams_top_the_kill_ring_with_colors_stripped(cx: &mut TestAppContext) {
    let handle = handle();
    run(&handle, "make", b"\x1b[31mred\x1b[0m out\n", b"warn\n");
    let plan = planned(&handle, StreamChoice::Both).unwrap();
    let message = cx.update(|cx| push_to_kill_ring(&plan, cx));
    assert!(message.contains("kill ring"), "{message}");
    assert!(message.contains("bytes"), "{message}");
    let entry = newest(cx).expect("the ring has an entry");
    assert_eq!(entry.text, "red out\nwarn");
    assert!(!entry.persist);
    // The store's lock was released: another writer can take it.
    assert!(handle.try_lock().is_some());
}

#[gpui::test]
fn stderr_only_pushes_the_error_output(cx: &mut TestAppContext) {
    let handle = handle();
    run(&handle, "make", b"fine\n", b"\x1b[1mbroken\x1b[0m\n");
    let plan = planned(&handle, StreamChoice::Stderr).unwrap();
    cx.update(|cx| push_to_kill_ring(&plan, cx));
    assert_eq!(newest(cx).unwrap().text, "broken");
}

#[test]
fn a_running_command_delivers_what_it_has_and_says_so() {
    let handle = handle();
    begin(&handle, "tail -f log");
    handle.lock().push_output(Stream::Stdout, b"line one\n");
    let plan = planned(&handle, StreamChoice::Both).unwrap();
    assert_eq!(plan.text, "line one");
    assert_eq!(plan.notes, vec![RUNNING_SUFFIX]);
    assert!(with_notes("x".into(), &plan.notes).contains("still running"));

    let quiet = self::handle();
    begin(&quiet, "sleep 9");
    assert_eq!(
        planned(&quiet, StreamChoice::Both),
        Err(RUNNING_EMPTY.to_string())
    );
}

#[test]
fn a_full_screen_program_delivers_no_text() {
    let handle = handle();
    begin(&handle, "vim");
    {
        let mut store = handle.lock();
        store.push_output(Stream::Stdout, b"screen bytes");
        store.set_full_screen(true);
    }
    finish(&handle);
    assert_eq!(
        planned(&handle, StreamChoice::Both),
        Err(FULL_SCREEN.to_string())
    );
}

#[test]
fn an_empty_store_says_no_commands_or_no_marks() {
    let handle = handle();
    // No mark at all: the shell has no integration.
    assert_eq!(
        planned(&handle, StreamChoice::Both),
        Err(NO_MARKS.to_string())
    );
    // A prompt mark arrived but no command ran yet.
    handle.lock().push_mark(Mark::PromptStart);
    assert_eq!(
        planned(&handle, StreamChoice::Both),
        Err(NO_COMMANDS.to_string())
    );
}

#[test]
fn scratch_names_are_unique() {
    let mut taken: Vec<String> = Vec::new();
    for _ in 0..4 {
        let name = unique_scratch_name(|name| taken.iter().any(|taken| taken == name));
        assert!(!taken.contains(&name));
        taken.push(name);
    }
    assert_eq!(
        taken,
        [
            "*terminal output*",
            "*terminal output<2>*",
            "*terminal output<3>*",
            "*terminal output<4>*"
        ]
    );
}

#[gpui::test]
fn a_serialized_session_holds_no_output(cx: &mut TestAppContext) {
    let handle = handle();
    run(&handle, "cat secrets", b"hunter2 token", b"");
    let plan = planned(&handle, StreamChoice::Both).unwrap();
    cx.update(|cx| editor::kill_ring::push_plain_text("ordinary kill".to_string(), cx));
    cx.update(|cx| push_to_kill_ring(&plan, cx));
    // The kill ring's saved form is what `db::kvp` receives; the entry is yankable in the
    // editor but is in neither.
    let json = ring_json(cx);
    assert!(json.contains("ordinary kill"));
    assert!(!json.contains("hunter2"));
    assert!(
        cx.update(|cx| editor::kill_ring::yank_text_unless_secret(cx))
            .is_none()
    );
    // The text is the live newest entry.
    assert_eq!(newest(cx).unwrap().text, "hunter2 token");
}

#[test]
fn clear_empties_the_store() {
    let handle = handle();
    run(&handle, "ls", b"a\n", b"");
    assert_eq!(handle.lock().len(), 1);
    handle.lock().clear();
    let store = handle.lock();
    assert!(store.is_empty());
    assert_eq!(store.output_bytes(), 0);
    assert!(store.last().is_none());
}

use std::path::PathBuf;
use std::sync::Arc;

use chrono::{FixedOffset, TimeDelta, TimeZone};

use crate::*;

fn time(hour: u32, minute: u32, second: u32) -> LocalTime {
    FixedOffset::west_opt(5 * 3600)
        .unwrap()
        .with_ymd_and_hms(2031, 3, 4, hour, minute, second)
        .unwrap()
}

fn fake() -> FakeClock {
    FakeClock::new(time(9, 0, 0))
}

fn store_with(clock: &FakeClock, limits: Limits) -> CaptureStore {
    CaptureStore::with_limits(Arc::new(clock.clone()), limits)
}

fn small_limits() -> Limits {
    Limits {
        head_bytes: 16,
        tail_bytes: 16,
        total_bytes: 1000,
        max_records: 200,
    }
}

fn start(store: &mut CaptureStore, command: &str) {
    store.push_mark(Mark::PromptStart);
    store.push_mark(Mark::CommandStart {
        cwd: PathBuf::from("/work/project"),
        command: command.to_string(),
    });
    store.push_mark(Mark::OutputStart);
}

fn end(store: &mut CaptureStore, exit: i32) {
    store.push_mark(Mark::CommandEnd { exit: Some(exit) });
}

fn run(store: &mut CaptureStore, command: &str, output: &[u8]) {
    start(store, command);
    store.push_output(Stream::Stdout, output);
    end(store, 0);
}

fn text(record: &CommandRecord) -> Vec<u8> {
    record
        .chunks()
        .flat_map(|chunk| chunk.bytes().iter().copied())
        .collect()
}

#[test]
fn one_record_is_built_from_marks() {
    let clock = fake();
    let mut store = store_with(&clock, small_limits());
    store.push_mark(Mark::PromptStart);
    clock.set(time(9, 1, 0));
    store.push_mark(Mark::CommandStart {
        cwd: PathBuf::from("/work/project"),
        command: "ls -l".to_string(),
    });
    store.push_mark(Mark::OutputStart);
    store.push_output(Stream::Stdout, b"a\n");
    store.push_output(Stream::Stderr, b"warn\n");
    clock.set(time(9, 1, 7));
    store.push_mark(Mark::CommandEnd { exit: Some(2) });

    assert_eq!(store.len(), 1);
    let record = store.last().unwrap();
    assert_eq!(record.id(), 1);
    assert_eq!(record.command(), "ls -l");
    assert_eq!(record.directory(), PathBuf::from("/work/project"));
    assert_eq!(record.started(), time(9, 1, 0));
    assert_eq!(record.ended(), Some(time(9, 1, 7)));
    assert_eq!(record.exit(), Some(2));
    assert!(!record.is_running());
    assert!(!record.full_screen());
    assert!(record.separable());
    assert_eq!(record.output_len(), 7);
    assert_eq!(record.dropped_bytes(), 0);
    assert_eq!(record.dropped_lines(), 0);
    assert!(store.running().is_none());
    assert!(std::ptr::eq(store.record(1).unwrap(), record));
}

#[test]
fn output_past_the_command_limit_keeps_head_and_tail_and_counts_dropped_lines() {
    let clock = fake();
    let mut store = store_with(&clock, small_limits());
    start(&mut store, "yes");
    for line in 0..10 {
        store.push_output(Stream::Stdout, format!("line-{line:02}\n").as_bytes());
    }
    end(&mut store, 0);

    let record = store.last().unwrap();
    // 10 lines of 8 bytes: the first two and the last two are kept.
    assert_eq!(
        text(record),
        b"line-00\nline-01\nline-08\nline-09\n".to_vec()
    );
    assert_eq!(record.output_len(), 32);
    assert_eq!(record.dropped_bytes(), 48);
    assert_eq!(record.dropped_lines(), 6);
    assert_eq!(record.total_output_bytes(), 80);
    assert_eq!(store.output_bytes(), 32);
    let head: Vec<u8> = record
        .head_chunks()
        .flat_map(|chunk| chunk.bytes().iter().copied())
        .collect();
    assert_eq!(head, b"line-00\nline-01\n".to_vec());
}

#[test]
fn one_huge_chunk_past_the_command_limit_keeps_head_and_tail() {
    let clock = fake();
    let mut store = store_with(&clock, small_limits());
    start(&mut store, "cat big");
    let mut big = Vec::new();
    for line in 0..100 {
        big.extend_from_slice(format!("line-{line:02}\n").as_bytes());
    }
    store.push_output(Stream::Stdout, &big);
    end(&mut store, 0);

    let record = store.last().unwrap();
    assert_eq!(text(record), [&big[..16], &big[big.len() - 16..]].concat());
    assert_eq!(record.dropped_bytes(), big.len() as u64 - 32);
    assert_eq!(record.dropped_lines(), 96);
}

#[test]
fn total_limit_drops_oldest_whole_records() {
    let clock = fake();
    let mut store = store_with(
        &clock,
        Limits {
            head_bytes: 10,
            tail_bytes: 10,
            total_bytes: 50,
            max_records: 200,
        },
    );
    for index in 1..=4 {
        run(&mut store, &format!("cmd {index}"), &[b'x'; 20]);
    }

    let ids: Vec<u64> = store.records().map(|record| record.id()).collect();
    assert_eq!(ids, vec![3, 4]);
    assert_eq!(store.output_bytes(), 40);
    assert!(store.record(1).is_none());
    assert_eq!(store.record(3).unwrap().output_len(), 20);
}

#[test]
fn the_201st_record_drops_the_first() {
    let clock = fake();
    let mut store = store_with(&clock, small_limits());
    for index in 1..=200 {
        run(&mut store, &format!("cmd {index}"), b"o");
    }
    assert_eq!(store.len(), 200);
    assert_eq!(store.records().next().unwrap().id(), 1);

    run(&mut store, "cmd 201", b"o");
    assert_eq!(store.len(), 200);
    assert_eq!(store.records().next().unwrap().id(), 2);
    assert_eq!(store.last().unwrap().id(), 201);
    assert!(store.record(1).is_none());
    assert_eq!(store.output_bytes(), 200);
}

#[test]
fn an_open_record_is_the_running_command() {
    let clock = fake();
    let mut store = store_with(&clock, small_limits());
    assert!(store.running().is_none());
    start(&mut store, "sleep 100");
    store.push_output(Stream::Stdout, b"partial");

    let running = store.running().unwrap();
    assert_eq!(running.command(), "sleep 100");
    assert!(running.is_running());
    assert_eq!(running.ended(), None);
    assert_eq!(running.exit(), None);
    assert_eq!(text(running), b"partial".to_vec());
    assert!(std::ptr::eq(running, store.last().unwrap()));

    clock.advance(TimeDelta::seconds(3));
    end(&mut store, 0);
    assert!(store.running().is_none());
    assert_eq!(store.last().unwrap().ended(), Some(time(9, 0, 3)));
}

#[test]
fn clear_empties_records_and_output_and_ids_continue() {
    let clock = fake();
    let mut store = store_with(&clock, small_limits());
    run(&mut store, "one", b"abc");
    run(&mut store, "two", b"def");
    assert_eq!(store.last().unwrap().id(), 2);

    store.clear();
    assert!(store.is_empty());
    assert!(store.last().is_none());
    assert_eq!(store.output_bytes(), 0);
    assert!(store.record(1).is_none());

    run(&mut store, "three", b"ghi");
    assert_eq!(store.len(), 1);
    assert_eq!(store.last().unwrap().id(), 3);
    assert_eq!(store.output_bytes(), 3);
}

#[test]
fn output_before_any_mark_is_not_recorded() {
    let clock = fake();
    let mut store = store_with(&clock, small_limits());
    store.push_output(Stream::Stdout, b"motd\n");
    store.push_mark(Mark::PromptStart);
    store.push_output(Stream::Stdout, b"prompt$ ");
    assert!(store.is_empty());
    assert_eq!(store.output_bytes(), 0);

    run(&mut store, "echo hi", b"hi\n");
    store.push_output(Stream::Stdout, b"prompt$ ");
    assert_eq!(store.len(), 1);
    assert_eq!(text(store.last().unwrap()), b"hi\n".to_vec());
}

#[test]
fn output_start_alone_opens_a_record() {
    let clock = fake();
    let mut store = store_with(&clock, small_limits());
    store.push_mark(Mark::OutputStart);
    store.push_output(Stream::Stdout, b"x");
    let record = store.running().unwrap();
    assert_eq!(record.command(), "");
    assert_eq!(text(record), b"x".to_vec());
}

#[test]
fn debug_output_holds_no_output_or_command_text() {
    let clock = fake();
    let mut store = store_with(&clock, small_limits());
    store.push_mark(Mark::CommandStart {
        cwd: PathBuf::from("/secret/dir"),
        command: "deploy --token hunter2".to_string(),
    });
    store.push_mark(Mark::OutputStart);
    store.push_output(Stream::Stdout, b"password: swordfish\n");
    store.push_output(Stream::Stderr, b"stderr-secret\n");
    store.push_mark(Mark::CommandEnd { exit: Some(0) });
    store.push_mark(Mark::CommandStart {
        cwd: PathBuf::from("/secret/dir"),
        command: "deploy --token hunter2".to_string(),
    });

    let handle: CaptureHandle = Arc::new(parking_lot::Mutex::new(store));
    let guard = handle.lock();
    let record = guard.record(1).unwrap();
    let mut printed = vec![
        format!("{guard:?}"),
        format!("{guard:#?}"),
        format!("{handle:?}"),
        format!("{record:?}"),
        format!("{record:#?}"),
        format!("{:?}", guard.records().collect::<Vec<_>>()),
        format!(
            "{:?}",
            Mark::CommandStart {
                cwd: PathBuf::from("/secret/dir"),
                command: "deploy --token hunter2".to_string(),
            }
        ),
    ];
    printed.extend(record.chunks().map(|chunk| format!("{chunk:?}")));
    assert!(printed.iter().all(|line| !line.is_empty()));
    for line in printed {
        for needle in [
            "password",
            "swordfish",
            "stderr-secret",
            "hunter2",
            "deploy",
            "/secret",
        ] {
            assert!(!line.contains(needle), "{needle:?} leaked into {line}");
        }
    }
}

#[test]
fn constants_have_the_documented_values() {
    assert_eq!(COMMAND_LIMIT_BYTES, 10 * 1024 * 1024);
    assert_eq!(HEAD_BYTES, 5 * 1024 * 1024);
    assert_eq!(TAIL_BYTES, 5 * 1024 * 1024);
    assert_eq!(TOTAL_LIMIT_BYTES, 100 * 1024 * 1024);
    assert_eq!(MAX_RECORDS, 200);
    let store = CaptureStore::new(Arc::new(fake()));
    assert_eq!(store.limits(), Limits::default());
    assert_eq!(
        store.limits().head_bytes + store.limits().tail_bytes,
        COMMAND_LIMIT_BYTES
    );
}

#[test]
fn full_screen_flag_applies_to_the_running_record_only() {
    let clock = fake();
    let mut store = store_with(&clock, small_limits());
    assert!(!store.set_full_screen(true));
    start(&mut store, "vim");
    assert!(store.set_full_screen(true));
    assert!(store.last().unwrap().full_screen());
    end(&mut store, 0);
    assert!(!store.set_full_screen(false));
    assert!(store.last().unwrap().full_screen());
}

#[test]
fn chunks_keep_stream_order_and_merge_neighbors() {
    let clock = fake();
    let mut store = store_with(
        &clock,
        Limits {
            head_bytes: 100,
            tail_bytes: 100,
            ..small_limits()
        },
    );
    start(&mut store, "mixed");
    store.push_output(Stream::Stdout, b"a");
    store.push_output(Stream::Stdout, b"b");
    store.push_output(Stream::Stderr, b"c");
    store.push_output(Stream::Stdout, b"d");
    let chunks: Vec<(Stream, Vec<u8>)> = store
        .last()
        .unwrap()
        .chunks()
        .map(|chunk| (chunk.stream(), chunk.bytes().to_vec()))
        .collect();
    assert_eq!(
        chunks,
        vec![
            (Stream::Stdout, b"ab".to_vec()),
            (Stream::Stderr, b"c".to_vec()),
            (Stream::Stdout, b"d".to_vec()),
        ]
    );
}

#[test]
fn a_new_command_closes_the_one_still_open_without_a_status() {
    let clock = fake();
    let mut store = store_with(&clock, small_limits());
    start(&mut store, "first");
    clock.advance(TimeDelta::seconds(5));
    start(&mut store, "second");
    let first = store.record(1).unwrap();
    assert_eq!(first.exit(), None);
    assert_eq!(first.ended(), Some(time(9, 0, 5)));
    assert_eq!(store.running().unwrap().id(), 2);
}

fn stderr_text(record: &CommandRecord) -> Vec<u8> {
    record
        .chunks()
        .filter(|chunk| chunk.stream() == Stream::Stderr)
        .flat_map(|chunk| chunk.bytes().iter().copied())
        .collect()
}

/// The shell ran two commands before the marks of the first one were applied:
/// each window still lands in its own record.
#[test]
fn stderr_windows_read_ahead_of_the_marks_join_their_records() {
    let clock = fake();
    let mut store = store_with(&clock, small_limits());
    store.set_streams_separable(false);
    start(&mut store, "one");
    store.push_mark(Mark::StderrApart);
    for text in [&b"err1"[..], b"err2"] {
        store.stderr_window_start();
        store.push_output(Stream::Stderr, text);
        store.stderr_window_end();
    }
    // A background job between commands: shown, not recorded.
    store.push_output(Stream::Stderr, b"stray");
    end(&mut store, 1);
    start(&mut store, "two");
    store.push_mark(Mark::StderrApart);
    end(&mut store, 2);

    let records: Vec<_> = store.records().collect();
    assert_eq!(records.len(), 2);
    assert_eq!(stderr_text(records[0]), b"err1");
    assert_eq!(stderr_text(records[1]), b"err2");
    assert_eq!(records[1].exit(), Some(2));
    assert!(records.iter().all(|record| record.separable()));
}

/// The end mark comes before the window's end marker: the record waits, with
/// the end mark's time and status, and takes the rest of its window.
#[test]
fn an_end_mark_before_the_window_ends_waits_for_it() {
    let clock = fake();
    let mut store = store_with(&clock, small_limits());
    store.set_streams_separable(false);
    start(&mut store, "one");
    store.push_mark(Mark::StderrApart);
    clock.set(time(9, 2, 0));
    end(&mut store, 3);
    assert!(store.stderr_end_pending());
    store.push_output(Stream::Stdout, b"prompt");
    clock.set(time(9, 3, 0));
    store.stderr_window_start();
    store.push_output(Stream::Stderr, b"late");
    assert!(store.running().is_some());
    store.stderr_window_end();
    assert!(!store.stderr_end_pending());
    let record = store.last().unwrap();
    assert!(!record.is_running());
    assert_eq!(record.ended(), Some(time(9, 2, 0)));
    assert_eq!(record.exit(), Some(3));
    assert_eq!(text(record), b"late");
}

/// A record that never announces a window (a shell that left fd 2 alone) is
/// not separable and closes at its end mark; a window that never ends is
/// closed by force.
#[test]
fn records_without_a_window_or_its_end() {
    let clock = fake();
    let mut store = store_with(&clock, small_limits());
    store.set_streams_separable(false);
    start(&mut store, "plain");
    end(&mut store, 0);
    assert!(!store.last().unwrap().separable());
    assert!(!store.stderr_end_pending());

    start(&mut store, "hangs");
    store.push_mark(Mark::StderrApart);
    store.stderr_window_start();
    end(&mut store, 0);
    assert!(store.stderr_end_pending());
    store.finish_stderr_end();
    assert!(!store.stderr_end_pending());
    assert!(store.running().is_none());
    // The rest of that window is not recorded anywhere.
    store.push_output(Stream::Stderr, b"after");
    assert_eq!(stderr_text(store.last().unwrap()), b"");
}

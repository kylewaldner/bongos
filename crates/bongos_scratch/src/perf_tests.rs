//! Perf gates of open notes on a 1 MB note: the edit handler and the autosave timer callback
//! (which takes the snapshot and spawns the write) each stay under 16 ms on the foreground, and so
//! does the foreground part of opening (from the background read's result to the buffer).
//!
//! The test executor runs background tasks on the test thread, so each test times only the
//! foreground handler, never `run_until_parked`. Each budget is the best of several runs.

use std::time::{Duration, Instant};

use gpui::TestAppContext;

use crate::notes::LoadedText;
use crate::notes_tests::{init, open_new};

const NOTE_SIZE: usize = 1024 * 1024;
const RUNS: usize = 5;
const BUDGET: Duration = Duration::from_millis(16);

fn note_text() -> String {
    let line = "- a line of a long scratch note, with some words in it\n";
    line.repeat(NOTE_SIZE / line.len() + 1)
}

#[gpui::test]
async fn perf_edit_handler_and_timer_callback_of_a_1_mb_note_stay_under_16_ms(
    cx: &mut TestAppContext,
) {
    let harness = init(cx);
    let (id, buffer) = open_new(&harness, cx).await;
    let text = note_text();
    buffer.update(cx, |buffer, cx| {
        buffer.edit([(0..0, text.as_str())], None, cx)
    });
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    assert_eq!(
        std::fs::metadata(harness.dirs.note_path(&id))
            .unwrap()
            .len() as usize,
        text.len()
    );

    let mut best_edit = Duration::MAX;
    let mut best_write = Duration::MAX;
    for run in 0..RUNS {
        // The edit itself is not timed: the handler is called on its own below.
        buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "x")], None, cx));
        let edit = harness.notes.update(cx, |notes, cx| {
            let start = Instant::now();
            notes.buffer_edited(&id, cx);
            start.elapsed()
        });
        let write = harness.notes.update(cx, |notes, cx| {
            let start = Instant::now();
            notes.start_write(&id, cx);
            start.elapsed()
        });
        cx.run_until_parked();
        eprintln!("run {run}: edit handler {edit:?}, timer callback {write:?}");
        best_edit = best_edit.min(edit);
        best_write = best_write.min(write);
    }
    assert_eq!(
        std::fs::read_to_string(harness.dirs.note_path(&id))
            .unwrap()
            .len(),
        text.len() + RUNS,
        "every run's write landed"
    );
    eprintln!("best edit handler {best_edit:?}, best timer callback {best_write:?}");
    assert!(best_edit < BUDGET, "the edit handler took {best_edit:?}");
    assert!(
        best_write < BUDGET,
        "the timer callback took {best_write:?}"
    );
}

#[gpui::test]
async fn perf_opening_a_1_mb_note_stays_under_16_ms_on_the_foreground(cx: &mut TestAppContext) {
    let harness = init(cx);
    let text = note_text();
    let mut best = Duration::MAX;
    for run in 0..RUNS {
        let id = harness.notes.update(cx, |notes, cx| notes.new_note(cx));
        // The background part: the read's text becomes a rope.
        let loaded = LoadedText::new(text.clone(), None);
        let (elapsed, buffer) = harness.notes.update(cx, |notes, cx| {
            let start = Instant::now();
            let buffer = notes.finish_open(id.clone(), Ok(loaded), None, cx);
            (start.elapsed(), buffer)
        });
        let buffer = buffer.expect("the note opens");
        assert_eq!(buffer.read_with(cx, |buffer, _| buffer.len()), text.len());
        harness.notes.update(cx, |notes, cx| notes.release(&id, cx));
        drop(buffer);
        cx.run_until_parked();
        eprintln!("run {run}: open {elapsed:?}");
        best = best.min(elapsed);
    }
    eprintln!("best open {best:?} (budget {BUDGET:?})");
    assert!(best < BUDGET, "opening took {best:?}");
}

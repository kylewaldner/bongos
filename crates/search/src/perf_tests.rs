//! Performance gate of the buffer search bar: typing 20 characters into the bar on a 64 MB buffer
//! of random 80-column lines, where the first characters match millions of places.

use crate::BufferSearchBar;
use editor::Editor;
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use language::Buffer;
use std::time::{Duration, Instant};
use workspace::ToolbarItemView as _;

const SIZE: usize = 64 * 1024 * 1024;
const TYPED: &str = "isearchtypingneedlez";
const RUNS: usize = 3;
const BUDGET: Duration = Duration::from_millis(8);

/// Random lowercase lines of 79 letters and a newline, from a fixed seed, with `needle` placed
/// just past the middle.
fn synthetic_text(needle: &str) -> String {
    let mut state: u64 = 0x2545_f491_4f6c_dd1d;
    let mut text = String::with_capacity(SIZE);
    while text.len() < SIZE {
        for _ in 0..79 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            text.push(char::from(b'a' + ((state >> 33) % 26) as u8));
        }
        text.push('\n');
    }
    let at = SIZE / 2 + 900 * 1024;
    text.replace_range(at..at + needle.len(), needle);
    text
}

fn bar_over_text(
    text: String,
    cx: &mut TestAppContext,
) -> (Entity<BufferSearchBar>, &mut VisualTestContext) {
    cx.update(|cx| {
        let store = settings::SettingsStore::test(cx);
        cx.set_global(store);
        editor::init(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        crate::init(cx);
    });
    let buffer = cx.new(|cx| Buffer::local(text, cx));
    let window = cx.add_window(|window, cx| {
        let editor = cx.new(|cx| Editor::for_buffer(buffer.clone(), None, window, cx));
        let mut search_bar = BufferSearchBar::new(None, window, cx);
        search_bar.set_active_pane_item(Some(&editor), window, cx);
        search_bar.show(window, cx);
        search_bar
    });
    let search_bar = window.root(cx).unwrap();
    let cx = VisualTestContext::from_window(*window, cx).into_mut();
    (search_bar, cx)
}

/// Types `TYPED` into the bar one character at a time, waiting for each search to finish, and
/// returns the slowest main-thread call of the pass.
fn type_the_query(search_bar: &Entity<BufferSearchBar>, cx: &mut VisualTestContext) -> Duration {
    let query_editor = search_bar.read_with(cx, |search_bar, _| search_bar.query_editor.clone());
    query_editor.update_in(cx, |editor, window, cx| editor.set_text("", window, cx));
    cx.run_until_parked();
    search_bar.update(cx, |search_bar, _| search_bar.main_thread_calls.clear());

    let mut slowest = Duration::ZERO;
    for character in TYPED.chars() {
        let started = Instant::now();
        query_editor.update_in(cx, |editor, window, cx| {
            editor.insert(&character.to_string(), window, cx)
        });
        slowest = slowest.max(started.elapsed());
        cx.run_until_parked();
    }
    let calls = search_bar.update(cx, |search_bar, _| {
        std::mem::take(&mut search_bar.main_thread_calls)
    });
    calls.into_iter().fold(slowest, Duration::max)
}

/// Every call the bar makes on the main thread while 20 characters are typed (the edit of the
/// query, the arrival of the matches and the move to the current match) takes under 8 ms, best of
/// 3 passes. The first characters match millions of places and the bar counts every one.
#[gpui::test]
async fn test_perf_typing_into_the_bar_on_a_large_file(cx: &mut TestAppContext) {
    assert_eq!(TYPED.len(), 20);
    let (search_bar, cx) = bar_over_text(synthetic_text(TYPED), cx);

    let mut best = Duration::MAX;
    for _ in 0..RUNS {
        best = best.min(type_the_query(&search_bar, cx));
    }
    assert!(best < BUDGET, "the slowest main-thread call took {best:?}");

    let (counter, color) = search_bar.read_with(cx, |search_bar, cx| search_bar.counter_text(cx));
    assert_eq!((counter.as_str(), color), ("1/1", None));
}

//! Performance gates: the engine's find and cancel and typing through a session, on a 64 MB
//! buffer of random 80-column lines, and the large-file typing gate, on a 100 MB buffer.

use crate::actions::Forward;
use crate::display;
use crate::engine::{Cancel, Engine, count, find};
use crate::session::test_session;
use crate::session_tests::{input, selections, start, status, workspace_with};
use bongos_isearch_model::{Direction, SearchSpec};
use editor::items::chunk_search_range;
use editor::{Editor, HighlightKey};
use futures::executor::block_on;
use gpui::{AppContext as _, Entity, TestAppContext, VisualContext as _, VisualTestContext};
use language::{Buffer, Capability, Point};
use multi_buffer::{Anchor, MultiBuffer, MultiBufferOffset, MultiBufferSnapshot, PathKey};
use project::search::SearchQuery;
use std::ops::Range;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const SIZE: usize = 64 * 1024 * 1024;
const NEEDLE: &str = "isearchneedle";
const RUNS: usize = 7;

/// Random lowercase lines of 79 letters and a newline, from a fixed seed, with `needle` placed
/// `needle_distance` bytes past the middle.
fn synthetic_text(needle: &str, needle_distance: usize) -> String {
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
    let at = SIZE / 2 + needle_distance;
    text.replace_range(at..at + needle.len(), needle);
    text
}

fn snapshot(cx: &mut TestAppContext, text: String) -> MultiBufferSnapshot {
    let buffer = cx.new(|cx| Buffer::local(text, cx));
    let multibuffer = cx.new(|cx| MultiBuffer::singleton(buffer, cx));
    multibuffer.read_with(cx, |multibuffer, cx| multibuffer.snapshot(cx))
}

fn query(string: &str) -> Arc<SearchQuery> {
    let mut spec = SearchSpec::new(false);
    spec.string = string.to_string();
    Engine::new().query(&spec).expect("valid pattern")
}

#[gpui::test]
fn test_perf_find_and_count_cancel(cx: &mut TestAppContext) {
    let needle_distance = 900 * 1024;
    let snapshot = snapshot(cx, synthetic_text(NEEDLE, needle_distance));
    let middle = MultiBufferOffset(SIZE / 2);

    // A find of a match within 1 MB of the start returns in under 8 ms, best of the runs.
    let needle = query(NEEDLE);
    let mut best = Duration::MAX;
    for _ in 0..RUNS {
        let started = Instant::now();
        let found = find(
            &snapshot,
            &needle,
            middle,
            Direction::Forward,
            false,
            &Cancel::new(),
        );
        best = best.min(started.elapsed());
        let expected = SIZE / 2 + needle_distance;
        assert_eq!(
            found,
            Some(MultiBufferOffset(expected)..MultiBufferOffset(expected + NEEDLE.len()))
        );
    }
    assert!(best < Duration::from_millis(8), "find took {best:?}");

    // A count of a common string stops within 5 ms of its cancel being set, best of the runs.
    // The cancel comes 2 ms in, far less than reading 64 MB once takes at memory speed, so the
    // count is always still running when it is canceled.
    let common = query("ab");
    let mut best = Duration::MAX;
    for _ in 0..RUNS {
        let cancel = Cancel::new();
        let (counted, latency) = thread::scope(|scope| {
            let worker = scope.spawn(|| {
                let counted = count(&snapshot, &common, usize::MAX, &cancel);
                (counted, Instant::now())
            });
            thread::sleep(Duration::from_millis(2));
            let canceled_at = Instant::now();
            cancel.cancel();
            let (counted, finished_at) = worker.join().expect("count does not panic");
            (counted, finished_at.saturating_duration_since(canceled_at))
        });
        assert_eq!(counted, None, "the count was still running when canceled");
        best = best.min(latency);
    }
    assert!(best < Duration::from_millis(5), "cancel took {best:?}");
}

/// Typing 20 characters into a session on the 64 MB buffer: every character stays in the input,
/// no `on_input` takes over 2 ms on the main thread, each character cancels the find before it,
/// and the view ends on the match of the whole string.
#[gpui::test]
async fn test_perf_typing_through_a_session(cx: &mut TestAppContext) {
    const TYPED: &str = "isearchtypingneedlez";
    assert_eq!(TYPED.len(), 20);
    let needle_distance = 900 * 1024;
    let text = synthetic_text(TYPED, needle_distance);
    let (workspace, editor, mut cx) = workspace_with(false, cx, move |project, window, cx| {
        let buffer = cx.new(|cx| Buffer::local(text, cx));
        let multibuffer = cx.new(|cx| MultiBuffer::singleton(buffer, cx));
        cx.new(|cx| Editor::for_multibuffer(multibuffer, Some(project.clone()), window, cx))
    })
    .await;
    let cx = &mut cx;
    editor.update_in(cx, |editor, window, cx| {
        editor.change_selections(Default::default(), window, cx, |s| {
            s.select_ranges([MultiBufferOffset(SIZE / 2)..MultiBufferOffset(SIZE / 2)])
        })
    });
    cx.run_until_parked();

    start(Forward, &workspace, cx);
    // Every character is typed before any find runs, as a fast typist does.
    cx.simulate_input(TYPED);
    cx.run_until_parked();

    assert_eq!(input(&workspace, cx), TYPED, "every character is kept");
    let state = test_session(&workspace, cx).expect("the session is open");
    let stats = state.borrow().stats.clone();
    assert_eq!(stats.inputs.len(), TYPED.len());
    let slowest = stats.inputs.iter().max().copied().unwrap_or_default();
    assert!(
        slowest < Duration::from_millis(2),
        "on_input took {slowest:?}"
    );
    assert_eq!(
        stats.canceled,
        TYPED.len() - 1,
        "each character cancels the find before it"
    );
    let at = SIZE / 2 + needle_distance;
    assert_eq!(
        selections(&editor, cx),
        vec![at + TYPED.len()..at + TYPED.len()]
    );
    assert_eq!(status(&workspace, cx), "1/1");
    cx.simulate_keystrokes("ctrl-g");
    cx.run_until_parked();
}

/// Typing 20 characters one by one into a session on the 100 MB buffer: no `on_input` takes over
/// 2 ms on the main thread.
#[gpui::test]
async fn test_perf_large_file_typing_stays_responsive(cx: &mut TestAppContext) {
    use crate::large_file_tests::{TYPED, large_text};
    use crate::session_tests::type_slowly;
    let text = large_text();
    let (workspace, _editor, mut cx) = workspace_with(false, cx, move |project, window, cx| {
        let buffer = cx.new(|cx| Buffer::local(text, cx));
        let multibuffer = cx.new(|cx| MultiBuffer::singleton(buffer, cx));
        cx.new(|cx| Editor::for_multibuffer(multibuffer, Some(project.clone()), window, cx))
    })
    .await;
    let cx = &mut cx;

    start(Forward, &workspace, cx);
    type_slowly(TYPED, cx);
    cx.run_until_parked();

    let state = test_session(&workspace, cx).expect("the session is open");
    let stats = state.borrow().stats.clone();
    assert_eq!(stats.inputs.len(), TYPED.len());
    let slowest = stats.inputs.iter().max().copied().unwrap_or_default();
    assert!(
        slowest < Duration::from_millis(2),
        "on_input took {slowest:?}"
    );
    cx.simulate_keystrokes("ctrl-g");
    cx.run_until_parked();
}

// ---------------------------------------------------------------------------------------------
// Backend measurement: the buffer-search scan of the editor against the isearch engine.
// ---------------------------------------------------------------------------------------------

/// A representative Kotlin source of about 1 KB, with two functions whose parameter list opens on
/// the line of the `fun`.
const KOTLIN: &str = r#"package example

import kotlin.math.max

data class Item(val name: String, val weight: Int)

class Cart(private val items: MutableList<Item> = mutableListOf()) {
    fun add(item: Item) {
        items.add(item)
        println("added ${item.name}")
    }

    fun render(
        prefix: String,
        suffix: String,
    ): String {
        return items.joinToString(separator = ", ", prefix = prefix, postfix = suffix) { it.name }
    }

    fun heaviest(): Item? = items.maxByOrNull { it.weight }

    fun total(): Int {
        var sum = 0
        for (item in items) {
            sum = max(sum, sum + item.weight)
        }
        return sum
    }

    fun describe(
        verbose: Boolean,
    ) {
        if (verbose) println("cart with ${items.size} items")
    }
}

fun main() {
    val cart = Cart()
    cart.add(Item("book", 3))
    println(cart.render("[", "]"))
}
"#;

fn median(mut values: Vec<Duration>) -> Duration {
    values.sort();
    values[values.len() / 2]
}

fn ms(duration: Duration) -> String {
    format!("{:.3}", duration.as_secs_f64() * 1000.0)
}

fn row(case: &str, backend: &str, metric: &str, duration: Duration) {
    println!("PERF | {case} | {backend} | {metric} | {} ms", ms(duration));
}

fn regex_query(string: &str) -> Arc<SearchQuery> {
    let mut spec = SearchSpec::new(true);
    spec.string = string.to_string();
    Engine::new().query(&spec).expect("valid pattern")
}

/// The live-text part of `Editor::find_matches`: every buffer range of the snapshot (deleted
/// hunks excluded) is cut by `chunk_search_range`, and the chunks are searched on scoped worker
/// threads, each driven by `block_on`. The results come back sorted, all at once.
fn zed_scan(snapshot: &MultiBufferSnapshot, query: &Arc<SearchQuery>) -> Vec<Range<Anchor>> {
    let threads = thread::available_parallelism().map_or(1, |n| n.get() as u32);
    let whole = snapshot.anchor_before(MultiBufferOffset(0))..snapshot.anchor_after(snapshot.len());
    let mut ranges = Vec::new();
    for (search_buffer, search_range, deleted_hunk_anchor) in
        snapshot.range_to_buffer_ranges_with_deleted_hunks(whole)
    {
        if deleted_hunk_anchor.is_some() {
            continue;
        }
        let chunks: Vec<Range<usize>> =
            chunk_search_range(search_buffer.text.clone(), query, threads, search_range).collect();
        let results: Vec<Vec<Range<Anchor>>> = thread::scope(|scope| {
            let handles: Vec<_> = chunks
                .into_iter()
                .map(|chunk| {
                    scope.spawn(move || {
                        block_on(query.search(search_buffer, Some(chunk.start..chunk.end)))
                            .into_iter()
                            .filter_map(|found| {
                                let start = search_buffer.anchor_after(chunk.start + found.start);
                                let end = search_buffer.anchor_before(chunk.start + found.end);
                                snapshot.anchor_range_in_buffer(start..end)
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("scan does not panic"))
                .collect()
        });
        for chunk in results {
            ranges.extend(chunk);
        }
    }
    ranges
}

fn isearch_count(snapshot: &MultiBufferSnapshot, query: &SearchQuery) -> usize {
    count(snapshot, query, usize::MAX, &Cancel::new())
        .expect("not canceled")
        .starts
        .len()
}

fn isearch_find(
    snapshot: &MultiBufferSnapshot,
    query: &SearchQuery,
) -> Option<Range<MultiBufferOffset>> {
    let middle = MultiBufferOffset(snapshot.len().0 / 2);
    find(
        snapshot,
        query,
        middle,
        Direction::Forward,
        false,
        &Cancel::new(),
    )
}

struct Case {
    name: &'static str,
    multibuffer: Entity<MultiBuffer>,
    query: Arc<SearchQuery>,
}

fn singleton_case(
    name: &'static str,
    text: String,
    query: Arc<SearchQuery>,
    cx: &mut VisualTestContext,
) -> Case {
    let buffer = cx.new(|cx| Buffer::local(text, cx));
    let multibuffer = cx.new(|cx| MultiBuffer::singleton(buffer, cx));
    Case {
        name,
        multibuffer,
        query,
    }
}

fn measure_case(case: &Case, cx: &mut VisualTestContext) {
    let name = case.name;
    let snapshot = case
        .multibuffer
        .read_with(cx, |multibuffer, cx| multibuffer.snapshot(cx));
    let query = &case.query;

    // Both backends must report the same number of matches.
    let matches = zed_scan(&snapshot, query);
    let counted = isearch_count(&snapshot, query);
    assert_eq!(matches.len(), counted, "{name}: match counts differ");
    println!("PERF | {name} | both | matches | {counted}");

    // (a) Time to first match. Zed's scan hands over its results only when every chunk is done, so
    // its first match is available when the full scan ends. isearch's find starts at the middle.
    let mut zed = Vec::new();
    let mut isearch = Vec::new();
    for _ in 0..RUNS {
        let started = Instant::now();
        let scanned = zed_scan(&snapshot, query);
        zed.push(started.elapsed());
        drop(scanned);
        let started = Instant::now();
        let found = isearch_find(&snapshot, query);
        isearch.push(started.elapsed());
        assert_eq!(found.is_some(), counted > 0, "{name}: find disagrees");
    }
    row(
        name,
        "zed-scan",
        "first-match (full scan, not incremental)",
        median(zed),
    );
    row(
        name,
        "isearch",
        "first-match (find from middle)",
        median(isearch),
    );

    // (b) Time to full count.
    let mut zed = Vec::new();
    let mut isearch = Vec::new();
    for _ in 0..RUNS {
        let started = Instant::now();
        let scanned = zed_scan(&snapshot, query);
        zed.push(started.elapsed());
        assert_eq!(scanned.len(), counted, "{name}: zed count");
        let started = Instant::now();
        let total = isearch_count(&snapshot, query);
        isearch.push(started.elapsed());
        assert_eq!(total, counted, "{name}: isearch count");
    }
    row(name, "zed-scan", "full-count", median(zed));
    row(name, "isearch", "full-count (no cap)", median(isearch));

    // (d) Main-thread apply cost, recorded only. Zed: the editor's background highlight call with
    // every match, which is what `BufferSearch::update_matches` ends in for an editor (the
    // approximation leaves out the match-index update and scrollbar marker work). isearch:
    // `display::highlight`, which highlights the visible text plus a screen above and below; the
    // test window has no laid out text, so its visible range is small, a lower bound.
    let editor = cx.new_window_entity(|window, cx| {
        Editor::for_multibuffer(case.multibuffer.clone(), None, window, cx)
    });
    let mut zed = Vec::new();
    let mut isearch = Vec::new();
    for _ in 0..RUNS {
        let started = Instant::now();
        editor.update_in(cx, |editor, _window, cx| {
            editor.highlight_background(
                HighlightKey::BufferSearchHighlights,
                &matches,
                |_, theme| theme.colors().search_match_background,
                cx,
            );
        });
        zed.push(started.elapsed());
        let started = Instant::now();
        editor.update_in(cx, |editor, _window, cx| {
            display::highlight(editor, Some(query), None, cx);
        });
        isearch.push(started.elapsed());
    }
    row(
        name,
        "zed-scan",
        "apply (approximated: highlight_background of all matches)",
        median(zed),
    );
    row(
        name,
        "isearch",
        "apply (display::highlight, visible window only)",
        median(isearch),
    );
}

/// Types `reconcile` one character at a time into the query of a 64 MB buffer, with a one
/// character edit of the buffer before every keystroke. Each keystroke runs to the end on both
/// backends, so no cancel is exercised (a canceled count would only be cheaper).
fn measure_typing(cx: &mut VisualTestContext) {
    const TYPED: &str = "reconcile";
    let buffer = cx.new(|cx| Buffer::local(synthetic_text(TYPED, 900 * 1024), cx));
    let multibuffer = cx.new(|cx| MultiBuffer::singleton(buffer.clone(), cx));
    let mut zed_first = Vec::new();
    let mut zed_total = Vec::new();
    let mut zed_key = Vec::new();
    let mut isearch_first = Vec::new();
    let mut isearch_total = Vec::new();
    let mut isearch_key = Vec::new();
    for _ in 0..RUNS {
        let mut zed_run = Vec::new();
        let mut first_run = Vec::new();
        let mut full_run = Vec::new();
        for end in 1..=TYPED.len() {
            buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "x")], None, cx));
            let snapshot = multibuffer.read_with(cx, |multibuffer, cx| multibuffer.snapshot(cx));
            let query = query(&TYPED[..end]);

            let started = Instant::now();
            let scanned = zed_scan(&snapshot, &query);
            zed_run.push(started.elapsed());

            let started = Instant::now();
            let found = isearch_find(&snapshot, &query);
            let first = started.elapsed();
            let total = isearch_count(&snapshot, &query);
            let full = started.elapsed();
            first_run.push(first);
            full_run.push(full);

            assert_eq!(
                scanned.len(),
                total,
                "typing {:?}: match counts differ",
                &TYPED[..end]
            );
            assert_eq!(found.is_some(), total > 0, "typing: find disagrees");
        }
        zed_first.push(median(zed_run.clone()));
        zed_key.push(median(zed_run.clone()));
        zed_total.push(zed_run.iter().sum::<Duration>());
        isearch_first.push(median(first_run));
        isearch_key.push(median(full_run.clone()));
        isearch_total.push(full_run.iter().sum::<Duration>());
    }
    let name = "typing-reconcile-64mb";
    row(
        name,
        "zed-scan",
        "typing per-key median, first match (= full scan)",
        median(zed_first),
    );
    row(
        name,
        "zed-scan",
        "typing per-key median, full count",
        median(zed_key),
    );
    row(
        name,
        "zed-scan",
        "typing total, full count (9 keys)",
        median(zed_total),
    );
    row(
        name,
        "isearch",
        "typing per-key median, first match",
        median(isearch_first),
    );
    row(
        name,
        "isearch",
        "typing per-key median, full count (find + count)",
        median(isearch_key),
    );
    row(
        name,
        "isearch",
        "typing total, full count (9 keys)",
        median(isearch_total),
    );
}

/// Three buffers of Kotlin, two excerpts each.
fn excerpt_case(cx: &mut VisualTestContext) -> Case {
    let text = KOTLIN.repeat(2000);
    let lines = text.lines().count() as u32;
    let multibuffer = cx.new(|cx| {
        let mut multibuffer = MultiBuffer::new(Capability::ReadWrite);
        for index in 0..3 {
            let buffer = cx.new(|cx| Buffer::local(text.clone(), cx));
            multibuffer.set_excerpts_for_path(
                PathKey::sorted(index),
                buffer,
                [
                    Point::new(0, 0)..Point::new(lines / 3, 0),
                    Point::new(lines / 2, 0)..Point::new(lines - 1, 0),
                ],
                0,
                cx,
            );
        }
        multibuffer
    });
    Case {
        name: "3-buffers-2-excerpts-kotlin",
        multibuffer,
        query: query("println"),
    }
}

fn machine() -> String {
    let cpuinfo = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let model = cpuinfo
        .lines()
        .find(|line| line.starts_with("model name"))
        .and_then(|line| line.split(':').nth(1))
        .map_or("unknown", str::trim)
        .to_string();
    let cores = thread::available_parallelism().map_or(0, |n| n.get());
    let profile = std::env::var("BONGOS_CARGO_PROFILE").unwrap_or_else(|_| "unknown".into());
    format!(
        "cpu={model} cores={cores} profile={profile} debug_assertions={}",
        cfg!(debug_assertions)
    )
}

/// Measures the buffer-search scan of the editor against the isearch engine on five cases and
/// prints a table (run with `--no-capture`). Asserts only that both report the same match counts.
#[gpui::test]
async fn measure_backends(cx: &mut TestAppContext) {
    let (_workspace, _editor, mut cx) = workspace_with(false, cx, move |project, window, cx| {
        let buffer = cx.new(|cx| Buffer::local("", cx));
        let multibuffer = cx.new(|cx| MultiBuffer::singleton(buffer, cx));
        cx.new(|cx| Editor::for_multibuffer(multibuffer, Some(project.clone()), window, cx))
    })
    .await;
    let cx = &mut cx;
    println!("PERF | machine | {}", machine());
    println!("PERF | columns | case | backend | metric | value (median of {RUNS} runs)");

    let small = singleton_case("1-small-main-kt", KOTLIN.to_string(), query("println"), cx);
    measure_case(&small, cx);
    drop(small);

    let big_text = synthetic_text(NEEDLE, 900 * 1024);
    let few = singleton_case("2-64mb-few-matches", big_text.clone(), query(NEEDLE), cx);
    measure_case(&few, cx);
    drop(few);
    let many = singleton_case("3-64mb-one-letter-many-matches", big_text, query("e"), cx);
    measure_case(&many, cx);
    drop(many);

    let regex = singleton_case(
        "4-64mb-kotlin-multiline-regex",
        KOTLIN.repeat(SIZE / KOTLIN.len()),
        regex_query(r"fun \w+\(\n"),
        cx,
    );
    measure_case(&regex, cx);
    drop(regex);

    let excerpts = excerpt_case(cx);
    measure_case(&excerpts, cx);
    drop(excerpts);

    measure_typing(cx);
}

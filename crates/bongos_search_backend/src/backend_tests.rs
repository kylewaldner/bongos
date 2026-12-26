use crate::{
    COUNT_WINDOW, Cancel, Direction, FindOutcome, InvalidPattern, QueryCache, find, find_with_hook,
    scan, scan_deleted_hunks, scan_with_threads, split,
};
use bongos_isearch_model::{Isearch, Request, SearchSpec, escape, window};
use buffer_diff::BufferDiff;
use gpui::{AppContext as _, TestAppContext};
use language::{Buffer, Capability, Point};
use multi_buffer::{
    ExcerptRange, MultiBuffer, MultiBufferOffset, MultiBufferSnapshot, PathKey, ToOffset as _,
};
use project::search::SearchQuery;
use std::ops::Range;
use std::sync::Arc;

fn query_for(string: &str, regex: bool) -> Result<Arc<SearchQuery>, InvalidPattern> {
    let mut spec = SearchSpec::new(regex);
    spec.string = string.to_string();
    QueryCache::new().query(&spec)
}

fn query(string: &str) -> Arc<SearchQuery> {
    query_for(string, false).expect("valid pattern")
}

fn regexp(string: &str) -> Arc<SearchQuery> {
    query_for(string, true).expect("valid pattern")
}

fn offsets(range: Range<usize>) -> Range<MultiBufferOffset> {
    MultiBufferOffset(range.start)..MultiBufferOffset(range.end)
}

fn singleton(cx: &mut TestAppContext, text: &str) -> MultiBufferSnapshot {
    let buffer = cx.new(|cx| Buffer::local(text, cx));
    let multibuffer = cx.new(|cx| MultiBuffer::singleton(buffer, cx));
    multibuffer.read_with(cx, |multibuffer, cx| multibuffer.snapshot(cx))
}

fn match_ranges(text: &str, needle: &str) -> Vec<Range<usize>> {
    text.match_indices(needle)
        .map(|(start, found)| start..start + found.len())
        .collect()
}

fn find_at(
    snapshot: &MultiBufferSnapshot,
    query: &SearchQuery,
    from: usize,
    direction: Direction,
    wrap: bool,
) -> Option<Range<usize>> {
    match find(
        snapshot,
        query,
        MultiBufferOffset(from),
        direction,
        wrap,
        &Cancel::new(),
    ) {
        FindOutcome::Found(range) => Some(range.start.0..range.end.0),
        FindOutcome::NotFound => None,
        FindOutcome::Canceled => panic!("the find was not canceled"),
    }
}

fn scanned(
    snapshot: &MultiBufferSnapshot,
    query: &SearchQuery,
    cap: Option<usize>,
) -> (Vec<Range<usize>>, bool) {
    let matches = scan(
        snapshot,
        query,
        MultiBufferOffset(0)..snapshot.len(),
        cap,
        &Cancel::new(),
    )
    .expect("not canceled");
    let ranges = matches
        .ranges
        .iter()
        .map(|range| range.start.0..range.end.0)
        .collect();
    (ranges, matches.capped)
}

#[gpui::test]
fn test_find_forward_and_backward(cx: &mut TestAppContext) {
    let text = "foo bar\nbaz foo\nqux foo end\n";
    let snapshot = singleton(cx, text);
    let query = query("foo");
    let all = match_ranges(text, "foo");
    assert_eq!(all.len(), 3);

    let mut from = 0;
    for expected in &all {
        let found = find_at(&snapshot, &query, from, Direction::Forward, false);
        assert_eq!(found.as_ref(), Some(expected));
        from = expected.end;
    }
    assert_eq!(
        find_at(&snapshot, &query, from, Direction::Forward, false),
        None
    );

    let mut from = usize::MAX;
    for expected in all.iter().rev() {
        let found = find_at(&snapshot, &query, from, Direction::Backward, false);
        assert_eq!(found.as_ref(), Some(expected));
        from = expected.start;
    }
    assert_eq!(
        find_at(&snapshot, &query, from, Direction::Backward, false),
        None
    );
}

#[gpui::test]
fn test_find_wraps_at_the_ends(cx: &mut TestAppContext) {
    let text = "a foo b\nc foo d\ne\n";
    let snapshot = singleton(cx, text);
    let query = query("foo");
    let all = match_ranges(text, "foo");

    assert_eq!(
        find_at(&snapshot, &query, all[1].end, Direction::Forward, false),
        None
    );
    assert_eq!(
        find_at(&snapshot, &query, all[1].end, Direction::Forward, true),
        Some(all[0].clone())
    );
    assert_eq!(
        find_at(&snapshot, &query, all[0].start, Direction::Backward, false),
        None
    );
    assert_eq!(
        find_at(&snapshot, &query, all[0].start, Direction::Backward, true),
        Some(all[1].clone())
    );
    let missing = self::query("nothing");
    assert_eq!(
        find(
            &snapshot,
            &missing,
            MultiBufferOffset(4),
            Direction::Forward,
            true,
            &Cancel::new()
        ),
        FindOutcome::NotFound
    );
}

#[gpui::test]
fn test_scan_lists_in_order_and_stops_at_the_cap(cx: &mut TestAppContext) {
    let text = "foo foo\nfoo\nxfoo foo\n";
    let snapshot = singleton(cx, text);
    let query = query("foo");
    let all = match_ranges(text, "foo");
    assert_eq!(all.len(), 5);

    assert_eq!(scanned(&snapshot, &query, None), (all.clone(), false));
    assert_eq!(
        scanned(&snapshot, &query, Some(5)),
        (all.clone(), false),
        "a cap equal to the count is not capped"
    );
    assert_eq!(
        scanned(&snapshot, &query, Some(2)),
        (all[..2].to_vec(), true)
    );

    let matches = scan(
        &snapshot,
        &query,
        MultiBufferOffset(0)..snapshot.len(),
        None,
        &Cancel::new(),
    )
    .expect("not canceled");
    assert_eq!(matches.index_of(MultiBufferOffset(all[3].start)), Some(3));
    assert_eq!(matches.index_of(MultiBufferOffset(1)), None);
}

#[gpui::test]
fn test_multiline_pattern(cx: &mut TestAppContext) {
    let text = "a\nb\nc\na\nb\nd\na b\n";
    let snapshot = singleton(cx, text);
    let query = query("a\nb");
    let all = match_ranges(text, "a\nb");
    assert_eq!(all.len(), 2);

    assert_eq!(scanned(&snapshot, &query, None), (all.clone(), false));
    assert_eq!(
        find_at(&snapshot, &query, 1, Direction::Forward, false),
        Some(all[1].clone())
    );
    assert_eq!(
        find_at(&snapshot, &query, usize::MAX, Direction::Backward, false),
        Some(all[1].clone())
    );
}

#[gpui::test]
fn test_three_excerpts_of_two_buffers(cx: &mut TestAppContext) {
    let buffer_a = cx.new(|cx| {
        Buffer::local(
            "alpha\nneedle one\nskip needle here\nneedle two\nomega\n",
            cx,
        )
    });
    let buffer_b = cx.new(|cx| Buffer::local("first\nneedle three\nlast\n", cx));
    let multibuffer = cx.new(|cx| {
        let mut multibuffer = MultiBuffer::new(Capability::ReadWrite);
        multibuffer.set_excerpts_for_path(
            PathKey::sorted(0),
            buffer_a.clone(),
            [
                Point::new(1, 0)..Point::new(1, 10),
                Point::new(3, 0)..Point::new(3, 10),
            ],
            0,
            cx,
        );
        multibuffer.set_excerpts_for_path(
            PathKey::sorted(1),
            buffer_b.clone(),
            [Point::new(1, 0)..Point::new(1, 12)],
            0,
            cx,
        );
        multibuffer
    });
    let snapshot = multibuffer.read_with(cx, |multibuffer, cx| multibuffer.snapshot(cx));
    let text = snapshot.text();
    assert!(!text.contains("skip"), "{text:?}");
    let query = query("needle");
    let all = match_ranges(&text, "needle");
    assert_eq!(all.len(), 3, "{text:?}");

    assert_eq!(scanned(&snapshot, &query, None), (all.clone(), false));
    let mut from = 0;
    for expected in &all {
        let found = find_at(&snapshot, &query, from, Direction::Forward, false);
        assert_eq!(found.as_ref(), Some(expected));
        from = expected.end;
    }
}

#[gpui::test]
fn test_deleted_hunks_are_found_only_by_scan_deleted_hunks(cx: &mut TestAppContext) {
    let buffer = cx.new(|cx| Buffer::local("one\nthree\nfour\n", cx));
    let diff = cx.new(|cx| {
        BufferDiff::new_with_base_text(
            "one\ntwo\nthree\nfour\n",
            &buffer.read(cx).text_snapshot(),
            cx,
        )
    });
    let multibuffer = cx.new(|cx| {
        let mut multibuffer = MultiBuffer::new(Capability::ReadWrite);
        let buffer_snapshot = buffer.read(cx).snapshot();
        multibuffer.set_excerpt_ranges_for_path(
            PathKey::sorted(0),
            buffer.clone(),
            &buffer_snapshot,
            vec![ExcerptRange::new(Point::zero()..Point::new(3, 0))],
            cx,
        );
        multibuffer.set_all_diff_hunks_expanded(cx);
        multibuffer.add_diff(diff.clone(), cx);
        multibuffer
    });
    cx.run_until_parked();
    let snapshot = multibuffer.read_with(cx, |multibuffer, cx| multibuffer.snapshot(cx));
    let text = snapshot.text();
    assert!(text.contains("two"), "the deleted hunk is shown: {text:?}");
    let whole = snapshot.anchor_before(MultiBufferOffset(0))..snapshot.anchor_after(snapshot.len());

    let two = query("two");
    assert_eq!(scanned(&snapshot, &two, None), (Vec::new(), false));
    let deleted = scan_deleted_hunks(&snapshot, &two, whole.clone(), &Cancel::new());
    assert_eq!(deleted.len(), 1, "{text:?}");
    let shown = text.find("two").expect("two is shown");
    assert_eq!(deleted[0].start.to_offset(&snapshot).0, shown);

    let three = query("three");
    assert_eq!(scanned(&snapshot, &three, None).0.len(), 1);
    assert!(scan_deleted_hunks(&snapshot, &three, whole, &Cancel::new()).is_empty());
}

#[gpui::test]
fn test_cancel_stops_a_scan(cx: &mut TestAppContext) {
    let snapshot = singleton(cx, "foo foo foo\n");
    let query = query("foo");
    let cancel = Cancel::new();
    cancel.cancel();

    assert_eq!(
        scan(
            &snapshot,
            &query,
            MultiBufferOffset(0)..snapshot.len(),
            None,
            &cancel
        ),
        None
    );
    assert_eq!(
        find(
            &snapshot,
            &query,
            MultiBufferOffset(0),
            Direction::Forward,
            false,
            &cancel
        ),
        FindOutcome::Canceled
    );
}

#[gpui::test]
fn test_invalid_regex_is_an_invalid_pattern(_cx: &mut TestAppContext) {
    let error = query_for("(unclosed", true).expect_err("the regexp does not compile");
    assert!(!error.0.is_empty());
    assert!(query_for("(unclosed", false).is_ok());
}

/// Every match reached by repeated finds from one end, each search starting past the last match.
fn walk(snapshot: &MultiBufferSnapshot, query: &SearchQuery, direction: Direction) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut from = match direction {
        Direction::Forward => 0,
        Direction::Backward => usize::MAX,
    };
    while let Some(found) = find_at(snapshot, query, from, direction, false) {
        starts.push(found.start);
        from = match direction {
            Direction::Forward => found.end,
            Direction::Backward => found.start,
        };
    }
    starts
}

/// The starts and the capped flag of a scan of `range`; `None` when canceled.
fn scan_starts(
    snapshot: &MultiBufferSnapshot,
    query: &SearchQuery,
    range: Range<usize>,
    cap: usize,
    cancel: &Cancel,
) -> Option<(Vec<usize>, bool)> {
    scan(snapshot, query, offsets(range), Some(cap), cancel).map(|matches| {
        let starts = matches.ranges.iter().map(|range| range.start.0).collect();
        (starts, matches.capped)
    })
}

/// A search from inside a line sees the whole line: a whole-word match needs real word
/// boundaries and `^`/`$` anchor to the real line start and end, not to `from`.
#[gpui::test]
fn test_find_from_mid_line_sees_the_whole_line(cx: &mut TestAppContext) {
    let mut spec = SearchSpec::new(false);
    spec.string = "ab".to_string();
    spec.symbol = true;
    let whole_word = QueryCache::new().query(&spec).expect("valid pattern");

    // "ab|ab ab": the "ab" after point is the end of a word, not a word.
    let snapshot = singleton(cx, "abab ab\n");
    assert_eq!(
        find_at(&snapshot, &whole_word, 2, Direction::Forward, false),
        Some(5..7)
    );
    // "ab ab|ab": the "ab" before point is the start of a word, not a word.
    let snapshot = singleton(cx, "ab abab\n");
    assert_eq!(
        find_at(&snapshot, &whole_word, 5, Direction::Backward, false),
        Some(0..2)
    );

    let snapshot = singleton(cx, "xfoo\nfoo\n");
    assert_eq!(
        find_at(&snapshot, &regexp("^foo"), 1, Direction::Forward, false),
        Some(5..8)
    );
    let snapshot = singleton(cx, "foo\nfoox\n");
    assert_eq!(
        find_at(&snapshot, &regexp("foo$"), 7, Direction::Backward, false),
        Some(0..3)
    );
}

/// A match straddling the search start, found by the whole-line search, does not hide the
/// overlapping match that starts (forward) or ends (backward) at a valid place.
#[gpui::test]
fn test_find_from_mid_line_past_a_straddling_match(cx: &mut TestAppContext) {
    let snapshot = singleton(cx, "aaa\n");
    assert_eq!(
        find_at(&snapshot, &query("aa"), 1, Direction::Forward, false),
        Some(1..3)
    );
    let snapshot = singleton(cx, "aaaa\n");
    assert_eq!(
        find_at(&snapshot, &query("aa"), 1, Direction::Forward, false),
        Some(1..3)
    );
    let snapshot = singleton(cx, "x\nfoooo\n");
    assert_eq!(
        find_at(&snapshot, &regexp("fo+"), 6, Direction::Backward, false),
        Some(2..6)
    );
    let snapshot = singleton(cx, "aaa\naaa\n");
    assert_eq!(
        find_at(&snapshot, &regexp(r"a+\na"), 2, Direction::Forward, false),
        Some(2..5)
    );
}

/// 80-byte lines of dots, `lines` of them.
fn dotted(lines: usize) -> String {
    let mut text = String::with_capacity(lines * 80);
    for _ in 0..lines {
        text.push_str(&".".repeat(79));
        text.push('\n');
    }
    text
}

/// Puts `END` at the end of the line before `line_start` and `START` at the start of that line,
/// so `END\nSTART` straddles the line start.
fn straddle(text: &mut String, line_start: usize) -> usize {
    text.replace_range(line_start - 4..line_start - 1, "END");
    text.replace_range(line_start..line_start + 5, "START");
    line_start - 4
}

fn text_line_start(text: &str) -> impl Fn(usize) -> usize + '_ {
    move |offset: usize| text[..offset].rfind('\n').map_or(0, |newline| newline + 1)
}

#[gpui::test]
fn test_multiline_pattern_across_window_boundaries(cx: &mut TestAppContext) {
    let mut text = dotted(15_000);
    let len = text.len();
    let find_boundary = window::plan(0, len, Direction::Forward, text_line_start(&text))[0].end;
    let scan_boundary = split(0..len, COUNT_WINDOW, text_line_start(&text))[0].end;
    let backward_boundary =
        window::plan(len, len, Direction::Backward, text_line_start(&text))[0].start;
    let mut expected = Vec::new();
    for boundary in [find_boundary, scan_boundary, backward_boundary] {
        // One match across the boundary and one starting in the overlap past it.
        expected.push(straddle(&mut text, boundary));
        expected.push(straddle(&mut text, boundary + 160));
    }
    expected.sort();
    let snapshot = singleton(cx, &text);

    for query in [query("END\nSTART"), regexp(r"END\nSTART")] {
        assert_eq!(walk(&snapshot, &query, Direction::Forward), expected);
        let mut backward = walk(&snapshot, &query, Direction::Backward);
        backward.reverse();
        assert_eq!(backward, expected);
        let scanned = scan_starts(&snapshot, &query, 0..len, 100, &Cancel::new());
        assert_eq!(scanned, Some((expected.clone(), false)));
    }
}

/// The overlap past a window ends inside a two-byte char; it is clipped to a char boundary.
#[gpui::test]
fn test_multiline_overlap_ending_inside_a_multibyte_char(cx: &mut TestAppContext) {
    let mut text = dotted(15_000);
    let len = text.len();
    let find_boundary = window::plan(0, len, Direction::Forward, text_line_start(&text))[0].end;
    let scan_boundary = split(0..len, COUNT_WINDOW, text_line_start(&text))[0].end;
    let mut expected = Vec::new();
    for boundary in [find_boundary, scan_boundary] {
        let overlap_end = boundary + window::OVERLAP;
        let line = text_line_start(&text)(overlap_end);
        // 79 bytes of two-byte chars, shifted by a dot so `overlap_end` falls inside one.
        let accented = if (overlap_end - line) % 2 == 1 {
            format!("{}.", "é".repeat(39))
        } else {
            format!(".{}", "é".repeat(39))
        };
        text.replace_range(line..line + 79, &accented);
        assert!(!text.is_char_boundary(overlap_end));
        expected.push(straddle(&mut text, boundary));
    }
    let snapshot = singleton(cx, &text);

    for query in [query("END\nSTART"), regexp(r"END\nSTART"), regexp(r"é\n")] {
        let expected = if query.as_str() == r"é\n" {
            match_ranges(&text, "é\n")
                .into_iter()
                .map(|range| range.start)
                .collect()
        } else {
            expected.clone()
        };
        assert_eq!(walk(&snapshot, &query, Direction::Forward), expected);
        let scanned = scan_starts(&snapshot, &query, 0..len, 100, &Cancel::new());
        assert_eq!(scanned, Some((expected, false)));
    }
}

#[gpui::test]
fn test_scan_cap_and_cancel(cx: &mut TestAppContext) {
    let text = "ab ab ab ab ab\n";
    let snapshot = singleton(cx, text);
    let query = query("ab");
    let starts = match_ranges(text, "ab")
        .into_iter()
        .map(|range| range.start)
        .collect::<Vec<_>>();
    let len = text.len();

    let capped = scan_starts(&snapshot, &query, 0..len, 3, &Cancel::new());
    assert_eq!(capped, Some((starts[..3].to_vec(), true)));
    let full = scan_starts(&snapshot, &query, 0..len, 100, &Cancel::new());
    assert_eq!(full, Some((starts, false)));

    let cancel = Cancel::new();
    cancel.cancel();
    assert_eq!(scan_starts(&snapshot, &query, 0..len, 100, &cancel), None);
}

#[gpui::test]
fn test_scan_in_a_range(cx: &mut TestAppContext) {
    let text = "ab ab ab\nab ab\n";
    let snapshot = singleton(cx, text);
    let query = query("ab");
    let len = text.len();
    let all = scan_starts(&snapshot, &query, 0..len, 100, &Cancel::new()).expect("not canceled");
    assert_eq!(all.0.len(), 5);

    // Only matches wholly inside the range count: the one straddling each end does not.
    assert_eq!(
        scan_starts(&snapshot, &query, 4..13, 100, &Cancel::new()),
        Some((vec![6, 9], false)),
        "{text:?}"
    );
    assert_eq!(
        scan_starts(&snapshot, &query, 3..len, 2, &Cancel::new()),
        Some((vec![3, 6], true))
    );
    assert_eq!(
        scan_starts(&snapshot, &query, 4..4, 100, &Cancel::new()),
        Some((Vec::new(), false))
    );

    // A multiline pattern never runs past the end of the range.
    let lines = regexp("ab\\nab");
    assert_eq!(
        scan_starts(&snapshot, &lines, 0..len, 100, &Cancel::new()),
        Some((vec![6], false))
    );
    assert_eq!(
        scan_starts(&snapshot, &lines, 0..10, 100, &Cancel::new()),
        Some((Vec::new(), false))
    );
}

#[gpui::test]
fn test_scan_is_the_same_on_any_number_of_threads(cx: &mut TestAppContext) {
    let mut text = dotted(15_000);
    for line in (0..15_000).step_by(7) {
        text.replace_range(line * 80 + 10..line * 80 + 13, "hit");
    }
    let snapshot = singleton(cx, &text);
    let query = query("hit");
    let expected = match_ranges(&text, "hit")
        .into_iter()
        .map(|range| MultiBufferOffset(range.start))
        .collect::<Vec<_>>();
    let all = MultiBufferOffset(0)..snapshot.len();
    for threads in [1, 3, 8] {
        let scanned = scan_with_threads(
            &snapshot,
            &query,
            all.clone(),
            Some(usize::MAX),
            &Cancel::new(),
            threads,
        )
        .expect("not canceled");
        let starts = scanned
            .ranges
            .iter()
            .map(|range| range.start)
            .collect::<Vec<_>>();
        assert_eq!(starts, expected);
        let capped = scan_with_threads(
            &snapshot,
            &query,
            all.clone(),
            Some(1000),
            &Cancel::new(),
            threads,
        )
        .expect("not canceled");
        let starts = capped
            .ranges
            .iter()
            .map(|range| range.start)
            .collect::<Vec<_>>();
        assert_eq!(starts, expected[..1000]);
        assert!(capped.capped);
    }
}

#[gpui::test]
fn test_canceled_find_stops_between_windows(cx: &mut TestAppContext) {
    let mut text = dotted(5_000);
    let late = text.len() - 100;
    text.replace_range(late..late + 6, "target");
    let snapshot = singleton(cx, &text);
    let query = query("target");

    let mut windows = 0;
    let found = find_with_hook(
        &snapshot,
        &query,
        MultiBufferOffset(0),
        Direction::Forward,
        false,
        &Cancel::new(),
        |_| windows += 1,
    );
    assert_eq!(found, FindOutcome::Found(offsets(late..late + 6)));
    assert!(windows > 1, "the match is past the first window");

    let cancel = Cancel::new();
    let mut windows = 0;
    let canceled = find_with_hook(
        &snapshot,
        &query,
        MultiBufferOffset(0),
        Direction::Forward,
        true,
        &cancel,
        |_| {
            windows += 1;
            cancel.cancel();
        },
    );
    assert_eq!(canceled, FindOutcome::Canceled);
    assert_eq!(windows, 1);

    // A clone shares the flag: canceling it cancels the original.
    let cancel = Cancel::new();
    let clone = cancel.clone();
    clone.cancel();
    assert!(cancel.is_canceled());
}

#[gpui::test]
fn test_query_cache_reuses_and_rejects_invalid_regexps(_cx: &mut TestAppContext) {
    let mut cache = QueryCache::new();
    let mut spec = SearchSpec::new(true);
    spec.string = "a(b".to_string();
    assert!(cache.query(&spec).is_err());

    spec.string = "a(b)".to_string();
    let first = cache.query(&spec).expect("valid");
    let second = cache.query(&spec).expect("valid");
    assert!(Arc::ptr_eq(&first, &second));
    spec.symbol = true;
    let third = cache.query(&spec).expect("valid");
    assert!(!Arc::ptr_eq(&first, &third));
}

#[gpui::test]
fn test_regexp_metacharacters_match_literally(cx: &mut TestAppContext) {
    let snapshot = singleton(cx, "x a.b(c)* y\n");
    let mut spec = SearchSpec::new(false);
    spec.string = "a.b(c)*".to_string();
    spec.symbol = true;
    let query = QueryCache::new().query(&spec).expect("valid");
    assert_eq!(
        find_at(&snapshot, &query, 0, Direction::Forward, false),
        Some(2..9)
    );
}

#[test]
fn test_escape_matches_regex_escape_for_ascii() {
    for byte in 0u8..=127 {
        let text = char::from(byte).to_string();
        assert_eq!(escape(&text), regex::escape(&text), "{byte}");
    }
}

/// A fake searcher: runs the finder on the snapshot for a request and returns its generation and
/// result.
fn search(snapshot: &MultiBufferSnapshot, request: &Request) -> (u64, Option<Range<usize>>) {
    let Request::Find {
        generation,
        spec,
        from,
        direction,
        wrap,
    } = request
    else {
        panic!("expected a find request");
    };
    let query = QueryCache::new().query(spec).expect("valid");
    let found = find_at(snapshot, &query, *from, *direction, *wrap);
    (*generation, found)
}

#[gpui::test]
fn test_only_the_newest_result_is_applied(cx: &mut TestAppContext) {
    let snapshot = singleton(cx, "fa fo fa fo\n");
    let mut isearch = Isearch::new(0, Direction::Forward, SearchSpec::new(false));

    let older = isearch.set_string("f");
    let newer = isearch.set_string("fo");
    let (older_generation, older_found) = search(&snapshot, &older);
    let (newer_generation, newer_found) = search(&snapshot, &newer);
    assert_eq!(older_found, Some(0..1));
    assert_eq!(newer_found, Some(3..5));

    // The newer result lands first; the older one arrives late and is dropped.
    assert!(isearch.apply(newer_generation, newer_found.clone()));
    assert!(!isearch.apply(older_generation, older_found));
    assert_eq!(isearch.current().found, newer_found);
    assert_eq!(isearch.current().string, "fo");

    // A result that arrives after a newer request is ignored too.
    let stale = isearch.repeat(Direction::Forward, None);
    let _ = isearch.repeat(Direction::Forward, None);
    let (stale_generation, stale_found) = search(&snapshot, &stale);
    assert!(!isearch.apply(stale_generation, stale_found));
    assert_eq!(isearch.current().found, newer_found);
}

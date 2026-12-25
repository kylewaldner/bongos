use crate::{
    Cancel, Direction, FindOutcome, InvalidPattern, QueryCache, find, scan, scan_deleted_hunks,
};
use bongos_isearch_model::SearchSpec;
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

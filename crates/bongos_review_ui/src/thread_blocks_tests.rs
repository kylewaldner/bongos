//! Tests of the threads in the diff: the plan of their blocks, the anchors, the walk with `]` and
//! `[` across files and the files that left the diff.

use std::collections::BTreeSet;
use std::time::{Duration, SystemTime};

use bongos_review_model::{
    NotesDoc, OUTDATED_THREADS_ONLY, PrFile, Side, Thread, ThreadState, anchor_thread,
};
use gpui::TestAppContext;
use language::Point;
use settings::ReviewFileList;

use crate::diff::{BlobPair, SideText};
use crate::diff_tests::{modified, surface};
use crate::files::{Row, build_rows};
use crate::surface_tests::{install_source, pair};
use crate::thread_blocks::{
    At, BlockSpot, is_outdated_only, navigation_order, outdated_only_files, parse_rfc3339,
    plan_blocks, replies_text, short_age, step,
};
use bongos_review::state::ViewState;
use bongos_review::store::PrData;
use bongos_review::store_fixture::{pull_request, thread};

const HEAD: &str = "// one\n// two\nfn a() {\n    new1();\n    keep();\n}\n";
const BASE: &str = "// one\n// two\nfn a() {\n    old1();\n    keep();\n}\n";
const HUNK: &str =
    "@@ -3,4 +3,4 @@ fn a() {\n fn a() {\n-    old1();\n+    new1();\n     keep();\n }";

fn make(id: &str, path: &str, line: Option<u32>, state: ThreadState, side: Side) -> Thread {
    let mut thread = thread(id);
    thread.id = id.into();
    thread.path = path.into();
    thread.line = line;
    thread.original_line = Some(line.unwrap_or(16));
    thread.side = side;
    thread.state = state;
    thread.outdated = line.is_none();
    thread.diff_hunk = HUNK.into();
    thread
}

/// An open thread, a resolved one, an outdated one that can be found again, one on a removed
/// line, one whose hunk is gone, and one on a file that left the diff.
fn fixture() -> Vec<Thread> {
    let mut gone_hunk = make("lost", "a.kt", None, ThreadState::Open, Side::Right);
    gone_hunk.diff_hunk = "@@ -1 +1 @@\n+not in the file".into();
    vec![
        make("open", "a.kt", Some(4), ThreadState::Open, Side::Right),
        make(
            "resolved",
            "a.kt",
            Some(5),
            ThreadState::Resolved,
            Side::Right,
        ),
        make("outdated", "a.kt", None, ThreadState::Open, Side::Right),
        make("removed", "a.kt", Some(4), ThreadState::Open, Side::Left),
        gone_hunk,
        make("alone", "gone.kt", None, ThreadState::Open, Side::Right),
    ]
}

fn files() -> Vec<PrFile> {
    vec![modified("a.kt")]
}

#[test]
fn there_is_one_block_per_thread_whatever_its_state() {
    let threads = fixture();
    let files = files();

    let plans = plan_blocks(&threads, &files, |_| (HEAD, BASE));

    assert_eq!(plans.len(), threads.len());
    let ids: Vec<&str> = plans.iter().map(|plan| plan.thread_id.as_str()).collect();
    assert_eq!(
        ids,
        ["open", "resolved", "outdated", "removed", "lost", "alone"]
    );
    assert_eq!(
        plans[0].spot,
        BlockSpot::Line {
            line: 4,
            side: Side::Right
        }
    );
    assert_eq!(
        plans[3].spot,
        BlockSpot::Line {
            line: 4,
            side: Side::Left
        }
    );
    assert_eq!(plans[4].spot, BlockSpot::FileTop);
    assert_eq!(
        plans[4].quote.as_deref(),
        Some("@@ -1 +1 @@\n+not in the file")
    );
    assert_eq!(plans[5].spot, BlockSpot::FileOnly);
}

#[test]
fn a_resolved_thread_is_one_line_and_an_open_one_is_taller() {
    let threads = fixture();
    let plans = plan_blocks(&threads, &files(), |_| (HEAD, BASE));

    assert!(plans[1].collapsed);
    assert_eq!(plans[1].rows, 1);
    assert!(!plans[0].collapsed);
    // A header, one comment line and the footer of key hints.
    assert_eq!(plans[0].rows, 3);
}

#[test]
fn an_outdated_thread_sits_at_the_last_line_of_its_diff_hunk() {
    let threads = fixture();
    let files = files();

    let plans = plan_blocks(&threads, &files, |_| (HEAD, BASE));

    // The last three lines of the hunk, `new1();`, `keep();` and `}`, are lines 4 to 6.
    assert_eq!(
        plans[2].spot,
        BlockSpot::Line {
            line: 6,
            side: Side::Right
        }
    );
    assert_eq!(
        plans[2].note.as_deref(),
        Some("outdated, originally line 16")
    );
    // The same anchor the model gives.
    let anchor = anchor_thread(&threads[2], files.first(), HEAD, BASE);
    assert_eq!(anchor.path, "a.kt");
}

#[test]
fn an_outdated_thread_on_the_left_is_found_in_the_base_text() {
    let mut left = make("left", "a.kt", None, ThreadState::Open, Side::Left);
    left.diff_hunk = "@@ -3,3 +3,3 @@\n fn a() {\n-    old1();\n     keep();".into();

    let plans = plan_blocks(&[left], &files(), |_| (HEAD, BASE));

    // `fn a() {`, `old1();` and `keep();` are lines 3 to 5 of the base.
    assert_eq!(
        plans[0].spot,
        BlockSpot::Line {
            line: 5,
            side: Side::Left
        }
    );
}

#[test]
fn a_file_that_left_the_diff_is_listed_for_its_threads_alone() {
    let threads = fixture();
    let files = files();

    let extra = outdated_only_files(&files, &threads);

    assert_eq!(extra.len(), 1);
    assert_eq!(extra[0].path, "gone.kt");
    assert!(is_outdated_only(&extra[0]));
    assert!(!is_outdated_only(&files[0]));

    let rows = build_rows(
        &files,
        &threads,
        &NotesDoc::parse(""),
        &ViewState::default(),
        ReviewFileList::List,
        "",
        &BTreeSet::new(),
    );
    let marks: Vec<(String, bool, usize)> = rows
        .iter()
        .filter_map(|row| match row {
            Row::File(file) => Some((file.file.path.clone(), file.outdated_only, file.threads)),
            Row::Dir(_) => None,
        })
        .collect();
    assert_eq!(
        marks,
        vec![
            ("a.kt".to_string(), false, 5),
            ("gone.kt".to_string(), true, 1)
        ]
    );
    assert_eq!(OUTDATED_THREADS_ONLY, "outdated threads only");

    // Its threads are planned alone: one block each, none lost.
    let alone: Vec<Thread> = threads
        .iter()
        .filter(|thread| thread.path == "gone.kt")
        .cloned()
        .collect();
    let plans = plan_blocks(&alone, &[], |_| ("", ""));
    assert_eq!(plans.len(), alone.len());
    assert_eq!(plans[0].spot, BlockSpot::FileOnly);
}

fn walk_threads() -> Vec<Thread> {
    vec![
        make("b1", "b.kt", Some(2), ThreadState::Open, Side::Right),
        make("a2", "a.kt", Some(9), ThreadState::Open, Side::Right),
        make("a1", "a.kt", Some(3), ThreadState::Resolved, Side::Right),
        make("c0", "c.kt", None, ThreadState::Open, Side::Right),
    ]
}

fn ids(order: &[crate::thread_blocks::Stop]) -> Vec<&str> {
    order.iter().map(|stop| stop.id.as_str()).collect()
}

#[test]
fn the_walk_goes_by_file_then_line() {
    let order = navigation_order(&walk_threads());

    // `c0` has no line now: it was made on line 16.
    assert_eq!(ids(&order), ["a1", "a2", "b1", "c0"]);
}

#[test]
fn next_from_the_last_thread_of_a_file_is_the_first_of_the_next_file() {
    let order = navigation_order(&walk_threads());

    let next = step(&order, At::Thread("a2"), 1).unwrap();
    assert_eq!((next.id.as_str(), next.path.as_str()), ("b1", "b.kt"));

    let previous = step(&order, At::Thread("b1"), -1).unwrap();
    assert_eq!(previous.id, "a2");

    // It does not wrap.
    assert_eq!(step(&order, At::Thread("c0"), 1), None);
    assert_eq!(step(&order, At::Thread("a1"), -1), None);
    // A count past the end stops on the last one.
    assert_eq!(step(&order, At::Thread("a1"), 9).unwrap().id, "c0");
    assert_eq!(step(&[], At::Thread("a1"), 1), None);
}

#[test]
fn the_walk_starts_from_the_cursor_when_no_thread_was_visited() {
    let order = navigation_order(&walk_threads());

    let at = |path, line| At::Position { path, line };
    assert_eq!(step(&order, at("a.kt", 1), 1).unwrap().id, "a1");
    assert_eq!(step(&order, at("a.kt", 3), 1).unwrap().id, "a2");
    assert_eq!(step(&order, at("a.kt", 9), 1).unwrap().id, "b1");
    assert_eq!(step(&order, at("a.kt", 5), -1).unwrap().id, "a1");
    assert_eq!(step(&order, at("a.kt", 9), -1).unwrap().id, "a1");
    assert_eq!(step(&order, at("a.kt", 1), -1), None);
    assert_eq!(step(&order, at("z.kt", 1), 1), None);
}

#[test]
fn ages_are_read_from_the_time_github_wrote() {
    assert_eq!(parse_rfc3339("2020-01-01T10:00:00Z"), Some(1_577_872_800));
    assert_eq!(
        parse_rfc3339("2020-01-01T11:00:00+01:00"),
        Some(1_577_872_800)
    );
    assert_eq!(
        parse_rfc3339("2020-01-01T10:00:00.250Z"),
        Some(1_577_872_800)
    );
    assert_eq!(parse_rfc3339("yesterday"), None);

    let at = |seconds: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(1_577_872_800 + seconds);
    assert_eq!(short_age("2020-01-01T10:00:00Z", at(5)), "now");
    assert_eq!(short_age("2020-01-01T10:00:00Z", at(300)), "5m");
    assert_eq!(short_age("2020-01-01T10:00:00Z", at(3 * 86_400)), "3d");
    assert_eq!(short_age("nonsense", at(5)), "");
    assert_eq!(replies_text(1), "1 reply");
    assert_eq!(replies_text(2), "2 replies");
}

fn data(threads: Vec<Thread>, files: Vec<PrFile>) -> PrData {
    PrData {
        pr: pull_request("a".repeat(40).as_str(), "main"),
        threads,
        stack: Vec::new(),
        files,
        fetched_at: SystemTime::UNIX_EPOCH,
    }
}

#[gpui::test]
async fn the_editor_holds_one_block_per_thread_of_the_file(cx: &mut TestAppContext) {
    let (surface, cx) = surface(cx).await;
    let threads: Vec<Thread> = fixture()
        .into_iter()
        .filter(|thread| thread.path == "a.kt")
        .collect();
    let session = surface.read_with(cx, |surface, _| surface.session().clone());
    session.update(cx, |session, cx| {
        session.set_data_for_test(data(threads.clone(), files()), cx)
    });

    let pair = BlobPair {
        base: SideText::Text(BASE.to_string()),
        head: SideText::Text(HEAD.to_string()),
    };
    let task = surface.update_in(cx, |surface, window, cx| {
        surface.show_pair(modified("a.kt"), pair, window, cx)
    });
    task.await.unwrap();

    surface.read_with(cx, |surface, _| {
        assert_eq!(surface.thread_block_count("a.kt"), threads.len());
        let outdated = surface.thread_plan("outdated").unwrap();
        assert_eq!(
            outdated.spot,
            BlockSpot::Line {
                line: 6,
                side: Side::Right
            }
        );
        assert!(surface.thread_plan("resolved").unwrap().collapsed);
    });

    // A refresh with fewer threads makes the blocks again: none is left behind.
    session.update(cx, |session, cx| {
        session.set_data_for_test(data(threads[..2].to_vec(), files()), cx)
    });
    surface.update(cx, |surface, cx| surface.refresh_thread_blocks(cx));
    surface.read_with(cx, |surface, _| {
        assert_eq!(surface.thread_block_count("a.kt"), 2);
        assert!(surface.thread_plan("outdated").is_none());
    });
}

#[gpui::test]
async fn revealing_a_thread_of_another_file_keeps_it_pending_while_the_file_opens(
    cx: &mut TestAppContext,
) {
    let (surface, cx) = surface(cx).await;
    let session = surface.read_with(cx, |surface, _| surface.session().clone());
    session.update(cx, |session, cx| {
        session.set_data_for_test(data(fixture(), files()), cx)
    });

    install_source(&surface, vec![("a.kt", pair(BASE, HEAD))], &[], cx);

    // The load clears the excerpts; the thread must survive that and wait for the install.
    surface.update_in(cx, |surface, window, cx| {
        surface.reveal_thread(modified("a.kt"), "open", window, cx)
    });

    surface.read_with(cx, |surface, _| {
        assert_eq!(surface.path(), Some("a.kt"));
        assert_eq!(surface.pending_thread(), Some("open"));
    });

    cx.run_until_parked();

    cx.update(|_, cx| {
        let surface = surface.read(cx);
        assert_eq!(surface.pending_thread(), None);
        // The thread "open" is on line 4 of the head.
        assert_eq!(
            surface.cursor(cx),
            Some(("a.kt".to_string(), Point::new(3, 0)))
        );
    });
}

#[gpui::test]
async fn a_file_that_left_the_diff_opens_with_its_threads_alone(cx: &mut TestAppContext) {
    let (surface, cx) = surface(cx).await;
    let threads = fixture();
    let session = surface.read_with(cx, |surface, _| surface.session().clone());
    session.update(cx, |session, cx| {
        session.set_data_for_test(data(threads.clone(), files()), cx)
    });
    let gone = outdated_only_files(&files(), &threads).remove(0);

    surface.update_in(cx, |surface, window, cx| {
        surface.open_file(gone, window, cx)
    });

    surface.read_with(cx, |surface, _| {
        assert!(surface.shows_threads_only());
        assert_eq!(surface.path(), Some("gone.kt"));
        assert_eq!(surface.thread_block_count("gone.kt"), 0);
    });
}

use std::cell::{Cell, RefCell};

use bongos_navigation_model::flags::Flags;
use fs::FakeFs;
use futures::StreamExt as _;
use gpui::{Task, TestAppContext};
use serde_json::{Map, Value as Json, json};
use settings::SettingsStore;
use util::path;
use util::rel_path::RelPath;

use super::*;
use crate::find::engine::FindRequest;

type Statuses = Rc<RefCell<Vec<QuickStatus>>>;

async fn project(tree: Json, cx: &mut TestAppContext) -> Entity<Project> {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
    });
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/root"), tree).await;
    Project::test(fs, [path!("/root").as_ref()], cx).await
}

fn start(
    project: &Entity<Project>,
    request: EngineRequest,
    cancel: &Cancel,
    cx: &mut TestAppContext,
) -> (mpsc::Receiver<Vec<Candidate>>, Rc<Collector>, Statuses) {
    let statuses = Statuses::default();
    let sink = statuses.clone();
    let cancel = cancel.clone();
    let (rx, collector) = cx.update(|cx| {
        search(
            project,
            request,
            cancel,
            move |status, _| sink.borrow_mut().push(status),
            cx,
        )
    });
    (rx, collector, statuses)
}

/// The request find in files makes for `input`.
fn find(input: &str) -> EngineRequest {
    FindRequest::new(input, Flags::default()).into()
}

fn texts(rows: &[Candidate]) -> Vec<String> {
    rows.iter().map(|row| row.primary.to_string()).collect()
}

fn paths(batches: &[Vec<Candidate>]) -> Vec<String> {
    let mut paths: Vec<String> = batches
        .iter()
        .flatten()
        .filter_map(|row| row.primary.split(':').next().map(str::to_string))
        .collect();
    paths.sort();
    paths.dedup();
    paths
}

fn quick_row(row: &Candidate) -> QuickRow {
    row.value
        .downcast_ref::<QuickRow>()
        .expect("a quick row")
        .clone()
}

fn count(matches: &Matches) -> usize {
    matches.iter().map(|(_, ranges)| ranges.len()).sum()
}

async fn open(project: &Entity<Project>, path: &str, cx: &mut TestAppContext) -> Entity<Buffer> {
    project
        .update(cx, |project, cx| project.open_local_buffer(path, cx))
        .await
        .expect("the buffer opens")
}

fn needles(buffer: &Entity<Buffer>, cx: &TestAppContext) -> Vec<Range<Anchor>> {
    buffer.read_with(cx, |buffer, _| {
        buffer
            .text()
            .match_indices("needle")
            .map(|(ix, found)| buffer.anchor_before(ix)..buffer.anchor_after(ix + found.len()))
            .collect()
    })
}

fn found(buffer: &Entity<Buffer>, cx: &TestAppContext) -> SearchResult {
    SearchResult::Buffer {
        ranges: needles(buffer, cx),
        buffer: buffer.clone(),
    }
}

/// Sets its flag when dropped: it stands in for Zed's search inside a fake search task.
struct DropGuard(Rc<Cell<bool>>);

impl Drop for DropGuard {
    fn drop(&mut self) {
        self.0.set(true);
    }
}

/// A search whose results the test sends by hand, and whose task records being dropped.
struct FakeSearch {
    results: async_channel::Sender<SearchResult>,
    dropped: Rc<Cell<bool>>,
    rows: mpsc::Receiver<Vec<Candidate>>,
    collector: Rc<Collector>,
    statuses: Statuses,
    cancel: Cancel,
}

fn fake_search(cx: &mut TestAppContext) -> FakeSearch {
    let (results, rx) = async_channel::unbounded();
    let dropped = Rc::new(Cell::new(false));
    let guard = DropGuard(dropped.clone());
    let task_handle: Task<()> = cx.spawn(async move |_| {
        let _guard = guard;
        futures::future::pending::<()>().await
    });
    let cancel = Cancel::new();
    let statuses = Statuses::default();
    let sink = statuses.clone();
    let on_status: StatusHandler = Rc::new(move |status, _| sink.borrow_mut().push(status));
    let query = find("needle")
        .query(false, PathStyle::local())
        .expect("a valid query");
    let stream_cancel = cancel.clone();
    let (rows, collector) = cx.update(|cx| {
        start_stream(
            SearchResults { task_handle, rx },
            query,
            stream_cancel,
            false,
            on_status,
            cx,
        )
    });
    FakeSearch {
        results,
        dropped,
        rows,
        collector,
        statuses,
        cancel,
    }
}

#[gpui::test]
async fn rows_read_path_line_and_snippet_with_the_match_highlighted(cx: &mut TestAppContext) {
    let project = project(
        json!({ "src": { "a.txt": "first line\nlet needle = 1;\n" } }),
        cx,
    )
    .await;
    let (rx, _, statuses) = start(&project, find("needle"), &Cancel::new(), cx);
    let batches: Vec<Vec<Candidate>> = rx.collect().await;
    cx.run_until_parked();

    assert_eq!(batches.len(), 1);
    let row = &batches[0][0];
    assert_eq!(texts(&batches[0]), ["src/a.txt:2  let needle = 1;"]);
    assert_eq!(row.highlights.len(), 1);
    assert_eq!(&row.primary[row.highlights[0].clone()], "needle");
    let QuickRow::Match { line, .. } = quick_row(row) else {
        panic!("a match row");
    };
    assert_eq!(line, 2);
    assert_eq!(
        *statuses.borrow(),
        [QuickStatus::Searching, QuickStatus::Done]
    );
    assert_eq!(QuickStatus::Searching.label(), "searching");
}

#[gpui::test]
async fn the_first_files_rows_arrive_before_the_search_completes(cx: &mut TestAppContext) {
    let project = project(json!({ "a.txt": "a needle\n", "b.txt": "b needle\n" }), cx).await;
    let a = open(&project, path!("/root/a.txt"), cx).await;
    let b = open(&project, path!("/root/b.txt"), cx).await;
    let mut search = fake_search(cx);

    search.results.send(found(&a, cx)).await.unwrap();
    let first = search.rows.next().await.expect("the first file's batch");
    assert_eq!(texts(&first), ["a.txt:1  a needle"]);
    cx.run_until_parked();
    assert!(search.rows.try_recv().is_err(), "nothing else yet");
    assert!(!search.results.is_closed(), "the task still runs");
    assert!(!search.statuses.borrow().contains(&QuickStatus::Done));
    assert!(!search.collector.has_ended());

    // The second file is released only now that the first batch has been received.
    search.results.send(found(&b, cx)).await.unwrap();
    search.results.close();
    let second = search.rows.next().await.expect("the second file's batch");
    assert_eq!(texts(&second), ["b.txt:1  b needle"]);
    assert!(search.rows.next().await.is_none());
    cx.run_until_parked();
    assert_eq!(*search.statuses.borrow(), [QuickStatus::Done]);
    assert!(search.dropped.get());
    assert!(search.collector.has_ended());
    assert_eq!(search.collector.match_count(), 2);
}

#[gpui::test]
async fn setting_cancel_or_dropping_the_receiver_ends_the_task_and_drops_the_search(
    cx: &mut TestAppContext,
) {
    let project = project(json!({ "a.txt": "a needle\n", "b.txt": "b needle\n" }), cx).await;
    let a = open(&project, path!("/root/a.txt"), cx).await;
    let b = open(&project, path!("/root/b.txt"), cx).await;

    // Cancel: the task ends while it waits for the next result, and sends nothing more. The
    // collector, still held, no longer holds the search.
    let mut search = fake_search(cx);
    search.results.send(found(&a, cx)).await.unwrap();
    assert!(search.rows.next().await.is_some());
    cx.run_until_parked();
    assert!(!search.dropped.get());
    search.cancel.cancel();
    cx.run_until_parked();
    assert!(search.dropped.get(), "the search is dropped");
    assert!(search.results.is_closed(), "the task has ended");
    assert!(search.results.try_send(found(&b, cx)).is_err());
    assert!(search.rows.next().await.is_none(), "no row after cancel");
    assert!(search.statuses.borrow().is_empty());
    assert!(search.collector.take_handoff().is_none());

    // A dropped receiver: the task ends at the search's next result, without reading it.
    let search = fake_search(cx);
    cx.run_until_parked();
    drop(search.rows);
    search.results.send(found(&b, cx)).await.unwrap();
    cx.run_until_parked();
    assert!(search.dropped.get(), "the search is dropped");
    assert!(search.results.is_closed(), "the task has ended");
    assert!(search.statuses.borrow().is_empty());
    assert!(search.collector.take_handoff().is_none());
}

#[gpui::test]
async fn matches_past_2000_rows_are_counted_in_one_more_row_and_all_recorded(
    cx: &mut TestAppContext,
) {
    // 41 files of 50 matching lines: 2,050 matches.
    let lines = "needle\n".repeat(50);
    let mut tree = Map::new();
    for ix in 0..41 {
        tree.insert(format!("f{ix:02}.txt"), Json::String(lines.clone()));
    }
    let project = project(Json::Object(tree), cx).await;
    let (rx, collector, _) = start(&project, find("needle"), &Cancel::new(), cx);
    let batches: Vec<Vec<Candidate>> = rx.collect().await;

    let rows: Vec<&Candidate> = batches.iter().flatten().collect();
    assert_eq!(rows.len(), 2_001);
    let matches = rows
        .iter()
        .filter(|row| matches!(quick_row(row), QuickRow::Match { .. }))
        .count();
    assert_eq!(matches, 2_000);
    let last = rows.last().unwrap();
    assert!(matches!(
        quick_row(last),
        QuickRow::More {
            count: 50,
            at_least: false
        }
    ));
    assert_eq!(last.primary.as_ref(), "50 more matches: RET opens them all");
    assert_eq!(batches.len(), 41, "one batch per file, then the more row");

    assert_eq!(collector.match_count(), 2_050, "recording does not stop");
    assert!(collector.has_ended());
    let handoff = collector.take_handoff().expect("a hand-off");
    assert_eq!(count(&handoff.matches), 2_050);
    assert_eq!(handoff.matches.len(), 41);
    assert!(handoff.rest.is_none(), "the search has ended");
    assert!(!handoff.limit_reached);
}

#[gpui::test]
async fn the_more_count_is_a_floor_once_zeds_search_hit_its_cap(cx: &mut TestAppContext) {
    let project = project(json!({ "a.txt": "needle\n".repeat(2_050) }), cx).await;
    let a = open(&project, path!("/root/a.txt"), cx).await;
    let search = fake_search(cx);
    search.results.send(found(&a, cx)).await.unwrap();
    search
        .results
        .send(SearchResult::LimitReached)
        .await
        .unwrap();
    search.results.close();
    let batches: Vec<Vec<Candidate>> = search.rows.collect().await;
    let last = batches.last().unwrap().last().unwrap();
    assert!(matches!(
        quick_row(last),
        QuickRow::More {
            count: 50,
            at_least: true
        }
    ));
    assert_eq!(
        last.primary.as_ref(),
        "50+ more matches: RET opens them all"
    );
    assert_eq!(more_label(50, false), "50 more matches: RET opens them all");
    assert!(search.collector.limit_reached());
}

#[gpui::test]
async fn a_huge_line_gives_the_same_snippet_as_a_short_one(cx: &mut TestAppContext) {
    let line = format!("{}needle{}", "x".repeat(500_000), "y".repeat(500_000));
    let project = project(json!({ "a.txt": line }), cx).await;
    let (rx, _, _) = start(&project, find("needle"), &Cancel::new(), cx);
    let batches: Vec<Vec<Candidate>> = rx.collect().await;
    let row = &batches[0][0];
    let expected = format!("a.txt:1  …{}needle{}…", "x".repeat(97), "y".repeat(97));
    assert_eq!(row.primary.as_ref(), expected);
    assert_eq!(&row.primary[row.highlights[0].clone()], "needle");
}

#[gpui::test]
async fn a_directory_a_glob_and_a_negated_glob_filter_the_files(cx: &mut TestAppContext) {
    let project = project(
        json!({
            "src": {
                "main": {
                    "A.kt": "needle",
                    "ATest.kt": "needle",
                    "B.java": "needle",
                    "deep": { "D.kt": "needle" },
                },
                "other": { "C.kt": "needle" },
            },
        }),
        cx,
    )
    .await;
    let (rx, _, _) = start(
        &project,
        find("needle -- src/main *.kt !*Test.kt"),
        &Cancel::new(),
        cx,
    );
    let batches: Vec<Vec<Candidate>> = rx.collect().await;
    assert_eq!(paths(&batches), ["src/main/A.kt", "src/main/deep/D.kt"]);

    // A glob with a `/` is not joined under the directory token.
    assert_eq!(
        find("needle -- src/main src/**/*.kt").include,
        ["src/**/*.kt"]
    );
    assert_eq!(find("needle -- src/main *.kt").include, ["src/main/*.kt"]);
}

#[gpui::test]
async fn include_and_exclude_both_set_skip_a_file_matching_both(cx: &mut TestAppContext) {
    let project = project(
        json!({
            "src": { "A.kt": "needle", "ATest.kt": "needle", "B.java": "needle" },
            "other": { "C.kt": "needle" },
        }),
        cx,
    )
    .await;
    let query = QuickQuery {
        text: "needle".to_string(),
        include: "*.kt, *.java".to_string(),
        exclude: "*Test.kt".to_string(),
        dir: Some("src".to_string()),
        ..QuickQuery::default()
    };
    let request = EngineRequest::from_query(&query, Vec::new());
    // The directory narrows the include patterns, not the exclude ones.
    assert_eq!(request.include, ["src/*.kt", "src/*.java"]);
    assert_eq!(request.exclude, ["*Test.kt"]);
    assert!(request.buffers.is_none());

    let (rx, collector, _) = start(&project, request, &Cancel::new(), cx);
    let batches: Vec<Vec<Candidate>> = rx.collect().await;
    assert_eq!(paths(&batches), ["src/A.kt", "src/B.java"]);
    let query = collector.query().expect("a search started");
    fn path(path: &str) -> &RelPath {
        RelPath::unix(path).unwrap()
    }
    assert!(query.match_path(path("src/A.kt")));
    assert!(!query.match_path(path("src/ATest.kt")), "excluded wins");
    assert!(
        !query.match_path(path("other/C.kt")),
        "outside the directory"
    );

    // A directory alone includes everything under it.
    let query = QuickQuery {
        dir: Some("src/".to_string()),
        ..QuickQuery::default()
    };
    assert_eq!(
        EngineRequest::from_query(&query, Vec::new()).include,
        ["src/**"]
    );
}

#[gpui::test]
async fn open_buffers_only_searches_the_given_buffers(cx: &mut TestAppContext) {
    let project = project(
        json!({ "a.txt": "needle", "b.txt": "needle", "c.txt": "needle" }),
        cx,
    )
    .await;
    let a = open(&project, path!("/root/a.txt"), cx).await;
    let _b = open(&project, path!("/root/b.txt"), cx).await;
    let flags = Flags {
        open_buffers: true,
        ..Flags::default()
    };
    let request = FindRequest::new("needle", flags).buffers(vec![a]);
    let (rx, _, _) = start(&project, request.into(), &Cancel::new(), cx);
    let batches: Vec<Vec<Candidate>> = rx.collect().await;
    assert_eq!(paths(&batches), ["a.txt"]);
}

#[gpui::test]
async fn an_invalid_regex_sends_nothing_and_reports_the_reason(cx: &mut TestAppContext) {
    let project = project(json!({ "a.txt": "needle(" }), cx).await;
    let request = EngineRequest {
        text: "needle(".to_string(),
        regex: true,
        ..EngineRequest::default()
    };
    let (rx, collector, statuses) = start(&project, request, &Cancel::new(), cx);
    let batches: Vec<Vec<Candidate>> = rx.collect().await;
    cx.run_until_parked();
    assert!(batches.is_empty());
    let statuses = statuses.borrow();
    assert_eq!(statuses.len(), 1);
    let label = statuses[0].label();
    assert!(
        matches!(statuses[0], QuickStatus::Invalid(_)),
        "{:?}",
        statuses[0]
    );
    let reason = label
        .strip_prefix("Invalid regexp: ")
        .expect("the status names the invalid regexp");
    assert!(!reason.trim().is_empty(), "the reason is given: {label}");
    assert!(collector.take_handoff().is_none());
}

#[gpui::test]
async fn a_hand_off_mid_stream_loses_and_repeats_nothing(cx: &mut TestAppContext) {
    let project = project(json!({ "a.txt": "a needle\n" }), cx).await;
    let a = open(&project, path!("/root/a.txt"), cx).await;
    let mut search = fake_search(cx);

    // More results than the rows can hold: the row loop waits for room with one result
    // recorded but not shown, and the rest are still in the search's channel.
    let sent = BATCHES_IN_FLIGHT * 2;
    for _ in 0..sent {
        search.results.send(found(&a, cx)).await.unwrap();
    }
    cx.run_until_parked();
    let recorded = search.collector.match_count();
    assert!(recorded > 0 && recorded < sent, "recorded {recorded}");

    let handoff = search.collector.take_handoff().expect("a hand-off");
    assert_eq!(count(&handoff.matches), recorded);
    let rest = handoff.rest.expect("the search still runs");

    // Closing the session stops nothing that was handed over.
    search.cancel.cancel();
    drop(search.collector);
    cx.run_until_parked();
    assert!(!search.dropped.get(), "the handed search still runs");
    let mut rows = 0;
    while let Some(batch) = search.rows.next().await {
        rows += batch.len();
    }
    assert!(rows < recorded, "the row loop stopped: {rows} rows");

    // The rest of the search continues in `rest`, with every result not recorded.
    search.results.send(found(&a, cx)).await.unwrap();
    let mut left = 0;
    while let Ok(result) = rest.rx.try_recv() {
        assert!(matches!(result, SearchResult::Buffer { .. }));
        left += 1;
    }
    assert_eq!(recorded + left, sent + 1, "nothing lost or repeated");
    assert!(search.statuses.borrow().is_empty());
    drop(rest);
    cx.run_until_parked();
    assert!(search.dropped.get(), "the search dies with its new owner");
}

#[gpui::test]
async fn a_second_hand_off_is_none(cx: &mut TestAppContext) {
    let project = project(json!({ "a.txt": "needle\n", "b.txt": "needle\n" }), cx).await;
    let (rx, collector, _) = start(&project, find("needle"), &Cancel::new(), cx);
    let batches: Vec<Vec<Candidate>> = rx.collect().await;
    assert_eq!(batches.len(), 2);

    let handoff = collector.take_handoff().expect("a hand-off");
    assert_eq!(count(&handoff.matches), 2);
    assert!(handoff.rest.is_none());
    assert_eq!(handoff.query.as_str(), "needle");
    let handed: HandedOver = handoff.into();
    assert_eq!(handed.matches.len(), 2);
    assert!(collector.take_handoff().is_none(), "a second call");

    // Empty text starts no search, so there is nothing to hand over.
    let (rx, collector, statuses) = start(&project, find(""), &Cancel::new(), cx);
    let batches: Vec<Vec<Candidate>> = rx.collect().await;
    cx.run_until_parked();
    assert!(batches.is_empty());
    assert_eq!(*statuses.borrow(), [QuickStatus::Done]);
    assert!(collector.query().is_none());
    assert!(collector.take_handoff().is_none());
}

mod perf_tests {
    use std::time::{Duration, Instant};

    use super::*;

    #[gpui::test]
    async fn the_first_batch_of_a_20000_file_project_arrives_within_100_ms(
        cx: &mut TestAppContext,
    ) {
        let mut tree = Map::new();
        for dir in 0..200 {
            let mut files = Map::new();
            for file in 0..100 {
                // One file in a hundred matches, the first one among them.
                let comment = if file == 0 { "needle" } else { "nothing" };
                files.insert(
                    format!("f{file:03}.kt"),
                    Json::String(format!("fun f{file}() {{}}\n// {comment} {dir}\n")),
                );
            }
            tree.insert(format!("d{dir:03}"), Json::Object(files));
        }
        let project = project(Json::Object(tree), cx).await;
        cx.run_until_parked();

        let mut times = Vec::new();
        for _ in 0..3 {
            let cancel = Cancel::new();
            let started = Instant::now();
            let (mut rx, _, _) = start(&project, find("needle"), &cancel, cx);
            assert!(
                rx.try_recv().is_err(),
                "search returns its receiver before anything is found"
            );
            let first = rx.next().await.expect("a first batch");
            times.push(started.elapsed());
            assert!(!first.is_empty());
            cancel.cancel();
            cx.run_until_parked();
        }
        let best = times.iter().min().copied().unwrap_or(Duration::MAX);
        eprintln!("first batch: best {best:?} of {times:?}");
        // The budget holds in an optimized build (the perf set is built with the `perf-test`
        // profile). In the dev profile the unoptimized project search and buffer opening make the
        // first batch take about a second here.
        if cfg!(not(debug_assertions)) {
            assert!(
                best < Duration::from_millis(100),
                "best of three was {best:?} ({times:?})"
            );
        }
    }
}

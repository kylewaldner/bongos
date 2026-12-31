//! Tests of the threads list: the filters, the grouping by file and the selection.

use bongos_review_model::{Thread, ThreadState};

use crate::threads_list::{
    ThreadFilter, ThreadsList, dump_threads, filter_counts, group_threads, visible_threads,
};
use bongos_review::store_fixture::thread;

fn make(id: &str, path: &str, line: u32, state: ThreadState, outdated: bool, mine: bool) -> Thread {
    let mut thread = thread(id);
    thread.id = id.into();
    thread.path = path.into();
    thread.line = (!outdated).then_some(line);
    thread.original_line = Some(line);
    thread.state = state;
    thread.outdated = outdated;
    thread.comments[0].by_viewer = mine;
    thread
}

fn fixture() -> Vec<Thread> {
    vec![
        make("a", "src/b.kt", 22, ThreadState::Open, false, false),
        make("b", "src/a.kt", 17, ThreadState::Open, false, true),
        make("c", "src/a.kt", 16, ThreadState::Open, true, false),
        make("d", "src/a.kt", 5, ThreadState::Resolved, false, false),
        make("e", "src/b.kt", 3, ThreadState::Resolved, true, true),
    ]
}

fn ids(threads: &[Thread], filter: ThreadFilter) -> Vec<String> {
    visible_threads(threads, filter)
        .into_iter()
        .map(|thread| thread.id.clone())
        .collect()
}

#[test]
fn each_filter_narrows_the_list() {
    let threads = fixture();

    assert_eq!(ids(&threads, ThreadFilter::Open), ["b", "a"]);
    assert_eq!(ids(&threads, ThreadFilter::Resolved), ["d", "e"]);
    assert_eq!(ids(&threads, ThreadFilter::Outdated), ["c", "e"]);
    assert_eq!(ids(&threads, ThreadFilter::Mine), ["b", "e"]);
    assert_eq!(filter_counts(&threads), [2, 2, 2, 2]);
}

#[test]
fn threads_are_grouped_by_file_in_line_order() {
    let threads = fixture();

    let groups = group_threads(&threads, ThreadFilter::Resolved);
    let shape: Vec<(&str, Vec<&str>)> = groups
        .iter()
        .map(|group| {
            (
                group.path,
                group.threads.iter().map(|t| t.id.as_str()).collect(),
            )
        })
        .collect();
    assert_eq!(
        shape,
        vec![("src/a.kt", vec!["d"]), ("src/b.kt", vec!["e"])]
    );

    let outdated = group_threads(&threads, ThreadFilter::Outdated);
    assert_eq!(outdated[0].threads[0].id, "c");
    assert!(group_threads(&[], ThreadFilter::Open).is_empty());
}

#[test]
fn the_dump_lists_the_filter_counts_and_the_visible_threads() {
    let dump = dump_threads(&fixture(), ThreadFilter::Open);

    assert_eq!(
        dump,
        "threads filter: open\n\
         threads counts: open 2, resolved 2, outdated 2, mine 2\n\
         threads file: src/a.kt\n\
         thread: src/a.kt:17 open b\n\
         threads file: src/b.kt\n\
         thread: src/b.kt:22 open a\n"
    );
}

#[test]
fn the_selection_stays_inside_the_list_and_resets_with_the_filter() {
    let mut list = ThreadsList::default();
    list.select_next(2);
    list.select_next(2);
    assert_eq!(list.selected, 1);
    list.select_previous();
    list.select_previous();
    assert_eq!(list.selected, 0);
    list.select_next(2);
    list.set_filter(ThreadFilter::Mine);
    assert_eq!((list.filter, list.selected), (ThreadFilter::Mine, 0));
    list.select_next(0);
    assert_eq!(list.selected, 0);
}

#[test]
fn a_shorter_list_clamps_the_selected_row() {
    let mut list = ThreadsList {
        selected: 4,
        ..ThreadsList::default()
    };

    list.clamp(3);
    assert_eq!(list.selected, 2);

    // A list that did not shrink below the row keeps it.
    list.clamp(10);
    assert_eq!(list.selected, 2);

    // An empty list leaves the first row selected.
    list.clamp(0);
    assert_eq!(list.selected, 0);
}

//! The watch of a shown task's tree: one refresh per burst of edits after the debounce, git's
//! noise ignored, and the watch held while any tab shows the task.

use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use fs::FakeFs;
use gpui::{Task, TestAppContext};
use serde_json::json;

use crate::tree_watch::{TreeWatches, relevant, watch_tree};

const DEBOUNCE: Duration = Duration::from_millis(500);

#[gpui::test]
async fn a_burst_of_edits_is_one_refresh_once_the_tree_is_quiet(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/tree",
        json!({
            ".git": { "HEAD": "ref: refs/heads/main\n", "objects": {} },
            "src": { "lib.rs": "pub fn one() {}\n" },
        }),
    )
    .await;
    let refreshes = Rc::new(Cell::new(0));
    let watch = cx.update(|cx| {
        let refreshes = refreshes.clone();
        watch_tree(
            fs.clone(),
            "/tree".into(),
            DEBOUNCE,
            move |_| refreshes.set(refreshes.get() + 1),
            cx,
        )
    });
    cx.run_until_parked();

    // Two edits closer together than the debounce: nothing until the tree is quiet, then one.
    fs.insert_file("/tree/src/lib.rs", b"pub fn two() {}\n".to_vec())
        .await;
    cx.run_until_parked();
    cx.executor().advance_clock(DEBOUNCE / 2);
    fs.insert_file("/tree/src/lib.rs", b"pub fn three() {}\n".to_vec())
        .await;
    cx.run_until_parked();
    cx.executor().advance_clock(DEBOUNCE * 3 / 4);
    cx.run_until_parked();
    assert_eq!(refreshes.get(), 0, "the second edit restarted the wait");
    cx.executor().advance_clock(DEBOUNCE);
    cx.run_until_parked();
    assert_eq!(refreshes.get(), 1);

    // Git's objects are no change of the tree; its HEAD is.
    fs.insert_file("/tree/.git/objects/ab", Vec::new()).await;
    cx.run_until_parked();
    cx.executor().advance_clock(DEBOUNCE * 2);
    cx.run_until_parked();
    assert_eq!(refreshes.get(), 1);
    fs.insert_file("/tree/.git/HEAD", b"ref: refs/heads/other\n".to_vec())
        .await;
    cx.run_until_parked();
    cx.executor().advance_clock(DEBOUNCE * 2);
    cx.run_until_parked();
    assert_eq!(refreshes.get(), 2);

    // A dropped watch refreshes nothing more.
    drop(watch);
    fs.insert_file("/tree/src/lib.rs", b"pub fn four() {}\n".to_vec())
        .await;
    cx.run_until_parked();
    cx.executor().advance_clock(DEBOUNCE * 2);
    cx.run_until_parked();
    assert_eq!(refreshes.get(), 2);
}

#[test]
fn only_the_tree_and_gits_head_index_and_refs_are_relevant() {
    let tree = Path::new("/tree");
    for (path, expected) in [
        ("/tree/src/lib.rs", true),
        ("/tree/.git/HEAD", true),
        ("/tree/.git/index", true),
        ("/tree/.git/refs/heads/main", true),
        ("/tree/.git/objects/ab/cd", false),
        ("/tree/.git/index.lock", false),
        ("/elsewhere/lib.rs", false),
    ] {
        assert_eq!(relevant(tree, Path::new(path)), expected, "{path}");
    }
}

#[gpui::test]
fn the_watch_of_a_task_lasts_while_any_tab_holds_it(_cx: &mut TestAppContext) {
    let watches = TreeWatches::default();
    let started = Cell::new(0);
    let start = || {
        started.set(started.get() + 1);
        Task::ready(())
    };
    let first = watches.hold("l1", start);
    let second = watches.hold("l1", start);
    assert_eq!(started.get(), 1, "one watch per task");
    assert!(watches.is_watched("l1"));
    drop(first);
    assert!(watches.is_watched("l1"));
    drop(second);
    assert!(!watches.is_watched("l1"));

    let _again = watches.hold("l1", start);
    assert_eq!(started.get(), 2, "a task shown again is watched again");
}

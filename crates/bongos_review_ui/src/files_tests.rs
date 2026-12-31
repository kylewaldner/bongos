//! Tests of the files column: its rows, counts, viewed marks, filter and tree, with a fake clock,
//! a store that never runs git and no window.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use bongos_review_model::{FakeClock, FileStatus, NotesDoc, PrFile, Thread, parse_pr_ref};
use gpui::{AppContext as _, BorrowAppContext as _, Entity, TestAppContext};
use settings::{ReviewFileList, ReviewLayout, SettingsStore};

use crate::files::{FileChosen, FileList, FileListEvent, Row, build_rows, matches_filter};
use crate::view::ReviewView;
use bongos_review::objects::ObjectStore;
use bongos_review::state::{ViewState, ViewStateStore};
use bongos_review::store::{PrData, PrSession, ReviewStore};
use bongos_review::store_fixture::{TASK, pull_request, thread};

const NOTES: &str = "# Review notes: acme/widgets#2

## Rounds half-up
id: n1 · by: kyle · state: draft
file: src/billing/rounding.rs:3, new, aaaa111
Use half-even.

## Second
id: n2 · by: kyle · state: draft
file: src/billing/rounding.rs:9, new, aaaa111
Again.

## Whole pull request
id: n3 · by: kyle · state: draft
file: pr
Not on a file.
";

fn file(path: &str, old: &str, new: &str) -> PrFile {
    PrFile {
        path: path.to_string(),
        old_path: None,
        status: FileStatus::Modified,
        added: 3,
        removed: 1,
        old_oid: old.to_string(),
        new_oid: new.to_string(),
        binary: false,
    }
}

fn four_files() -> Vec<PrFile> {
    vec![
        file("src/billing/rounding.rs", "1111", "2222"),
        file("src/billing/totals.rs", "3333", "4444"),
        file("src/main.rs", "5555", "6666"),
        file("README.md", "7777", "8888"),
    ]
}

fn thread_on(path: &str, id: &str) -> Thread {
    let mut thread = thread(id);
    thread.path = path.to_string();
    thread.id = id.to_string();
    thread
}

fn data(files: Vec<PrFile>, threads: Vec<Thread>) -> PrData {
    PrData {
        pr: pull_request("a1b2c3d4e5f60718293a4b5c6d7e8f9012345678", "main"),
        threads,
        stack: Vec::new(),
        files,
        fetched_at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    }
}

fn paths(rows: &[Row]) -> Vec<String> {
    rows.iter()
        .map(|row| match row {
            Row::Dir(dir) => format!("{}/", dir.path),
            Row::File(file) => file.file.path.clone(),
        })
        .collect()
}

struct Setup {
    _dir: tempfile::TempDir,
    objects: ObjectStore,
    state_store: ViewStateStore,
    session: Entity<PrSession>,
    list: Entity<FileList>,
}

impl Setup {
    fn new(files: Vec<PrFile>, threads: Vec<Thread>, cx: &mut TestAppContext) -> Self {
        cx.update(|cx| {
            if !cx.has_global::<SettingsStore>() {
                let store = SettingsStore::new(cx, &settings::default_settings());
                cx.set_global(store);
            }
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content.review.get_or_insert_default().enabled = Some(true);
                });
            });
        });
        let dir = tempfile::tempdir().unwrap();
        let objects = ObjectStore::new("git", dir.path().join("mirror"));
        let clock = Arc::new(FakeClock::at_unix_seconds(1_700_000_000));
        let store = cx.new({
            let objects = objects.clone();
            let cache = dir.path().join("cache");
            move |_| ReviewStore::new(objects, cache, clock)
        });
        let key = parse_pr_ref("acme/widgets#2").unwrap();
        let session = store.update(cx, |store, cx| store.session(TASK, key, None, cx).unwrap());
        session.update(cx, |session, cx| session.set_data(data(files, threads), cx));
        let state_store = ViewStateStore::new(dir.path().join("state"));
        let list = Self::open(&session, &state_store, cx);
        Self {
            _dir: dir,
            objects,
            state_store,
            session,
            list,
        }
    }

    fn open(
        session: &Entity<PrSession>,
        state_store: &ViewStateStore,
        cx: &mut TestAppContext,
    ) -> Entity<FileList> {
        cx.new(|cx| FileList::new(session.clone(), state_store.clone(), cx))
    }

    fn saved(&self, cx: &mut TestAppContext) -> ViewState {
        let settings = cx.update(|cx| {
            use settings::Settings as _;
            bongos_review::ReviewSettings::get_global(cx).clone()
        });
        self.state_store.load(TASK, &settings)
    }
}

fn big_files(count: usize) -> Vec<PrFile> {
    (0..count)
        .map(|n| {
            file(
                &format!("src/module{}/file{n}.rs", n % 12),
                &format!("{n:040x}"),
                &format!("{:040x}", n + 10_000),
            )
        })
        .collect()
}

#[gpui::test]
async fn three_hundred_files_list_before_any_blob_is_read(cx: &mut TestAppContext) {
    let setup = Setup::new(big_files(300), Vec::new(), cx);

    setup.list.read_with(cx, |list, cx| {
        assert_eq!(list.file_rows().count(), 300);
        assert_eq!(list.file_count(cx), 300);
    });
    assert_eq!(setup.objects.blob_read_count(), 0);
    assert_eq!(setup.objects.clone_count(), 0);
}

#[gpui::test]
async fn counts_match_the_threads_and_the_notes(cx: &mut TestAppContext) {
    let threads = vec![
        thread_on("src/billing/rounding.rs", "T1"),
        thread_on("src/billing/rounding.rs", "T2"),
        thread_on("src/main.rs", "T3"),
    ];
    let setup = Setup::new(four_files(), threads, cx);
    setup
        .list
        .update(cx, |list, cx| list.set_notes_text(NOTES, cx));

    setup.list.read_with(cx, |list, _| {
        let counts: Vec<(String, usize, usize)> = list
            .file_rows()
            .map(|row| (row.file.path.clone(), row.threads, row.notes))
            .collect();
        assert_eq!(
            counts,
            vec![
                ("README.md".to_string(), 0, 0),
                ("src/billing/rounding.rs".to_string(), 2, 2),
                ("src/billing/totals.rs".to_string(), 0, 0),
                ("src/main.rs".to_string(), 1, 0),
            ]
        );
    });
}

#[gpui::test]
async fn viewed_persists_and_resets_when_the_blob_pair_changes(cx: &mut TestAppContext) {
    let setup = Setup::new(four_files(), Vec::new(), cx);
    setup.list.update(cx, |list, cx| {
        list.toggle_viewed("src/main.rs", cx);
        list.set_viewed("README.md", true, cx);
        list.set_viewed("README.md", false, cx);
        list.set_viewed("nonexistent.rs", true, cx);
    });
    setup.list.read_with(cx, |list, cx| {
        assert!(list.is_viewed("src/main.rs", cx));
        assert!(!list.is_viewed("README.md", cx));
        assert_eq!(list.viewed_count(cx), 1);
    });

    // A tab opened again on the same task still has the mark.
    let reopened = Setup::open(&setup.session, &setup.state_store, cx);
    reopened.read_with(cx, |list, cx| assert!(list.is_viewed("src/main.rs", cx)));
    assert_eq!(
        setup
            .saved(cx)
            .viewed
            .get("src/main.rs")
            .map(String::as_str),
        Some("5555..6666")
    );

    // The file's new blob changes: the mark resets, and the reset is saved.
    let mut changed = four_files();
    changed[2].new_oid = "9999".to_string();
    setup.session.update(cx, |session, cx| {
        session.set_data(data(changed, Vec::new()), cx)
    });
    setup.list.read_with(cx, |list, cx| {
        assert!(!list.is_viewed("src/main.rs", cx));
        assert_eq!(list.viewed_count(cx), 0);
    });
    assert!(setup.saved(cx).viewed.is_empty());
}

#[gpui::test]
async fn toggles_keep_the_other_fields_of_the_saved_state(cx: &mut TestAppContext) {
    let setup = Setup::new(four_files(), Vec::new(), cx);
    // Another writer (the tab's layout toggle) changes the file between two of this column's.
    let mut other = setup.saved(cx);
    other.layout = ReviewLayout::Bottom;
    setup.state_store.save(TASK, &other).unwrap();

    setup
        .list
        .update(cx, |list, cx| list.toggle_viewed("src/main.rs", cx));
    setup.list.update(cx, |list, cx| list.toggle_tree(cx));

    let saved = setup.saved(cx);
    assert_eq!(saved.layout, ReviewLayout::Bottom);
    assert_eq!(saved.file_list, ReviewFileList::Tree);
    assert!(saved.viewed.contains_key("src/main.rs"));
}

#[gpui::test]
async fn the_filter_narrows_the_list_and_the_tree(cx: &mut TestAppContext) {
    let setup = Setup::new(four_files(), Vec::new(), cx);

    setup
        .list
        .update(cx, |list, cx| list.set_filter("BILLING", cx));
    setup.list.read_with(cx, |list, _| {
        assert_eq!(
            paths(list.rows()),
            vec!["src/billing/rounding.rs", "src/billing/totals.rs"]
        );
    });

    setup.list.update(cx, |list, cx| {
        list.set_filter("billing tot", cx);
        list.toggle_tree(cx);
    });
    setup.list.read_with(cx, |list, _| {
        assert_eq!(
            paths(list.rows()),
            vec!["src/", "src/billing/", "src/billing/totals.rs"]
        );
    });

    setup.list.update(cx, |list, cx| list.set_filter("", cx));
    setup
        .list
        .read_with(cx, |list, _| assert_eq!(list.file_rows().count(), 4));
    assert!(matches_filter("a/B.rs", "b.RS a"));
    assert!(!matches_filter("a/B.rs", "c"));
}

#[test]
fn the_tree_groups_by_directory_with_sorted_files() {
    let files = four_files();
    let rows = build_rows(
        &files,
        &[],
        &NotesDoc::parse(""),
        &ViewState::default(),
        ReviewFileList::Tree,
        "",
        &BTreeSet::new(),
    );

    assert_eq!(
        paths(&rows),
        vec![
            "src/",
            "src/billing/",
            "src/billing/rounding.rs",
            "src/billing/totals.rs",
            "src/main.rs",
            "README.md",
        ]
    );
    let depths: Vec<usize> = rows.iter().map(Row::depth).collect();
    assert_eq!(depths, vec![0, 1, 2, 2, 1, 0]);
    let Row::Dir(billing) = &rows[1] else {
        panic!("a folder row");
    };
    assert_eq!((billing.name.as_str(), billing.files), ("billing", 2));

    let collapsed = BTreeSet::from(["src/billing".to_string()]);
    let rows = build_rows(
        &files,
        &[],
        &NotesDoc::parse(""),
        &ViewState::default(),
        ReviewFileList::Tree,
        "",
        &collapsed,
    );
    assert_eq!(
        paths(&rows),
        vec!["src/", "src/billing/", "src/main.rs", "README.md"]
    );
}

#[gpui::test]
async fn the_mode_toggles_and_folders_collapse(cx: &mut TestAppContext) {
    let setup = Setup::new(four_files(), Vec::new(), cx);
    setup.list.read_with(cx, |list, _| {
        assert_eq!(list.mode(), ReviewFileList::List);
        assert_eq!(list.rows().len(), 4);
    });

    setup.list.update(cx, |list, cx| list.toggle_tree(cx));
    setup.list.read_with(cx, |list, _| {
        assert_eq!(list.mode(), ReviewFileList::Tree);
        assert_eq!(list.rows().len(), 6);
    });
    assert_eq!(setup.saved(cx).file_list, ReviewFileList::Tree);

    setup.list.update(cx, |list, cx| list.toggle_dir("src", cx));
    setup.list.read_with(cx, |list, _| {
        assert_eq!(paths(list.rows()), vec!["src/", "README.md"]);
    });
}

#[gpui::test]
async fn confirm_chooses_the_selected_file_and_moves_with_the_arrows(cx: &mut TestAppContext) {
    let setup = Setup::new(four_files(), Vec::new(), cx);
    let chosen: Arc<Mutex<Vec<FileChosen>>> = Arc::default();
    let _subscription = cx.update(|cx| {
        let chosen = chosen.clone();
        cx.subscribe(&setup.list, move |_, event: &FileListEvent, _| {
            if let FileListEvent::FileChosen(file) = event {
                chosen.lock().unwrap().push(file.clone());
            }
        })
    });

    setup.list.update(cx, |list, cx| {
        list.confirm(cx);
        list.select_next(cx);
        list.select_next(cx);
        list.select_next(cx);
        list.select_previous(cx);
        list.confirm(cx);
    });

    let chosen = chosen.lock().unwrap().clone();
    assert_eq!(chosen.len(), 1);
    assert_eq!(chosen[0].file.path, "src/billing/rounding.rs");
    assert_eq!(chosen[0].blob_pair, "1111..2222");
    assert_eq!(
        setup.saved(cx).open_file.map(|open| open.path),
        Some("src/billing/rounding.rs".to_string())
    );
    setup.list.read_with(cx, |list, _| {
        assert_eq!(list.selected(), Some("f:src/billing/rounding.rs"));
    });
}

#[gpui::test]
async fn the_tab_hosts_the_column_and_toggles_its_tree(cx: &mut TestAppContext) {
    let setup = Setup::new(four_files(), Vec::new(), cx);
    let view = cx.new(|cx| {
        ReviewView::new(
            setup.session.clone(),
            setup.state_store.clone(),
            Arc::new(FakeClock::at_unix_seconds(1_700_000_000)),
            cx,
        )
    });

    view.update(cx, |view, cx| view.toggle_file_tree(cx));
    view.update(cx, |view, cx| view.toggle_layout(cx));

    let saved = setup.saved(cx);
    assert_eq!(saved.file_list, ReviewFileList::Tree);
    assert_eq!(saved.layout, ReviewLayout::Bottom);
    view.read_with(cx, |view, cx| {
        assert_eq!(view.file_list().read(cx).mode(), ReviewFileList::Tree);
    });
}

#[gpui::test]
async fn the_tab_counts_the_notes_of_the_notes_file_on_disk(cx: &mut TestAppContext) {
    let setup = Setup::new(four_files(), Vec::new(), cx);
    let notes_dir = tempfile::tempdir().unwrap();
    let notes_file = notes_dir.path().join("notes.md");
    std::fs::write(&notes_file, NOTES).unwrap();

    let open = |path: std::path::PathBuf, cx: &mut TestAppContext| {
        cx.new(|cx| {
            ReviewView::with_notes_file(
                setup.session.clone(),
                setup.state_store.clone(),
                Arc::new(FakeClock::at_unix_seconds(1_700_000_000)),
                Some(path),
                cx,
            )
        })
    };
    let view = open(notes_file, cx);
    view.read_with(cx, |view, cx| {
        let counts: Vec<usize> = view
            .file_list()
            .read(cx)
            .file_rows()
            .map(|row| row.notes)
            .collect();
        assert_eq!(counts, vec![0, 2, 0, 0]);
    });

    let missing = open(notes_dir.path().join("absent.md"), cx);
    missing.read_with(cx, |view, cx| {
        assert!(
            view.file_list()
                .read(cx)
                .file_rows()
                .all(|row| row.notes == 0)
        );
    });
}

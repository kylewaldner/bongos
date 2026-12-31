//! Tests of moving through the diff by hunk and file, marking a file viewed from the diff and
//! opening the file at the cursor in an editor, in a test window with fake blobs.

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::Result;
use bongos_review_model::{FakeClock, PrFile, Side, parse_pr_ref};
use editor::{Editor, SelectionEffects};
use futures::FutureExt as _;
use futures::future::LocalBoxFuture;
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, TestAppContext, VisualTestContext, WindowHandle,
};
use language::Point;
use multi_buffer::{MultiBufferRow, ToPoint as _};
use project::{FakeFs, Project};
use settings::{Settings as _, SettingsStore};
use theme::LoadThemes;
use workspace::{MultiWorkspace, Workspace};

use crate::actions::LastToast;
use crate::diff::BlobPair;
use crate::diff_tests::modified;
use crate::nav::{
    FIRST_FILE, LAST_HUNK, file_target, first_hunk_after, last_hunk_before, step_index,
};
use crate::open_editor::{CodeSource, Opening, blob_title, decide};
use crate::register;
use crate::surface::{HunkSummary, RevealTarget};
use crate::surface_tests::{install_source, pair};
use crate::view::ReviewView;
use bongos_review::objects::ObjectStore;
use bongos_review::state::ViewStateStore;
use bongos_review::store::{PrData, PrSession, ReviewStore};
use bongos_review::store_fixture::{TASK, pull_request};

const HEAD: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
const BASE: &str = "b2c3d4e5f60718293a4b5c6d7e8f901234567812";

fn hunk(start: u32, end: u32) -> HunkSummary {
    HunkSummary {
        index: 0,
        old_range: start..end,
        new_range: start..end,
    }
}

#[test]
fn hunk_positions_step_from_a_line_inside_between_and_outside_hunks() {
    let hunks = [hunk(5, 7), hunk(20, 21), hunk(40, 40)];
    // On the first line of a hunk, next is the hunk after it.
    assert_eq!(first_hunk_after(&hunks, 5), Some(1));
    assert_eq!(first_hunk_after(&hunks, 1), Some(0));
    assert_eq!(first_hunk_after(&hunks, 6), Some(1));
    assert_eq!(first_hunk_after(&hunks, 40), None);
    // Inside a hunk, previous is the hunk before it.
    assert_eq!(last_hunk_before(&hunks, 6), None);
    assert_eq!(last_hunk_before(&hunks, 7), Some(0));
    assert_eq!(last_hunk_before(&hunks, 20), Some(0));
    assert_eq!(last_hunk_before(&hunks, 30), Some(1));
    assert_eq!(last_hunk_before(&hunks, u32::MAX), Some(2));
    assert_eq!(first_hunk_after(&[], 1), None);
}

#[test]
fn indexes_and_files_clamp_at_the_ends() {
    assert_eq!(step_index(3, 1, true), Some(2));
    assert_eq!(step_index(3, 2, true), None);
    assert_eq!(step_index(3, 1, false), Some(0));
    assert_eq!(step_index(3, 0, false), None);
    assert_eq!(file_target(0, 1, 3, true), (1, false));
    assert_eq!(file_target(1, 5, 3, true), (2, true));
    assert_eq!(file_target(2, 1, 3, true), (2, true));
    assert_eq!(file_target(0, 1, 3, false), (0, true));
    assert_eq!(file_target(2, 1, 3, false), (1, false));
    assert_eq!(file_target(1, 3, 3, false), (0, true));
}

/// 30 lines of which the lines in `changed` differ on the head side.
fn lines(changed: &[u32]) -> BlobPair {
    let base: Vec<String> = (1..=30).map(|line| format!("line {line}")).collect();
    let head: Vec<String> = (1..=30)
        .map(|line| {
            if changed.contains(&line) {
                format!("changed {line}")
            } else {
                format!("line {line}")
            }
        })
        .collect();
    pair(&(base.join("\n") + "\n"), &(head.join("\n") + "\n"))
}

struct Rig {
    view: Entity<ReviewView>,
    workspace: Entity<Workspace>,
    _dir: tempfile::TempDir,
}

fn init_test(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(LoadThemes::JustBase, cx);
        language::language_settings::AllLanguageSettings::register(cx);
        editor::init(cx);
        project::project_settings::ProjectSettings::register(cx);
        project::WorktreeSettings::register(cx);
        workspace::WorkspaceSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let review = content.review.get_or_insert_default();
                review.enabled = Some(true);
                // Only the first file loads on its own: the moves load the others.
                review.eager_load_files = Some(1);
            });
        });
    });
}

fn data(files: Vec<PrFile>) -> PrData {
    PrData {
        pr: pull_request(HEAD, "main"),
        threads: Vec::new(),
        stack: Vec::new(),
        files,
        fetched_at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    }
}

/// A Review tab over `a.rs`, `b.rs` and `c.rs`, showing every file, the cursor on `a.rs` line 1.
async fn rig(cx: &mut TestAppContext) -> (Rig, &mut VisualTestContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.background_executor.clone());
    fs.insert_tree(
        "/root",
        serde_json::json!({ "a.rs": "", "b.rs": "", "c.rs": "" }),
    )
    .await;
    fs.insert_tree("/wt", serde_json::json!({ "a.rs": "worktree text\n" }))
        .await;
    let project = Project::test(fs, ["/root".as_ref()], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        { cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx)) };
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    workspace.update(cx, |workspace, _| register(workspace));

    let dir = tempfile::tempdir().unwrap();
    let objects = ObjectStore::new("git", dir.path().join("mirror"));
    let clock = Arc::new(FakeClock::at_unix_seconds(1_700_000_000));
    let store = cx.new(|_| ReviewStore::new(objects, dir.path().join("cache"), clock.clone()));
    let key = parse_pr_ref("acme/widgets#2").unwrap();
    let session: Entity<PrSession> =
        store.update(cx, |store, cx| store.session(TASK, key, None, cx).unwrap());
    let files = ["a.rs", "b.rs", "c.rs"].map(modified).to_vec();
    session.update(cx, |session, cx| session.set_data_for_test(data(files), cx));
    let view = cx.new(|cx| {
        ReviewView::with_notes_file(
            session,
            ViewStateStore::new(dir.path().join("state")),
            clock,
            None,
            cx,
        )
    });
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx)
    });
    cx.run_until_parked();
    let diff = view.read_with(cx, |view, _| view.diff().cloned().expect("the diff"));
    install_source(
        &diff,
        vec![
            ("a.rs", lines(&[5, 20])),
            ("b.rs", lines(&[5, 20])),
            ("c.rs", lines(&[8])),
        ],
        &[],
        cx,
    );
    view.update_in(cx, |view, window, cx| view.toggle_all_files(window, cx));
    cx.run_until_parked();
    let rig = Rig {
        view,
        workspace,
        _dir: dir,
    };
    reveal(&rig, "a.rs", None, cx);
    (rig, cx)
}

fn reveal(rig: &Rig, file: &str, hunk: Option<usize>, cx: &mut VisualTestContext) {
    let target = RevealTarget {
        file: file.to_string(),
        line: None,
        side: Side::Right,
        hunk,
    };
    rig.view.update_in(cx, |view, window, cx| {
        view.reveal(target, window, cx).unwrap()
    });
    cx.run_until_parked();
}

/// The file and 0-based row of the cursor in the buffer.
fn cursor(rig: &Rig, cx: &mut VisualTestContext) -> (String, u32) {
    rig.view.read_with(cx, |view, cx| {
        let (path, point) = view.diff().unwrap().read(cx).cursor(cx).unwrap();
        (path, point.row)
    })
}

fn row_of_hunk(rig: &Rig, file: &str, index: usize, cx: &mut VisualTestContext) -> u32 {
    rig.view.read_with(cx, |view, cx| {
        view.hunks(file, cx)[index].new_range.start - 1
    })
}

fn last_toast(cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_, cx| cx.try_global::<LastToast>().map(|toast| toast.0.clone()))
}

fn step_hunk(rig: &Rig, delta: isize, cx: &mut VisualTestContext) {
    rig.view
        .update_in(cx, |view, window, cx| view.step_hunk(delta, window, cx));
    cx.run_until_parked();
}

#[gpui::test]
async fn next_hunk_on_the_last_hunk_of_a_file_lands_on_the_first_of_the_next_file(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(cx).await;
    // `b.rs` is not loaded yet.
    rig.view.read_with(cx, |view, cx| {
        assert!(view.hunks("b.rs", cx).is_empty());
    });
    reveal(&rig, "a.rs", Some(1), cx);
    assert_eq!(cursor(&rig, cx), ("a.rs".to_string(), 19));

    step_hunk(&rig, 1, cx);

    let first = row_of_hunk(&rig, "b.rs", 0, cx);
    assert_eq!(cursor(&rig, cx), ("b.rs".to_string(), first));
    assert_eq!(first, 4);
    assert_eq!(last_toast(cx), None);
    // And one step back returns to the last hunk of `a.rs`.
    step_hunk(&rig, -1, cx);
    assert_eq!(cursor(&rig, cx), ("a.rs".to_string(), 19));
}

#[gpui::test]
async fn a_count_moves_that_many_hunks_and_stops_with_a_message_at_the_end(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(cx).await;

    // C-u 3 n from the top of `a.rs`: a0, a1, b0.
    step_hunk(&rig, 3, cx);
    assert_eq!(cursor(&rig, cx), ("b.rs".to_string(), 4));

    // Five more would pass the end: b1, c0, then the last hunk is the end.
    step_hunk(&rig, 5, cx);
    let last = row_of_hunk(&rig, "c.rs", 0, cx);
    assert_eq!(cursor(&rig, cx), ("c.rs".to_string(), last));
    assert_eq!(last_toast(cx).as_deref(), Some(LAST_HUNK));
}

#[gpui::test]
async fn previous_file_on_the_first_file_stays_and_says_so(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx).await;
    reveal(&rig, "a.rs", Some(1), cx);
    assert_eq!(last_toast(cx), None);

    rig.view
        .update_in(cx, |view, window, cx| view.step_file(-1, window, cx));
    cx.run_until_parked();

    assert_eq!(cursor(&rig, cx), ("a.rs".to_string(), 19));
    assert_eq!(last_toast(cx).as_deref(), Some(FIRST_FILE));

    // Next file goes to the first hunk of `b.rs`; a count of 9 stops at the last file.
    rig.view
        .update_in(cx, |view, window, cx| view.step_file(1, window, cx));
    cx.run_until_parked();
    assert_eq!(cursor(&rig, cx), ("b.rs".to_string(), 4));
    rig.view
        .update_in(cx, |view, window, cx| view.step_file(9, window, cx));
    cx.run_until_parked();
    assert_eq!(cursor(&rig, cx), ("c.rs".to_string(), 7));
}

#[gpui::test]
async fn toggling_viewed_in_the_diff_marks_the_file_in_the_list(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx).await;
    reveal(&rig, "b.rs", None, cx);
    let viewed = |cx: &mut VisualTestContext| {
        rig.view.read_with(cx, |view, cx| {
            let list = view.file_list().read(cx);
            (list.is_viewed("a.rs", cx), list.is_viewed("b.rs", cx))
        })
    };
    assert_eq!(viewed(cx), (false, false));

    rig.view
        .update(cx, |view, cx| view.toggle_viewed_at_point(cx));
    assert_eq!(viewed(cx), (false, true));
    assert_eq!(
        rig.view
            .read_with(cx, |view, cx| view.file_list().read(cx).viewed_count(cx)),
        1
    );

    rig.view
        .update(cx, |view, cx| view.toggle_viewed_at_point(cx));
    assert_eq!(viewed(cx), (false, false));
}

/// Blobs by id, the worktree and its head, with a record of the blobs asked for.
struct FakeCode {
    worktree: Option<PathBuf>,
    head: Option<String>,
    blobs: HashMap<String, String>,
}

impl CodeSource for FakeCode {
    fn worktree(&self) -> Option<PathBuf> {
        self.worktree.clone()
    }

    fn worktree_head(&self, _dir: PathBuf) -> LocalBoxFuture<'static, Option<String>> {
        let head = self.head.clone();
        async move { head }.boxed_local()
    }

    fn base_commit(&self) -> LocalBoxFuture<'static, Option<String>> {
        async { Some(BASE.to_string()) }.boxed_local()
    }

    fn blob_text(&self, oid: String) -> LocalBoxFuture<'static, Result<String>> {
        let text = self.blobs.get(&oid).cloned();
        async move { text.ok_or_else(|| anyhow::anyhow!("no blob {oid}")) }.boxed_local()
    }
}

fn fake_code(head: Option<&str>) -> Rc<FakeCode> {
    let file = modified("a.rs");
    Rc::new(FakeCode {
        worktree: Some(PathBuf::from("/wt")),
        head: head.map(str::to_string),
        blobs: HashMap::from([
            (file.new_oid, "head blob\n".repeat(30)),
            (file.old_oid, "base blob\n".repeat(30)),
        ]),
    })
}

fn open_in_editor(rig: &Rig, code: Rc<FakeCode>, cx: &mut VisualTestContext) {
    rig.view.update_in(cx, |view, window, cx| {
        view.set_code_source(code);
        view.open_in_editor(window, cx)
    });
    cx.run_until_parked();
}

fn active_editor(rig: &Rig, cx: &mut VisualTestContext) -> Entity<Editor> {
    rig.workspace
        .update(cx, |workspace, cx| workspace.active_item_as::<Editor>(cx))
        .expect("an editor is the active item")
}

/// (title, read only, text, row of the cursor) of an editor.
fn describe(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> (String, bool, String, u32) {
    cx.update(|_, cx| {
        let editor = editor.read(cx);
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let row = editor
            .selections
            .newest_anchor()
            .head()
            .to_point(&snapshot)
            .row;
        (
            editor.title(cx).to_string(),
            editor.read_only(cx),
            snapshot.text(),
            row,
        )
    })
}

fn select_row(rig: &Rig, row: u32, cx: &mut VisualTestContext) {
    let diff = rig
        .view
        .read_with(cx, |view, _| view.diff().cloned().unwrap());
    let editor = diff.read_with(cx, |diff, cx| diff.editor.read(cx).rhs_editor().clone());
    editor.update_in(cx, |editor, window, cx| {
        let point = Point::new(row, 0);
        editor.change_selections(SelectionEffects::default(), window, cx, |selections| {
            selections.select_ranges([point..point])
        });
    });
    cx.run_until_parked();
}

#[gpui::test]
async fn open_in_editor_uses_the_worktree_when_its_head_is_the_pull_request_head(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(cx).await;
    reveal(&rig, "a.rs", Some(1), cx);

    open_in_editor(&rig, fake_code(Some(HEAD)), cx);

    let editor = active_editor(&rig, cx);
    let (title, read_only, text, _) = describe(&editor, cx);
    assert_eq!(title, "a.rs");
    assert!(!read_only);
    assert_eq!(text, "worktree text\n");
}

#[gpui::test]
async fn open_in_editor_opens_the_head_blob_when_the_worktree_is_elsewhere(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(cx).await;
    reveal(&rig, "a.rs", Some(1), cx);
    let line = rig
        .view
        .read_with(cx, |view, cx| view.hunks("a.rs", cx)[1].new_range.start);

    open_in_editor(&rig, fake_code(Some(BASE)), cx);

    let editor = active_editor(&rig, cx);
    let (title, read_only, text, row) = describe(&editor, cx);
    assert_eq!(title, "a.rs @ a1b2c3d");
    assert!(read_only);
    assert_eq!(text, "head blob\n".repeat(30));
    assert_eq!(row, line - 1);
}

#[gpui::test]
async fn open_in_editor_on_a_removed_line_opens_the_base_blob(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx).await;
    // The first removed row of the diff of `a.rs`: its line 5 of the base.
    let removed = rig.view.read_with(cx, |view, cx| {
        let snapshot = view
            .diff()
            .unwrap()
            .read(cx)
            .multibuffer()
            .read(cx)
            .snapshot(cx);
        snapshot
            .row_infos(MultiBufferRow(0))
            .find(|info| info.diff_status.is_some_and(|status| status.is_deleted()))
            .and_then(|info| info.multibuffer_row.map(|row| row.0))
            .expect("a removed line")
    });
    select_row(&rig, removed, cx);

    // Even with the worktree on the head, a removed line is not in it.
    open_in_editor(&rig, fake_code(Some(HEAD)), cx);

    let editor = active_editor(&rig, cx);
    let (title, read_only, text, row) = describe(&editor, cx);
    assert_eq!(title, "a.rs @ b2c3d4e");
    assert!(read_only);
    assert_eq!(text, "base blob\n".repeat(30));
    assert_eq!(row, 4);
}

#[test]
fn deciding_what_to_open_reads_the_head_of_the_worktree_only_for_the_head_side() {
    let file = modified("src/lib.rs");
    let code = FakeCode {
        worktree: None,
        head: None,
        blobs: HashMap::new(),
    };
    let opening = smol::block_on(decide(&code, &file, HEAD, Side::Right, 3));
    assert_eq!(
        opening,
        Opening::Blob {
            title: blob_title("src/lib.rs", HEAD),
            oid: file.new_oid,
            line: 3
        }
    );
    assert_eq!(blob_title("src/lib.rs", HEAD), "src/lib.rs @ a1b2c3d");
}

fn chip_hunks() -> Vec<RevealTarget> {
    [("a.rs", 20), ("c.rs", 8)]
        .map(|(file, line)| RevealTarget {
            file: file.to_string(),
            line: Some(line),
            side: Side::Right,
            hunk: None,
        })
        .to_vec()
}

#[gpui::test]
async fn the_node_chip_limits_next_and_previous_hunk_to_the_hunks_of_the_node(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(cx).await;
    let hunks = chip_hunks();
    let first = hunks[0].clone();
    rig.view.update_in(cx, |view, window, cx| {
        view.set_node_chip(
            Some(crate::NodeChip {
                title: "Rounding".to_string(),
                hunks,
            }),
            cx,
        );
        view.reveal(first, window, cx).unwrap();
    });
    cx.run_until_parked();
    rig.view.read_with(cx, |view, _| {
        assert_eq!(view.chip_label().as_deref(), Some("from diagram: Rounding"))
    });
    assert_eq!(cursor(&rig, cx), ("a.rs".to_string(), 19));

    // `b.rs` has hunks of its own, which `n` skips.
    step_hunk(&rig, 1, cx);
    assert_eq!(cursor(&rig, cx), ("c.rs".to_string(), 7));
    assert_eq!(last_toast(cx), None);

    // The end of the node's hunks is the end.
    step_hunk(&rig, 1, cx);
    assert_eq!(cursor(&rig, cx), ("c.rs".to_string(), 7));
    assert_eq!(last_toast(cx).as_deref(), Some(LAST_HUNK));

    step_hunk(&rig, -1, cx);
    assert_eq!(cursor(&rig, cx), ("a.rs".to_string(), 19));
}

#[gpui::test]
async fn escape_clears_the_node_chip_and_the_hunk_moves_are_free_again(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx).await;
    rig.view.update(cx, |view, cx| {
        view.set_node_chip(
            Some(crate::NodeChip {
                title: "Rounding".to_string(),
                hunks: chip_hunks(),
            }),
            cx,
        )
    });
    // `reveal` focuses the diff editor, whose own `Esc` binding (`editor: cancel`) is tried first
    // and lets the key through when it has nothing to cancel.
    reveal(&rig, "a.rs", Some(1), cx);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    rig.view
        .read_with(cx, |view, _| assert_eq!(view.node_chip(), None));

    step_hunk(&rig, 1, cx);
    assert_eq!(cursor(&rig, cx), ("b.rs".to_string(), 4));
}

#[gpui::test]
async fn hunk_indexes_are_the_positions_in_the_hunks_of_the_file(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx).await;
    reveal(&rig, "b.rs", Some(1), cx);
    rig.view.read_with(cx, |view, cx| {
        let hunks = view.hunks("b.rs", cx);
        assert!(!hunks.is_empty());
        for (position, hunk) in hunks.iter().enumerate() {
            assert_eq!(hunk.index, position);
        }
    });
}

#[gpui::test]
async fn the_place_at_the_cursor_names_its_file_line_and_hunk(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx).await;
    reveal(&rig, "b.rs", Some(1), cx);
    let place = rig.view.read_with(cx, |view, cx| view.place_at_cursor(cx));
    assert_eq!(
        place,
        Some(RevealTarget {
            file: "b.rs".to_string(),
            line: Some(20),
            side: Side::Right,
            hunk: Some(1),
        })
    );

    select_row(&rig, 12, cx);
    let place = rig.view.read_with(cx, |view, cx| view.place_at_cursor(cx));
    let place = place.expect("a place");
    assert!(place.line.is_some(), "{place:?}");
    assert_eq!(place.hunk, None, "a line between hunks is in none");
}

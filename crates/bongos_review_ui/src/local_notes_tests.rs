//! Tests of the local note commands: `review: delete note` (a first one strikes the note through,
//! a second one asks and removes it), `review: prune notes`, `review: next note` and `review:
//! previous note`, and what `e` offers on a stale note. The keys are pressed in a test window over
//! the fake file system.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use bongos_minibuffer::ReadKeyView;
use bongos_review_model::{
    FakeClock, FileStatus, NoteAnchor, NoteState, NoteStatus, NotesDoc, PrFile, Side,
    effective_status, parse_pr_ref,
};
use editor::{Editor, SelectionEffects, ToPoint as _};
use fs::Fs as _;
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Focusable as _, KeyBinding, TestAppContext,
    VisualTestContext, WindowHandle,
};
use language::Point;
use project::{FakeFs, Project};
use settings::{Settings as _, SettingsStore};
use theme::LoadThemes;
use workspace::{MultiWorkspace, Workspace};

use crate::actions::LastToast;
use crate::diff::{BlobPair, DiffSurface, SideText};
use crate::view::ReviewView;
use crate::{register, review};
use bongos_review::notes_file::{NotesFile, NotesFileEvent};
use bongos_review::objects::ObjectStore;
use bongos_review::state::ViewStateStore;
use bongos_review::store::{PrData, PrSession, ReviewStore};
use bongos_review::store_fixture::{TASK, pull_request};

pub(crate) const HEAD: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
pub(crate) const BASE_TEXT: &str = "fn total() {\n    sum.round(HALF_UP)\n}\n";
pub(crate) const HEAD_TEXT: &str = "fn total() {\n    sum.round(HALF_EVEN)\n}\n";
pub(crate) const NOTES_PATH: &str = "/notes/notes.md";
const TITLE: &str = "# Review notes: acme/widgets#2\n\n";

/// One note block of the text of a notes file: `id`, `file` (the text after `file: `), `state`.
fn note(id: &str, file: &str, state: &str, body: &str) -> String {
    format!("## Note {id}\nfile: {file}\nid: {id} · by: kyle · state: {state}\n\n{body}\n\n")
}

pub(crate) fn notes_text(notes: &[String]) -> String {
    format!("{TITLE}{}", notes.concat())
}

pub(crate) fn modified(path: &str) -> PrFile {
    PrFile {
        path: path.to_string(),
        old_path: None,
        status: FileStatus::Modified,
        added: 1,
        removed: 1,
        old_oid: "1".repeat(40),
        new_oid: "2".repeat(40),
        binary: false,
    }
}

pub(crate) struct Rig {
    pub(crate) fs: Arc<FakeFs>,
    pub(crate) workspace: Entity<Workspace>,
    pub(crate) diff: Entity<DiffSurface>,
    pub(crate) notes: Entity<NotesFile>,
    pub(crate) view: Entity<ReviewView>,
    pub(crate) session: Entity<PrSession>,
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
        command_palette_hooks::init(cx);
        bongos_minibuffer::init(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.review.get_or_insert_default().enabled = Some(true);
            });
        });
        let diff = "ReviewDiff && !ReviewInput";
        cx.bind_keys([
            KeyBinding::new("ctrl-c r a", review::AddNote, Some("Workspace")),
            KeyBinding::new("e", review::EditNote, Some(diff)),
            KeyBinding::new("d", review::DeleteNote, Some(diff)),
            KeyBinding::new("n", review::NextNote::default(), Some(diff)),
            KeyBinding::new("p", review::PreviousNote::default(), Some(diff)),
            KeyBinding::new("enter", editor::actions::Newline, Some("Editor")),
            KeyBinding::new("ctrl-c ctrl-c", review::SaveInput, Some("ReviewInput")),
            KeyBinding::new("ctrl-c ctrl-k", review::CancelInput, Some("ReviewInput")),
        ]);
    });
}

/// A Review tab in a window with the diff of `a.rs` shown over a notes file holding `notes`. The
/// diff has the focus. Rows: 0 `fn total() {`, 1 the removed line, 2
/// the added line, 3 `}`.
pub(crate) async fn rig<'a>(
    notes: &str,
    cx: &'a mut TestAppContext,
) -> (Rig, &'a mut VisualTestContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.background_executor.clone());
    fs.insert_tree("/root", serde_json::json!({ "a.rs": "" }))
        .await;
    fs.create_dir(Path::new("/notes")).await.unwrap();
    fs.insert_file(NOTES_PATH, notes.as_bytes().to_vec()).await;
    let project = Project::test(fs.clone(), ["/root".as_ref()], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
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
    session.update(cx, |session, cx| {
        session.set_data_for_test(
            PrData {
                pr: pull_request(HEAD, "main"),
                threads: Vec::new(),
                stack: Vec::new(),
                files: vec![modified("a.rs")],
                fetched_at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
            },
            cx,
        )
    });
    let view = cx.new(|cx| {
        ReviewView::with_notes_file(
            session.clone(),
            ViewStateStore::new(dir.path().join("state")),
            clock,
            Some(NOTES_PATH.into()),
            cx,
        )
    });
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx)
    });
    cx.run_until_parked();
    let diff = view.read_with(cx, |view, _| view.diff().cloned().expect("the diff"));
    let notes = view.read_with(cx, |view, _| view.notes().cloned().expect("the notes"));
    diff.update(cx, |diff, _| diff.set_author("kyle"));
    let shown = diff.update_in(cx, |diff, window, cx| {
        let pair = BlobPair {
            base: SideText::Text(BASE_TEXT.to_string()),
            head: SideText::Text(HEAD_TEXT.to_string()),
        };
        diff.show_pair(modified("a.rs"), pair, window, cx)
    });
    shown.await.unwrap();
    cx.run_until_parked();
    focus_diff(&diff, cx);
    (
        Rig {
            fs,
            workspace,
            diff,
            notes,
            view,
            session,
            _dir: dir,
        },
        cx,
    )
}

fn focus_diff(diff: &Entity<DiffSurface>, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        let handle = diff.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    });
}

fn rhs(diff: &Entity<DiffSurface>, cx: &mut VisualTestContext) -> Entity<Editor> {
    diff.read_with(cx, |diff, cx| diff.editor.read(cx).rhs_editor().clone())
}

pub(crate) fn select_row(diff: &Entity<DiffSurface>, row: u32, cx: &mut VisualTestContext) {
    let editor = rhs(diff, cx);
    editor.update_in(cx, |editor, window, cx| {
        editor.change_selections(SelectionEffects::default(), window, cx, |selections| {
            selections.select_ranges([Point::new(row, 0)..Point::new(row, 0)])
        });
    });
    cx.run_until_parked();
}

fn cursor_row(diff: &Entity<DiffSurface>, cx: &mut VisualTestContext) -> u32 {
    let editor = rhs(diff, cx);
    editor.update(cx, |editor, cx| {
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        editor
            .selections
            .newest_anchor()
            .head()
            .to_point(&snapshot)
            .row
    })
}

pub(crate) fn press(keys: &str, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(keys);
    cx.run_until_parked();
}

fn prompt(rig: &Rig, cx: &mut VisualTestContext) -> Option<String> {
    rig.workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_modal::<ReadKeyView>(cx)
            .map(|view| view.read(cx).prompt_text().to_string())
    })
}

fn toast(cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_, cx| cx.try_global::<LastToast>().map(|toast| toast.0.clone()))
}

pub(crate) async fn disk(rig: &Rig) -> NotesDoc {
    NotesDoc::parse(&rig.fs.load(Path::new(NOTES_PATH)).await.unwrap())
}

pub(crate) const LINE_2: &str = "a.rs:2, new, a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";

#[gpui::test]
async fn d_discards_the_note_at_point_and_it_shows_struck_through(cx: &mut TestAppContext) {
    let (rig, cx) = rig(
        &notes_text(&[note("n1", LINE_2, "draft", "Use half-even.")]),
        cx,
    )
    .await;
    select_row(&rig.diff, 2, cx);

    press("d", cx);

    let doc = disk(&rig).await;
    assert_eq!(doc.notes().len(), 1, "discarding keeps the note");
    assert_eq!(doc.notes()[0].state(), Some(&NoteState::Discarded));
    assert_eq!(doc.notes()[0].body(), "Use half-even.");
    assert_eq!(effective_status(&doc.notes()[0]), NoteStatus::Discarded);
    assert!(
        crate::note_blocks::NoteBlockData::from_note(0, &doc.notes()[0]).struck(),
        "a discarded note is drawn struck through"
    );
    rig.diff
        .read_with(cx, |diff, _| assert_eq!(diff.note_block_count(), 1));
    assert!(prompt(&rig, cx).is_none(), "the first d asks nothing");
}

#[gpui::test]
async fn a_second_d_asks_and_y_removes_the_note_and_n_keeps_it(cx: &mut TestAppContext) {
    let (rig, cx) = rig(
        &notes_text(&[
            note("n1", LINE_2, "discarded", "Gone."),
            note("n2", "pr", "draft", "Stays."),
        ]),
        cx,
    )
    .await;
    select_row(&rig.diff, 2, cx);

    press("d", cx);
    let question = prompt(&rig, cx).expect("a question");
    assert!(
        question.starts_with("Remove this discarded note from notes.md?"),
        "{question}"
    );
    assert_eq!(
        disk(&rig).await.notes().len(),
        2,
        "nothing before the answer"
    );

    press("n", cx);
    assert!(prompt(&rig, cx).is_none());
    assert_eq!(disk(&rig).await.notes().len(), 2, "n keeps the note");

    focus_diff(&rig.diff, cx);
    press("d", cx);
    press("y", cx);
    let doc = disk(&rig).await;
    assert_eq!(doc.notes().len(), 1, "y removes the note");
    assert_eq!(doc.notes()[0].id(), Some("n2"));
    rig.diff
        .read_with(cx, |diff, _| assert_eq!(diff.note_block_count(), 1));
}

#[gpui::test]
async fn prune_removes_every_discarded_note_in_one_write(cx: &mut TestAppContext) {
    let (rig, cx) = rig(
        &notes_text(&[
            note("n1", LINE_2, "discarded", "One."),
            note("n2", "pr", "draft", "Keep."),
            note("n3", "a.rs:3, new, aaaa1111", "discarded", "Three."),
            note("n4", "pr", "discarded", "Four."),
        ]),
        cx,
    )
    .await;
    let writes = Arc::new(AtomicUsize::new(0));
    cx.update(|_, cx| {
        let writes = writes.clone();
        cx.subscribe(&rig.notes, move |_, event: &NotesFileEvent, _| {
            if matches!(event, NotesFileEvent::Written) {
                writes.fetch_add(1, Ordering::SeqCst);
            }
        })
        .detach();
    });

    cx.dispatch_action(review::PruneNotes);
    cx.run_until_parked();

    let doc = disk(&rig).await;
    assert_eq!(doc.notes().len(), 1);
    assert_eq!(doc.notes()[0].id(), Some("n2"));
    assert_eq!(doc.notes()[0].body(), "Keep.");
    assert_eq!(writes.load(Ordering::SeqCst), 1, "one write for all three");
    assert_eq!(toast(cx).as_deref(), Some("Pruned 3 discarded notes."));

    cx.dispatch_action(review::PruneNotes);
    cx.run_until_parked();
    assert_eq!(
        writes.load(Ordering::SeqCst),
        1,
        "nothing to prune writes nothing"
    );
    assert_eq!(
        toast(cx).as_deref(),
        Some("There are no discarded notes to prune.")
    );
}

#[gpui::test]
async fn prune_after_a_discard_with_d_removes_the_note_and_its_block(cx: &mut TestAppContext) {
    let (rig, cx) = rig(
        &notes_text(&[note("n1", LINE_2, "draft", "Use half-even.")]),
        cx,
    )
    .await;
    select_row(&rig.diff, 2, cx);
    press("d", cx);
    cx.dispatch_action(review::PruneNotes);
    cx.run_until_parked();
    assert!(disk(&rig).await.notes().is_empty());
    rig.diff
        .read_with(cx, |diff, _| assert_eq!(diff.note_block_count(), 0));
}

fn stale_notes() -> String {
    notes_text(&[note(
        "n1",
        "a.rs:1, new, aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111",
        "stale",
        "Old lines.",
    )])
}

#[gpui::test]
async fn re_anchor_at_point_updates_the_header_and_makes_the_note_a_draft(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&stale_notes(), cx).await;
    // The removed line, row 1: the old side, line 2.
    select_row(&rig.diff, 1, cx);

    press("e", cx);
    let question = prompt(&rig, cx).expect("a menu");
    assert!(question.contains("stale"), "{question}");
    assert!(question.contains("Re-anchor"), "{question}");
    assert!(
        disk(&rig).await.notes()[0].state() == Some(&NoteState::Stale),
        "nothing is written before a choice"
    );

    press("r", cx);
    let doc = disk(&rig).await;
    assert_eq!(doc.notes().len(), 1);
    let note = &doc.notes()[0];
    assert_eq!(
        note.anchor(),
        &NoteAnchor::Line {
            path: "a.rs".into(),
            line: 2,
            end_line: None,
            side: Side::Left,
            sha: HEAD.into(),
        }
    );
    assert_eq!(note.state(), Some(&NoteState::Draft));
    assert_eq!(note.body(), "Old lines.");
    assert!(prompt(&rig, cx).is_none());
}

#[gpui::test]
async fn a_stale_note_can_become_a_pr_note(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&stale_notes(), cx).await;
    select_row(&rig.diff, 2, cx);
    press("e", cx);
    press("p", cx);
    let note = disk(&rig).await.notes()[0].clone();
    assert_eq!(note.anchor(), &NoteAnchor::Pr);
    assert_eq!(note.state(), Some(&NoteState::Draft));
    assert_eq!(note.body(), "Old lines.");
}

#[gpui::test]
async fn a_stale_note_can_be_discarded_from_the_menu(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&stale_notes(), cx).await;
    select_row(&rig.diff, 2, cx);
    press("e", cx);
    press("d", cx);
    let note = disk(&rig).await.notes()[0].clone();
    assert_eq!(note.state(), Some(&NoteState::Discarded));
}

#[gpui::test]
async fn another_key_in_the_stale_menu_leaves_the_note(cx: &mut TestAppContext) {
    let text = stale_notes();
    let (rig, cx) = rig(&text, cx).await;
    select_row(&rig.diff, 2, cx);
    press("e", cx);
    assert!(prompt(&rig, cx).is_some());
    press("x", cx);
    assert_eq!(
        rig.fs.load(Path::new(NOTES_PATH)).await.unwrap(),
        text,
        "nothing written"
    );
}

#[gpui::test]
async fn e_on_a_draft_note_still_opens_the_editor(cx: &mut TestAppContext) {
    let (rig, cx) = rig(
        &notes_text(&[note("n1", LINE_2, "draft", "Use half-even.")]),
        cx,
    )
    .await;
    select_row(&rig.diff, 2, cx);
    press("e", cx);
    assert!(prompt(&rig, cx).is_none());
    rig.diff.read_with(cx, |diff, cx| {
        let input = diff.note_input().expect("the editor opened");
        assert_eq!(input.read(cx).text(cx), "Use half-even.");
    });
}

#[gpui::test]
async fn next_and_previous_note_move_the_cursor_between_note_blocks(cx: &mut TestAppContext) {
    let (rig, cx) = rig(
        &notes_text(&[
            note("n1", "pr", "draft", "On the whole change."),
            note("n2", LINE_2, "draft", "On line 2."),
            note(
                "n3",
                "a.rs:3, new, a1b2c3d4e5f60718293a4b5c6d7e8f9012345678",
                "draft",
                "On line 3.",
            ),
        ]),
        cx,
    )
    .await;
    select_row(&rig.diff, 0, cx);
    assert_eq!(cursor_row(&rig.diff, cx), 0);

    press("n", cx);
    assert_eq!(cursor_row(&rig.diff, cx), 2, "the note of line 2");
    press("n", cx);
    assert_eq!(cursor_row(&rig.diff, cx), 3, "the note of line 3");
    press("n", cx);
    assert_eq!(cursor_row(&rig.diff, cx), 3, "no note after the last");

    press("p", cx);
    assert_eq!(cursor_row(&rig.diff, cx), 2);
    press("p", cx);
    assert_eq!(
        cursor_row(&rig.diff, cx),
        0,
        "the pull request note is at the top"
    );
    press("p", cx);
    assert_eq!(cursor_row(&rig.diff, cx), 0, "no note before the first");
}

#[gpui::test]
async fn typing_d_in_a_note_editor_inserts_the_letter(cx: &mut TestAppContext) {
    let text = notes_text(&[note("n1", LINE_2, "draft", "Use half-even.")]);
    let (rig, cx) = rig(&text, cx).await;
    select_row(&rig.diff, 3, cx);
    press("ctrl-c r a", cx);
    cx.simulate_input("dnpe");
    rig.diff.read_with(cx, |diff, cx| {
        let input = diff.note_input().expect("the editor is open");
        assert_eq!(input.read(cx).text(cx), "dnpe", "the keys are letters here");
    });
    press("ctrl-c ctrl-k", cx);
    assert_eq!(
        rig.fs.load(Path::new(NOTES_PATH)).await.unwrap(),
        text,
        "nothing was discarded or written"
    );
}

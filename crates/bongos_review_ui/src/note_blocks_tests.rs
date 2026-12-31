//! Tests of the notes in the diff: what a note block shows, and the editor blocks a note is added
//! and edited in, typed with the keys in a test window over the fake file system.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use bongos_review_model::{
    FakeClock, FileStatus, NoteAnchor, NoteState, NoteStatus, NotesDoc, PrFile, Side, parse_pr_ref,
};
use editor::{Editor, SelectionEffects};
use fs::Fs as _;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Focusable as _, KeyBinding, TestAppContext,
    VisualTestContext, WindowHandle,
};
use language::Point;
use project::{FakeFs, Project};
use settings::{Settings as _, SettingsStore};
use theme::LoadThemes;
use workspace::MultiWorkspace;

use crate::diff::{BlobPair, DiffSurface, SideText};
use crate::diff_notes::describe_error;
use crate::note_blocks::{
    BadgeTone, MAX_BODY_ROWS, NoteBlockData, NoteInputView, heading_of, input_height,
};
use crate::surface_tests::{install_source, pair};
use crate::view::ReviewView;
use crate::{register, review};
use bongos_review::notes_file::{
    NOTES_DEBOUNCE, NotesFile, NotesFileError, PrevHeadMarker, RelocationSources, SideTexts,
};
use bongos_review::notes_relocation::Relocator;
use bongos_review::objects::ObjectStore;
use bongos_review::state::ViewStateStore;
use bongos_review::store::{HeadMoved, PrData, PrSession, PrSessionEvent, ReviewStore};
use bongos_review::store_fixture::{TASK, pull_request};

const HEAD: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
const BASE_TEXT: &str = "fn total() {\n    sum.round(HALF_UP)\n}\n";
const HEAD_TEXT: &str = "fn total() {\n    sum.round(HALF_EVEN)\n}\n";
const NOTES_PATH: &str = "/notes/notes.md";

const ONE_NOTE: &str = "# Review notes: acme/widgets#2

## Rounds half-even
file: a.rs:2, new, aaaa1111
id: n1 · by: kyle · state: draft
```snippet
    sum.round(HALF_EVEN)
```

Use half-even here.
";

const CHECKED: &str = "# Review notes: acme/widgets#2

## Tax is rounded per line
file: a.rs:2, new, aaaa1111
id: n1 · by: kyle · state: draft

tax is rounded per line

### Verdict
by: agent · checked: CHECKED_HASH
confirmed, tax rounds per line.
";

fn modified(path: &str) -> PrFile {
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

fn parse_one(text: &str) -> NoteBlockData {
    let doc = NotesDoc::parse(text);
    NoteBlockData::from_note(0, &doc.notes()[0])
}

#[test]
fn a_checked_note_has_the_agent_badge_the_verdict_row_and_the_edit_hint() {
    let hash = bongos_review_model::body_hash("tax is rounded per line");
    let data = parse_one(&CHECKED.replace("CHECKED_HASH", &hash));
    assert_eq!(data.status, NoteStatus::Checked);
    assert_eq!(data.badge(), "note, agent-checked");
    assert_eq!(data.location(), "local, not posted");
    assert_eq!(data.tone(), BadgeTone::Check);
    assert_eq!(
        data.verdict.as_deref(),
        Some("confirmed, tax rounds per line.")
    );
    assert_eq!(
        data.hints(),
        [("e", "edit"), ("d", "discard"), ("s", "post as thread")]
    );
    assert_eq!(data.height(), 4, "header, text, verdict and hints");
    assert!(!data.struck());
}

#[test]
fn a_verdict_for_an_older_body_is_not_shown_and_the_note_is_a_draft() {
    let data = parse_one(&CHECKED.replace("CHECKED_HASH", "0000"));
    assert_eq!(data.status, NoteStatus::Draft);
    assert_eq!(data.badge(), "note, draft");
    assert_eq!(data.verdict, None);
    assert_eq!(data.height(), 3);
}

#[test]
fn each_state_has_its_badge_tone_and_hints() {
    let note = |state: &str, file: &str| {
        parse_one(&format!(
            "## A note\nfile: {file}\nid: n1 · by: kyle · state: {state}\nText.\n"
        ))
    };
    let line = "a.rs:2, new, aaaa1111";
    let posted = note("posted https://example.test/1", line);
    assert_eq!(
        (posted.badge().as_str(), posted.tone()),
        ("note, posted", BadgeTone::Posted)
    );
    assert_eq!(posted.location(), "posted");
    assert!(posted.hints().is_empty());

    let posting = note("posting 2026-01-01T10:00:00Z", line);
    assert_eq!(posting.badge(), "note, posting");
    assert_eq!(posting.tone(), BadgeTone::Posting);

    let stale = note("stale", line);
    assert_eq!(
        (stale.badge().as_str(), stale.tone()),
        ("note, stale", BadgeTone::Stale)
    );
    assert_eq!(
        stale.hints(),
        [("e", "re-anchor or pr note"), ("d", "discard")],
        "a stale note has no plain edit: e asks, d discards"
    );

    let discarded = note("discarded", line);
    assert_eq!(discarded.badge(), "note, discarded");
    assert!(discarded.struck());
    assert!(discarded.hints().is_empty());

    let pr_note = note("draft", "pr");
    assert_eq!(
        (pr_note.badge().as_str(), pr_note.tone()),
        ("pr note, draft", BadgeTone::Pr)
    );
}

#[test]
fn a_long_note_is_cut_and_the_editor_height_is_bounded() {
    let body: String = (1..=20).map(|n| format!("line {n}\n")).collect();
    let data = parse_one(&format!("## Long\nfile: pr\nid: n1 · by: kyle\n{body}"));
    let shown = data.shown_body();
    assert_eq!(shown.len(), MAX_BODY_ROWS);
    assert_eq!(shown.last().map(String::as_str), Some("…"));

    assert_eq!(
        input_height(1, false),
        4,
        "two lines at least, header and hints"
    );
    assert_eq!(input_height(3, true), 6);
    assert_eq!(input_height(100, false), 10, "eight lines at most");
}

#[test]
fn the_heading_is_the_first_line_cut_to_a_length() {
    assert_eq!(heading_of("\n  First line  \nsecond"), "First line");
    let long = "word ".repeat(40);
    let heading = heading_of(&long);
    assert!(heading.ends_with('…') && heading.chars().count() <= 72);
    assert_eq!(heading_of(""), "");
}

#[test]
fn a_changed_note_explains_it_and_other_errors_name_the_cause() {
    let mismatch =
        NotesFileError::Edit(bongos_review_model::NoteEditError::TargetMismatch { index: 0 });
    assert!(describe_error(&mismatch).contains("changed in notes.md"));
    let closed = describe_error(&NotesFileError::Closed);
    assert!(closed.contains("closed") && closed.contains("Your text is kept"));
}

#[test]
fn both_emacs_keymaps_bind_the_note_keys() {
    for keymap in [
        include_str!("../../../assets/keymaps/linux/emacs.json"),
        include_str!("../../../assets/keymaps/macos/emacs.json"),
    ] {
        for wanted in [
            "\"ctrl-c r a\": \"review::AddNote\"",
            "\"ctrl-c r A\": \"review::AddPrNote\"",
            "\"context\": \"ReviewDiff && !ReviewInput\"",
            "\"e\": \"review::EditNote\"",
            "\"d\": \"review::DeleteNote\"",
            "\"context\": \"ReviewInput\"",
            "\"ctrl-c ctrl-c\": \"review::SaveInput\"",
            "\"ctrl-c ctrl-k\": \"review::CancelInput\"",
        ] {
            assert!(keymap.contains(wanted), "missing {wanted}");
        }
    }
}

struct Rig {
    fs: Arc<FakeFs>,
    view: Entity<ReviewView>,
    diff: Entity<DiffSurface>,
    session: Entity<PrSession>,
    notes: Entity<NotesFile>,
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
                content.review.get_or_insert_default().enabled = Some(true);
            });
        });
        // The keys of `assets/keymaps/*/emacs.json` that this feature binds, and the single
        // letters of the diff that the next step binds, so the context is tested with them.
        cx.bind_keys([
            KeyBinding::new("ctrl-c r a", review::AddNote, Some("Workspace")),
            KeyBinding::new("ctrl-c r shift-a", review::AddPrNote, Some("Workspace")),
            KeyBinding::new("e", review::EditNote, Some("ReviewDiff && !ReviewInput")),
            KeyBinding::new(
                "n",
                review::NextNote::default(),
                Some("ReviewDiff && !ReviewInput"),
            ),
            KeyBinding::new("s", review::PostNote, Some("ReviewDiff && !ReviewInput")),
            KeyBinding::new("d", review::DeleteNote, Some("ReviewDiff && !ReviewInput")),
            KeyBinding::new("enter", editor::actions::Newline, Some("Editor")),
            KeyBinding::new(
                "enter",
                review::LoadFile,
                Some("ReviewDiff > Editor && !ReviewInput"),
            ),
            KeyBinding::new("ctrl-c ctrl-c", review::SaveInput, Some("ReviewInput")),
            KeyBinding::new("ctrl-c ctrl-k", review::CancelInput, Some("ReviewInput")),
        ]);
    });
}

fn data() -> PrData {
    PrData {
        pr: pull_request(HEAD, "main"),
        threads: Vec::new(),
        stack: Vec::new(),
        files: vec![modified("a.rs")],
        fetched_at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    }
}

/// A Review tab in a window with the diff of `a.rs` shown, over a fake file system whose notes
/// file holds `notes`. The diff has the focus.
async fn rig<'a>(
    notes: Option<&str>,
    cx: &'a mut TestAppContext,
) -> (Rig, &'a mut VisualTestContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.background_executor.clone());
    fs.insert_tree("/root", serde_json::json!({ "a.rs": "" }))
        .await;
    fs.create_dir(Path::new("/notes")).await.unwrap();
    if let Some(notes) = notes {
        fs.insert_file(NOTES_PATH, notes.as_bytes().to_vec()).await;
    }
    let project = Project::test(fs.clone(), ["/root".as_ref()], cx).await;
    let window: WindowHandle<MultiWorkspace> = {
        let project = project.clone();
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx))
    };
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
    session.update(cx, |session, cx| session.set_data_for_test(data(), cx));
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
    let notes = view.read_with(cx, |view, cx| view.notes(cx).expect("the notes"));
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
            view,
            diff,
            session,
            notes,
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

/// Selects the multibuffer range `start..end`. Rows: 0 `fn total() {`, 1 the removed line, 2 the
/// added line, 3 `}`.
fn select(diff: &Entity<DiffSurface>, start: Point, end: Point, cx: &mut VisualTestContext) {
    let editor = rhs(diff, cx);
    editor.update_in(cx, |editor, window, cx| {
        editor.change_selections(SelectionEffects::default(), window, cx, |selections| {
            selections.select_ranges([start..end])
        });
    });
    cx.run_until_parked();
}

async fn disk(rig: &Rig) -> NotesDoc {
    NotesDoc::parse(&rig.fs.load(Path::new(NOTES_PATH)).await.unwrap_or_default())
}

fn input_text(diff: &Entity<DiffSurface>, cx: &mut VisualTestContext) -> Option<String> {
    diff.read_with(cx, |diff, cx| {
        diff.note_input().map(|input| input.read(cx).text(cx))
    })
}

fn input_error(diff: &Entity<DiffSurface>, cx: &mut VisualTestContext) -> Option<String> {
    diff.read_with(cx, |diff, cx| {
        diff.note_input()
            .and_then(|input| input.read(cx).error().map(str::to_string))
    })
}

#[gpui::test]
async fn adding_a_note_with_the_keys_writes_one_note_with_file_side_range_sha_and_snippet(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(None, cx).await;
    // The added line, row 2.
    select(&rig.diff, Point::new(2, 3), Point::new(2, 3), cx);

    cx.simulate_keystrokes("ctrl-c r a");
    cx.run_until_parked();
    assert_eq!(
        input_text(&rig.diff, cx),
        Some(String::new()),
        "the editor opened"
    );

    cx.simulate_input("tax is rounded per line");
    assert_eq!(
        input_text(&rig.diff, cx).as_deref(),
        Some("tax is rounded per line")
    );
    cx.simulate_keystrokes("ctrl-c ctrl-c");
    cx.run_until_parked();

    let doc = disk(&rig).await;
    assert_eq!(doc.notes().len(), 1, "exactly one note");
    let note = &doc.notes()[0];
    assert_eq!(
        note.anchor(),
        &NoteAnchor::Line {
            path: "a.rs".into(),
            line: 2,
            end_line: None,
            side: Side::Right,
            sha: HEAD.into(),
        }
    );
    assert_eq!(
        note.snippet(),
        Some(&["    sum.round(HALF_EVEN)".to_string()][..])
    );
    assert_eq!(note.body(), "tax is rounded per line");
    assert_eq!(note.heading(), "tax is rounded per line");
    assert_eq!(note.by(), Some("kyle"));
    assert_eq!(note.state(), Some(&NoteState::Draft));

    assert!(input_text(&rig.diff, cx).is_none(), "the editor closed");
    rig.diff
        .read_with(cx, |diff, _| assert_eq!(diff.note_block_count(), 1));
}

#[gpui::test]
async fn a_note_on_a_removed_line_is_on_the_old_side(cx: &mut TestAppContext) {
    let (rig, cx) = rig(None, cx).await;
    select(&rig.diff, Point::new(1, 2), Point::new(1, 2), cx);

    cx.simulate_keystrokes("ctrl-c r a");
    cx.run_until_parked();
    cx.simulate_input("the old rounding");
    cx.simulate_keystrokes("ctrl-c ctrl-c");
    cx.run_until_parked();

    let doc = disk(&rig).await;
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
    assert_eq!(
        note.snippet(),
        Some(&["    sum.round(HALF_UP)".to_string()][..])
    );
}

#[gpui::test]
async fn a_selection_of_lines_is_a_range_with_each_line_in_the_snippet(cx: &mut TestAppContext) {
    let (rig, cx) = rig(None, cx).await;
    // From the added line to the closing brace; the head lines 2 and 3.
    select(&rig.diff, Point::new(2, 0), Point::new(3, 1), cx);

    cx.simulate_keystrokes("ctrl-c r a");
    cx.run_until_parked();
    cx.simulate_input("these two");
    cx.simulate_keystrokes("ctrl-c ctrl-c");
    cx.run_until_parked();

    let doc = disk(&rig).await;
    let note = &doc.notes()[0];
    assert_eq!(
        note.anchor(),
        &NoteAnchor::Line {
            path: "a.rs".into(),
            line: 2,
            end_line: Some(3),
            side: Side::Right,
            sha: HEAD.into(),
        }
    );
    assert_eq!(
        note.snippet(),
        Some(&["    sum.round(HALF_EVEN)".to_string(), "}".to_string()][..])
    );
}

#[gpui::test]
async fn the_pr_note_has_no_file_line_and_no_snippet(cx: &mut TestAppContext) {
    let (rig, cx) = rig(None, cx).await;

    cx.simulate_keystrokes("ctrl-c r shift-a");
    cx.run_until_parked();
    cx.simulate_input("The whole change needs a changelog entry");
    cx.simulate_keystrokes("ctrl-c ctrl-c");
    cx.run_until_parked();

    let doc = disk(&rig).await;
    assert_eq!(doc.notes().len(), 1);
    assert_eq!(doc.notes()[0].anchor(), &NoteAnchor::Pr);
    assert_eq!(doc.notes()[0].snippet(), None);
    assert_eq!(doc.notes()[0].by(), Some("kyle"));
}

#[gpui::test]
async fn typing_n_s_d_and_e_in_a_note_inserts_letters_but_e_in_the_diff_edits(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(Some(ONE_NOTE), cx).await;
    select(&rig.diff, Point::new(3, 0), Point::new(3, 0), cx);
    cx.simulate_keystrokes("ctrl-c r a");
    cx.run_until_parked();
    assert_eq!(input_text(&rig.diff, cx), Some(String::new()));

    // The keys that act on the diff are bound under `ReviewDiff && !ReviewInput`; in the note
    // editor they must be letters.
    cx.simulate_input("nsde");
    assert_eq!(input_text(&rig.diff, cx).as_deref(), Some("nsde"));
    cx.simulate_keystrokes("ctrl-c ctrl-k");
    cx.run_until_parked();
    assert!(input_text(&rig.diff, cx).is_none());
    let before = disk(&rig).await;
    assert_eq!(before.notes().len(), 1, "cancel wrote nothing");

    // With the focus back in the diff, `e` is the key: it opens the note on the cursor line.
    select(&rig.diff, Point::new(2, 0), Point::new(2, 0), cx);
    cx.simulate_keystrokes("e");
    cx.run_until_parked();
    assert_eq!(
        input_text(&rig.diff, cx).as_deref(),
        Some("Use half-even here.")
    );
}

#[gpui::test]
async fn enter_in_a_note_inserts_a_newline_despite_the_diff_load_file_binding(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(Some(ONE_NOTE), cx).await;
    select(&rig.diff, Point::new(3, 0), Point::new(3, 0), cx);
    cx.simulate_keystrokes("ctrl-c r a");
    cx.run_until_parked();
    assert_eq!(input_text(&rig.diff, cx), Some(String::new()));

    cx.simulate_input("a");
    cx.simulate_keystrokes("enter");
    cx.simulate_input("b");
    assert_eq!(input_text(&rig.diff, cx).as_deref(), Some("a\nb"));
}

#[gpui::test]
async fn cancel_writes_nothing_and_closes_the_editor(cx: &mut TestAppContext) {
    let (rig, cx) = rig(None, cx).await;
    select(&rig.diff, Point::new(2, 0), Point::new(2, 0), cx);
    cx.simulate_keystrokes("ctrl-c r a");
    cx.run_until_parked();
    cx.simulate_input("never written");
    cx.simulate_keystrokes("ctrl-c ctrl-k");
    cx.run_until_parked();

    assert!(input_text(&rig.diff, cx).is_none());
    assert!(
        rig.fs.load(Path::new(NOTES_PATH)).await.is_err(),
        "no notes file was made"
    );
    rig.notes
        .read_with(cx, |notes, _| assert!(notes.doc().notes().is_empty()));
}

#[gpui::test]
async fn editing_a_note_with_e_changes_its_body_and_keeps_one_note(cx: &mut TestAppContext) {
    let (rig, cx) = rig(Some(ONE_NOTE), cx).await;
    rig.diff.read_with(cx, |diff, _| {
        assert_eq!(diff.note_block_count(), 1, "the note is shown in the diff");
    });
    select(&rig.diff, Point::new(2, 0), Point::new(2, 0), cx);

    cx.simulate_keystrokes("e");
    cx.run_until_parked();
    let input = rig
        .diff
        .read_with(cx, |diff, _| diff.note_input().cloned())
        .expect("the editor opened");
    assert_eq!(
        input_text(&rig.diff, cx).as_deref(),
        Some("Use half-even here.")
    );
    rig.diff.read_with(cx, |diff, _| {
        assert_eq!(
            diff.note_block_count(),
            0,
            "the edited note is in the editor"
        );
    });

    let editor = input.read_with(cx, |input, _| input.editor().clone());
    editor.update_in(cx, |editor, window, cx| {
        editor.set_text("Use banker's rounding here.", window, cx)
    });
    cx.simulate_keystrokes("ctrl-c ctrl-c");
    cx.run_until_parked();

    let doc = disk(&rig).await;
    assert_eq!(doc.notes().len(), 1);
    assert_eq!(doc.notes()[0].body(), "Use banker's rounding here.");
    assert_eq!(
        doc.notes()[0].heading(),
        "Rounds half-even",
        "the heading is kept"
    );
    assert!(input_text(&rig.diff, cx).is_none());
    rig.diff
        .read_with(cx, |diff, _| assert_eq!(diff.note_block_count(), 1));
}

#[gpui::test]
async fn a_failed_write_shows_the_error_and_keeps_the_text(cx: &mut TestAppContext) {
    let (rig, cx) = rig(None, cx).await;
    select(&rig.diff, Point::new(2, 0), Point::new(2, 0), cx);
    cx.simulate_keystrokes("ctrl-c r a");
    cx.run_until_parked();
    cx.simulate_input("do not lose this");
    // The file cannot be read as text, so the write is refused.
    rig.fs.insert_file(NOTES_PATH, vec![b'#', 0xff, 0xfe]).await;

    cx.simulate_keystrokes("ctrl-c ctrl-c");
    cx.run_until_parked();

    assert_eq!(
        input_text(&rig.diff, cx).as_deref(),
        Some("do not lose this")
    );
    let error = input_error(&rig.diff, cx).expect("an error is shown");
    assert!(error.contains("Your text is kept"), "{error}");
    assert!(rig.diff.read_with(cx, |diff, cx| {
        !diff.note_input().unwrap().read(cx).is_saving()
    }));
    assert_eq!(
        rig.fs.load_bytes(Path::new(NOTES_PATH)).await.unwrap(),
        vec![b'#', 0xff, 0xfe],
        "the file was left as it was"
    );

    // Once the file is whole again the same text saves.
    rig.fs.insert_file(NOTES_PATH, Vec::new()).await;
    cx.simulate_keystrokes("ctrl-c ctrl-c");
    cx.run_until_parked();
    assert!(input_text(&rig.diff, cx).is_none());
    assert_eq!(disk(&rig).await.notes()[0].body(), "do not lose this");
}

#[gpui::test]
async fn a_set_body_on_a_note_changed_outside_fails_and_the_editor_keeps_its_text(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(Some(ONE_NOTE), cx).await;
    select(&rig.diff, Point::new(2, 0), Point::new(2, 0), cx);
    cx.simulate_keystrokes("e");
    cx.run_until_parked();
    let editor = rig.diff.read_with(cx, |diff, cx| {
        diff.note_input().unwrap().read(cx).editor().clone()
    });
    editor.update_in(cx, |editor, window, cx| {
        editor.set_text("my edit", window, cx)
    });

    // An agent rewrote the note in the meantime.
    let rewritten = ONE_NOTE.replace("Use half-even here.", "The agent says otherwise.");
    rig.fs
        .insert_file(NOTES_PATH, rewritten.clone().into_bytes())
        .await;
    cx.simulate_keystrokes("ctrl-c ctrl-c");
    cx.run_until_parked();

    let error = input_error(&rig.diff, cx).expect("the editor says so");
    assert!(error.contains("changed in notes.md"), "{error}");
    assert_eq!(input_text(&rig.diff, cx).as_deref(), Some("my edit"));
    assert_eq!(
        rig.fs.load(Path::new(NOTES_PATH)).await.unwrap(),
        rewritten,
        "the outside text was not overwritten"
    );
}

#[gpui::test]
async fn a_note_appended_outside_shows_in_the_diff_when_the_file_changes(cx: &mut TestAppContext) {
    let (rig, cx) = rig(Some(ONE_NOTE), cx).await;
    rig.diff
        .read_with(cx, |diff, _| assert_eq!(diff.note_block_count(), 1));

    let appended = format!(
        "{ONE_NOTE}\n## From the agent\nfile: a.rs:3, new, aaaa1111\nby: agent\nCheck the brace.\n"
    );
    rig.fs.insert_file(NOTES_PATH, appended.into_bytes()).await;
    cx.run_until_parked();
    cx.executor().advance_clock(NOTES_DEBOUNCE);
    cx.run_until_parked();

    rig.diff
        .read_with(cx, |diff, _| assert_eq!(diff.note_block_count(), 2));
}

#[gpui::test]
async fn the_file_list_counts_follow_the_notes_file(cx: &mut TestAppContext) {
    let (rig, cx) = rig(None, cx).await;
    let counts = |cx: &mut VisualTestContext| {
        rig.view.read_with(cx, |view, cx| {
            view.file_list()
                .read(cx)
                .file_rows()
                .map(|row| row.notes)
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(counts(cx), vec![0]);

    select(&rig.diff, Point::new(2, 0), Point::new(2, 0), cx);
    cx.simulate_keystrokes("ctrl-c r a");
    cx.run_until_parked();
    cx.simulate_input("count me");
    cx.simulate_keystrokes("ctrl-c ctrl-c");
    cx.run_until_parked();

    assert_eq!(counts(cx), vec![1], "no reopening of the tab needed");
}

struct CountingMarker(Arc<AtomicUsize>);

impl PrevHeadMarker for CountingMarker {
    fn remove(&self) -> BoxFuture<'static, Result<(), String>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        async { Ok(()) }.boxed()
    }
}

struct FakeRelocator {
    sources: RelocationSources,
    removed: Arc<AtomicUsize>,
}

impl Relocator for FakeRelocator {
    fn prepare(
        &self,
        _: HeadMoved,
        _: Vec<PrFile>,
    ) -> BoxFuture<'static, Result<(RelocationSources, Arc<dyn PrevHeadMarker>), String>> {
        let sources = self.sources.clone();
        let marker: Arc<dyn PrevHeadMarker> = Arc::new(CountingMarker(self.removed.clone()));
        async move { Ok((sources, marker)) }.boxed()
    }
}

#[gpui::test]
async fn a_head_move_relocates_the_notes_and_removes_the_prev_head_marker(cx: &mut TestAppContext) {
    let (rig, cx) = rig(Some(ONE_NOTE), cx).await;
    let removed = Arc::new(AtomicUsize::new(0));
    let moved_text = "// one\n// two\n// three\nfn total() {\n    sum.round(HALF_EVEN)\n}\n";
    let relocator = Arc::new(FakeRelocator {
        sources: RelocationSources {
            head: SideTexts {
                sha: "bbbb2222".into(),
                texts: [("a.rs".to_string(), moved_text.to_string())]
                    .into_iter()
                    .collect(),
            },
            base: SideTexts::default(),
        },
        removed: removed.clone(),
    });
    rig.view
        .update(cx, |view, cx| view.set_relocator(relocator, cx));
    // The diff is built again at the new head; it reads from here, not from git.
    install_source(
        &rig.diff,
        vec![("a.rs", pair(BASE_TEXT, HEAD_TEXT))],
        &[],
        cx,
    );

    rig.session.update(cx, |_, cx| {
        cx.emit(PrSessionEvent::HeadMoved(HeadMoved {
            old: "aaaa1111".into(),
            new: "bbbb2222".into(),
            changed_files: vec!["a.rs".into()],
        }))
    });
    cx.run_until_parked();

    let doc = disk(&rig).await;
    assert_eq!(
        doc.notes()[0].anchor(),
        &NoteAnchor::Line {
            path: "a.rs".into(),
            line: 5,
            end_line: None,
            side: Side::Right,
            sha: "bbbb2222".into(),
        },
        "the note moved with its snippet"
    );
    assert_eq!(
        removed.load(Ordering::SeqCst),
        1,
        "the marker was removed once"
    );
    let _ = &rig.notes;
}

#[gpui::test]
async fn the_input_editor_has_the_review_input_context(cx: &mut TestAppContext) {
    let (rig, cx) = rig(None, cx).await;
    select(&rig.diff, Point::new(2, 0), Point::new(2, 0), cx);
    cx.simulate_keystrokes("ctrl-c r a");
    cx.run_until_parked();

    let input: Entity<NoteInputView> = rig
        .diff
        .read_with(cx, |diff, _| diff.note_input().cloned())
        .unwrap();
    let focused = cx.update(|window, cx| {
        input
            .read(cx)
            .editor()
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
    });
    assert!(focused, "the editor of the note has the focus");
}

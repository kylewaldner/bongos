//! Tests of the scratch note list in a workspace: its rows, opening a note from it, the sort
//! commands and the sort prompt, and reading the folder again.

use std::sync::Arc;

use bongos_minibuffer::SessionView;
use bongos_scratch_model::{
    Index, NoteId, NoteStore, SortChoice, SortKey, format_date, full_timestamp,
};
use chrono::{DateTime, FixedOffset, Local, Offset as _, TimeZone as _, Utc};
use gpui::{
    BorrowAppContext as _, Entity, Focusable as _, KeyBinding, TestAppContext, VisualTestContext,
    WindowHandle,
};
use language::LanguageRegistry;
use parking_lot::Mutex;
use project::Project;
use settings::SettingsStore;
use tempfile::TempDir;
use workspace::{AppState, MultiWorkspace, Pane, Workspace};
use zed_actions::minibuffer;

use crate::list_view::ask_sort;
use crate::{
    NoteView, SORT_CHOICES, SORT_HOST, ScratchClock, ScratchDirs, ScratchListView, init_notes,
    list_tab, scratch, scratch_list,
};

/// A clock the test sets.
struct TestClock(Mutex<DateTime<Utc>>);

impl ScratchClock for TestClock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock()
    }
}

fn at(hour: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 3, 4, hour, 0, 0).unwrap()
}

fn offset() -> FixedOffset {
    Local::now().offset().fix()
}

/// The three notes of the folder, by id: alpha, bravo and charlie.
struct Seed {
    alpha: NoteId,
    bravo: NoteId,
    charlie: NoteId,
}

fn id(text: &str) -> NoteId {
    NoteId::parse(text).expect("an id")
}

/// Writes three notes whose created, modified and opened dates each order them differently:
/// created, oldest to newest, alpha bravo charlie; modified, newest first, alpha charlie bravo;
/// opened, newest first, bravo alpha charlie.
fn seed(dirs: &ScratchDirs, clock: Arc<TestClock>) -> Seed {
    let seed = Seed {
        alpha: id("20260304-090000-aaaa"),
        bravo: id("20260304-100000-bbbb"),
        charlie: id("20260304-110000-cccc"),
    };
    let (mut store, _) = NoteStore::open(dirs.clone(), clock).expect("the folder opens");
    store
        .write_note(&seed.alpha, "alpha note", at(9), None)
        .unwrap();
    store
        .write_note(&seed.bravo, "bravo note", at(10), None)
        .unwrap();
    store
        .write_note(&seed.charlie, "charlie note", at(11), None)
        .unwrap();
    let print = store.fingerprint(&seed.alpha).unwrap();
    store
        .write_note(&seed.alpha, "alpha note edited", at(13), Some(&print))
        .unwrap();
    store.set_opened(&seed.alpha, at(12)).unwrap();
    store.set_opened(&seed.bravo, at(14)).unwrap();
    store.set_opened(&seed.charlie, at(11)).unwrap();
    seed
}

struct Env {
    dirs: ScratchDirs,
    clock: Arc<TestClock>,
    workspace: Entity<Workspace>,
    seed: Option<Seed>,
    cx: VisualTestContext,
    _dir: TempDir,
}

/// Scratch notes on over a folder that holds the seed notes when `seeded`, in a workspace window
/// with the minibuffer strip pinned and `ctrl-u` and `f1` bound.
async fn setup(cx: &mut TestAppContext, seeded: bool) -> Env {
    let dir = tempfile::tempdir().expect("a temp dir");
    let dirs = ScratchDirs::new(dir.path().join("scratch"));
    let clock = Arc::new(TestClock(Mutex::new(at(15))));
    let seed = seeded.then(|| seed(&dirs, clock.clone()));
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        command_palette_hooks::init(cx);
        bongos_emacs::init(cx);
        bongos_minibuffer::init(cx);
        bongos_prompts::init(cx);
        bongos_markdown::init(cx);
        crate::init(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store
                .set_user_settings(r#"{ "scratch": { "enabled": true } }"#, cx)
                .result()
                .unwrap();
            store.update_user_settings(cx, |content| {
                let minibuffer = content.minibuffer.get_or_insert_default();
                minibuffer.enabled_for = Some(vec![SORT_HOST.to_string()]);
                minibuffer.style = Some(settings::MinibufferStyleContent::Minibuffer);
            });
        });
        cx.bind_keys([
            KeyBinding::new(
                "ctrl-u",
                bongos_emacs::actions::UniversalArgument,
                Some("Editor"),
            ),
            KeyBinding::new("f1", scratch::SortByCreated, None),
        ]);
        let languages = Arc::new(LanguageRegistry::test(cx.background_executor().clone()));
        init_notes(dirs.clone(), clock.clone(), languages, cx);
        app_state
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        crate::register(workspace);
        window.focus(&workspace.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    Env {
        dirs,
        clock,
        workspace,
        seed,
        cx,
        _dir: dir,
    }
}

impl Env {
    fn seed(&self) -> &Seed {
        self.seed.as_ref().expect("a seeded folder")
    }

    /// Runs `scratch: list` and returns the list.
    fn list(&mut self) -> Entity<ScratchListView> {
        self.cx.dispatch_action(scratch::List);
        self.cx.run_until_parked();
        self.active_list().expect("the active item is the list")
    }

    fn active_list(&mut self) -> Option<Entity<ScratchListView>> {
        self.cx.read(|cx| {
            self.workspace
                .read(cx)
                .active_item(cx)?
                .downcast::<ScratchListView>()
        })
    }

    fn pane(&mut self) -> Entity<Pane> {
        self.cx
            .read(|cx| self.workspace.read(cx).active_pane().clone())
    }

    fn run(&mut self, action: impl gpui::Action) {
        self.cx.dispatch_action(action);
        self.cx.run_until_parked();
    }

    fn previews(&mut self, list: &Entity<ScratchListView>) -> Vec<String> {
        self.cx.read(|cx| {
            list.read(cx)
                .model()
                .expect("the list is loaded")
                .rows
                .iter()
                .map(|row| row.preview.clone())
                .collect()
        })
    }

    fn header(&mut self, list: &Entity<ScratchListView>) -> Vec<String> {
        self.cx.read(|cx| {
            list.read(cx)
                .model()
                .expect("the list is loaded")
                .header
                .iter()
                .map(|column| column.label.clone())
                .collect()
        })
    }
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

#[gpui::test]
async fn the_list_shows_every_notes_preview_created_and_modified(cx: &mut TestAppContext) {
    let mut env = setup(cx, true).await;
    let list = env.list();
    assert_eq!(
        env.previews(&list),
        strings(&["alpha note edited", "charlie note", "bravo note"]),
        "the default sort is by modified"
    );
    assert_eq!(
        env.header(&list),
        strings(&["Note", "Created", "Modified ▼"])
    );
    let now = at(15);
    env.cx.read(|cx| {
        let list = list.read(cx);
        assert_eq!(list.cursor(), 0, "the cursor starts on the first row");
        let model = list.model().unwrap();
        let expected = [(at(9), at(13)), (at(11), at(11)), (at(10), at(10))];
        for (row, (created, modified)) in model.rows.iter().zip(expected) {
            assert_eq!(row.created.text, format_date(created, now, offset()));
            assert_eq!(row.created.tooltip, full_timestamp(created, offset()));
            assert_eq!(row.modified.text, format_date(modified, now, offset()));
            assert_eq!(row.modified.tooltip, full_timestamp(modified, offset()));
            assert_eq!(row.opened, None);
        }
    });
}

#[gpui::test]
async fn open_opens_the_note_in_the_lists_pane_and_the_list_stays(cx: &mut TestAppContext) {
    let mut env = setup(cx, true).await;
    let list = env.list();
    env.run(menu::SelectNext);
    let charlie = env.seed().charlie.clone();
    assert_eq!(
        env.cx.read(|cx| list.read(cx).current_id()),
        Some(charlie.clone())
    );
    env.run(scratch_list::Open);
    let pane = env.pane();
    env.cx.read(|cx| {
        let note = pane
            .read(cx)
            .active_item()
            .and_then(|item| item.downcast::<NoteView>())
            .expect("the note is the active tab");
        assert_eq!(note.read(cx).id(), &charlie);
        assert_eq!(list_tab(&pane, cx), Some(list.clone()), "the list stays");
        assert_eq!(pane.read(cx).items_len(), 2);
    });
}

#[gpui::test]
async fn each_sort_command_orders_the_rows_and_marks_the_header(cx: &mut TestAppContext) {
    let mut env = setup(cx, true).await;
    let list = env.list();
    env.run(scratch::SortByCreated);
    assert_eq!(
        env.previews(&list),
        strings(&["charlie note", "bravo note", "alpha note edited"])
    );
    assert_eq!(
        env.header(&list),
        strings(&["Note", "Created ▼", "Modified"])
    );
    env.run(scratch::SortByLastOpened);
    assert_eq!(
        env.previews(&list),
        strings(&["bravo note", "alpha note edited", "charlie note"])
    );
    assert_eq!(
        env.header(&list),
        strings(&["Note", "Created", "Modified", "Last opened ▼"])
    );
    env.run(scratch::SortByModified);
    assert_eq!(
        env.previews(&list),
        strings(&["alpha note edited", "charlie note", "bravo note"])
    );
    assert_eq!(
        env.header(&list),
        strings(&["Note", "Created", "Modified ▼"])
    );
}

#[gpui::test]
async fn a_prefix_argument_reverses_and_none_clears_it(cx: &mut TestAppContext) {
    let mut env = setup(cx, true).await;
    let list = env.list();
    // The prefix argument is typed in an editor.
    env.run(scratch::New);
    env.cx.simulate_keystrokes("ctrl-u f1");
    env.cx.run_until_parked();
    assert_eq!(
        env.previews(&list),
        strings(&["alpha note edited", "bravo note", "charlie note"])
    );
    assert_eq!(
        env.header(&list),
        strings(&["Note", "Created ▲", "Modified"])
    );
    env.cx.simulate_keystrokes("f1");
    env.cx.run_until_parked();
    assert_eq!(
        env.previews(&list),
        strings(&["charlie note", "bravo note", "alpha note edited"])
    );
    assert_eq!(
        env.header(&list),
        strings(&["Note", "Created ▼", "Modified"])
    );
}

#[gpui::test]
async fn the_choice_survives_reopening_the_store(cx: &mut TestAppContext) {
    let mut env = setup(cx, true).await;
    env.list();
    env.run(scratch::SortByLastOpened);
    let wanted = SortChoice {
        by: SortKey::Opened,
        reversed: false,
    };
    let bytes = std::fs::read(env.dirs.index_path()).expect("the index is saved");
    assert_eq!(Index::parse(&bytes).unwrap().sort, wanted);
    let (store, _) = NoteStore::open(env.dirs.clone(), env.clock.clone()).expect("it reopens");
    assert_eq!(store.sort(), wanted);
}

#[gpui::test]
async fn the_prompt_offers_three_choices_with_the_current_one_as_default(cx: &mut TestAppContext) {
    let mut env = setup(cx, true).await;
    let list = env.list();
    assert_eq!(SORT_CHOICES, ["created", "modified", "last opened"]);
    env.run(scratch::SortByLastOpened);

    let notes = env
        .cx
        .read(|cx| crate::ScratchNotes::global(cx).expect("the registry exists"));
    let handle = env
        .workspace
        .update_in(&mut env.cx, |workspace, window, cx| {
            ask_sort(workspace, notes, SortKey::Opened, false, window, cx)
        });
    env.cx.run_until_parked();
    env.cx.read(|cx| {
        assert!(handle.is_open());
        assert_eq!(handle.selected_index(cx), Some(2));
        let value = handle.selected(cx).expect("a row is selected");
        assert_eq!(value.downcast_ref::<SortKey>(), Some(&SortKey::Opened));
    });
    env.run(minibuffer::Cancel);

    // Through the command: the default is the sort in force, and confirming keeps it.
    env.run(scratch::Sort);
    let prompt = env
        .cx
        .read(|cx| env.workspace.read(cx).active_modal::<SessionView>(cx))
        .expect("the prompt is open");
    env.cx.read(|cx| {
        assert_eq!(prompt.read(cx).prompt_text(), "Sort scratch notes by: ");
    });
    env.run(minibuffer::Confirm);
    assert_eq!(
        env.header(&list),
        strings(&["Note", "Created", "Modified", "Last opened ▼"])
    );
}

#[gpui::test]
async fn refresh_picks_up_a_note_file_added_to_the_folder(cx: &mut TestAppContext) {
    let mut env = setup(cx, true).await;
    let list = env.list();
    assert_eq!(env.previews(&list).len(), 3);
    let added = id("20260304-160000-zzzz");
    std::fs::write(env.dirs.note_path(&added), "zulu note").expect("the file is written");
    env.run(scratch_list::Refresh);
    let previews = env.previews(&list);
    assert_eq!(previews.len(), 4);
    assert!(previews.contains(&"zulu note".to_string()), "{previews:?}");
}

#[gpui::test]
async fn with_no_notes_the_list_says_so(cx: &mut TestAppContext) {
    let mut env = setup(cx, false).await;
    let list = env.list();
    env.cx.read(|cx| {
        let model = list.read(cx).model().expect("the list is loaded");
        assert!(model.rows.is_empty());
        assert_eq!(
            model.empty.as_deref(),
            Some("No scratch notes. C-c s n creates one.")
        );
    });
}

#[gpui::test]
async fn the_list_tab_reports_scratch_list_mode(cx: &mut TestAppContext) {
    let mut env = setup(cx, true).await;
    let list = env.list();
    let mode = env.cx.read(|cx| {
        workspace::item::ItemHandle::major_mode(&list, cx)
            .as_str()
            .to_string()
    });
    assert_eq!(mode, "scratch-list-mode");
}

//! Tests of the hidden buffer limits: the question about hidden live buffers, with a test buffer
//! kind, and the release of hidden clean file buffers, with files on a fake disk.

use std::{
    cell::Cell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use anyhow::Result;
use bongos_buffers_core::live::{self, BufferKind};
use bongos_buffers_model::{BufferId, KillCheck, ModeName, RestoreRecord, ShowRule};
use bongos_minibuffer::ReadKeyView;
use editor::{Editor, MultiBufferOffset, SelectionEffects, ToOffset as _};
use gpui::{
    AnyWindowHandle, App, AppContext as _, BorrowAppContext as _, Context, Entity, EventEmitter,
    FocusHandle, Focusable, IntoElement, Render, SharedString, Task, TestAppContext, Window,
    WindowHandle,
};
use project::Project;
use serde_json::json;
use settings::SettingsStore;
use workspace::{
    AppState, MultiWorkspace, OpenOptions, Pane, SaveIntent, Workspace,
    item::{Item, ItemHandle},
};

use crate::kinds::file;
use crate::limit::{limit_question, times_asked};

/// A test buffer whose process may start while it is hidden.
struct State {
    name: String,
    live: Cell<bool>,
    kills: Cell<usize>,
}

struct TestKind(Rc<State>);

struct TestView {
    focus_handle: FocusHandle,
    name: SharedString,
}

impl EventEmitter<()> for TestView {}

impl Focusable for TestView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TestView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

impl Item for TestView {
    type Event = ();

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        self.name.clone()
    }
}

impl BufferKind for TestKind {
    fn kind_name(&self) -> &'static str {
        "test"
    }

    fn name(&self, _: &App) -> SharedString {
        self.0.name.clone().into()
    }

    fn major_mode(&self, _: &App) -> ModeName {
        ModeName::new("test-mode")
    }

    fn show_rule(&self) -> ShowRule {
        ShowRule::Twice
    }

    fn new_view(
        &self,
        _: &Entity<Workspace>,
        _: &mut Window,
        cx: &mut App,
    ) -> Option<Box<dyn ItemHandle>> {
        let name = self.0.name.clone().into();
        Some(Box::new(cx.new(|cx| TestView {
            focus_handle: cx.focus_handle(),
            name,
        })))
    }

    fn kill_check(&self, _: &App) -> KillCheck {
        // Not mid-turn: the kill asks nothing more.
        KillCheck::Clean
    }

    fn kill(&self, _: &mut Window, _: &mut App) -> Task<Result<()>> {
        self.0.kills.set(self.0.kills.get() + 1);
        Task::ready(Ok(()))
    }

    fn has_live_process(&self, _: &App) -> bool {
        self.0.live.get()
    }

    fn restore_record(&self, _: &App) -> Option<RestoreRecord> {
        None
    }
}

/// Installs everything the limits need, with buffers on and `keep_parsed_hidden_files` as given.
fn init_test(cx: &mut TestAppContext, keep_parsed: usize) -> Arc<AppState> {
    let params = cx.update(|cx| {
        let params = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_minibuffer::init(cx);
        bongos_emacs::init(cx);
        bongos_navigation::init(cx);
        bongos_buffers_core::init(cx);
        crate::init(cx);
        params
    });
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content
                    .buffers
                    .get_or_insert_default()
                    .keep_parsed_hidden_files = Some(keep_parsed);
            });
        });
    });
    params
}

async fn open_window(
    params: &AppState,
    roots: &[&Path],
    cx: &mut TestAppContext,
) -> (AnyWindowHandle, Entity<Workspace>) {
    let project = Project::test(params.fs.clone(), roots.iter().copied(), cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace");
    let window: AnyWindowHandle = window.into();
    in_window(cx, window, |window, cx| {
        let pane = workspace.read(cx).active_pane().clone();
        window.focus(&pane.focus_handle(cx), cx);
    });
    (window, workspace)
}

fn in_window<R>(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    f: impl FnOnce(&mut Window, &mut App) -> R,
) -> R {
    let result = cx
        .update_window(window, |_, window, cx| f(window, cx))
        .expect("the window is open");
    cx.run_until_parked();
    result
}

fn active_pane(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> Entity<Pane> {
    workspace.read_with(cx, |workspace, _| workspace.active_pane().clone())
}

fn state(name: &str, live: bool) -> Rc<State> {
    Rc::new(State {
        name: name.to_string(),
        live: Cell::new(live),
        kills: Cell::new(0),
    })
}

/// Registers a buffer that no pane shows.
fn register(state: &Rc<State>, cx: &mut TestAppContext) -> BufferId {
    let kind: Rc<dyn BufferKind> = Rc::new(TestKind(state.clone()));
    cx.update(|cx| live::register(kind, None, cx))
        .expect("registry installed")
}

/// Registers `count` hidden buffers with live processes, `p1` the oldest.
fn hidden_live(count: usize, cx: &mut TestAppContext) -> Vec<(Rc<State>, BufferId)> {
    (1..=count)
        .map(|n| {
            let state = state(&format!("p{n}"), true);
            let id = register(&state, cx);
            (state, id)
        })
        .collect()
}

/// Switches `pane` to buffer `id`.
fn switch(
    id: BufferId,
    workspace: &Entity<Workspace>,
    pane: &Entity<Pane>,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) {
    in_window(cx, window, |window, cx| {
        live::show(id, workspace, pane, window, cx)
    });
}

/// The question the workspace asks now.
fn prompt(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> Option<String> {
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_modal::<ReadKeyView>(cx)
            .map(|view| view.read(cx).prompt_text().to_string())
    })
}

fn answer(window: AnyWindowHandle, keys: &str, cx: &mut TestAppContext) {
    cx.simulate_keystrokes(window, keys);
    cx.run_until_parked();
}

fn alive(id: BufferId, cx: &mut TestAppContext) -> bool {
    cx.update(|cx| live::list(cx).iter().any(|row| row.id == id))
}

fn asked(cx: &mut TestAppContext) -> usize {
    cx.update(|cx| times_asked(cx))
}

/// A window whose pane shows `main`, with two shown buffers to switch between.
async fn window_with_buffers(
    cx: &mut TestAppContext,
) -> (
    AnyWindowHandle,
    Entity<Workspace>,
    Entity<Pane>,
    [BufferId; 2],
) {
    let params = init_test(cx, 32);
    let (window, workspace) = open_window(&params, &[], cx).await;
    let pane = active_pane(&workspace, cx);
    let main = register(&state("main", false), cx);
    let other = register(&state("other", false), cx);
    switch(other, &workspace, &pane, window, cx);
    switch(main, &workspace, &pane, window, cx);
    (window, workspace, pane, [main, other])
}

/// Nine hidden live buffers and a switch: the question about the oldest is open.
async fn nine_hidden_asked(
    cx: &mut TestAppContext,
) -> (
    AnyWindowHandle,
    Entity<Workspace>,
    Entity<Pane>,
    [BufferId; 2],
    Vec<(Rc<State>, BufferId)>,
) {
    let (window, workspace, pane, shown) = window_with_buffers(cx).await;
    let live = hidden_live(9, cx);
    switch(shown[1], &workspace, &pane, window, cx);
    assert_eq!(
        prompt(&workspace, cx).as_deref(),
        Some(limit_question(9, 8, "p1").as_str())
    );
    (window, workspace, pane, shown, live)
}

#[gpui::test]
async fn nine_hidden_live_buffers_ask_once_to_kill_the_oldest(cx: &mut TestAppContext) {
    let (window, workspace, pane, shown, live) = nine_hidden_asked(cx).await;
    assert_eq!(asked(cx), 1);
    // Two more switches in one turn while it is open ask nothing more.
    in_window(cx, window, |window, cx| {
        live::show(shown[0], &workspace, &pane, window, cx);
        live::show(shown[1], &workspace, &pane, window, cx);
    });
    assert_eq!(asked(cx), 1);
    assert!(live.iter().all(|(state, _)| state.kills.get() == 0));
}

#[gpui::test]
async fn two_switches_in_one_turn_ask_once(cx: &mut TestAppContext) {
    let (window, workspace, pane, shown) = window_with_buffers(cx).await;
    hidden_live(9, cx);
    in_window(cx, window, |window, cx| {
        live::show(shown[1], &workspace, &pane, window, cx);
        live::show(shown[0], &workspace, &pane, window, cx);
    });
    assert_eq!(asked(cx), 1);
    assert_eq!(
        prompt(&workspace, cx).as_deref(),
        Some(limit_question(9, 8, "p1").as_str())
    );
}

#[gpui::test]
async fn a_question_whose_window_closed_is_asked_again(cx: &mut TestAppContext) {
    let params = init_test(cx, 32);
    let (window, workspace) = open_window(&params, &[], cx).await;
    let pane = active_pane(&workspace, cx);
    let main = register(&state("main", false), cx);
    let other = register(&state("other", false), cx);
    switch(other, &workspace, &pane, window, cx);
    switch(main, &workspace, &pane, window, cx);
    hidden_live(9, cx);
    switch(other, &workspace, &pane, window, cx);
    assert_eq!(asked(cx), 1);
    assert!(prompt(&workspace, cx).is_some());

    // The window closes with the question open, so it is never answered.
    cx.update_window(window, |_, window, _| window.remove_window())
        .expect("the window is open");
    cx.run_until_parked();
    drop((workspace, pane));

    let (window, workspace) = open_window(&params, &[], cx).await;
    let pane = active_pane(&workspace, cx);
    switch(main, &workspace, &pane, window, cx);
    assert_eq!(asked(cx), 2);
    assert_eq!(
        prompt(&workspace, cx).as_deref(),
        Some(limit_question(9, 8, "p1").as_str())
    );
}

#[gpui::test]
async fn under_the_limit_nothing_is_asked(cx: &mut TestAppContext) {
    let (window, workspace, pane, shown) = window_with_buffers(cx).await;
    hidden_live(8, cx);
    switch(shown[1], &workspace, &pane, window, cx);
    switch(shown[0], &workspace, &pane, window, cx);
    assert_eq!(prompt(&workspace, cx), None);
    assert_eq!(asked(cx), 0);
}

#[gpui::test]
async fn yes_kills_the_oldest(cx: &mut TestAppContext) {
    let (window, workspace, _, _, live) = nine_hidden_asked(cx).await;
    answer(window, "y", cx);
    assert_eq!(prompt(&workspace, cx), None);
    assert_eq!(live[0].0.kills.get(), 1);
    assert!(!alive(live[0].1, cx));
    assert!(live[1..].iter().all(|(state, id)| {
        state.kills.get() == 0 && cx.update(|cx| live::list(cx).iter().any(|row| row.id == *id))
    }));
}

#[gpui::test]
async fn no_is_not_asked_again_until_a_tenth_live_buffer_appears(cx: &mut TestAppContext) {
    let (window, workspace, pane, shown, live) = nine_hidden_asked(cx).await;
    answer(window, "n", cx);
    assert_eq!(prompt(&workspace, cx), None);
    switch(shown[0], &workspace, &pane, window, cx);
    switch(shown[1], &workspace, &pane, window, cx);
    assert_eq!(prompt(&workspace, cx), None);
    assert_eq!(asked(cx), 1);

    register(&state("p10", true), cx);
    switch(shown[0], &workspace, &pane, window, cx);
    assert_eq!(
        prompt(&workspace, cx).as_deref(),
        Some(limit_question(10, 8, "p1").as_str())
    );
    assert_eq!(asked(cx), 2);
    assert!(live.iter().all(|(state, _)| state.kills.get() == 0));
}

#[gpui::test]
async fn a_buffer_that_turns_live_while_hidden_counts(cx: &mut TestAppContext) {
    let (window, workspace, pane, shown) = window_with_buffers(cx).await;
    hidden_live(8, cx);
    let idle = state("idle", false);
    register(&idle, cx);
    switch(shown[1], &workspace, &pane, window, cx);
    assert_eq!(prompt(&workspace, cx), None);

    idle.live.set(true);
    switch(shown[0], &workspace, &pane, window, cx);
    assert_eq!(
        prompt(&workspace, cx).as_deref(),
        Some(limit_question(9, 8, "p1").as_str())
    );
}

/// A window on `/root` with `a.kt` and `b.kt` where no hidden clean file keeps its parsed state.
async fn file_window(
    cx: &mut TestAppContext,
) -> (Arc<AppState>, AnyWindowHandle, Entity<Workspace>) {
    let params = init_test(cx, 0);
    params
        .fs
        .as_fake()
        .insert_tree(
            "/root",
            json!({ "a.kt": "fun a() {}\n", "b.kt": "fun b() {}\n", "c.kt": "fun c() {}\n" }),
        )
        .await;
    let (window, workspace) = open_window(&params, &[Path::new("/root")], cx).await;
    (params, window, workspace)
}

async fn open(
    name: &str,
    workspace: &Entity<Workspace>,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) -> Entity<Editor> {
    let path = PathBuf::from("/root").join(name);
    let task = in_window(cx, window, |window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_abs_path(path, OpenOptions::default(), window, cx)
        })
    });
    let item = task.await.expect("the file opens");
    cx.run_until_parked();
    item.downcast::<Editor>()
        .expect("a file opens in an editor")
}

fn id_of(editor: &Entity<Editor>, cx: &mut TestAppContext) -> BufferId {
    cx.update(|cx| live::id_for_item(editor, cx))
        .expect("the file is a buffer")
}

/// Closes the tab of `editor`, which hides its buffer.
async fn close(
    editor: &Entity<Editor>,
    pane: &Entity<Pane>,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) {
    let item_id = editor.item_id();
    let closing = in_window(cx, window, |window, cx| {
        pane.update(cx, |pane, cx| {
            pane.close_item_by_id(item_id, SaveIntent::Close, window, cx)
        })
    });
    closing.await.expect("the tab closes");
    cx.run_until_parked();
}

/// The text and cursor offset of the editor `pane` shows.
fn shown_text_and_cursor(pane: &Entity<Pane>, cx: &mut TestAppContext) -> (String, usize) {
    cx.update(|cx| {
        let editor = pane
            .read(cx)
            .active_item()
            .and_then(|item| item.downcast::<Editor>())
            .expect("an editor is shown");
        let editor = editor.read(cx);
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let cursor = editor
            .selections
            .newest_anchor()
            .head()
            .to_offset(&snapshot)
            .0;
        (snapshot.text(), cursor)
    })
}

/// Opens `a.kt` with its cursor at 4, hides it and switches to `b.kt`, which releases `a.kt`.
async fn release_a(
    cx: &mut TestAppContext,
) -> (Arc<AppState>, AnyWindowHandle, Entity<Workspace>, BufferId) {
    let (params, window, workspace) = file_window(cx).await;
    let pane = active_pane(&workspace, cx);
    let editor = open("a.kt", &workspace, window, cx).await;
    let id = id_of(&editor, cx);
    in_window(cx, window, |window, cx| {
        editor.update(cx, |editor, cx| {
            editor.change_selections(SelectionEffects::no_scroll(), window, cx, |selections| {
                selections.select_ranges([MultiBufferOffset(4)..MultiBufferOffset(4)])
            })
        })
    });
    let buffer = cx.update(|cx| {
        editor
            .read(cx)
            .buffer()
            .read(cx)
            .as_singleton()
            .expect("singleton")
            .downgrade()
    });
    close(&editor, &pane, window, cx).await;
    drop(editor);
    open("b.kt", &workspace, window, cx).await;
    assert!(!cx.update(|cx| file::is_parsed(id, cx)));
    assert!(buffer.upgrade().is_none(), "the buffer is released");
    let rows = cx.update(|cx| live::list(cx));
    let row = rows.iter().find(|row| row.id == id).expect("still listed");
    assert_eq!(row.name.as_ref(), "a.kt");
    assert!(row.shown_in.is_empty());
    (params, window, workspace, id)
}

fn show_in_active_pane(
    id: BufferId,
    workspace: &Entity<Workspace>,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) -> Entity<Pane> {
    let pane = active_pane(workspace, cx);
    switch(id, workspace, &pane, window, cx);
    pane
}

#[gpui::test]
async fn a_released_clean_file_reloads_with_its_cursor_offset(cx: &mut TestAppContext) {
    let (_, window, workspace, id) = release_a(cx).await;
    let pane = show_in_active_pane(id, &workspace, window, cx);
    assert!(cx.update(|cx| file::is_parsed(id, cx)));
    assert_eq!(
        shown_text_and_cursor(&pane, cx),
        ("fun a() {}\n".to_string(), 4)
    );
    // Still one entry for the file.
    let rows = cx.update(|cx| live::list(cx));
    assert_eq!(rows.iter().filter(|row| row.name == "a.kt").count(), 1);
}

#[gpui::test]
async fn a_file_changed_on_disk_while_released_shows_the_new_text(cx: &mut TestAppContext) {
    let (params, window, workspace, id) = release_a(cx).await;
    params
        .fs
        .as_fake()
        .insert_file("/root/a.kt", b"fun changed() {}\n".to_vec())
        .await;
    cx.run_until_parked();
    let pane = show_in_active_pane(id, &workspace, window, cx);
    assert_eq!(
        shown_text_and_cursor(&pane, cx),
        ("fun changed() {}\n".to_string(), 4)
    );
}

#[gpui::test]
async fn a_dirty_file_is_never_released(cx: &mut TestAppContext) {
    let (_, window, workspace) = file_window(cx).await;
    let pane = active_pane(&workspace, cx);
    let editor = open("a.kt", &workspace, window, cx).await;
    let id = id_of(&editor, cx);
    in_window(cx, window, |window, cx| {
        editor.update(cx, |editor, cx| editor.insert("// x\n", window, cx))
    });
    close(&editor, &pane, window, cx).await;
    drop(editor);
    open("b.kt", &workspace, window, cx).await;
    assert!(cx.update(|cx| file::is_parsed(id, cx)));
    let rows = cx.update(|cx| live::list(cx));
    let row = rows.iter().find(|row| row.id == id).expect("still listed");
    assert!(row.dirty);
    assert!(row.shown_in.is_empty());
    let pane = show_in_active_pane(id, &workspace, window, cx);
    assert_eq!(shown_text_and_cursor(&pane, cx).0, "// x\nfun a() {}\n");
}

#[gpui::test]
async fn a_late_reload_does_not_take_back_a_pane_switched_away(cx: &mut TestAppContext) {
    let (_, window, workspace, id) = release_a(cx).await;
    let pane = active_pane(&workspace, cx);
    let other = register(&state("other", false), cx);
    // The pane moves on before the released file finishes loading.
    in_window(cx, window, |window, cx| {
        live::show(id, &workspace, &pane, window, cx);
        live::show(other, &workspace, &pane, window, cx);
    });
    cx.run_until_parked();
    let shown = cx.update(|cx| {
        pane.read(cx)
            .active_item()
            .map(|item| item.tab_content_text(0, cx))
    });
    assert_eq!(shown.as_deref(), Some("other"));
}

#[gpui::test]
async fn the_last_of_two_released_files_shown_in_one_pane_wins(cx: &mut TestAppContext) {
    let (_, window, workspace) = file_window(cx).await;
    let pane = active_pane(&workspace, cx);
    let a_editor = open("a.kt", &workspace, window, cx).await;
    let a = id_of(&a_editor, cx);
    // Holding `a.kt`'s text keeps it open in the project, so its reload ends before `b.kt`'s.
    let a_text = cx.update(|cx| {
        a_editor
            .read(cx)
            .buffer()
            .read(cx)
            .as_singleton()
            .expect("singleton")
    });
    close(&a_editor, &pane, window, cx).await;
    drop(a_editor);
    let b_editor = open("b.kt", &workspace, window, cx).await;
    let b = id_of(&b_editor, cx);
    close(&b_editor, &pane, window, cx).await;
    drop(b_editor);
    open("c.kt", &workspace, window, cx).await;
    assert!(!cx.update(|cx| file::is_parsed(a, cx) || file::is_parsed(b, cx)));
    in_window(cx, window, |window, cx| {
        live::show(a, &workspace, &pane, window, cx);
        live::show(b, &workspace, &pane, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(shown_text_and_cursor(&pane, cx).0, "fun b() {}\n");
    drop(a_text);
}

#[gpui::test]
async fn an_updated_row_fact_runs_no_limit_check(cx: &mut TestAppContext) {
    let (window, workspace, pane, shown) = window_with_buffers(cx).await;
    let hidden = hidden_live(9, cx);
    // Quiet while the switch back to the shown buffer happens, then every process starts.
    for (state, _) in &hidden {
        state.live.set(false);
    }
    switch(shown[0], &workspace, &pane, window, cx);
    for (state, _) in &hidden {
        state.live.set(true);
    }
    assert_eq!(asked(cx), 0);
    let emit = |event: live::LiveBuffersEvent, cx: &mut TestAppContext| {
        cx.update(|cx| {
            let registry = live::LiveBuffers::global(cx).expect("registry installed");
            registry.update(cx, |_, cx| cx.emit(event));
        });
        cx.run_until_parked();
    };
    emit(live::LiveBuffersEvent::Updated(shown[0]), cx);
    assert_eq!(asked(cx), 0, "an update is not a switch");
    // The same event as a switch does ask, so the check above could have failed.
    emit(live::LiveBuffersEvent::Changed(shown[0]), cx);
    assert_eq!(asked(cx), 1);
}

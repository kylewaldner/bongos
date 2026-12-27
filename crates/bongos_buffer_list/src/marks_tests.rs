//! Tests of the marks of the buffer list (`d`, `s`, `u`) and of running them (`x`), with the
//! kill handler of the buffers crate and a test buffer kind.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use anyhow::{Result, anyhow};
use bongos_buffer_list_model::{Line, Mark};
use bongos_buffers::kill::modified_question;
use bongos_buffers_core::live::{self, BufferKind};
use bongos_buffers_model::{BufferId, KillCheck, ModeName, RestoreRecord, ShowRule};
use bongos_minibuffer::ReadKeyView;
use futures::channel::oneshot;
use gpui::{
    Action, AnyWindowHandle, App, AppContext as _, BorrowAppContext as _, Context, Entity,
    EventEmitter, FocusHandle, Focusable, IntoElement, Render, SharedString, Task, TestAppContext,
    Window,
};
use project::Project;
use theme::LoadThemes;
use workspace::{
    AppState, MinibufferRouting, Workspace,
    item::{Item, ItemHandle, SaveOptions},
};

use crate::view_tests::{open_list, open_window};
use crate::*;

/// The shared state of a test buffer: what it would lose and what was done to it.
pub(crate) struct State {
    name: &'static str,
    modified: Cell<bool>,
    live: Option<&'static str>,
    saves: Cell<usize>,
    kills: Cell<usize>,
    fail_save: Cell<bool>,
    fail_kill: Cell<bool>,
    /// A save that waits until the sender of this is used or dropped.
    gate: RefCell<Option<oneshot::Receiver<()>>>,
}

pub(crate) fn state(name: &'static str) -> Rc<State> {
    Rc::new(State {
        name,
        modified: Cell::new(false),
        live: None,
        saves: Cell::new(0),
        kills: Cell::new(0),
        fail_save: Cell::new(false),
        fail_kill: Cell::new(false),
        gate: RefCell::new(None),
    })
}

fn modified(name: &'static str) -> Rc<State> {
    let state = state(name);
    state.modified.set(true);
    state
}

fn live_process(name: &'static str, reason: &'static str) -> Rc<State> {
    let mut state = Rc::into_inner(state(name)).expect("a new state");
    state.live = Some(reason);
    Rc::new(state)
}

/// Makes the next save of `state` wait; the returned sender lets it end.
fn gate(state: &Rc<State>) -> oneshot::Sender<()> {
    let (sender, receiver) = oneshot::channel();
    *state.gate.borrow_mut() = Some(receiver);
    sender
}

pub(crate) struct TestKind(pub(crate) Rc<State>);

struct TestView {
    focus_handle: FocusHandle,
    state: Rc<State>,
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
        self.state.name.into()
    }

    fn is_dirty(&self, _: &App) -> bool {
        self.state.modified.get()
    }

    fn can_save(&self, _: &App) -> bool {
        true
    }

    fn save(
        &mut self,
        _: SaveOptions,
        _: Entity<Project>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        if self.state.fail_save.get() {
            return Task::ready(Err(anyhow!("the disk is full")));
        }
        let state = self.state.clone();
        let gate = state.gate.borrow_mut().take();
        cx.spawn(async move |_, _| {
            if let Some(gate) = gate {
                gate.await.ok();
            }
            state.saves.set(state.saves.get() + 1);
            state.modified.set(false);
            Ok(())
        })
    }
}

impl BufferKind for TestKind {
    fn kind_name(&self) -> &'static str {
        "test"
    }

    fn name(&self, _: &App) -> SharedString {
        self.0.name.into()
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
        let state = self.0.clone();
        Some(Box::new(cx.new(|cx| TestView {
            focus_handle: cx.focus_handle(),
            state,
        })))
    }

    fn kill_check(&self, _: &App) -> KillCheck {
        if self.0.modified.get() {
            KillCheck::Modified
        } else if let Some(reason) = self.0.live {
            KillCheck::Live(reason.to_string())
        } else {
            KillCheck::Clean
        }
    }

    fn kill(&self, _: &mut Window, _: &mut App) -> Task<Result<()>> {
        if self.0.fail_kill.get() {
            return Task::ready(Err(anyhow!("the process will not stop")));
        }
        self.0.kills.set(self.0.kills.get() + 1);
        Task::ready(Ok(()))
    }

    fn has_live_process(&self, _: &App) -> bool {
        self.0.live.is_some()
    }

    fn restore_record(&self, _: &App) -> Option<RestoreRecord> {
        None
    }
}

/// Installs the registry, the kill handler, the minibuffer and the list, and collects the
/// messages of the echo area.
pub(crate) fn init_test(cx: &mut TestAppContext) -> Rc<RefCell<Vec<String>>> {
    cx.update(|cx| {
        AppState::test(cx);
        theme_settings::init(LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_minibuffer::init(cx);
        bongos_emacs::init(cx);
        bongos_navigation::init(cx);
        bongos_buffers_core::init(cx);
        bongos_buffers::init(cx);
        crate::init(cx);
    });
    let messages = Rc::new(RefCell::new(Vec::new()));
    cx.update(|cx| {
        let messages = messages.clone();
        cx.update_global::<MinibufferRouting, _>(|routing, _| {
            routing.set_message_hook(Some(Rc::new(move |_, _, text, _| {
                messages.borrow_mut().push(text.to_string());
                true
            })));
        });
    });
    messages
}

pub(crate) fn register(state: &Rc<State>, cx: &mut TestAppContext) -> BufferId {
    let kind: Rc<dyn BufferKind> = Rc::new(TestKind(state.clone()));
    cx.update(|cx| live::register(kind, None, cx))
        .expect("the registry is installed")
}

/// Shows buffer `id` in the active pane.
fn show(
    id: BufferId,
    workspace: &Entity<Workspace>,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) {
    cx.update_window(window, |_, window, cx| {
        let pane = workspace.read(cx).active_pane().clone();
        live::show(id, workspace, &pane, window, cx);
    })
    .expect("the window is open");
    cx.run_until_parked();
}

/// A window with the list open and focused, and the list's view.
pub(crate) async fn list_window(
    cx: &mut TestAppContext,
) -> (AnyWindowHandle, Entity<Workspace>, Entity<BufferListView>) {
    let (window, workspace) = open_window(cx).await;
    let window: AnyWindowHandle = window.into();
    let view = open_list(&workspace, window, cx);
    focus_list(&view, window, cx);
    (window, workspace, view)
}

fn focus_list(view: &Entity<BufferListView>, window: AnyWindowHandle, cx: &mut TestAppContext) {
    cx.update_window(window, |_, window, cx| {
        let handle = view.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    })
    .expect("the window is open");
    cx.run_until_parked();
}

pub(crate) fn dispatch(action: impl Action, window: AnyWindowHandle, cx: &mut TestAppContext) {
    cx.update_window(window, |_, window, cx| {
        window.draw(cx).clear();
        window.dispatch_action(action.boxed_clone(), cx);
    })
    .expect("the window is open");
    cx.run_until_parked();
}

pub(crate) fn model(
    view: &Entity<BufferListView>,
    cx: &mut TestAppContext,
) -> Entity<BufferListModel> {
    cx.update(|cx| view.read(cx).model().clone())
}

fn set_mark(view: &Entity<BufferListView>, ids: &[BufferId], mark: Mark, cx: &mut TestAppContext) {
    let model = model(view, cx);
    model.update(cx, |model, cx| model.set_marks(ids, Some(mark), cx));
    cx.run_until_parked();
}

fn mark_of(view: &Entity<BufferListView>, id: BufferId, cx: &mut TestAppContext) -> Option<Mark> {
    cx.update(|cx| {
        view.read(cx)
            .model()
            .read(cx)
            .state()
            .marks
            .get(&id)
            .copied()
    })
}

pub(crate) fn mark_count(view: &Entity<BufferListView>, cx: &mut TestAppContext) -> usize {
    cx.update(|cx| view.read(cx).model().read(cx).state().marks.len())
}

fn running(model: &Entity<BufferListModel>, cx: &mut TestAppContext) -> bool {
    cx.update(|cx| model.read(cx).is_running())
}

fn alive(id: BufferId, cx: &mut TestAppContext) -> bool {
    cx.update(|cx| live::row(id, cx).is_some())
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

fn active_buffer(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> Option<BufferId> {
    cx.update(|cx| {
        let item = workspace.read(cx).active_pane().read(cx).active_item()?;
        live::id_for_item(item.as_ref(), cx)
    })
}

/// Moves the cursor down until it is on the row of `id`.
fn go_to(
    id: BufferId,
    view: &Entity<BufferListView>,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) {
    for _ in 0..20 {
        if cx.update(|cx| view.read(cx).cursor_row()) == Some(id) {
            return;
        }
        dispatch(Next, window, cx);
    }
    panic!("the cursor never reached the row");
}

/// Moves the cursor with Next and Previous until it is on `line`.
fn go_to_line(
    line: usize,
    view: &Entity<BufferListView>,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) {
    for _ in 0..40 {
        let at = cursor(view, cx);
        if at == line {
            return;
        }
        if at < line {
            dispatch(Next, window, cx);
        } else {
            dispatch(Previous, window, cx);
        }
    }
    panic!("the cursor never reached line {line}");
}

fn cursor(view: &Entity<BufferListView>, cx: &mut TestAppContext) -> usize {
    cx.update(|cx| view.read(cx).listing().cursor)
}

#[gpui::test]
async fn d_s_and_u_mark_the_cursor_row_and_move_down(cx: &mut TestAppContext) {
    init_test(cx);
    register(&state("first"), cx);
    register(&state("second"), cx);
    let (window, _, view) = list_window(cx).await;
    // Three rows (two buffers and the list): the top two are never the last line.
    let rows: Vec<BufferId> = cx.update(|cx| {
        view.read(cx)
            .listing()
            .lines
            .iter()
            .filter_map(|line| match line {
                Line::Row { row, .. } => Some(row.id),
                Line::Group { .. } => None,
            })
            .collect()
    });
    assert_eq!(rows.len(), 3);
    let (top, middle) = (rows[0], rows[1]);

    go_to(top, &view, window, cx);
    let line = cursor(&view, cx);
    dispatch(MarkKill, window, cx);
    assert_eq!(mark_of(&view, top, cx), Some(Mark::Kill));
    assert_eq!(cursor(&view, cx), line + 1);
    assert_eq!(cx.update(|cx| view.read(cx).cursor_row()), Some(middle));
    // The listing draws the mark.
    let drawn = cx.update(|cx| {
        view.read(cx)
            .listing()
            .lines
            .iter()
            .find_map(|line| match line {
                Line::Row { row, .. } if row.id == top => Some(row.mark),
                _ => None,
            })
    });
    assert_eq!(drawn, Some(Some(Mark::Kill)));

    dispatch(MarkSave, window, cx);
    assert_eq!(mark_of(&view, middle, cx), Some(Mark::Save));
    assert_eq!(cursor(&view, cx), line + 2);

    dispatch(Previous, window, cx);
    dispatch(Previous, window, cx);
    assert_eq!(cx.update(|cx| view.read(cx).cursor_row()), Some(top));
    dispatch(Unmark, window, cx);
    assert_eq!(mark_of(&view, top, cx), None);
    assert_eq!(mark_of(&view, middle, cx), Some(Mark::Save));
    assert_eq!(cursor(&view, cx), line + 1);
}

#[gpui::test]
async fn a_mark_on_a_group_line_marks_every_row_of_the_group_even_folded(cx: &mut TestAppContext) {
    init_test(cx);
    let first = register(&state("first"), cx);
    let second = register(&state("second"), cx);
    let (window, _, view) = list_window(cx).await;
    let list = cx
        .update(|cx| list_buffer_id(cx))
        .expect("the list is live");

    // Line 0 is the `(no project)` group; fold it, then mark it.
    assert_eq!(cursor(&view, cx), 0);
    dispatch(ToggleFold, window, cx);
    assert_eq!(cursor(&view, cx), 0);
    dispatch(MarkSave, window, cx);
    for id in [first, second, list] {
        assert_eq!(mark_of(&view, id, cx), Some(Mark::Save));
    }

    dispatch(Previous, window, cx);
    assert_eq!(cursor(&view, cx), 0);
    dispatch(Unmark, window, cx);
    assert_eq!(mark_count(&view, cx), 0);
}

#[gpui::test]
async fn x_with_no_marks_echoes_no_marks(cx: &mut TestAppContext) {
    let messages = init_test(cx);
    let (window, workspace, view) = list_window(cx).await;
    dispatch(Execute, window, cx);
    assert!(
        messages.borrow().contains(&NO_MARKS.to_string()),
        "{:?}",
        messages.borrow()
    );
    assert_eq!(prompt(&workspace, cx), None);
    assert!(!running(&model(&view, cx), cx));
}

#[gpui::test]
async fn x_asks_once_per_modified_and_once_per_live_buffer_before_it_kills(
    cx: &mut TestAppContext,
) {
    init_test(cx);
    let clean = state("clean");
    let edited = modified("edited");
    let shell = live_process("*shell*", "make is running");
    let ids = [
        register(&clean, cx),
        register(&edited, cx),
        register(&shell, cx),
    ];
    let (window, workspace, view) = list_window(cx).await;
    let model = model(&view, cx);
    set_mark(&view, &ids, Mark::Kill, cx);

    dispatch(Execute, window, cx);
    let (mut save_questions, mut yes_or_no) = (0, 0);
    for _ in 0..5 {
        let Some(question) = prompt(&workspace, cx) else {
            break;
        };
        if question == modified_question("edited") {
            // Nothing with edits dies before its answer.
            assert!(alive(ids[1], cx));
            assert_eq!(edited.kills.get(), 0);
            save_questions += 1;
            answer(window, "d", cx);
        } else {
            assert_eq!(question, "make is running; kill buffer anyway? ");
            assert!(alive(ids[2], cx));
            assert_eq!(shell.kills.get(), 0);
            yes_or_no += 1;
            answer(window, "y", cx);
        }
    }
    assert_eq!((save_questions, yes_or_no), (1, 1));
    assert_eq!(prompt(&workspace, cx), None);
    for id in ids {
        assert!(!alive(id, cx));
    }
    assert_eq!(
        [clean.kills.get(), edited.kills.get(), shell.kills.get()],
        [1, 1, 1]
    );
    // Discarded, not saved.
    assert_eq!(edited.saves.get(), 0);
    assert_eq!(mark_count(&view, cx), 0);
    assert!(!running(&model, cx));
    // The list keeps the focus after the kills, as ibuffer does.
    let focused = window
        .update(cx, |_, window, cx| {
            view.read(cx).focus_handle(cx).is_focused(window)
        })
        .unwrap();
    assert!(focused);
}

#[gpui::test]
async fn a_cancel_stops_the_kill_and_keeps_the_remaining_marks(cx: &mut TestAppContext) {
    init_test(cx);
    let edited = modified("edited");
    let shell = live_process("*shell*", "make is running");
    let ids = [register(&edited, cx), register(&shell, cx)];
    let (window, workspace, view) = list_window(cx).await;
    let model = model(&view, cx);
    set_mark(&view, &ids, Mark::Kill, cx);

    dispatch(Execute, window, cx);
    let question = prompt(&workspace, cx).expect("the first question");
    if question == modified_question("edited") {
        answer(window, "c", cx);
    } else {
        answer(window, "n", cx);
    }
    // The cancel stops the kill: no second question.
    assert_eq!(prompt(&workspace, cx), None);
    for id in ids {
        assert!(alive(id, cx));
        assert_eq!(mark_of(&view, id, cx), Some(Mark::Kill));
    }
    assert_eq!([edited.kills.get(), shell.kills.get()], [0, 0]);
    assert!(edited.modified.get());
    assert!(!running(&model, cx));
}

#[gpui::test]
async fn s_saves_a_file_buffer_with_no_question(cx: &mut TestAppContext) {
    init_test(cx);
    let edited = modified("edited.rs");
    let id = register(&edited, cx);
    let (window, workspace, view) = list_window(cx).await;
    let model = model(&view, cx);
    show(id, &workspace, window, cx);
    let list = cx
        .update(|cx| list_buffer_id(cx))
        .expect("the list is live");
    show(list, &workspace, window, cx);
    focus_list(&view, window, cx);
    set_mark(&view, &[id], Mark::Save, cx);

    dispatch(Execute, window, cx);
    assert_eq!(prompt(&workspace, cx), None);
    assert_eq!(edited.saves.get(), 1);
    assert!(!edited.modified.get());
    assert!(alive(id, cx));
    assert_eq!(mark_of(&view, id, cx), None);
    assert!(!running(&model, cx));
}

#[gpui::test]
async fn a_failed_save_keeps_its_mark_and_the_kills_still_run(cx: &mut TestAppContext) {
    let messages = init_test(cx);
    let failing = modified("full.rs");
    failing.fail_save.set(true);
    let clean = state("clean");
    let failing_id = register(&failing, cx);
    let clean_id = register(&clean, cx);
    let (window, workspace, view) = list_window(cx).await;
    let model = model(&view, cx);
    show(failing_id, &workspace, window, cx);
    let list = cx
        .update(|cx| list_buffer_id(cx))
        .expect("the list is live");
    show(list, &workspace, window, cx);
    focus_list(&view, window, cx);
    set_mark(&view, &[failing_id], Mark::Save, cx);
    set_mark(&view, &[clean_id], Mark::Kill, cx);

    dispatch(Execute, window, cx);
    assert!(
        messages
            .borrow()
            .contains(&"Could not save full.rs: the disk is full".to_string()),
        "{:?}",
        messages.borrow()
    );
    assert!(alive(failing_id, cx));
    assert_eq!(mark_of(&view, failing_id, cx), Some(Mark::Save));
    assert!(!alive(clean_id, cx));
    assert_eq!(clean.kills.get(), 1);
    assert_eq!(mark_of(&view, clean_id, cx), None);
    assert!(!running(&model, cx));
}

#[gpui::test]
async fn a_failed_kill_echoes_and_keeps_the_mark(cx: &mut TestAppContext) {
    let messages = init_test(cx);
    let stuck = state("stuck");
    stuck.fail_kill.set(true);
    let id = register(&stuck, cx);
    let (window, _, view) = list_window(cx).await;
    let model = model(&view, cx);
    set_mark(&view, &[id], Mark::Kill, cx);

    dispatch(Execute, window, cx);
    assert!(
        messages
            .borrow()
            .contains(&"Could not kill stuck: the process will not stop".to_string()),
        "{:?}",
        messages.borrow()
    );
    assert!(alive(id, cx));
    assert_eq!(mark_of(&view, id, cx), Some(Mark::Kill));
    assert!(!running(&model, cx));
}

#[gpui::test]
async fn the_lists_own_mark_runs_last_and_the_pane_shows_the_previous_buffer(
    cx: &mut TestAppContext,
) {
    init_test(cx);
    let (window, workspace) = open_window(cx).await;
    let window: AnyWindowHandle = window.into();
    let previous = state("previous");
    let previous_id = register(&previous, cx);
    show(previous_id, &workspace, window, cx);
    let edited = modified("edited");
    let edited_id = register(&edited, cx);
    let view = open_list(&workspace, window, cx);
    focus_list(&view, window, cx);
    let model = model(&view, cx);
    let list = cx
        .update(|cx| list_buffer_id(cx))
        .expect("the list is live");
    set_mark(&view, &[edited_id, list], Mark::Kill, cx);

    dispatch(Execute, window, cx);
    assert_eq!(
        prompt(&workspace, cx).as_deref(),
        Some(modified_question("edited").as_str())
    );
    // The list waits for the other kills.
    assert!(alive(list, cx));
    answer(window, "d", cx);

    assert_eq!(prompt(&workspace, cx), None);
    assert!(!alive(edited_id, cx));
    assert!(!alive(list, cx));
    assert_eq!(cx.update(|cx| list_buffer_id(cx)), None);
    assert_eq!(active_buffer(&workspace, cx), Some(previous_id));
    assert!(alive(previous_id, cx));
    assert!(!running(&model, cx));
}

#[gpui::test]
async fn the_list_is_not_killed_while_another_mark_is_kept(cx: &mut TestAppContext) {
    let messages = init_test(cx);
    let edited = modified("edited");
    let edited_id = register(&edited, cx);
    let (window, workspace, view) = list_window(cx).await;
    let model = model(&view, cx);
    let list = cx
        .update(|cx| list_buffer_id(cx))
        .expect("the list is live");
    set_mark(&view, &[edited_id, list], Mark::Kill, cx);

    dispatch(Execute, window, cx);
    answer(window, "c", cx);
    assert_eq!(prompt(&workspace, cx), None);
    assert!(alive(edited_id, cx));
    assert!(alive(list, cx));
    assert_eq!(mark_of(&view, edited_id, cx), Some(Mark::Kill));
    assert_eq!(mark_of(&view, list, cx), Some(Mark::Kill));
    assert!(!running(&model, cx));
    // The user is told why the list stays.
    assert!(
        messages.borrow().contains(&LIST_KEPT.to_string()),
        "{:?}",
        messages.borrow()
    );
}

#[gpui::test]
async fn a_second_x_while_running_echoes_marks_are_running(cx: &mut TestAppContext) {
    let messages = init_test(cx);
    let edited = modified("edited");
    let id = register(&edited, cx);
    let (window, workspace, view) = list_window(cx).await;
    let model = model(&view, cx);
    set_mark(&view, &[id], Mark::Kill, cx);

    dispatch(Execute, window, cx);
    assert!(running(&model, cx));
    let question = prompt(&workspace, cx);
    assert_eq!(
        question.as_deref(),
        Some(modified_question("edited").as_str())
    );

    dispatch(Execute, window, cx);
    assert!(
        messages.borrow().contains(&MARKS_RUNNING.to_string()),
        "{:?}",
        messages.borrow()
    );
    // Still the one question of the first run.
    assert_eq!(prompt(&workspace, cx), question);

    answer(window, "c", cx);
    assert_eq!(prompt(&workspace, cx), None);
    assert!(!running(&model, cx));
    assert!(alive(id, cx));
    assert_eq!(mark_of(&view, id, cx), Some(Mark::Kill));
}

#[gpui::test]
async fn the_running_flag_clears_when_the_run_fails(cx: &mut TestAppContext) {
    init_test(cx);
    let slow = modified("slow.rs");
    let release = gate(&slow);
    let clean = state("clean");
    let slow_id = register(&slow, cx);
    let clean_id = register(&clean, cx);
    let (window, workspace, view) = list_window(cx).await;
    let model = model(&view, cx);
    show(slow_id, &workspace, window, cx);
    let list = cx
        .update(|cx| list_buffer_id(cx))
        .expect("the list is live");
    show(list, &workspace, window, cx);
    focus_list(&view, window, cx);
    set_mark(&view, &[slow_id], Mark::Save, cx);
    set_mark(&view, &[clean_id], Mark::Kill, cx);

    dispatch(Execute, window, cx);
    assert!(running(&model, cx));
    // The window closes while the save waits: the kill can no longer be asked for there.
    cx.update_window(window, |_, window, _| window.remove_window())
        .expect("the window is open");
    cx.run_until_parked();
    release.send(()).ok();
    cx.run_until_parked();

    assert!(!running(&model, cx));
    assert!(alive(clean_id, cx));
    assert_eq!(clean.kills.get(), 0);
    let kept = cx.update(|cx| model.read(cx).state().marks.get(&clean_id).copied());
    assert_eq!(kept, Some(Mark::Kill));
}

#[gpui::test]
async fn a_buffer_killed_elsewhere_mid_run_is_skipped_and_its_mark_dropped(
    cx: &mut TestAppContext,
) {
    init_test(cx);
    let slow = modified("slow.rs");
    let release = gate(&slow);
    let gone = state("gone");
    let kept = state("kept");
    let slow_id = register(&slow, cx);
    let gone_id = register(&gone, cx);
    let kept_id = register(&kept, cx);
    let (window, workspace, view) = list_window(cx).await;
    let model = model(&view, cx);
    show(slow_id, &workspace, window, cx);
    let list = cx
        .update(|cx| list_buffer_id(cx))
        .expect("the list is live");
    show(list, &workspace, window, cx);
    focus_list(&view, window, cx);
    set_mark(&view, &[slow_id], Mark::Save, cx);
    set_mark(&view, &[gone_id, kept_id], Mark::Kill, cx);

    dispatch(Execute, window, cx);
    assert!(running(&model, cx));
    // Killed by another path while the save waits.
    cx.update(|cx| assert!(live::remove(gone_id, cx)));
    cx.run_until_parked();
    assert_eq!(mark_of(&view, gone_id, cx), None);
    // The kill waits for the save.
    assert_eq!(slow.saves.get(), 0);
    assert_eq!(kept.kills.get(), 0);
    assert!(alive(kept_id, cx));
    assert!(running(&model, cx));
    release.send(()).ok();
    cx.run_until_parked();

    assert!(!running(&model, cx));
    assert_eq!(slow.saves.get(), 1);
    assert_eq!(gone.kills.get(), 0);
    assert_eq!(kept.kills.get(), 1);
    assert!(!alive(kept_id, cx));
    assert_eq!(mark_count(&view, cx), 0);
}

#[gpui::test]
async fn marks_on_a_second_group_line_reach_only_that_group(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = project::FakeFs::new(cx.executor());
    project::Fs::create_dir(fs.as_ref(), std::path::Path::new("/second"))
        .await
        .expect("the directory is created");
    let project = project::Project::test(fs, [std::path::Path::new("/second")], cx).await;
    let loose = register(&state("loose"), cx);
    let homed = {
        let kind: Rc<dyn BufferKind> = Rc::new(TestKind(state("homed")));
        let weak = project.downgrade();
        cx.update(|cx| live::register(kind, Some(weak), cx))
            .expect("the registry is installed")
    };
    let other = {
        let kind: Rc<dyn BufferKind> = Rc::new(TestKind(state("other")));
        let weak = project.downgrade();
        cx.update(|cx| live::register(kind, Some(weak), cx))
            .expect("the registry is installed")
    };
    let (window, _, view) = list_window(cx).await;
    let list = cx
        .update(|cx| list_buffer_id(cx))
        .expect("the list is live");

    // The line of the top group of the project: the other top group is `(no project)`.
    let second = cx
        .update(|cx| {
            view.read(cx)
                .listing()
                .lines
                .iter()
                .position(|line| matches!(line, Line::Group { title, depth: 0, .. } if title.contains("second")))
        })
        .expect("the project has a group line");
    go_to_line(second, &view, window, cx);

    dispatch(MarkKill, window, cx);
    assert_eq!(mark_of(&view, homed, cx), Some(Mark::Kill));
    assert_eq!(mark_of(&view, other, cx), Some(Mark::Kill));
    assert_eq!(mark_of(&view, loose, cx), None);
    assert_eq!(mark_of(&view, list, cx), None);
    assert_eq!(mark_count(&view, cx), 2);

    go_to_line(second, &view, window, cx);
    dispatch(MarkSave, window, cx);
    assert_eq!(mark_of(&view, homed, cx), Some(Mark::Save));
    assert_eq!(mark_of(&view, other, cx), Some(Mark::Save));
    assert_eq!(mark_count(&view, cx), 2);

    go_to_line(second, &view, window, cx);
    dispatch(Unmark, window, cx);
    assert_eq!(mark_count(&view, cx), 0);
}

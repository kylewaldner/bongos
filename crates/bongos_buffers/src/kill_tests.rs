//! Tests of killing buffers of the live buffer registry, with a test buffer kind and a test view.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};

use anyhow::{Result, anyhow};
use bongos_buffers_core::live::{self, BufferKind};
use bongos_buffers_model::{BufferId, KillCheck, ModeName, RestoreRecord, ShowRule};
use bongos_minibuffer::ReadKeyView;
use gpui::{
    AnyWindowHandle, App, AppContext as _, BorrowAppContext as _, Context, Entity, EventEmitter,
    FocusHandle, Focusable, IntoElement, Render, SharedString, Task, TestAppContext, Window,
    WindowHandle,
};
use project::Project;
use workspace::{
    AppState, MinibufferRouting, MultiWorkspace, Pane, SplitDirection, Workspace,
    item::{Item, ItemHandle, SaveOptions},
};

use crate::actions::KillBuffer;
use crate::kill::modified_question;

/// The shared state of a test buffer: its model and what was done to it.
struct State {
    name: &'static str,
    rule: ShowRule,
    modified: Cell<bool>,
    live: Option<&'static str>,
    saves: Cell<usize>,
    kills: Cell<usize>,
    fail_kill: Cell<bool>,
    fail_save: Cell<bool>,
    /// A save that ends without writing the changes.
    leave_modified: Cell<bool>,
    /// A save that ends with the buffer gone from the registry, as a scratch buffer taken by a
    /// note.
    vanish: Cell<Option<BufferId>>,
}

struct TestKind(Rc<State>);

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
        self.state.saves.set(self.state.saves.get() + 1);
        if let Some(id) = self.state.vanish.get() {
            live::remove(id, cx);
        } else if !self.state.leave_modified.get() {
            self.state.modified.set(false);
        }
        Task::ready(Ok(()))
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
        self.0.rule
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

fn state(name: &'static str) -> Rc<State> {
    Rc::new(State {
        name,
        rule: ShowRule::Twice,
        modified: Cell::new(false),
        live: None,
        saves: Cell::new(0),
        kills: Cell::new(0),
        fail_kill: Cell::new(false),
        fail_save: Cell::new(false),
        leave_modified: Cell::new(false),
        vanish: Cell::new(None),
    })
}

fn live_state(name: &'static str, reason: &'static str) -> Rc<State> {
    let mut state = Rc::into_inner(state(name)).expect("a new state");
    state.live = Some(reason);
    Rc::new(state)
}

/// Installs everything the kill needs and collects the messages of the echo area.
fn init_test(cx: &mut TestAppContext) -> (Arc<AppState>, Rc<RefCell<Vec<String>>>) {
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
    (params, messages)
}

async fn open_window(
    params: &AppState,
    cx: &mut TestAppContext,
) -> (AnyWindowHandle, Entity<Workspace>) {
    let project = Project::test(params.fs.clone(), [], cx).await;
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

fn split(
    workspace: &Entity<Workspace>,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) -> Entity<Pane> {
    in_window(cx, window, |window, cx| {
        workspace.update(cx, |workspace, cx| {
            let pane = workspace.active_pane().clone();
            workspace.split_pane(pane, SplitDirection::Right, window, cx)
        })
    })
}

fn register(state: &Rc<State>, cx: &mut TestAppContext) -> BufferId {
    let kind: Rc<dyn BufferKind> = Rc::new(TestKind(state.clone()));
    cx.update(|cx| live::register(kind, None, cx))
        .expect("registry installed")
}

fn show(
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

/// Starts killing `ids` in `window` and runs until the kill waits for an answer or is done.
fn start_kill(
    ids: Vec<BufferId>,
    workspace: &Entity<Workspace>,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) -> Task<Result<()>> {
    in_window(cx, window, |window, cx| {
        live::kill_many(ids, workspace, window, cx)
    })
}

fn answer(window: AnyWindowHandle, keys: &str, cx: &mut TestAppContext) {
    cx.simulate_keystrokes(window, keys);
    cx.run_until_parked();
}

/// The question the workspace asks now.
fn prompt(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> Option<String> {
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_modal::<ReadKeyView>(cx)
            .map(|view| view.read(cx).prompt_text().to_string())
    })
}

fn alive(id: BufferId, cx: &mut TestAppContext) -> bool {
    cx.update(|cx| live::list(cx).iter().any(|row| row.id == id))
}

/// The buffer the active tab of `pane` belongs to.
fn shown(pane: &Entity<Pane>, cx: &mut TestAppContext) -> Option<BufferId> {
    cx.update(|cx| {
        let item = pane.read(cx).active_item()?;
        live::id_for_item(item.as_ref(), cx)
    })
}

/// The title of every tab of `pane`.
fn titles(pane: &Entity<Pane>, cx: &mut TestAppContext) -> Vec<String> {
    cx.update(|cx| {
        pane.read(cx)
            .items()
            .map(|item| item.tab_content_text(0, cx).to_string())
            .collect()
    })
}

#[gpui::test]
async fn a_clean_buffer_dies_with_no_prompt(cx: &mut TestAppContext) {
    let (params, _) = init_test(cx);
    let (window, workspace) = open_window(&params, cx).await;
    let pane = active_pane(&workspace, cx);
    let other = state("other");
    let other_id = register(&other, cx);
    let clean = state("clean");
    let id = register(&clean, cx);
    show(other_id, &workspace, &pane, window, cx);
    show(id, &workspace, &pane, window, cx);
    in_window(cx, window, |window, cx| {
        window.focus(&pane.focus_handle(cx), cx)
    });

    cx.dispatch_action(window, KillBuffer);
    cx.run_until_parked();

    assert_eq!(prompt(&workspace, cx), None);
    assert!(!alive(id, cx));
    assert_eq!(clean.kills.get(), 1);
    assert_eq!(titles(&pane, cx), ["other"]);
    assert_eq!(shown(&pane, cx), Some(other_id));
}

/// A window showing a modified buffer `notes` over another buffer, the kill of it asked, and the
/// messages of the echo area.
async fn ask_about_modified(
    cx: &mut TestAppContext,
) -> (
    AnyWindowHandle,
    Entity<Workspace>,
    Entity<Pane>,
    Rc<State>,
    BufferId,
    Task<Result<()>>,
    Rc<RefCell<Vec<String>>>,
) {
    let (params, messages) = init_test(cx);
    let (window, workspace) = open_window(&params, cx).await;
    let pane = active_pane(&workspace, cx);
    let other_id = register(&state("other"), cx);
    show(other_id, &workspace, &pane, window, cx);
    let modified = state("notes");
    modified.modified.set(true);
    let id = register(&modified, cx);
    show(id, &workspace, &pane, window, cx);
    let kill = start_kill(vec![id], &workspace, window, cx);
    assert_eq!(
        prompt(&workspace, cx).as_deref(),
        Some(modified_question("notes").as_str())
    );
    (window, workspace, pane, modified, id, kill, messages)
}

#[gpui::test]
async fn a_modified_buffer_asks_and_save_writes_it_before_the_kill(cx: &mut TestAppContext) {
    let (window, workspace, pane, modified, id, kill, _) = ask_about_modified(cx).await;
    answer(window, "s", cx);
    kill.await.unwrap();
    assert_eq!(prompt(&workspace, cx), None);
    assert_eq!(modified.saves.get(), 1);
    assert_eq!(modified.kills.get(), 1);
    assert!(!alive(id, cx));
    assert_eq!(titles(&pane, cx), ["other"]);
}

#[gpui::test]
async fn a_modified_buffer_asks_and_discard_drops_it_unsaved(cx: &mut TestAppContext) {
    let (window, workspace, pane, modified, id, kill, _) = ask_about_modified(cx).await;
    answer(window, "d", cx);
    kill.await.unwrap();
    assert_eq!(prompt(&workspace, cx), None);
    assert_eq!(modified.saves.get(), 0);
    assert_eq!(modified.kills.get(), 1);
    assert!(!alive(id, cx));
    assert_eq!(titles(&pane, cx), ["other"]);
}

#[gpui::test]
async fn a_modified_buffer_asks_and_cancel_keeps_it(cx: &mut TestAppContext) {
    let (window, workspace, pane, modified, id, kill, _) = ask_about_modified(cx).await;
    // RET answers the default, which is cancel.
    answer(window, "enter", cx);
    kill.await.unwrap();
    assert_eq!(prompt(&workspace, cx), None);
    assert_eq!(modified.saves.get(), 0);
    assert_eq!(modified.kills.get(), 0);
    assert!(alive(id, cx));
    assert!(modified.modified.get());
    assert_eq!(shown(&pane, cx), Some(id));
}

#[gpui::test]
async fn a_save_that_fails_echoes_and_keeps_the_buffer(cx: &mut TestAppContext) {
    let (window, workspace, pane, modified, id, kill, messages) = ask_about_modified(cx).await;
    modified.fail_save.set(true);
    answer(window, "s", cx);
    kill.await.unwrap();
    assert_eq!(prompt(&workspace, cx), None);
    assert!(
        messages
            .borrow()
            .contains(&"Could not save notes: the disk is full".to_string()),
        "{:?}",
        messages.borrow()
    );
    assert_eq!(modified.kills.get(), 0);
    assert!(alive(id, cx));
    assert!(modified.modified.get());
    assert_eq!(shown(&pane, cx), Some(id));
    assert!(!cx.update(|cx| live::is_killing(id, cx)));
}

#[gpui::test]
async fn a_clean_buffer_edited_while_another_is_asked_about_is_asked_about_too(
    cx: &mut TestAppContext,
) {
    let (params, _) = init_test(cx);
    let (window, workspace) = open_window(&params, cx).await;
    let first = state("first");
    first.modified.set(true);
    let second = state("second");
    let ids = [register(&first, cx), register(&second, cx)];

    let kill = start_kill(ids.to_vec(), &workspace, window, cx);
    assert_eq!(
        prompt(&workspace, cx).as_deref(),
        Some(modified_question("first").as_str())
    );
    // Clean when the kill began, edited while the first question is open.
    second.modified.set(true);
    answer(window, "d", cx);
    assert!(!alive(ids[0], cx));
    assert_eq!(
        prompt(&workspace, cx).as_deref(),
        Some(modified_question("second").as_str()),
        "the edited buffer is asked about before it is killed"
    );
    answer(window, "c", cx);
    kill.await.unwrap();

    assert_eq!(prompt(&workspace, cx), None);
    assert!(alive(ids[1], cx));
    assert!(second.modified.get());
    assert_eq!([first.kills.get(), second.kills.get()], [1, 0]);
    assert!(!cx.update(|cx| live::is_killing(ids[1], cx)));
}

#[gpui::test]
async fn a_live_buffer_asks_and_no_keeps_it(cx: &mut TestAppContext) {
    let (params, _) = init_test(cx);
    let (window, workspace) = open_window(&params, cx).await;
    let pane = active_pane(&workspace, cx);
    let other_id = register(&state("other"), cx);
    show(other_id, &workspace, &pane, window, cx);
    let term = live_state("*terminal*", "gradle is running");
    let id = register(&term, cx);
    show(id, &workspace, &pane, window, cx);

    let kill = start_kill(vec![id], &workspace, window, cx);
    assert_eq!(
        prompt(&workspace, cx).as_deref(),
        Some("gradle is running; kill buffer anyway? ")
    );
    answer(window, "n", cx);
    kill.await.unwrap();
    assert_eq!(prompt(&workspace, cx), None);
    assert!(alive(id, cx));
    assert_eq!(term.kills.get(), 0);
    assert_eq!(shown(&pane, cx), Some(id));

    // Asked again, yes kills it.
    let kill = start_kill(vec![id], &workspace, window, cx);
    answer(window, "y", cx);
    kill.await.unwrap();
    assert!(!alive(id, cx));
    assert_eq!(term.kills.get(), 1);
    assert_eq!(shown(&pane, cx), Some(other_id));
}

#[gpui::test]
async fn a_buffer_in_three_windows_of_two_os_windows_closes_everywhere(cx: &mut TestAppContext) {
    let (params, _) = init_test(cx);
    let (window_1, workspace_1) = open_window(&params, cx).await;
    let (window_2, workspace_2) = open_window(&params, cx).await;
    let left = active_pane(&workspace_1, cx);
    let right = split(&workspace_1, window_1, cx);
    let only = active_pane(&workspace_2, cx);
    // `older` was used before `newer`; both are hidden.
    let older = register(&state("older"), cx);
    let newer = register(&state("newer"), cx);
    let doomed = state("doomed");
    let id = register(&doomed, cx);
    show(id, &workspace_1, &left, window_1, cx);
    show(id, &workspace_1, &right, window_1, cx);
    show(id, &workspace_2, &only, window_2, cx);
    assert_eq!(cx.update(|cx| live::views_of(id, cx)).len(), 3);

    start_kill(vec![id], &workspace_1, window_1, cx)
        .await
        .unwrap();

    assert!(!alive(id, cx));
    assert_eq!(doomed.kills.get(), 1);
    for pane in [&left, &right, &only] {
        assert!(!titles(pane, cx).contains(&"doomed".to_string()));
    }
    // Each window shows the most recent buffer it does not show already.
    let mut first_window = [shown(&left, cx), shown(&right, cx)];
    first_window.sort();
    assert_eq!(first_window, [Some(older), Some(newer)]);
    assert_eq!(shown(&only, cx), Some(newer));
}

#[gpui::test]
async fn kill_many_of_three_with_a_cancel_on_the_second_kills_only_the_first(
    cx: &mut TestAppContext,
) {
    let (params, _) = init_test(cx);
    let (window, workspace) = open_window(&params, cx).await;
    let first = state("first");
    first.modified.set(true);
    let second = state("second");
    second.modified.set(true);
    let third = state("third");
    let ids = [
        register(&first, cx),
        register(&second, cx),
        register(&third, cx),
    ];

    let kill = start_kill(ids.to_vec(), &workspace, window, cx);
    assert_eq!(
        prompt(&workspace, cx).as_deref(),
        Some(modified_question("first").as_str())
    );
    answer(window, "d", cx);
    assert_eq!(
        prompt(&workspace, cx).as_deref(),
        Some(modified_question("second").as_str())
    );
    answer(window, "c", cx);
    kill.await.unwrap();

    assert_eq!(prompt(&workspace, cx), None);
    assert_eq!(
        ids.map(|id| alive(id, cx)),
        [false, true, true],
        "only the first is killed"
    );
    assert_eq!(
        [first.kills.get(), second.kills.get(), third.kills.get()],
        [1, 0, 0]
    );
}

#[gpui::test]
async fn killing_the_only_buffer_leaves_scratch_shown(cx: &mut TestAppContext) {
    let (params, _) = init_test(cx);
    let (window, workspace) = open_window(&params, cx).await;
    let pane = active_pane(&workspace, cx);
    let id = register(&state("lonely"), cx);
    show(id, &workspace, &pane, window, cx);

    start_kill(vec![id], &workspace, window, cx).await.unwrap();

    assert!(!alive(id, cx));
    assert_eq!(titles(&pane, cx), ["*scratch*"]);
}

#[gpui::test]
async fn a_failing_kind_kill_keeps_the_entry_and_echoes(cx: &mut TestAppContext) {
    let (params, messages) = init_test(cx);
    let (window, workspace) = open_window(&params, cx).await;
    let pane = active_pane(&workspace, cx);
    let other_id = register(&state("other"), cx);
    show(other_id, &workspace, &pane, window, cx);
    let stuck = state("stuck");
    stuck.fail_kill.set(true);
    let id = register(&stuck, cx);
    show(id, &workspace, &pane, window, cx);

    start_kill(vec![id], &workspace, window, cx).await.unwrap();

    assert!(alive(id, cx));
    assert!(
        messages
            .borrow()
            .contains(&"Could not kill stuck: the process will not stop".to_string()),
        "{:?}",
        messages.borrow()
    );
    // Its views are closed and nothing else is shown again.
    assert_eq!(titles(&pane, cx), ["other"]);
    assert!(!cx.update(|cx| live::is_killing(id, cx)));
}

#[gpui::test]
async fn a_second_kill_while_asking_is_ignored_and_a_show_waits_for_the_result(
    cx: &mut TestAppContext,
) {
    let (params, _) = init_test(cx);
    let (window, workspace) = open_window(&params, cx).await;
    let pane = active_pane(&workspace, cx);
    let other_id = register(&state("other"), cx);
    show(other_id, &workspace, &pane, window, cx);
    let modified = state("notes");
    modified.modified.set(true);
    let id = register(&modified, cx);

    let kill = start_kill(vec![id], &workspace, window, cx);
    assert!(prompt(&workspace, cx).is_some());
    // Ignored: it neither asks again nor replaces the question.
    let second = start_kill(vec![id], &workspace, window, cx);
    second.await.unwrap();
    assert_eq!(
        prompt(&workspace, cx).as_deref(),
        Some(modified_question("notes").as_str())
    );
    // The show waits for the answer.
    show(id, &workspace, &pane, window, cx);
    assert_eq!(shown(&pane, cx), Some(other_id));

    answer(window, "c", cx);
    kill.await.unwrap();
    cx.run_until_parked();
    assert!(alive(id, cx));
    assert_eq!(shown(&pane, cx), Some(id));
}

#[gpui::test]
async fn a_save_that_leaves_the_buffer_modified_keeps_it_and_drops_the_kill_mark(
    cx: &mut TestAppContext,
) {
    let (window, workspace, pane, modified, id, kill, _) = ask_about_modified(cx).await;
    modified.leave_modified.set(true);
    answer(window, "s", cx);
    kill.await.unwrap();
    assert_eq!(prompt(&workspace, cx), None);
    assert_eq!(modified.saves.get(), 1);
    assert_eq!(modified.kills.get(), 0);
    assert!(alive(id, cx));
    assert_eq!(shown(&pane, cx), Some(id));
    assert!(!cx.update(|cx| live::is_killing(id, cx)));
}

#[gpui::test]
async fn a_save_that_takes_the_buffer_out_of_the_registry_ends_the_kill_with_nothing_left(
    cx: &mut TestAppContext,
) {
    let (window, workspace, _, modified, id, kill, _) = ask_about_modified(cx).await;
    modified.vanish.set(Some(id));
    answer(window, "s", cx);
    kill.await.unwrap();
    assert_eq!(prompt(&workspace, cx), None);
    assert_eq!(modified.saves.get(), 1);
    assert_eq!(modified.kills.get(), 0, "nothing is left to kill");
    assert!(!alive(id, cx));
    assert!(!cx.update(|cx| live::is_killing(id, cx)));
}

//! Tests of killing a buffer from the switcher, of the recently closed rows and of the M-o pane
//! entries.

use std::{cell::RefCell, path::Path, rc::Rc, sync::Arc};

use bongos_buffers_core::live::{self, BufferKind};
use bongos_buffers_model::{BufferId, KillCheck, ModeName, RestoreRecord, ShowRule};
use bongos_minibuffer::{Candidate, Session, SessionHandle, Source};
use bongos_window::test_support::split_center;
use editor::Editor;
use fs::FakeFs;
use gpui::{
    App, AppContext as _, BorrowAppContext as _, Context, Entity, EntityId, EventEmitter,
    FocusHandle, Focusable, IntoElement, Render, SharedString, Task, TestAppContext,
    VisualTestContext, Window, WindowHandle, div,
};
use project::{Fs as _, Project, ProjectPath};
use serde_json::json;
use settings::{KeymapFile, SettingsStore};
use workspace::{
    AppState, MinibufferRouting, MultiWorkspace, Pane, SaveIntent, Workspace, WorkspaceHandle as _,
    item::{Item, ItemEvent},
};
use zed_actions::minibuffer;

use crate::actions::KillBuffer;
use crate::goto_file_open::FileTarget;
use crate::registry::NO_PICKER;
use crate::switcher::{HOST, candidates, start};
use crate::switcher_kill::current;

async fn setup(cx: &mut TestAppContext) -> (Entity<Workspace>, VisualTestContext, Arc<FakeFs>) {
    let params = cx.update(|cx| {
        let params = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_minibuffer::init(cx);
        crate::init(cx);
        let bindings =
            KeymapFile::load_asset_allow_partial_failure("keymaps/specific-overrides.json", cx)
                .expect("the overrides keymap loads");
        cx.bind_keys(bindings);
        params
    });
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let minibuffer = content.minibuffer.get_or_insert_default();
                minibuffer.enabled_for = Some(vec![HOST.to_string()]);
                minibuffer.style = Some(settings::MinibufferStyleContent::Minibuffer);
            });
        });
    });
    let fs = params.fs.as_fake();
    fs.insert_tree(
        "/root",
        json!({
            "a.txt": "a\n",
            "b.txt": "b\n",
            "c.txt": "c\n",
            "keep1.txt": "keep one\n",
            "keep2.txt": "keep two\n",
            "moved.txt": "moved\n",
        }),
    )
    .await;
    let project = Project::test(params.fs.clone(), ["/root".as_ref()], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        window.focus(&workspace.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    cx.update(|_, cx| bongos_buffers_core::init(cx));
    (workspace, cx, fs)
}

fn project_path(
    workspace: &Entity<Workspace>,
    rel: &str,
    cx: &mut VisualTestContext,
) -> ProjectPath {
    cx.read(|cx| workspace.file_project_paths(cx))
        .into_iter()
        .find(|path| path.path.as_unix_str() == rel)
        .unwrap_or_else(|| panic!("{rel} is in the worktree"))
}

/// Opens `rel` in `pane` as its active item, and returns the editor.
async fn open(
    workspace: &Entity<Workspace>,
    pane: &Entity<Pane>,
    rel: &str,
    cx: &mut VisualTestContext,
) -> Entity<Editor> {
    let path = project_path(workspace, rel, cx);
    let weak = pane.downgrade();
    let task = workspace.update_in(cx, |workspace, window, cx| {
        workspace.open_path(path, Some(weak), true, window, cx)
    });
    let item = task.await.expect("the file opens");
    cx.run_until_parked();
    cx.read(|cx| item.act_as::<Editor>(cx))
        .expect("a file opens as an editor")
}

/// Puts the active item of `pane` on its navigation history, as leaving it with a jump would.
fn record_in_history(pane: &Entity<Pane>, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        let editor = pane
            .read(cx)
            .active_item()
            .and_then(|item| item.act_as::<Editor>(cx))
            .expect("the active item is an editor");
        let item: Arc<dyn workspace::item::WeakItemHandle + Send + Sync> =
            Arc::new(editor.downgrade());
        pane.update(cx, |pane, cx| {
            pane.nav_history_mut()
                .push::<()>(None, item, false, None, cx)
        });
    });
}

fn close(pane: &Entity<Pane>, item: EntityId, cx: &mut VisualTestContext) {
    let task = pane.update_in(cx, |pane, window, cx| {
        pane.close_item_by_id(item, SaveIntent::Skip, window, cx)
    });
    cx.run_until_parked();
    drop(task);
}

fn items(pane: &Entity<Pane>, cx: &mut VisualTestContext) -> Vec<EntityId> {
    cx.read(|cx| pane.read(cx).items().map(|item| item.item_id()).collect())
}

fn active_pane(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<Pane> {
    cx.read(|cx| workspace.read(cx).active_pane().clone())
}

fn focus(pane: &Entity<Pane>, cx: &mut VisualTestContext) {
    cx.update(|window, cx| window.focus(&pane.focus_handle(cx), cx));
    cx.run_until_parked();
}

fn pane_count(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> usize {
    cx.read(|cx| workspace.read(cx).center_panes().len())
}

fn open_switcher(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> SessionHandle {
    let handle = cx.update(|window, cx| start(workspace, window, cx));
    cx.run_until_parked();
    handle.expect("the switcher opens")
}

/// The switcher that is open now.
fn switcher(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> SessionHandle {
    cx.read(|cx| current(cx, workspace.entity_id()))
        .expect("a switcher is open")
        .handle
}

fn set_input(handle: &SessionHandle, text: &str, cx: &mut VisualTestContext) {
    cx.update(|window, cx| handle.set_input(text, window, cx));
    cx.run_until_parked();
}

fn select_next(cx: &mut VisualTestContext) {
    cx.dispatch_action(minibuffer::SelectNext);
    cx.run_until_parked();
}

fn answer(keys: &str, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(keys);
    cx.run_until_parked();
}

fn rows(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<Candidate> {
    cx.read(|cx| candidates(workspace.read(cx), cx))
}

fn titles(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<String> {
    rows(workspace, cx)
        .iter()
        .map(|row| row.primary.to_string())
        .collect()
}

fn capture_messages(cx: &mut VisualTestContext) -> Rc<RefCell<Vec<String>>> {
    let messages = Rc::new(RefCell::new(Vec::<String>::new()));
    cx.update(|_, cx| {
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

/// Opens a.txt, b.txt and c.txt, and closes a.txt, which stays on the navigation history.
async fn with_a_closed_file(
    workspace: &Entity<Workspace>,
    pane: &Entity<Pane>,
    cx: &mut VisualTestContext,
) -> (EntityId, EntityId) {
    let a = open(workspace, pane, "a.txt", cx).await;
    record_in_history(pane, cx);
    let b = open(workspace, pane, "b.txt", cx).await;
    record_in_history(pane, cx);
    open(workspace, pane, "c.txt", cx).await;
    close(pane, a.entity_id(), cx);
    (a.entity_id(), b.entity_id())
}

#[gpui::test]
async fn recently_closed_rows_come_after_buffer_rows_dimmed_and_the_setting_hides_them(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx, _) = setup(cx).await;
    let cx = &mut cx;
    let pane = active_pane(&workspace, cx);
    with_a_closed_file(&workspace, &pane, cx).await;
    register(FakeKind::clean("notes.txt", ShowRule::Twice), cx);

    let rows = rows(&workspace, cx);
    let names: Vec<_> = rows.iter().map(|row| row.primary.as_ref()).collect();
    assert_eq!(
        names,
        ["notes.txt", "a.txt"],
        "registry buffers, then closed files; open items without a buffer have no row"
    );
    assert_eq!(
        rows.iter().map(|row| row.dimmed).collect::<Vec<_>>(),
        [false, true]
    );
    let closed = rows.last().expect("a closed row");
    assert!(matches!(
        closed.value.downcast_ref::<FileTarget>(),
        Some(FileTarget::Project(path)) if path.path.as_unix_str() == "a.txt"
    ));

    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content
                    .navigation
                    .get_or_insert_default()
                    .include_recent_closed = Some(false);
            });
        });
    });
    assert_eq!(titles(&workspace, cx), ["notes.txt"], "hidden when off");
}

#[gpui::test]
async fn recently_closed_rows_are_at_most_fifty(cx: &mut TestAppContext) {
    let (workspace, mut cx, fs) = setup(cx).await;
    let cx = &mut cx;
    fs.create_dir(Path::new("/root/many"))
        .await
        .expect("the directory is created");
    for ix in 0..55 {
        fs.insert_file(format!("/root/many/f{ix:02}.txt"), b"x\n".to_vec())
            .await;
    }
    cx.run_until_parked();
    let pane = active_pane(&workspace, cx);
    for ix in 0..55 {
        let editor = open(&workspace, &pane, &format!("many/f{ix:02}.txt"), cx).await;
        record_in_history(&pane, cx);
        close(&pane, editor.entity_id(), cx);
    }

    let closed = rows(&workspace, cx).iter().filter(|row| row.dimmed).count();
    assert_eq!(closed, 50);
}

#[gpui::test]
async fn ret_on_a_recently_closed_row_reopens_the_file_and_the_row_previews(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx, _) = setup(cx).await;
    let cx = &mut cx;
    let pane = active_pane(&workspace, cx);
    with_a_closed_file(&workspace, &pane, cx).await;

    let handle = open_switcher(&workspace, cx);
    assert!(cx.read(|cx| {
        handle
            .selected(cx)
            .is_some_and(|value| value.downcast_ref::<FileTarget>().is_some())
    }));
    assert!(
        cx.read(|cx| pane.read(cx).preview().is_some()),
        "the closed file previews in its pane"
    );
    let before = items(&pane, cx);
    assert_eq!(before.len(), 2, "previewing adds no item");

    cx.dispatch_action(minibuffer::Confirm);
    cx.run_until_parked();

    let titles = cx.read(|cx| {
        pane.read(cx)
            .items()
            .map(|item| item.tab_content_text(0, cx).to_string())
            .collect::<Vec<_>>()
    });
    assert_eq!(titles, ["b.txt", "c.txt", "a.txt"]);
    assert_eq!(
        cx.read(|cx| pane
            .read(cx)
            .active_item()
            .map(|item| item.tab_content_text(0, cx))),
        Some("a.txt".into())
    );
    assert!(cx.read(|cx| pane.read(cx).preview().is_none()));
}

/// Two panes: `source` with `keep` tabs and the registry buffer `moved.txt` last, and the pane that
/// is not active. Returns the panes and the buffer.
async fn two_panes_with_a_buffer_to_move(
    workspace: &Entity<Workspace>,
    keep: &[&str],
    cx: &mut VisualTestContext,
) -> (Vec<Entity<Pane>>, BufferId) {
    let panes = cx.update(|window, cx| split_center(workspace, 2, window, cx));
    open(workspace, &panes[1], "c.txt", cx).await;
    for name in keep {
        open(workspace, &panes[0], name, cx).await;
    }
    let moved = register(FakeKind::clean("moved.txt", ShowRule::Moves), cx);
    show(moved, workspace, &panes[0], cx);
    focus(&panes[0], cx);
    (panes, moved)
}

/// Opens the switcher on `moved.txt`, opens the M-o menu and answers it with `keys`.
fn move_through_menu(workspace: &Entity<Workspace>, keys: &str, cx: &mut VisualTestContext) {
    let handle = open_switcher(workspace, cx);
    set_input(&handle, "moved", cx);
    cx.dispatch_action(minibuffer::Actions);
    cx.run_until_parked();
    answer(keys, cx);
}

#[gpui::test]
async fn m_o_other_pane_shows_the_buffer_there_and_keeps_every_tab_of_the_source(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx, _) = setup(cx).await;
    let cx = &mut cx;
    let (panes, _) =
        two_panes_with_a_buffer_to_move(&workspace, &["keep1.txt", "keep2.txt"], cx).await;
    let kept = items(&panes[0], cx)[..2].to_vec();

    move_through_menu(&workspace, "o", cx);

    assert_eq!(items(&panes[0], cx), kept, "every other tab stays");
    assert_eq!(items(&panes[1], cx).len(), 2, "the buffer joined c.txt");
    assert_eq!(pane_count(&workspace, cx), 2);
    assert_eq!(active_pane(&workspace, cx), panes[1]);
}

#[gpui::test]
async fn m_o_split_right_shows_the_buffer_in_a_new_pane_keeping_the_source_tabs(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx, _) = setup(cx).await;
    let cx = &mut cx;
    let (panes, _) =
        two_panes_with_a_buffer_to_move(&workspace, &["keep1.txt", "keep2.txt"], cx).await;
    let kept = items(&panes[0], cx)[..2].to_vec();

    move_through_menu(&workspace, "r", cx);

    assert_eq!(items(&panes[0], cx), kept);
    assert_eq!(pane_count(&workspace, cx), 3);
    let created = active_pane(&workspace, cx);
    assert!(!panes.contains(&created));
    assert_eq!(items(&created, cx).len(), 1);
}

#[gpui::test]
async fn m_o_split_down_shows_the_buffer_in_a_new_pane_and_keeps_a_source_that_it_empties(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx, _) = setup(cx).await;
    let cx = &mut cx;
    let (panes, _) = two_panes_with_a_buffer_to_move(&workspace, &[], cx).await;
    assert_eq!(items(&panes[0], cx).len(), 1);

    move_through_menu(&workspace, "d", cx);

    assert_eq!(items(&panes[0], cx), [], "the source stays, empty");
    assert_eq!(pane_count(&workspace, cx), 3);
    let created = active_pane(&workspace, cx);
    assert!(!panes.contains(&created));
    assert_eq!(items(&created, cx).len(), 1);
}

/// Three panes: `keep1.txt` and the registry buffer `moved.txt` in the first, `c.txt` in the
/// last. Returns the panes.
async fn three_panes_with_a_buffer_to_move(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Vec<Entity<Pane>> {
    let panes = cx.update(|window, cx| split_center(workspace, 3, window, cx));
    open(workspace, &panes[2], "c.txt", cx).await;
    open(workspace, &panes[0], "keep1.txt", cx).await;
    let moved = register(FakeKind::clean("moved.txt", ShowRule::Moves), cx);
    show(moved, workspace, &panes[0], cx);
    focus(&panes[0], cx);
    panes
}

#[gpui::test]
async fn m_o_pane_by_letter_shows_the_buffer_in_the_picked_pane(cx: &mut TestAppContext) {
    let (workspace, mut cx, _) = setup(cx).await;
    let cx = &mut cx;
    let panes = three_panes_with_a_buffer_to_move(&workspace, cx).await;
    let kept = items(&panes[0], cx)[..1].to_vec();

    move_through_menu(&workspace, "p", cx);
    assert!(
        items(&panes[2], cx).len() == 1,
        "nothing moves before a letter"
    );
    answer("d", cx);
    for p in &panes { eprintln!("DBG {:?}", items(p, cx)); }
    cx.run_until_parked();
    for p in &panes { eprintln!("DBG2 {:?}", items(p, cx)); }

    assert_eq!(items(&panes[0], cx), kept);
    assert_eq!(items(&panes[2], cx).len(), 2);
    assert!(items(&panes[1], cx).is_empty());
    assert_eq!(pane_count(&workspace, cx), 3);
}

#[gpui::test]
async fn the_open_in_pane_action_asks_for_a_pane_letter_like_m_o_p(cx: &mut TestAppContext) {
    let (workspace, mut cx, _) = setup(cx).await;
    let cx = &mut cx;
    let panes = three_panes_with_a_buffer_to_move(&workspace, cx).await;
    let kept = items(&panes[0], cx)[..1].to_vec();

    let handle = open_switcher(&workspace, cx);
    set_input(&handle, "moved", cx);
    cx.dispatch_action(crate::actions::OpenInPane);
    cx.run_until_parked();
    assert!(
        !handle.is_open(),
        "the switcher ends as the menu entry does"
    );
    assert!(
        items(&panes[2], cx).len() == 1,
        "nothing moves before a letter"
    );
    answer("d", cx);

    assert_eq!(items(&panes[0], cx), kept);
    assert_eq!(items(&panes[2], cx).len(), 2);
    assert_eq!(pane_count(&workspace, cx), 3);
}

#[gpui::test]
async fn the_open_in_pane_action_with_the_m_o_menu_open_still_asks_for_a_pane_letter(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx, _) = setup(cx).await;
    let cx = &mut cx;
    let panes = three_panes_with_a_buffer_to_move(&workspace, cx).await;

    let handle = open_switcher(&workspace, cx);
    set_input(&handle, "moved", cx);
    cx.dispatch_action(minibuffer::Actions);
    cx.run_until_parked();
    cx.dispatch_action(crate::actions::OpenInPane);
    cx.run_until_parked();
    assert!(!handle.is_open());
    answer("d", cx);

    assert_eq!(items(&panes[2], cx).len(), 2);
    assert_eq!(pane_count(&workspace, cx), 3);
}

#[gpui::test]
async fn the_open_in_pane_action_in_a_picker_without_pane_entries_echoes_and_keeps_it(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx, _) = setup(cx).await;
    let cx = &mut cx;
    let session = Session::completing_read(HOST, "Other: ")
        .source(Source::Fixed(vec![Candidate::text("one")]));
    let handle = cx.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            bongos_minibuffer::open(workspace, session, window, cx)
        })
    });
    cx.run_until_parked();
    let messages = capture_messages(cx);

    cx.dispatch_action(crate::actions::OpenInPane);
    cx.run_until_parked();

    assert_eq!(*messages.borrow(), [NO_PICKER]);
    assert!(handle.is_open(), "a picker without pane entries stays open");
}

#[gpui::test]
async fn m_o_on_a_recently_closed_row_opens_the_file_in_the_chosen_pane(cx: &mut TestAppContext) {
    let (workspace, mut cx, _) = setup(cx).await;
    let cx = &mut cx;
    let panes = cx.update(|window, cx| split_center(&workspace, 2, window, cx));
    let a = open(&workspace, &panes[0], "a.txt", cx).await;
    record_in_history(&panes[0], cx);
    open(&workspace, &panes[0], "b.txt", cx).await;
    close(&panes[0], a.entity_id(), cx);
    focus(&panes[0], cx);

    let handle = open_switcher(&workspace, cx);
    set_input(&handle, "a.txt", cx);
    cx.dispatch_action(minibuffer::Actions);
    cx.run_until_parked();
    answer("o", cx);

    let titles = cx.read(|cx| {
        panes[1]
            .read(cx)
            .items()
            .map(|item| item.tab_content_text(0, cx).to_string())
            .collect::<Vec<_>>()
    });
    assert_eq!(titles, ["a.txt"]);
    assert_eq!(
        items(&panes[0], cx).len(),
        1,
        "the source pane is as it was"
    );
}

/// Opens the switcher, with two files open when `with_files`, closes it first when
/// `close_first`, then closes the window. Says whether the switcher's preview is gone, and whether
/// the project of the window is.
async fn released_after_window_closes(
    with_files: bool,
    close_first: bool,
    cx: &mut TestAppContext,
) -> (bool, bool) {
    let (workspace, mut cx, _) = setup(cx).await;
    let cx = &mut cx;
    let project = cx.read(|cx| workspace.read(cx).project().downgrade());
    let pane = active_pane(&workspace, cx);
    if with_files {
        open(&workspace, &pane, "a.txt", cx).await;
        open(&workspace, &pane, "b.txt", cx).await;
    }
    let handle = open_switcher(&workspace, cx);
    select_next(cx);
    let preview = cx
        .read(|cx| current(cx, workspace.entity_id()))
        .expect("the switcher is registered")
        .preview;
    if close_first {
        cx.update(|window, cx| handle.close(window, cx));
        cx.run_until_parked();
    }
    drop((handle, pane, workspace));

    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
    (preview.upgrade().is_none(), project.upgrade().is_none())
}

#[gpui::test]
async fn closing_the_window_with_the_switcher_open_releases_its_project(cx: &mut TestAppContext) {
    let (preview, project) = released_after_window_closes(false, false, cx).await;
    assert!(preview, "the preview is released");
    assert!(project, "the project is released");
}

#[gpui::test]
async fn closing_the_window_releases_the_preview_of_a_switcher_that_previewed(
    cx: &mut TestAppContext,
) {
    let (preview, _) = released_after_window_closes(true, false, cx).await;
    assert!(preview, "the preview is released");
}

#[gpui::test]
async fn closing_the_window_after_the_switcher_closed_releases_its_preview(
    cx: &mut TestAppContext,
) {
    let (preview, _) = released_after_window_closes(true, true, cx).await;
    assert!(preview, "the preview is released");
}

/// The one clean view of a [`FakeKind`] buffer.
struct FakeItem {
    name: &'static str,
    focus_handle: FocusHandle,
}

impl EventEmitter<ItemEvent> for FakeItem {}

impl Focusable for FakeItem {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for FakeItem {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl Item for FakeItem {
    type Event = ItemEvent;

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(ItemEvent)) {
        f(*event)
    }

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        self.name.into()
    }
}

/// A buffer of the live buffer registry.
struct FakeKind {
    name: &'static str,
    rule: ShowRule,
    check: KillCheck,
}

impl FakeKind {
    fn clean(name: &'static str, rule: ShowRule) -> Self {
        Self {
            name,
            rule,
            check: KillCheck::Clean,
        }
    }

    fn modified(name: &'static str, rule: ShowRule) -> Self {
        Self {
            check: KillCheck::Modified,
            ..Self::clean(name, rule)
        }
    }
}

impl BufferKind for FakeKind {
    fn kind_name(&self) -> &'static str {
        "fake"
    }

    fn name(&self, _: &App) -> SharedString {
        self.name.into()
    }

    fn major_mode(&self, _: &App) -> ModeName {
        ModeName::new("fake-mode")
    }

    fn show_rule(&self) -> ShowRule {
        self.rule
    }

    fn new_view(
        &self,
        _: &Entity<Workspace>,
        _: &mut Window,
        cx: &mut App,
    ) -> Option<Box<dyn workspace::ItemHandle>> {
        let name = self.name;
        Some(Box::new(cx.new(|cx| FakeItem {
            name,
            focus_handle: cx.focus_handle(),
        })))
    }

    fn kill_check(&self, _: &App) -> KillCheck {
        self.check.clone()
    }

    fn kill(&self, _: &mut Window, _: &mut App) -> Task<anyhow::Result<()>> {
        Task::ready(Ok(()))
    }

    fn has_live_process(&self, _: &App) -> bool {
        false
    }

    fn restore_record(&self, _: &App) -> Option<RestoreRecord> {
        None
    }
}

fn register(kind: FakeKind, cx: &mut VisualTestContext) -> BufferId {
    let kind: Rc<dyn BufferKind> = Rc::new(kind);
    cx.update(|_, cx| live::register(kind, None, cx))
        .expect("the registry is installed")
}

fn show(
    id: BufferId,
    workspace: &Entity<Workspace>,
    pane: &Entity<Pane>,
    cx: &mut VisualTestContext,
) {
    cx.update(|window, cx| live::show(id, workspace, pane, window, cx));
    cx.run_until_parked();
}

/// A kill handler that records what it is asked to kill, and removes the buffers from the
/// registry when `removes`.
fn record_kills(removes: bool, cx: &mut VisualTestContext) -> Rc<RefCell<Vec<Vec<BufferId>>>> {
    let asked = Rc::new(RefCell::new(Vec::<Vec<BufferId>>::new()));
    cx.update(|_, cx| {
        let asked = asked.clone();
        live::set_kill_handler(
            move |ids, _, _, cx| {
                if removes {
                    for id in &ids {
                        live::remove(*id, cx);
                    }
                }
                asked.borrow_mut().push(ids);
                Task::ready(Ok(()))
            },
            cx,
        );
    });
    asked
}

#[gpui::test]
async fn ctrl_k_kills_a_live_buffer_through_the_registry(cx: &mut TestAppContext) {
    let (workspace, mut cx, _) = setup(cx).await;
    let cx = &mut cx;
    let asked = record_kills(false, cx);
    let id = register(FakeKind::clean("Doc.kt", ShowRule::Twice), cx);
    let pane = active_pane(&workspace, cx);
    show(id, &workspace, &pane, cx);
    let handle = open_switcher(&workspace, cx);
    answer("ctrl-k", cx);
    assert_eq!(*asked.borrow(), [vec![id]]);
    assert!(
        handle.is_open(),
        "a buffer that asks nothing keeps the switcher"
    );
}

#[gpui::test]
async fn kill_on_a_clean_buffer_removes_its_row_and_keeps_the_switcher_with_its_input(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx, _) = setup(cx).await;
    let cx = &mut cx;
    let asked = record_kills(true, cx);
    register(FakeKind::clean("a.txt", ShowRule::Twice), cx);
    let b = register(FakeKind::clean("b.txt", ShowRule::Twice), cx);
    register(FakeKind::clean("c.txt", ShowRule::Twice), cx);

    let handle = open_switcher(&workspace, cx);
    set_input(&handle, "txt", cx);
    select_next(cx);
    assert_eq!(titles(&workspace, cx), ["c.txt", "b.txt", "a.txt"]);

    // The real key, from the keymap.
    answer("ctrl-k", cx);

    assert_eq!(*asked.borrow(), [vec![b]]);
    assert_eq!(titles(&workspace, cx), ["c.txt", "a.txt"]);
    assert!(handle.is_open(), "the switcher stays");
    assert_eq!(cx.read(|cx| handle.input(cx)).as_deref(), Some("txt"));
    assert_eq!(cx.read(|cx| handle.selected_index(cx)), Some(1));
}

#[gpui::test]
async fn kill_on_the_only_buffer_leaves_no_row(cx: &mut TestAppContext) {
    let (workspace, mut cx, _) = setup(cx).await;
    let cx = &mut cx;
    record_kills(true, cx);
    register(FakeKind::clean("a.txt", ShowRule::Twice), cx);

    let handle = open_switcher(&workspace, cx);
    cx.dispatch_action(KillBuffer);
    cx.run_until_parked();

    assert_eq!(titles(&workspace, cx), Vec::<String>::new());
    assert!(handle.is_open());
    assert!(
        cx.read(|cx| handle.selected(cx)).is_none(),
        "no row is left"
    );
}

#[gpui::test]
async fn kill_on_a_modified_buffer_reopens_the_switcher_with_its_input_and_row(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx, _) = setup(cx).await;
    let cx = &mut cx;
    // The kill is answered with a cancel: nothing is removed.
    let asked = record_kills(false, cx);
    register(FakeKind::clean("a.txt", ShowRule::Twice), cx);
    let b = register(FakeKind::modified("b.txt", ShowRule::Twice), cx);
    register(FakeKind::clean("c.txt", ShowRule::Twice), cx);

    let old = open_switcher(&workspace, cx);
    set_input(&old, "txt", cx);
    select_next(cx);
    cx.dispatch_action(KillBuffer);
    cx.run_until_parked();

    assert_eq!(*asked.borrow(), [vec![b]]);
    assert!(!old.is_open(), "the switcher closes for the question");
    let reopened = switcher(&workspace, cx);
    assert_eq!(cx.read(|cx| reopened.input(cx)).as_deref(), Some("txt"));
    assert_eq!(cx.read(|cx| reopened.selected_index(cx)), Some(1));
    assert_eq!(titles(&workspace, cx), ["c.txt", "b.txt", "a.txt"]);
}

#[gpui::test]
async fn kill_on_a_recently_closed_row_says_it_is_not_a_buffer(cx: &mut TestAppContext) {
    let (workspace, mut cx, _) = setup(cx).await;
    let cx = &mut cx;
    let pane = active_pane(&workspace, cx);
    with_a_closed_file(&workspace, &pane, cx).await;
    let messages = capture_messages(cx);

    open_switcher(&workspace, cx);
    cx.dispatch_action(KillBuffer);
    cx.run_until_parked();

    assert_eq!(*messages.borrow(), [crate::switcher_kill::NOT_A_BUFFER]);
}

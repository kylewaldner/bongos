use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use bongos_buffers_core::live::{self, BufferKind};
use bongos_buffers_model::{BufferId, KillCheck, ModeName, RestoreRecord, ShowRule};
use bongos_emacs::actions::UniversalArgument;
use bongos_emacs::prefix_arg;
use bongos_minibuffer::minibuffer_for_window;
use gpui::{
    Action, App, AppContext as _, Axis, BorrowAppContext as _, Context, Entity, EntityId,
    EventEmitter, FocusHandle, Focusable, InteractiveElement as _, IntoElement, KeyBinding, Render,
    SharedString, Styled as _, Task, TestAppContext, VisualTestContext, Window, WindowHandle, div,
};
use project::{Fs as _, Project, ProjectPath};
use settings::SettingsStore;
use workspace::{
    AppState, MultiWorkspace, Pane, SplitDirection, Workspace, WorkspaceHandle as _,
    item::{Item, ItemHandle},
};

use crate::actions::{
    DeleteWindow, MoveBufferToPane, SplitWindowBelow, SplitWindowRight, ToggleDeleteOtherWindows,
};
use crate::test_support::{
    TreeSnapshot, add_editor, add_side_window, layout_snapshot, split_center,
};

/// A workspace in a multi-workspace window on a project of three 40-line files, `one.txt`,
/// `two.txt` and `three.txt`, none open yet. `ctrl-u` starts a prefix argument in an editor and
/// `f1` splits below.
async fn setup(
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, [ProjectPath; 3], VisualTestContext) {
    let params = cx.update(|cx| {
        let params = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        bongos_emacs::init(cx);
        bongos_minibuffer::init(cx);
        crate::init(cx);
        cx.bind_keys([
            KeyBinding::new("ctrl-u", UniversalArgument, Some("Editor")),
            KeyBinding::new("f1", SplitWindowBelow, None),
        ]);
        params
    });
    let fake = params.fs.as_fake();
    fake.create_dir("/root".as_ref()).await.unwrap();
    for name in ["one", "two", "three"] {
        let text = (1..=40)
            .map(|ix| format!("{name} {ix}\n"))
            .collect::<String>();
        fake.insert_file(format!("/root/{name}.txt"), text.into_bytes())
            .await;
    }
    let project = Project::test(params.fs.clone(), ["/root".as_ref()], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    let all = cx.read(|cx| workspace.file_project_paths(cx));
    let path = |name: &str| {
        all.iter()
            .find(|path| path.path.file_name() == Some(name))
            .unwrap()
            .clone()
    };
    let paths = [path("one.txt"), path("two.txt"), path("three.txt")];
    (workspace, paths, cx)
}

/// Opens `path` in `pane`, focused, and waits for it.
async fn open_in(
    workspace: &Entity<Workspace>,
    pane: &Entity<Pane>,
    path: &ProjectPath,
    cx: &mut VisualTestContext,
) {
    workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.open_path_preview(
                path.clone(),
                Some(pane.downgrade()),
                true,
                false,
                true,
                window,
                cx,
            )
        })
        .await
        .unwrap();
    cx.run_until_parked();
}

fn run(action: impl Action, cx: &mut VisualTestContext) {
    cx.dispatch_action(action);
    cx.run_until_parked();
}

fn center_panes(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<Entity<Pane>> {
    cx.update(|_, cx| workspace.read(cx).center_panes())
}

/// The center pane that holds focus.
fn focused_pane(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<Entity<Pane>> {
    cx.update(|window, cx| {
        workspace
            .read(cx)
            .center_panes()
            .into_iter()
            .find(|pane| pane.focus_handle(cx).contains_focused(window, cx))
    })
}

fn active_path(pane: &Entity<Pane>, cx: &mut VisualTestContext) -> Option<ProjectPath> {
    cx.update(|_, cx| {
        pane.read(cx)
            .active_item()
            .and_then(|item| item.project_path(cx))
    })
}

/// How many tabs are open in every pane of the window.
fn open_items(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> usize {
    cx.update(|_, cx| {
        workspace
            .read(cx)
            .panes()
            .iter()
            .map(|pane| pane.read(cx).items_len())
            .sum()
    })
}

fn focus_active_item(pane: &Entity<Pane>, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        let item = pane.read(cx).active_item().expect("an active item");
        window.focus(&item.item_focus_handle(cx), cx);
    });
    cx.run_until_parked();
}

/// The axis of the center's root split.
fn root_axis(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<Axis> {
    match cx.update(|_, cx| layout_snapshot(workspace, cx)).tree {
        TreeSnapshot::Axis { axis, .. } => Some(axis),
        TreeSnapshot::Pane(_) => None,
    }
}

/// The echo area's log, newest first.
fn echoed(cx: &mut VisualTestContext) -> Vec<String> {
    let strip = cx
        .update(|window, cx| minibuffer_for_window(window.window_handle(), cx))
        .expect("the window has a strip");
    strip.read_with(cx, |strip, _| {
        strip
            .messages()
            .into_iter()
            .map(|line| line.text.to_string())
            .collect()
    })
}

/// One center pane with `one.txt`, `two.txt` and `three.txt` opened in that order, so
/// `three.txt` is current and `two.txt` the most recent other buffer.
async fn three_buffers(
    workspace: &Entity<Workspace>,
    paths: &[ProjectPath; 3],
    cx: &mut VisualTestContext,
) -> Entity<Pane> {
    let pane = center_panes(workspace, cx).remove(0);
    for path in paths {
        open_in(workspace, &pane, path, cx).await;
    }
    pane
}

/// Splits in `direction`, and checks that the new pane follows the original along `axis`, shows
/// `two.txt` and has focus, and that the original still shows `three.txt`.
async fn check_split(action: impl Action, axis: Axis, cx: &mut TestAppContext) {
    let (workspace, paths, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let pane = three_buffers(&workspace, &paths, cx).await;
    run(action, cx);
    let panes = center_panes(&workspace, cx);
    assert_eq!(panes.len(), 2);
    assert_eq!(panes[0], pane);
    assert_eq!(root_axis(&workspace, cx), Some(axis));
    assert_eq!(active_path(&panes[1], cx), Some(paths[1].clone()));
    assert_eq!(active_path(&pane, cx), Some(paths[2].clone()));
    assert_eq!(focused_pane(&workspace, cx), Some(panes[1].clone()));
}

#[gpui::test]
async fn test_split_below_shows_recent_other_buffer(cx: &mut TestAppContext) {
    check_split(SplitWindowBelow, Axis::Vertical, cx).await;
}

#[gpui::test]
async fn test_split_right_shows_recent_other_buffer(cx: &mut TestAppContext) {
    check_split(SplitWindowRight, Axis::Horizontal, cx).await;
}

#[gpui::test]
async fn test_split_with_one_buffer_shows_it(cx: &mut TestAppContext) {
    let (workspace, paths, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let pane = center_panes(&workspace, cx).remove(0);
    open_in(&workspace, &pane, &paths[0], cx).await;
    run(SplitWindowRight, cx);
    let panes = center_panes(&workspace, cx);
    assert_eq!(panes.len(), 2);
    assert_eq!(active_path(&panes[0], cx), Some(paths[0].clone()));
    assert_eq!(active_path(&panes[1], cx), Some(paths[0].clone()));
    let ids = cx.update(|_, cx| {
        panes
            .iter()
            .map(|pane| pane.read(cx).active_item().map(|item| item.item_id()))
            .collect::<Vec<_>>()
    });
    assert_ne!(
        ids[0], ids[1],
        "the new pane shows a clone, not the same tab"
    );
}

#[gpui::test]
async fn test_split_with_prefix_argument_keeps_focus(cx: &mut TestAppContext) {
    let (workspace, paths, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let pane = three_buffers(&workspace, &paths, cx).await;
    cx.simulate_keystrokes("ctrl-u f1");
    cx.run_until_parked();
    let panes = center_panes(&workspace, cx);
    assert_eq!(panes.len(), 2);
    assert_eq!(root_axis(&workspace, cx), Some(Axis::Vertical));
    assert_eq!(active_path(&panes[1], cx), Some(paths[1].clone()));
    assert_eq!(focused_pane(&workspace, cx), Some(pane.clone()));
    assert_eq!(
        cx.update(|_, cx| workspace.read(cx).active_pane().clone()),
        pane
    );
    let left = cx.update(|window, cx| {
        (
            prefix_arg::pending(window, cx),
            prefix_arg::take(window, cx),
        )
    });
    assert_eq!(left, (None, None), "the argument is taken once");
}

#[gpui::test]
async fn test_split_while_zoomed_unzooms_first(cx: &mut TestAppContext) {
    let (workspace, paths, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let pane = three_buffers(&workspace, &paths, cx).await;
    let other = cx.update(|window, cx| {
        let other = workspace.update(cx, |workspace, cx| {
            workspace.split_pane(pane.clone(), workspace::SplitDirection::Right, window, cx)
        });
        add_editor(&workspace, &other, window, cx);
        other
    });
    cx.run_until_parked();
    focus_active_item(&pane, cx);
    run(ToggleDeleteOtherWindows, cx);
    assert!(cx.update(|_, cx| workspace.read(cx).zoomed_item().is_some()));
    run(SplitWindowBelow, cx);
    assert!(cx.update(|_, cx| workspace.read(cx).zoomed_item().is_none()));
    let panes = center_panes(&workspace, cx);
    assert_eq!(panes.len(), 3);
    let zoomed = cx.update(|_, cx| {
        panes
            .iter()
            .map(|pane| pane.read(cx).is_zoomed())
            .collect::<Vec<_>>()
    });
    assert_eq!(zoomed, vec![false; 3]);
    assert_eq!(panes[0], pane);
    assert_eq!(panes[2], other);
    assert_eq!(focused_pane(&workspace, cx), Some(panes[1].clone()));
}

#[gpui::test]
async fn test_delete_window_on_sole_pane_changes_nothing(cx: &mut TestAppContext) {
    let (workspace, paths, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let pane = three_buffers(&workspace, &paths, cx).await;
    let before = cx.update(|_, cx| layout_snapshot(&workspace, cx));
    run(DeleteWindow, cx);
    assert_eq!(echoed(cx), vec!["Sole pane".to_string()]);
    assert_eq!(cx.update(|_, cx| layout_snapshot(&workspace, cx)), before);
    assert_eq!(center_panes(&workspace, cx), vec![pane.clone()]);
    assert_eq!(focused_pane(&workspace, cx), Some(pane));
}

#[gpui::test]
async fn test_delete_window_moves_tabs_to_sibling_and_ends_dedication(cx: &mut TestAppContext) {
    let (workspace, paths, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let panes = cx.update(|window, cx| split_center(&workspace, 2, window, cx));
    cx.run_until_parked();
    open_in(&workspace, &panes[0], &paths[2], cx).await;
    open_in(&workspace, &panes[1], &paths[0], cx).await;
    open_in(&workspace, &panes[1], &paths[1], cx).await;
    cx.update(|_, cx| panes[1].update(cx, |pane, cx| pane.set_dedicated(true, cx)));
    assert_eq!(focused_pane(&workspace, cx), Some(panes[1].clone()));
    let items = open_items(&workspace, cx);
    run(DeleteWindow, cx);
    assert_eq!(center_panes(&workspace, cx), vec![panes[0].clone()]);
    assert_eq!(open_items(&workspace, cx), items);
    let moved = cx.update(|_, cx| {
        panes[0]
            .read(cx)
            .items()
            .filter_map(|item| item.project_path(cx))
            .collect::<Vec<_>>()
    });
    assert_eq!(
        moved,
        vec![paths[2].clone(), paths[0].clone(), paths[1].clone()]
    );
    assert_eq!(focused_pane(&workspace, cx), Some(panes[0].clone()));
    let dedicated = cx.update(|_, cx| {
        workspace
            .read(cx)
            .panes()
            .iter()
            .chain(&panes)
            .any(|pane| pane.read(cx).is_dedicated())
    });
    assert!(!dedicated, "no pane is dedicated");
}

#[gpui::test]
async fn test_delete_window_in_side_window_hides_its_buffer(cx: &mut TestAppContext) {
    let (workspace, paths, mut cx) = buffers_setup(true, cx).await;
    let cx = &mut cx;
    let center = center_panes(&workspace, cx).remove(0);
    open_in(&workspace, &center, &paths[0], cx).await;
    let before = cx.update(|_, cx| layout_snapshot(&workspace, cx));
    let center_items = item_ids(&center, cx);
    let (side, id, item) = cx.update(|window, cx| {
        let (side, id, item) = add_side_window(&workspace, SplitDirection::Down, window, cx);
        window.focus(&item.item_focus_handle(cx), cx);
        (side, id, item)
    });
    cx.run_until_parked();
    assert_eq!(
        center_panes(&workspace, cx),
        vec![center.clone(), side.clone()]
    );
    assert_eq!(focused_pane(&workspace, cx), Some(side));

    run(DeleteWindow, cx);
    assert_eq!(center_panes(&workspace, cx), vec![center.clone()]);
    assert_eq!(cx.update(|_, cx| layout_snapshot(&workspace, cx)), before);
    assert_eq!(item_ids(&center, cx), center_items);
    let shown = cx.update(|_, cx| {
        workspace
            .read(cx)
            .panes()
            .iter()
            .any(|pane| pane.read(cx).index_for_item(item.as_ref()).is_some())
    });
    assert!(!shown, "no window shows the side window's buffer");
    assert!(listed(cx).contains(&id), "the buffer is hidden, not killed");
    assert_eq!(focused_pane(&workspace, cx), Some(center));
    assert_eq!(echoed(cx), Vec::<String>::new());
}

// While `buffers.enabled` is on, window commands follow the buffer's show rule.

/// The model of a test buffer, shared by all its views.
struct TestModel {
    text: String,
}

/// A view of a test buffer, with its own point.
struct TestView {
    focus_handle: FocusHandle,
    name: &'static str,
    model: Entity<TestModel>,
    point: usize,
}

impl EventEmitter<()> for TestView {}

impl Focusable for TestView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TestView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().track_focus(&self.focus_handle).size_full()
    }
}

impl Item for TestView {
    type Event = ();

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        self.name.into()
    }
}

struct TestKind {
    name: &'static str,
    rule: ShowRule,
    model: Entity<TestModel>,
    views_made: Cell<usize>,
}

impl BufferKind for TestKind {
    fn kind_name(&self) -> &'static str {
        "test"
    }

    fn name(&self, _: &App) -> SharedString {
        self.name.into()
    }

    fn major_mode(&self, _: &App) -> ModeName {
        ModeName::new("test-mode")
    }

    fn show_rule(&self) -> ShowRule {
        self.rule
    }

    fn new_view(
        &self,
        _: &Entity<Workspace>,
        _: &mut Window,
        cx: &mut App,
    ) -> Option<Box<dyn ItemHandle>> {
        self.views_made.set(self.views_made.get() + 1);
        let model = self.model.clone();
        let name = self.name;
        let view = cx.new(|cx| TestView {
            focus_handle: cx.focus_handle(),
            name,
            model,
            point: 0,
        });
        Some(Box::new(view))
    }

    fn kill_check(&self, _: &App) -> KillCheck {
        KillCheck::Clean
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

fn new_kind(name: &'static str, rule: ShowRule, cx: &mut App) -> Rc<TestKind> {
    Rc::new(TestKind {
        name,
        rule,
        model: cx.new(|_| TestModel {
            text: String::new(),
        }),
        views_made: Cell::new(0),
    })
}

/// [`setup`] with the live buffer registry installed and `buffers.enabled` set to `enabled`.
async fn buffers_setup(
    enabled: bool,
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, [ProjectPath; 3], VisualTestContext) {
    let (workspace, paths, mut cx) = setup(cx).await;
    cx.update(|_, cx| {
        bongos_buffers_core::init(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.buffers.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
    cx.run_until_parked();
    (workspace, paths, cx)
}

/// Registers a buffer of a new test kind, without showing it.
fn register(
    name: &'static str,
    rule: ShowRule,
    cx: &mut VisualTestContext,
) -> (BufferId, Rc<TestKind>) {
    cx.update(|_, cx| {
        let kind = new_kind(name, rule, cx);
        let dyn_kind: Rc<dyn BufferKind> = kind.clone();
        let id = live::register(dyn_kind, None, cx).expect("registry installed");
        (id, kind)
    })
}

/// Shows buffer `id` in `pane`, focused, and returns its view there.
fn show(
    id: BufferId,
    workspace: &Entity<Workspace>,
    pane: &Entity<Pane>,
    cx: &mut VisualTestContext,
) -> Box<dyn ItemHandle> {
    cx.update(|window, cx| live::show(id, workspace, pane, window, cx));
    cx.run_until_parked();
    cx.update(|_, cx| pane.read(cx).active_item().expect("the buffer is shown"))
}

/// Registers a buffer and shows it in `pane`.
fn show_new(
    name: &'static str,
    rule: ShowRule,
    workspace: &Entity<Workspace>,
    pane: &Entity<Pane>,
    cx: &mut VisualTestContext,
) -> (BufferId, Rc<TestKind>, Box<dyn ItemHandle>) {
    let (id, kind) = register(name, rule, cx);
    let item = show(id, workspace, pane, cx);
    (id, kind, item)
}

fn split_once(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<Pane> {
    let pane = cx.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            let pane = workspace.active_pane().clone();
            workspace.split_pane(pane, workspace::SplitDirection::Right, window, cx)
        })
    });
    cx.run_until_parked();
    pane
}

fn test_view(item: &dyn ItemHandle) -> Entity<TestView> {
    item.downcast::<TestView>().expect("a test view")
}

fn point(item: &dyn ItemHandle, cx: &mut VisualTestContext) -> usize {
    test_view(item).read_with(cx, |view, _| view.point)
}

fn item_ids(pane: &Entity<Pane>, cx: &mut VisualTestContext) -> Vec<EntityId> {
    cx.update(|_, cx| pane.read(cx).items().map(|item| item.item_id()).collect())
}

fn listed(cx: &mut VisualTestContext) -> Vec<BufferId> {
    let mut ids: Vec<BufferId> =
        cx.update(|_, cx| live::list(cx).into_iter().map(|row| row.id).collect());
    ids.sort();
    ids
}

fn sorted(mut ids: Vec<BufferId>) -> Vec<BufferId> {
    ids.sort();
    ids
}

/// Installs a fallback that records each call and shows a new `scratch` buffer in the
/// workspace's empty center pane.
fn scratch_fallback(cx: &mut VisualTestContext) -> Rc<RefCell<Vec<BufferId>>> {
    let calls = Rc::new(RefCell::new(Vec::new()));
    cx.update({
        let calls = calls.clone();
        |_, cx| {
            live::set_empty_window_fallback(
                move |workspace, window, cx| {
                    let kind = new_kind("scratch", ShowRule::Twice, cx);
                    let Some(id) = live::register(kind, None, cx) else {
                        return;
                    };
                    calls.borrow_mut().push(id);
                    let empty = workspace
                        .read(cx)
                        .center_panes()
                        .into_iter()
                        .find(|pane| pane.read(cx).items_len() == 0);
                    if let Some(pane) = empty {
                        live::show(id, workspace, &pane, window, cx);
                    }
                },
                cx,
            )
        }
    });
    calls
}

#[gpui::test]
async fn test_split_of_twice_buffer_adds_a_view_with_its_own_point(cx: &mut TestAppContext) {
    let (workspace, _, mut cx) = buffers_setup(true, cx).await;
    let cx = &mut cx;
    let pane = center_panes(&workspace, cx).remove(0);
    let (id, kind, first) = show_new("file", ShowRule::Twice, &workspace, &pane, cx);
    test_view(first.as_ref()).update(cx, |view, _| view.point = 5);

    run(SplitWindowRight, cx);
    let panes = center_panes(&workspace, cx);
    assert_eq!(panes.len(), 2);
    assert_eq!(item_ids(&panes[0], cx), vec![first.item_id()]);
    let second = cx.update(|_, cx| panes[1].read(cx).active_item().expect("a view"));
    assert_ne!(second.item_id(), first.item_id());
    assert_eq!(kind.views_made.get(), 2);
    cx.update(|_, cx| assert_eq!(live::id_for_item(second.as_ref(), cx), Some(id)));
    assert_eq!(focused_pane(&workspace, cx), Some(panes[1].clone()));

    // Point is per view; an edit through one view is seen by the other.
    assert_eq!(point(second.as_ref(), cx), 0);
    test_view(second.as_ref()).update(cx, |view, cx| {
        view.point = 2;
        view.model
            .update(cx, |model, _| model.text.push_str("shared"));
    });
    assert_eq!(point(first.as_ref(), cx), 5);
    let text = test_view(first.as_ref()).read_with(cx, |view, cx| view.model.read(cx).text.clone());
    assert_eq!(text, "shared");
    assert_eq!(listed(cx), vec![id]);
}

#[gpui::test]
async fn test_split_of_moves_buffer_moves_its_view(cx: &mut TestAppContext) {
    let (workspace, _, mut cx) = buffers_setup(true, cx).await;
    let cx = &mut cx;
    let fallbacks = scratch_fallback(cx);
    let pane = center_panes(&workspace, cx).remove(0);
    let (older, _) = register("older", ShowRule::Twice, cx);
    let (recent, _) = register("recent", ShowRule::Twice, cx);
    let (term, kind, item) = show_new("term", ShowRule::Moves, &workspace, &pane, cx);
    test_view(item.as_ref()).update(cx, |view, _| view.point = 3);

    run(SplitWindowBelow, cx);
    let panes = center_panes(&workspace, cx);
    assert_eq!(panes.len(), 2);
    assert_eq!(panes[0], pane);
    assert_eq!(item_ids(&panes[1], cx), vec![item.item_id()]);
    assert_eq!(kind.views_made.get(), 1);
    assert_eq!(point(item.as_ref(), cx), 3);
    assert_eq!(focused_pane(&workspace, cx), Some(panes[1].clone()));
    // The window it left shows the most recent other buffer.
    let left = cx.update(|_, cx| pane.read(cx).active_item().expect("a buffer is shown"));
    cx.update(|_, cx| assert_eq!(live::id_for_item(left.as_ref(), cx), Some(recent)));
    assert_eq!(item_ids(&pane, cx).len(), 1);
    assert!(fallbacks.borrow().is_empty());
    assert_eq!(listed(cx), sorted(vec![older, recent, term]));
}

#[gpui::test]
async fn test_public_split_pane_does_not_move_a_moves_buffer(cx: &mut TestAppContext) {
    // Diagram focus mode splits with this function while `buffers.enabled` is on.
    let (workspace, _, mut cx) = buffers_setup(true, cx).await;
    let cx = &mut cx;
    let pane = center_panes(&workspace, cx).remove(0);
    let (term, kind, item) = show_new("term", ShowRule::Moves, &workspace, &pane, cx);

    let new_pane = workspace
        .update_in(cx, |workspace, window, cx| {
            crate::split_pane(
                workspace,
                pane.clone(),
                SplitDirection::Right,
                true,
                window,
                cx,
            )
        })
        .await
        .expect("the pane is split");
    cx.run_until_parked();

    assert_eq!(center_panes(&workspace, cx).len(), 2);
    assert_eq!(item_ids(&pane, cx), vec![item.item_id()]);
    assert!(item_ids(&new_pane, cx).is_empty());
    assert_eq!(kind.views_made.get(), 1);
    assert_eq!(listed(cx), vec![term]);
}

#[gpui::test]
async fn test_delete_window_keeps_every_buffer(cx: &mut TestAppContext) {
    let (workspace, _, mut cx) = buffers_setup(true, cx).await;
    let cx = &mut cx;
    let fallbacks = scratch_fallback(cx);
    let first = center_panes(&workspace, cx).remove(0);
    let (a, _, a_item) = show_new("a", ShowRule::Twice, &workspace, &first, cx);
    let (b, _, b_item) = show_new("b", ShowRule::Twice, &workspace, &first, cx);
    let second = split_once(&workspace, cx);
    let (term, _, term_item) = show_new("term", ShowRule::Moves, &workspace, &second, cx);
    assert_eq!(focused_pane(&workspace, cx), Some(second.clone()));

    run(DeleteWindow, cx);
    assert_eq!(center_panes(&workspace, cx), vec![first.clone()]);
    assert_eq!(
        item_ids(&first, cx),
        vec![a_item.item_id(), b_item.item_id(), term_item.item_id()]
    );
    assert_eq!(listed(cx), sorted(vec![a, b, term]));
    assert!(
        fallbacks.borrow().is_empty(),
        "the closed window is not filled"
    );
}

#[gpui::test]
async fn test_delete_other_windows_and_back_keeps_every_buffer(cx: &mut TestAppContext) {
    let (workspace, _, mut cx) = buffers_setup(true, cx).await;
    let cx = &mut cx;
    let first = center_panes(&workspace, cx).remove(0);
    let (a, _, _) = show_new("a", ShowRule::Twice, &workspace, &first, cx);
    let second = split_once(&workspace, cx);
    let (term, _, _) = show_new("term", ShowRule::Moves, &workspace, &second, cx);
    let (hidden, _) = register("hidden", ShowRule::Twice, cx);
    let items = open_items(&workspace, cx);

    run(ToggleDeleteOtherWindows, cx);
    assert!(cx.update(|_, cx| workspace.read(cx).zoomed_item().is_some()));
    assert_eq!(listed(cx), sorted(vec![a, term, hidden]));
    run(ToggleDeleteOtherWindows, cx);
    assert!(cx.update(|_, cx| workspace.read(cx).zoomed_item().is_none()));
    assert_eq!(center_panes(&workspace, cx), vec![first, second]);
    assert_eq!(open_items(&workspace, cx), items);
    assert_eq!(listed(cx), sorted(vec![a, term, hidden]));
}

#[gpui::test]
async fn test_window_emptied_by_a_move_shows_the_fallback(cx: &mut TestAppContext) {
    let (workspace, _, mut cx) = buffers_setup(true, cx).await;
    let cx = &mut cx;
    let fallbacks = scratch_fallback(cx);
    let pane = center_panes(&workspace, cx).remove(0);
    let (term, _, item) = show_new("term", ShowRule::Moves, &workspace, &pane, cx);

    run(SplitWindowRight, cx);
    let panes = center_panes(&workspace, cx);
    assert_eq!(panes.len(), 2);
    assert_eq!(item_ids(&panes[1], cx), vec![item.item_id()]);
    let scratch = fallbacks.borrow().clone();
    assert_eq!(scratch.len(), 1, "the fallback runs once");
    let left = cx.update(|_, cx| pane.read(cx).active_item().expect("the fallback shows one"));
    cx.update(|_, cx| assert_eq!(live::id_for_item(left.as_ref(), cx), Some(scratch[0])));
    assert_eq!(listed(cx), sorted(vec![term, scratch[0]]));
}

#[gpui::test]
async fn test_move_buffer_to_pane_moves_the_view_with_its_point(cx: &mut TestAppContext) {
    let (workspace, _, mut cx) = buffers_setup(true, cx).await;
    let cx = &mut cx;
    let first = center_panes(&workspace, cx).remove(0);
    let (hidden, _) = register("hidden", ShowRule::Twice, cx);
    let second = split_once(&workspace, cx);
    let (other, _, other_item) = show_new("other", ShowRule::Twice, &workspace, &second, cx);
    let (a, kind, a_item) = show_new("a", ShowRule::Twice, &workspace, &first, cx);
    test_view(a_item.as_ref()).update(cx, |view, _| view.point = 7);
    assert_eq!(focused_pane(&workspace, cx), Some(first.clone()));

    // With two windows the other one is picked at once.
    run(MoveBufferToPane, cx);
    assert_eq!(
        item_ids(&second, cx),
        vec![other_item.item_id(), a_item.item_id()]
    );
    assert_eq!(point(a_item.as_ref(), cx), 7);
    assert_eq!(kind.views_made.get(), 1);
    assert_eq!(focused_pane(&workspace, cx), Some(second.clone()));
    // The source window shows the most recent buffer no window shows.
    let left = cx.update(|_, cx| first.read(cx).active_item().expect("a buffer is shown"));
    cx.update(|_, cx| assert_eq!(live::id_for_item(left.as_ref(), cx), Some(hidden)));
    assert_eq!(listed(cx), sorted(vec![hidden, other, a]));
}

#[gpui::test]
async fn test_split_with_buffers_off_clones_as_before(cx: &mut TestAppContext) {
    let (workspace, paths, mut cx) = buffers_setup(false, cx).await;
    let cx = &mut cx;
    let pane = center_panes(&workspace, cx).remove(0);
    let (term, kind, term_item) = show_new("term", ShowRule::Moves, &workspace, &pane, cx);
    open_in(&workspace, &pane, &paths[0], cx).await;

    run(SplitWindowRight, cx);
    let panes = center_panes(&workspace, cx);
    assert_eq!(panes.len(), 2);
    // The listed buffer that cannot be cloned stays where it was.
    assert!(item_ids(&panes[0], cx).contains(&term_item.item_id()));
    assert_eq!(kind.views_made.get(), 1);
    assert_eq!(active_path(&panes[0], cx), Some(paths[0].clone()));
    assert_eq!(active_path(&panes[1], cx), Some(paths[0].clone()));
    let ids = cx.update(|_, cx| {
        panes
            .iter()
            .map(|pane| pane.read(cx).active_item().map(|item| item.item_id()))
            .collect::<Vec<_>>()
    });
    assert_ne!(ids[0], ids[1], "the new pane shows a clone");
    assert_eq!(listed(cx), vec![term]);
}

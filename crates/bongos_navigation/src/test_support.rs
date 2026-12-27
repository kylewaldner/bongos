//! Helpers for the tests of the navigation pickers.

use std::{ops::Range, path::PathBuf};

use editor::{Editor, scroll::ScrollOffset};
use gpui::{
    App, BorrowAppContext as _, Entity, EntityId, Focusable as _, Point as PixelPoint,
    TestAppContext, VisualTestContext, WindowHandle,
};
use language::Point;
use project::{Fs as _, Project, ProjectPath};
use settings::SettingsStore;
use workspace::{AppState, MultiWorkspace, Pane, Workspace, WorkspaceHandle as _};

/// Everything a picker must leave as it found it, to compare before it opens and after it ends.
#[derive(Clone, Debug, PartialEq)]
pub struct WorldSnapshot {
    /// Every pane that can hold items, in `Workspace::item_panes` order.
    pub panes: Vec<PaneSnapshot>,
    pub recent_navigation_history: Vec<(ProjectPath, Option<PathBuf>)>,
}

/// One pane.
#[derive(Clone, Debug, PartialEq)]
pub struct PaneSnapshot {
    pub pane: EntityId,
    pub items: Vec<EntityId>,
    pub active_index: usize,
    /// `(item, timestamp)` in the pane's activation order.
    pub activation_history: Vec<(EntityId, usize)>,
    /// Entries on the back and forward navigation stacks.
    pub nav_history: (usize, usize),
    pub tab_count: usize,
    /// The entity of the view in the pane's preview slot.
    pub preview: Option<EntityId>,
    pub editors: Vec<EditorSnapshot>,
}

/// One editor item.
#[derive(Clone, Debug, PartialEq)]
pub struct EditorSnapshot {
    pub item: EntityId,
    pub selections: Vec<Range<Point>>,
    pub scroll_position: PixelPoint<ScrollOffset>,
}

impl WorldSnapshot {
    /// The same snapshot with every preview slot empty.
    pub fn without_previews(mut self) -> Self {
        for pane in &mut self.panes {
            pane.preview = None;
        }
        self
    }
}

/// Captures every pane of `workspace` and its recent navigation history.
pub fn world_snapshot(workspace: &Entity<Workspace>, cx: &mut App) -> WorldSnapshot {
    let panes = workspace.read(cx).item_panes(cx);
    let panes = panes
        .iter()
        .map(|pane| {
            let (mut snapshot, items) = {
                let pane_ref = pane.read(cx);
                let items = pane_ref
                    .items()
                    .map(|item| item.boxed_clone())
                    .collect::<Vec<_>>();
                let snapshot = PaneSnapshot {
                    pane: pane.entity_id(),
                    items: items.iter().map(|item| item.item_id()).collect(),
                    active_index: pane_ref.active_item_index(),
                    activation_history: pane_ref
                        .activation_history()
                        .iter()
                        .map(|entry| (entry.entity_id, entry.timestamp))
                        .collect(),
                    nav_history: pane_ref.nav_history().stack_depths(),
                    tab_count: pane_ref.items_len(),
                    preview: pane_ref.preview().map(|view| view.entity_id()),
                    editors: Vec::new(),
                };
                (snapshot, items)
            };
            snapshot.editors = items
                .iter()
                .filter_map(|item| {
                    let editor = item.act_as::<Editor>(cx)?;
                    Some(editor_snapshot(item.item_id(), &editor, cx))
                })
                .collect();
            snapshot
        })
        .collect();
    let recent_navigation_history = workspace.read(cx).recent_navigation_history(None, cx);
    WorldSnapshot {
        panes,
        recent_navigation_history,
    }
}

fn editor_snapshot(item: EntityId, editor: &Entity<Editor>, cx: &mut App) -> EditorSnapshot {
    editor.update(cx, |editor, cx| {
        let display_snapshot = editor.display_snapshot(cx);
        EditorSnapshot {
            item,
            selections: editor.selections.ranges::<Point>(&display_snapshot),
            scroll_position: editor.scroll_position(cx),
        }
    })
}

/// A workspace on `/root` holding `files`, with the quick project search routed to the minibuffer.
pub(crate) async fn setup(
    cx: &mut TestAppContext,
    files: &[(&str, &str)],
) -> (Entity<Workspace>, VisualTestContext) {
    let params = cx.update(|cx| {
        let params = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_minibuffer::init(cx);
        bongos_query_replace::init(cx);
        crate::init(cx);
        params
    });
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let minibuffer = content.minibuffer.get_or_insert_default();
                minibuffer.enabled_for = Some(vec![crate::quick::session::HOST.to_string()]);
                minibuffer.style = Some(settings::MinibufferStyleContent::Minibuffer);
            });
        });
    });
    let fake = params.fs.as_fake();
    fake.create_dir("/root".as_ref())
        .await
        .expect("the root directory is created");
    for (name, content) in files {
        if let Some((dir, _)) = name.rsplit_once('/') {
            fake.create_dir(format!("/root/{dir}").as_ref())
                .await
                .expect("the directory is created");
        }
        fake.insert_file(format!("/root/{name}"), content.as_bytes().to_vec())
            .await;
    }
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
    (workspace, cx)
}

fn project_path(
    workspace: &Entity<Workspace>,
    name: &str,
    cx: &mut VisualTestContext,
) -> ProjectPath {
    cx.read(|cx| workspace.file_project_paths(cx))
        .into_iter()
        .find(|path| path.path.as_unix_str().ends_with(name))
        .expect("the file is in the worktree")
}

/// Opens `name` in the active pane and returns its editor.
pub(crate) async fn open_file(
    workspace: &Entity<Workspace>,
    name: &str,
    cx: &mut VisualTestContext,
) -> Entity<Editor> {
    let path = project_path(workspace, name, cx);
    let task = workspace.update_in(cx, |workspace, window, cx| {
        workspace.open_path(path, None, true, window, cx)
    });
    let item = task.await.expect("the file opens");
    cx.run_until_parked();
    item.downcast::<Editor>().expect("an editor")
}

pub(crate) fn select(
    editor: &Entity<Editor>,
    range: std::ops::Range<Point>,
    cx: &mut VisualTestContext,
) {
    editor.update_in(cx, |editor, window, cx| {
        editor.change_selections(Default::default(), window, cx, |selections| {
            selections.select_ranges([range])
        });
    });
    cx.run_until_parked();
}

pub(crate) fn dispatch(name: &str, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        let action = cx.build_action(name, None).expect("the action exists");
        window.dispatch_action(action, cx);
    });
    cx.run_until_parked();
}

pub(crate) fn type_text(text: &str, cx: &mut VisualTestContext) {
    cx.simulate_input(text);
    cx.run_until_parked();
}

pub(crate) fn active_pane(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Entity<Pane> {
    cx.read(|cx| workspace.read(cx).active_pane().clone())
}

pub(crate) fn active_editor(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Entity<Editor> {
    cx.read(|cx| workspace.read(cx).active_item_as::<Editor>(cx))
        .expect("an editor is active")
}

pub(crate) fn selections(
    editor: &Entity<Editor>,
    cx: &mut VisualTestContext,
) -> Vec<std::ops::Range<Point>> {
    editor.update(cx, |editor, cx| {
        let snapshot = editor.display_snapshot(cx);
        editor.selections.ranges::<Point>(&snapshot)
    })
}

pub(crate) fn file_name(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> String {
    cx.read(|cx| {
        let buffer = editor
            .read(cx)
            .buffer()
            .read(cx)
            .as_singleton()
            .expect("one buffer");
        let file = buffer.read(cx).file().expect("a file");
        file.path().as_unix_str().to_string()
    })
}

/// The world as a picker must leave it. Focus going to the picker and back stamps the pane's
/// active item again, so activations are compared by order, not by stamp.
pub(crate) fn world(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> WorldSnapshot {
    let mut world = cx.update(|_, cx| world_snapshot(workspace, cx));
    for pane in &mut world.panes {
        for (_, stamp) in &mut pane.activation_history {
            *stamp = 0;
        }
    }
    world
}

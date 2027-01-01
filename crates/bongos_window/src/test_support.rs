//! Helpers for tests of window commands: a snapshot of the whole layout to compare before and
//! after a command, and builders for pane trees with editors, terminals and side windows.

use std::rc::Rc;

use bongos_buffers_core::{
    live::{self, BufferKind},
    surface::SURFACE_KIND,
};
use bongos_buffers_model::{BufferId, KillCheck, ModeName, RestoreRecord, ShowRule};
use editor::Editor;
use gpui::{
    App, AppContext as _, Axis, Context, Entity, EntityId, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, Point, Render, SharedString, Styled as _, Task, Window,
    div,
};
use terminal::TerminalBuilder;
use terminal_view::TerminalView;
use workspace::{
    Pane, SplitDirection, Workspace,
    item::{Item, ItemHandle},
    pane_group::Member,
};

/// `names` as `<name>.txt` files of `lines` lines each, `<name> <line>`, for a test project.
pub fn numbered_files(names: &[&str], lines: usize) -> Vec<(String, String)> {
    names
        .iter()
        .map(|name| {
            let text = (1..=lines)
                .map(|ix| format!("{name} {ix}\n"))
                .collect::<String>();
            (format!("{name}.txt"), text)
        })
        .collect()
}

/// The borrowed form of `files` that the window bootstrap's options take.
pub fn file_refs(files: &[(String, String)]) -> Vec<(&str, &str)> {
    files
        .iter()
        .map(|(path, text)| (path.as_str(), text.as_str()))
        .collect()
}

/// One pane: what a window command could change in it.
#[derive(Debug, Clone, PartialEq)]
pub struct PaneSnapshot {
    pub items: Vec<EntityId>,
    pub active_index: usize,
    pub pinned_count: usize,
    pub preview_item: Option<EntityId>,
    /// Entries on the back and forward navigation stacks.
    pub nav_history: (usize, usize),
    /// The scroll position of each item, `None` for an item that is not an editor.
    pub scroll_positions: Vec<Option<Point<f64>>>,
}

/// The pane tree of the center.
#[derive(Debug, Clone, PartialEq)]
pub enum TreeSnapshot {
    Pane(PaneSnapshot),
    Axis {
        axis: Axis,
        flexes: Vec<f32>,
        members: Vec<TreeSnapshot>,
    },
}

/// The center's tree shape, flexes and the state of every pane in it.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutSnapshot {
    pub tree: TreeSnapshot,
}

/// Captures the center layout of `workspace`.
pub fn layout_snapshot(workspace: &Entity<Workspace>, cx: &mut App) -> LayoutSnapshot {
    let root = workspace.read(cx).center_group().root.clone();
    LayoutSnapshot {
        tree: snapshot_member(&root, cx),
    }
}

fn snapshot_member(member: &Member, cx: &mut App) -> TreeSnapshot {
    match member {
        Member::Pane(pane) => TreeSnapshot::Pane(snapshot_pane(pane, cx)),
        Member::Axis(axis) => TreeSnapshot::Axis {
            axis: axis.axis,
            flexes: axis.flexes.lock().clone(),
            members: axis
                .members
                .iter()
                .map(|member| snapshot_member(member, cx))
                .collect(),
        },
    }
}

fn snapshot_pane(pane: &Entity<Pane>, cx: &mut App) -> PaneSnapshot {
    let (handles, active_index, pinned_count, preview_item, nav_history) = {
        let pane = pane.read(cx);
        (
            pane.items()
                .map(|item| item.boxed_clone())
                .collect::<Vec<_>>(),
            pane.active_item_index(),
            pane.pinned_count(),
            pane.preview_item_id(),
            pane.nav_history().stack_depths(),
        )
    };
    let scroll_positions = handles
        .iter()
        .map(|item| {
            item.act_as::<Editor>(cx)
                .map(|editor| editor.update(cx, |editor, cx| editor.scroll_position(cx)))
        })
        .collect();
    PaneSnapshot {
        items: handles.iter().map(|item| item.item_id()).collect(),
        active_index,
        pinned_count,
        preview_item,
        nav_history,
        scroll_positions,
    }
}

/// Splits the active center pane to the right until the center has `count` panes, and returns
/// them in tree order. The first pane is the one that exists already.
pub fn split_center(
    workspace: &Entity<Workspace>,
    count: usize,
    window: &mut Window,
    cx: &mut App,
) -> Vec<Entity<Pane>> {
    workspace.update(cx, |workspace, cx| {
        let mut last = workspace.center_panes().pop().expect("a center pane");
        for _ in workspace.center_panes().len()..count {
            last = workspace.split_pane(last, SplitDirection::Right, window, cx);
        }
        workspace.center_panes()
    })
}

/// Opens a new single-line editor in `pane`, as its active item.
pub fn add_editor(
    workspace: &Entity<Workspace>,
    pane: &Entity<Pane>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Editor> {
    let editor = cx.new(|cx| Editor::single_line(window, cx));
    workspace.update(cx, |workspace, cx| {
        workspace.add_item(
            pane.clone(),
            Box::new(editor.clone()),
            None,
            true,
            true,
            window,
            cx,
        );
    });
    editor
}

/// Opens a display-only terminal (no process) in `pane`, as its active item.
pub fn add_terminal(
    workspace: &Entity<Workspace>,
    pane: &Entity<Pane>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<TerminalView> {
    let project = workspace.read(cx).project().clone();
    let weak_workspace = workspace.downgrade();
    let terminal = cx.new(|cx| {
        TerminalBuilder::new_display_only(
            Default::default(),
            terminal::terminal_settings::AlternateScroll::On,
            None,
            0,
            cx.background_executor(),
            util::paths::PathStyle::local(),
        )
        .subscribe(cx)
    });
    let view = cx.new(|cx| {
        TerminalView::new(
            terminal,
            weak_workspace,
            None,
            project.downgrade(),
            window,
            cx,
        )
    });
    pane.update(cx, |pane, cx| {
        pane.add_item(Box::new(view.clone()), true, false, None, window, cx);
    });
    view
}

/// A view a side window shows in tests, standing in for a surface such as the project tree.
pub struct SideView {
    focus_handle: FocusHandle,
}

impl EventEmitter<()> for SideView {}

impl Focusable for SideView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SideView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().track_focus(&self.focus_handle).size_full()
    }
}

impl Item for SideView {
    type Event = ();

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        "side".into()
    }
}

/// A surface buffer kind whose one view is a [`SideView`].
struct SideKind;

impl BufferKind for SideKind {
    fn kind_name(&self) -> &'static str {
        SURFACE_KIND
    }

    fn name(&self, _: &App) -> SharedString {
        "side".into()
    }

    fn major_mode(&self, _: &App) -> ModeName {
        ModeName::new("side-mode")
    }

    fn show_rule(&self) -> ShowRule {
        ShowRule::Moves
    }

    fn new_view(
        &self,
        _: &Entity<Workspace>,
        _: &mut Window,
        cx: &mut App,
    ) -> Option<Box<dyn ItemHandle>> {
        let view = cx.new(|cx| SideView {
            focus_handle: cx.focus_handle(),
        });
        Some(Box::new(view))
    }

    fn kill_check(&self, _: &App) -> KillCheck {
        KillCheck::Clean
    }

    fn kill(&self, _: &mut Window, _: &mut App) -> Task<gpui::Result<()>> {
        Task::ready(Ok(()))
    }

    fn has_live_process(&self, _: &App) -> bool {
        false
    }

    fn restore_record(&self, _: &App) -> Option<RestoreRecord> {
        None
    }
}

/// Adds a side window along the `direction` edge of the center, as showing a surface does: a
/// dedicated pane showing a new surface buffer. Needs the live buffer registry
/// (`bongos_buffers_core::init`). Returns the pane, the buffer and its view.
pub fn add_side_window(
    workspace: &Entity<Workspace>,
    direction: SplitDirection,
    window: &mut Window,
    cx: &mut App,
) -> (Entity<Pane>, BufferId, Box<dyn ItemHandle>) {
    let id =
        live::register(Rc::new(SideKind), None, cx).expect("the live buffer registry is installed");
    let pane = workspace.update(cx, |workspace, cx| {
        workspace.split_pane_at_edge(direction, 0.25, window, cx)
    });
    pane.update(cx, |pane, cx| pane.set_dedicated(true, cx));
    live::show(id, workspace, &pane, window, cx);
    let item = pane
        .read(cx)
        .active_item()
        .expect("the side window shows its buffer");
    (pane, id, item)
}

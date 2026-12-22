//! Tests of surfaces as buffers with two test view types.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use bongos_buffers_model::{BufferId, ModeName, ShowRule};
use gpui::{
    AnyWindowHandle, App, AppContext as _, BorrowAppContext as _, Context, Entity, FocusHandle,
    Focusable, InteractiveElement as _, IntoElement, Render, Styled as _, Task, TestAppContext,
    Window,
};
use project::{FakeFs, Project};
use settings::SettingsStore;
use theme::LoadThemes;
use workspace::{
    Pane, Workspace,
    item::{ItemHandle, SerializableItem},
};

use crate::{
    live::{self, LiveBuffers},
    surface::{
        self, Side, SurfaceItem, SurfaceRecord, SurfaceSize, SurfaceSpec, SurfaceView,
        restore_item, surface_buffer,
    },
};

struct Panel {
    focus_handle: FocusHandle,
    text: String,
    active: Vec<bool>,
    renders: Rc<Cell<usize>>,
}

impl Panel {
    fn new(renders: Rc<Cell<usize>>, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            text: String::new(),
            active: Vec::new(),
            renders,
        }
    }
}

impl Focusable for Panel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Panel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.renders.set(self.renders.get() + 1);
        gpui::div().size_full().track_focus(&self.focus_handle)
    }
}

impl SurfaceView for Panel {
    const KIND: &'static str = "TestPanelSurface";

    fn payload(&self, _: &App) -> String {
        self.text.clone()
    }

    fn restore(&mut self, payload: &str, _: &mut Window, _: &mut Context<Self>) {
        self.text = payload.to_string();
    }
}

struct Other {
    focus_handle: FocusHandle,
}

impl Focusable for Other {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Other {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

const PANEL_SIZE: SurfaceSize = SurfaceSize::Fraction(0.25);

fn init_test(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(LoadThemes::JustBase, cx);
        crate::init(cx);
    });
}

fn set_enabled(cx: &mut TestAppContext, enabled: bool) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.buffers.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
}

/// Registers `Panel` and returns the count of panels made.
fn register_panel(cx: &mut TestAppContext) -> Rc<Cell<usize>> {
    register_panel_with(ShowRule::Moves, cx)
}

/// Registers `Panel` with `show_rule` and returns the count of panels made.
fn register_panel_with(show_rule: ShowRule, cx: &mut TestAppContext) -> Rc<Cell<usize>> {
    let made = Rc::new(Cell::new(0));
    cx.update({
        let made = made.clone();
        |cx| {
            surface::register_surface(
                SurfaceSpec::<Panel> {
                    title: "Panel".into(),
                    mode: ModeName::new("panel-mode"),
                    side: Side::Right,
                    size: PANEL_SIZE,
                    constructor: Rc::new(move |_, _, cx| {
                        made.set(made.get() + 1);
                        Some(cx.new(|cx| Panel::new(Rc::new(Cell::new(0)), cx)))
                    }),
                    on_active: Some(Rc::new(|panel, active, _, _| panel.active.push(active))),
                    show_rule,
                },
                cx,
            )
        }
    });
    made
}

fn register_other(cx: &mut TestAppContext) -> Rc<Cell<usize>> {
    let made = Rc::new(Cell::new(0));
    cx.update({
        let made = made.clone();
        |cx| {
            surface::register_surface(
                SurfaceSpec::<Other> {
                    title: "Other".into(),
                    mode: ModeName::new("other-mode"),
                    side: Side::Bottom,
                    size: SurfaceSize::Pixels(200.),
                    constructor: Rc::new(move |_, _, cx| {
                        made.set(made.get() + 1);
                        Some(cx.new(|cx| Other {
                            focus_handle: cx.focus_handle(),
                        }))
                    }),
                    on_active: None,
                    show_rule: ShowRule::Moves,
                },
                cx,
            )
        }
    });
    made
}

async fn open_window(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<Workspace>) {
    let fs = FakeFs::new(cx.executor());
    let project = Project::test(fs, None, cx).await;
    let window = cx.add_window(|window, cx| Workspace::test_new(project, window, cx));
    let workspace = window.root(cx).expect("the window holds a workspace");
    (window.into(), workspace)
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

fn pane_items(pane: &Entity<Pane>, cx: &mut TestAppContext) -> Vec<Box<dyn ItemHandle>> {
    pane.read_with(cx, |pane, _| {
        pane.items().map(|item| item.boxed_clone()).collect()
    })
}

fn create_hidden(workspace: &Entity<Workspace>, window: AnyWindowHandle, cx: &mut TestAppContext) {
    in_window(cx, window, |window, cx| {
        surface::create_hidden(workspace, window, cx)
    });
}

fn find_panel(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> Option<Entity<Panel>> {
    workspace.read_with(cx, |workspace, cx| {
        workspace::buffers::surface::<Panel>(workspace, cx)
    })
}

fn show_panel(
    workspace: &Entity<Workspace>,
    focus: bool,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) -> Option<Entity<Panel>> {
    in_window(cx, window, |window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace::buffers::show_surface::<Panel>(workspace, focus, window, cx)
        })
    })
}

fn close_panel(workspace: &Entity<Workspace>, window: AnyWindowHandle, cx: &mut TestAppContext) {
    in_window(cx, window, |window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace::buffers::close_surface::<Panel>(workspace, window, cx)
        })
    });
}

fn panel_buffer(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> Option<BufferId> {
    cx.update(|cx| surface_buffer::<Panel>(workspace, cx))
}

/// Installs a kill handler that kills each buffer's kind.
fn kill_through_kinds(cx: &mut TestAppContext) {
    cx.update(|cx| {
        live::set_kill_handler(
            |ids, _, window, cx| {
                for id in ids {
                    let kind =
                        LiveBuffers::global(cx).and_then(|registry| registry.read(cx).kind(id));
                    if let Some(kind) = kind {
                        kind.kill(window, cx).detach();
                    }
                }
                Task::ready(Ok(()))
            },
            cx,
        )
    });
}

fn kill(
    id: BufferId,
    workspace: &Entity<Workspace>,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) {
    in_window(cx, window, |window, cx| {
        live::kill(id, workspace, window, cx).detach()
    });
}

fn surface_rows(cx: &mut TestAppContext) -> Vec<(String, usize)> {
    let mut rows: Vec<(String, usize)> = cx.update(|cx| {
        live::list(cx)
            .into_iter()
            .filter(|row| row.kind == "surface")
            .map(|row| (row.name.to_string(), row.shown_in.len()))
            .collect()
    });
    rows.sort();
    rows
}

#[gpui::test]
async fn surface_item_renders_its_view_and_carries_its_mode(cx: &mut TestAppContext) {
    init_test(cx);
    let renders = Rc::new(Cell::new(0));
    let view = cx.new(|cx| Panel::new(renders.clone(), cx));
    let window = cx.add_window({
        let view = view.clone();
        |_, _| {
            SurfaceItem::new(
                view,
                "Panel".into(),
                ModeName::new("panel-mode"),
                None,
                None,
            )
        }
    });
    cx.run_until_parked();
    let item = window.root(cx).expect("the window holds the item");

    assert!(renders.get() > 0);
    cx.update(|cx| {
        let handle: &dyn ItemHandle = &item;
        assert_eq!(handle.major_mode(cx).as_str(), "panel-mode");
        assert_eq!(handle.tab_content_text(0, cx).as_ref(), "Panel");
        assert_eq!(
            item.read(cx).focus_handle(cx),
            view.read(cx).focus_handle.clone()
        );
        assert_eq!(item.read(cx).view(), &view);
        assert_eq!(
            item.read(cx).show_rule(),
            bongos_buffers_model::ShowRule::Moves
        );
    });
}

#[gpui::test]
async fn surface_item_serializes_and_deserializes_by_kind(cx: &mut TestAppContext) {
    init_test(cx);
    set_enabled(cx, true);
    let made = register_panel(cx);
    let (window_1, workspace_1) = open_window(cx).await;
    let (window_2, workspace_2) = open_window(cx).await;
    show_panel(&workspace_1, false, window_1, cx).expect("the panel is shown");
    let item = pane_items(&active_pane(&workspace_1, cx), cx)
        .remove(0)
        .downcast::<SurfaceItem<Panel>>()
        .expect("a panel surface");
    let shown_view = item.read_with(cx, |item, _| item.view().clone());
    shown_view.update(cx, |panel, _| panel.text = "hello".into());

    assert_eq!(
        <SurfaceItem<Panel> as SerializableItem>::serialized_item_kind(),
        "TestPanelSurface"
    );
    let record = item.read_with(cx, |item, cx| item.record(cx));
    assert_eq!(
        record,
        SurfaceRecord {
            kind: "TestPanelSurface".into(),
            payload: "hello".into(),
        }
    );

    // Restored in another workspace: that workspace's own surface, with the saved state.
    let restored = in_window(cx, window_2, |window, cx| {
        restore_item::<Panel>(record.clone(), &workspace_2, window, cx)
    })
    .expect("a panel record restores a panel");
    let restored_view = restored.read_with(cx, |item, _| item.view().clone());
    assert_ne!(restored_view, shown_view);
    assert_eq!(
        restored_view.read_with(cx, |panel, _| panel.text.clone()),
        "hello"
    );
    assert_eq!(find_panel(&workspace_2, cx), Some(restored_view));
    assert_eq!(made.get(), 2);

    // A record of another kind restores nothing.
    let other = SurfaceRecord {
        kind: "Other".into(),
        payload: "hello".into(),
    };
    let refused = in_window(cx, window_2, |window, cx| {
        restore_item::<Panel>(other, &workspace_2, window, cx)
    });
    assert!(refused.is_err());
    assert_eq!(made.get(), 2);
}

#[gpui::test]
async fn surface_finds_a_hidden_surface_only_while_enabled(cx: &mut TestAppContext) {
    init_test(cx);
    let (window, workspace) = open_window(cx).await;
    let made = register_panel(cx);
    set_enabled(cx, false);

    // Off: `create_hidden` makes nothing.
    create_hidden(&workspace, window, cx);
    assert_eq!(made.get(), 0);
    assert!(surface_rows(cx).is_empty());

    set_enabled(cx, true);
    create_hidden(&workspace, window, cx);
    assert_eq!(made.get(), 1);

    // Off: no hook, so the docks are read and hold no panel.
    set_enabled(cx, false);
    assert_eq!(find_panel(&workspace, cx), None);

    set_enabled(cx, true);
    let found = find_panel(&workspace, cx).expect("the hidden panel is found");
    assert!(pane_items(&active_pane(&workspace, cx), cx).is_empty());
    assert_eq!(surface_rows(cx), vec![("Panel".to_string(), 0)]);
    // Found again, the same view.
    assert_eq!(find_panel(&workspace, cx), Some(found));
    assert_eq!(made.get(), 1);

    set_enabled(cx, false);
    assert_eq!(find_panel(&workspace, cx), None);
}

#[gpui::test]
async fn show_surface_goes_through_the_side_handler_and_recreates_after_a_kill(
    cx: &mut TestAppContext,
) {
    init_test(cx);
    set_enabled(cx, true);
    let made = register_panel(cx);
    let (window, workspace) = open_window(cx).await;
    let pane = active_pane(&workspace, cx);
    let asked = Rc::new(RefCell::new(Vec::new()));
    cx.update({
        let asked = asked.clone();
        |cx| {
            surface::set_side_handler(
                move |id, side, size, workspace, window, cx| {
                    asked.borrow_mut().push((id, side, size));
                    let pane = workspace.read(cx).active_pane().clone();
                    live::show(id, workspace, &pane, window, cx);
                },
                cx,
            )
        }
    });
    kill_through_kinds(cx);

    let first = show_panel(&workspace, true, window, cx).expect("the panel is shown");
    let first_id = panel_buffer(&workspace, cx).expect("the panel has a buffer");
    assert_eq!(*asked.borrow(), vec![(first_id, Side::Right, PANEL_SIZE)]);
    assert_eq!(pane_items(&pane, cx).len(), 1);
    in_window(cx, window, |window, cx| {
        assert!(first.read(cx).focus_handle.is_focused(window));
    });

    kill(first_id, &workspace, window, cx);
    assert!(pane_items(&pane, cx).is_empty());
    assert_eq!(find_panel(&workspace, cx), None);
    assert!(surface_rows(cx).is_empty());
    assert_eq!(made.get(), 1);

    let second = show_panel(&workspace, false, window, cx).expect("the panel is made again");
    assert_ne!(second, first);
    assert_eq!(made.get(), 2);
    let second_id = panel_buffer(&workspace, cx).expect("the panel has a buffer again");
    assert_ne!(second_id, first_id);
    assert_eq!(asked.borrow().len(), 2);
    assert_eq!(asked.borrow()[1], (second_id, Side::Right, PANEL_SIZE));
    assert_eq!(pane_items(&pane, cx).len(), 1);
    assert_eq!(find_panel(&workspace, cx), Some(second));
}

#[gpui::test]
async fn close_surface_hides_and_keeps_the_model(cx: &mut TestAppContext) {
    init_test(cx);
    set_enabled(cx, true);
    let made = register_panel(cx);
    let (window, workspace) = open_window(cx).await;
    let pane = active_pane(&workspace, cx);

    // No side handler: the panel shows in the active pane.
    let view = show_panel(&workspace, false, window, cx).expect("the panel is shown");
    view.update(cx, |panel, _| panel.text = "kept".into());
    assert_eq!(pane_items(&pane, cx).len(), 1);
    assert_eq!(surface_rows(cx), vec![("Panel".to_string(), 1)]);

    close_panel(&workspace, window, cx);
    assert!(pane_items(&pane, cx).is_empty());
    assert_eq!(surface_rows(cx), vec![("Panel".to_string(), 0)]);
    assert_eq!(find_panel(&workspace, cx), Some(view.clone()));

    // Shown again: the same view, with its state.
    let again = show_panel(&workspace, false, window, cx).expect("the panel is shown again");
    assert_eq!(again, view);
    assert_eq!(view.read_with(cx, |panel, _| panel.text.clone()), "kept");
    assert_eq!(made.get(), 1);
}

#[gpui::test]
async fn create_hidden_makes_one_hidden_entry_per_type_per_workspace(cx: &mut TestAppContext) {
    init_test(cx);
    set_enabled(cx, true);
    let panels = register_panel(cx);
    let others = register_other(cx);
    kill_through_kinds(cx);
    let (window_1, workspace_1) = open_window(cx).await;
    let (window_2, workspace_2) = open_window(cx).await;

    create_hidden(&workspace_1, window_1, cx);
    create_hidden(&workspace_1, window_1, cx);
    create_hidden(&workspace_2, window_2, cx);
    assert_eq!(
        surface_rows(cx),
        vec![
            ("Other".to_string(), 0),
            ("Other".to_string(), 0),
            ("Panel".to_string(), 0),
            ("Panel".to_string(), 0),
        ]
    );
    assert_eq!((panels.get(), others.get()), (2, 2));
    assert!(pane_items(&active_pane(&workspace_1, cx), cx).is_empty());
    assert_ne!(find_panel(&workspace_1, cx), find_panel(&workspace_2, cx));

    // A killed surface is not made again by `create_hidden`.
    let id = panel_buffer(&workspace_1, cx).expect("the panel has a buffer");
    kill(id, &workspace_1, window_1, cx);
    create_hidden(&workspace_1, window_1, cx);
    assert_eq!(
        surface_rows(cx),
        vec![
            ("Other".to_string(), 0),
            ("Other".to_string(), 0),
            ("Panel".to_string(), 0),
        ]
    );
    assert_eq!((panels.get(), others.get()), (2, 2));
    assert_eq!(find_panel(&workspace_1, cx), None);
}

#[gpui::test]
async fn set_active_is_forwarded_on_show_and_hide(cx: &mut TestAppContext) {
    init_test(cx);
    set_enabled(cx, true);
    register_panel(cx);
    let (window, workspace) = open_window(cx).await;
    let pane = active_pane(&workspace, cx);
    let active = |view: &Entity<Panel>, cx: &mut TestAppContext| {
        view.read_with(cx, |panel, _| panel.active.clone())
    };

    let view = show_panel(&workspace, false, window, cx).expect("the panel is shown");
    assert_eq!(active(&view, cx), vec![true]);
    // Showing it where it is already shown changes nothing.
    show_panel(&workspace, false, window, cx);
    assert_eq!(active(&view, cx), vec![true]);

    close_panel(&workspace, window, cx);
    assert_eq!(active(&view, cx), vec![true, false]);

    show_panel(&workspace, false, window, cx);
    assert_eq!(active(&view, cx), vec![true, false, true]);

    // Another tab in front of it hides it, and switching back shows it.
    let other_view = cx.new(|cx| Other {
        focus_handle: cx.focus_handle(),
    });
    let other = cx.new(|_| {
        SurfaceItem::new(
            other_view,
            "Other".into(),
            ModeName::new("other-mode"),
            None,
            None,
        )
    });
    in_window(cx, window, |window, cx| {
        pane.update(cx, |pane, cx| {
            pane.add_item(Box::new(other), true, true, None, window, cx)
        })
    });
    assert_eq!(active(&view, cx), vec![true, false, true, false]);
    in_window(cx, window, |window, cx| {
        pane.update(cx, |pane, cx| pane.activate_item(0, true, true, window, cx))
    });
    assert_eq!(active(&view, cx), vec![true, false, true, false, true]);

    // Shown again through the registry, as the buffer switcher does.
    in_window(cx, window, |window, cx| {
        pane.update(cx, |pane, cx| pane.activate_item(1, true, true, window, cx))
    });
    let id = panel_buffer(&workspace, cx).expect("the panel has a buffer");
    in_window(cx, window, |window, cx| {
        live::show(id, &workspace, &pane, window, cx)
    });
    assert_eq!(
        active(&view, cx),
        vec![true, false, true, false, true, false, true]
    );

    // A hide from the registry is forwarded too.
    let item = pane_items(&pane, cx).remove(0);
    in_window(cx, window, |window, cx| {
        live::hide(item.as_ref(), window, cx)
    });
    assert_eq!(
        active(&view, cx),
        vec![true, false, true, false, true, false, true, false]
    );
}

#[gpui::test]
async fn a_released_workspace_drops_its_surface_buffers(cx: &mut TestAppContext) {
    init_test(cx);
    set_enabled(cx, true);
    register_panel(cx);
    let (window_1, workspace_1) = open_window(cx).await;
    let (window_2, workspace_2) = open_window(cx).await;
    create_hidden(&workspace_1, window_1, cx);
    create_hidden(&workspace_2, window_2, cx);
    let view = find_panel(&workspace_1, cx)
        .expect("the hidden panel is found")
        .downgrade();
    assert_eq!(surface_rows(cx).len(), 2);

    drop(workspace_1);
    cx.update_window(window_1, |_, window, _| window.remove_window())
        .expect("the window is open");
    cx.run_until_parked();

    assert_eq!(surface_rows(cx), vec![("Panel".to_string(), 0)]);
    assert!(view.upgrade().is_none());
    assert!(find_panel(&workspace_2, cx).is_some());
}

#[gpui::test]
async fn a_twice_surface_gets_a_view_per_pane(cx: &mut TestAppContext) {
    init_test(cx);
    set_enabled(cx, true);
    let made = register_panel_with(ShowRule::Twice, cx);
    let (window, workspace) = open_window(cx).await;
    let first_pane = active_pane(&workspace, cx);
    create_hidden(&workspace, window, cx);
    let id = panel_buffer(&workspace, cx).expect("the panel has a buffer");
    let rule = cx.update(|cx| {
        LiveBuffers::global(cx)
            .and_then(|registry| registry.read(cx).kind(id).map(|k| k.show_rule()))
    });
    assert_eq!(rule, Some(ShowRule::Twice));
    let second_pane = in_window(cx, window, |window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.split_pane(
                first_pane.clone(),
                workspace::SplitDirection::Right,
                window,
                cx,
            )
        })
    });
    for pane in [&first_pane, &second_pane] {
        in_window(cx, window, |window, cx| {
            live::show(id, &workspace, pane, window, cx)
        });
    }
    assert_eq!(pane_items(&first_pane, cx).len(), 1);
    assert_eq!(pane_items(&second_pane, cx).len(), 1);
    assert_eq!(made.get(), 2);
    let views: Vec<_> = cx.update(|cx| {
        [&first_pane, &second_pane]
            .iter()
            .map(|pane| {
                let item = pane.read(cx).items().next().expect("the panel is shown");
                item.act_as::<SurfaceItem<Panel>>(cx)
                    .map(|item| item.read(cx).view().clone())
            })
            .collect()
    });
    assert!(views.iter().all(Option::is_some));
    assert_ne!(views[0], views[1]);
}

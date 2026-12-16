//! Hooks that let a buffer layer decide how pane items are closed.
//!
//! Every hook is optional. With no hook set, panes close and save items
//! exactly as they always have.

use std::{any::TypeId, collections::HashMap, future::Future, rc::Rc};

use gpui::{
    AnyView, App, AsyncWindowContext, Context, Entity, Global, TaskExt as _, WeakEntity, Window,
};

use crate::{Workspace, item::ItemHandle};

type HideHook = Rc<dyn Fn(&dyn ItemHandle, &mut App) -> bool>;
type HiddenDirtyHook = Rc<dyn Fn(&App) -> Vec<Box<dyn ItemHandle>>>;

struct GlobalHideHook(HideHook);

impl Global for GlobalHideHook {}

struct GlobalHiddenDirtyHook(HiddenDirtyHook);

impl Global for GlobalHiddenDirtyHook {}

/// Installs the hook asked whether closing an item from a pane should only
/// hide it: when the hook answers true, the pane drops its handle to the item
/// with no save prompt, and the item lives on for whoever else holds it.
/// Replaces any hook set before.
pub fn set_hide_hook(hook: impl Fn(&dyn ItemHandle, &mut App) -> bool + 'static, cx: &mut App) {
    cx.set_global(GlobalHideHook(Rc::new(hook)));
}

/// Removes the hide hook, restoring the normal close behavior.
pub fn clear_hide_hook(cx: &mut App) {
    if cx.has_global::<GlobalHideHook>() {
        cx.remove_global::<GlobalHideHook>();
    }
}

/// Whether closing `item` from a pane should hide it instead of closing it.
/// False when no hide hook is set.
pub fn should_hide(item: &dyn ItemHandle, cx: &mut App) -> bool {
    let Some(hook) = cx.try_global::<GlobalHideHook>().map(|hook| hook.0.clone()) else {
        return false;
    };
    hook(item, cx)
}

/// Installs the hook that lists items that are hidden from every pane but
/// still have unsaved changes. Replaces any hook set before.
pub fn set_hidden_dirty_hook(
    hook: impl Fn(&App) -> Vec<Box<dyn ItemHandle>> + 'static,
    cx: &mut App,
) {
    cx.set_global(GlobalHiddenDirtyHook(Rc::new(hook)));
}

/// Removes the hidden dirty items hook.
pub fn clear_hidden_dirty_hook(cx: &mut App) {
    if cx.has_global::<GlobalHiddenDirtyHook>() {
        cx.remove_global::<GlobalHiddenDirtyHook>();
    }
}

/// The hidden items with unsaved changes, as reported by the hidden dirty
/// items hook. Empty when no hook is set.
pub fn hidden_dirty_items(cx: &App) -> Vec<Box<dyn ItemHandle>> {
    match cx.try_global::<GlobalHiddenDirtyHook>() {
        Some(hook) => (hook.0.clone())(cx),
        None => Vec::new(),
    }
}

type FindSurface = Rc<dyn Fn(&Workspace, &App) -> Option<AnyView>>;
type ShowSurface =
    Rc<dyn Fn(&mut Workspace, bool, &mut Window, &mut Context<Workspace>) -> Option<AnyView>>;
type EnsureSurface =
    Rc<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) -> Option<AnyView>>;
type CloseSurface = Rc<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)>;

/// How a buffer layer finds, makes, shows and closes the surface of one view
/// type. The answers are type-erased; `surface`, `ensure_surface`,
/// `show_surface` and `close_surface` downcast them to the view type the hook
/// was set for.
#[derive(Clone)]
pub struct SurfaceHook {
    pub find: FindSurface,
    /// Makes the surface, hidden, when the workspace has none (it was killed
    /// or never made), and answers it without showing it.
    pub ensure: EnsureSurface,
    pub show: ShowSurface,
    pub close: CloseSurface,
}

#[derive(Default)]
struct GlobalSurfaceHooks(HashMap<TypeId, SurfaceHook>);

impl Global for GlobalSurfaceHooks {}

/// Installs the hook that answers `surface`, `show_surface` and
/// `close_surface` for view type `V`. Replaces any hook set before for `V`.
pub fn set_surface_hook<V: 'static>(hook: SurfaceHook, cx: &mut App) {
    cx.default_global::<GlobalSurfaceHooks>()
        .0
        .insert(TypeId::of::<V>(), hook);
}

/// Removes the surface hook for `V`, restoring the dock lookup.
pub fn clear_surface_hook<V: 'static>(cx: &mut App) {
    if cx.has_global::<GlobalSurfaceHooks>() {
        cx.global_mut::<GlobalSurfaceHooks>()
            .0
            .remove(&TypeId::of::<V>());
    }
}

fn surface_hook<V: 'static>(cx: &App) -> Option<SurfaceHook> {
    cx.try_global::<GlobalSurfaceHooks>()?
        .0
        .get(&TypeId::of::<V>())
        .cloned()
}

/// The view of type `V` the workspace shows as a surface. With a hook set for
/// `V` the hook answers first; the docks are searched for a panel of that type
/// when it has no surface, or with no hook.
pub fn surface<V: 'static>(workspace: &Workspace, cx: &App) -> Option<Entity<V>> {
    surface_hook::<V>(cx)
        .and_then(|hook| (hook.find)(workspace, cx))
        .and_then(|view| view.downcast::<V>().ok())
        .or_else(|| workspace.dock_view::<V>(cx))
}

/// Like [`surface`], but while a hook is set for `V` and the workspace has no
/// surface of that type and no docked panel, the surface is made, hidden.
pub fn ensure_surface<V: 'static>(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Option<Entity<V>> {
    if let Some(view) = surface::<V>(workspace, cx) {
        return Some(view);
    }
    let hook = surface_hook::<V>(cx)?;
    (hook.ensure)(workspace, window, cx)?.downcast::<V>().ok()
}

/// Runs `f` with the panel of type `P`, for actions that work through the
/// panel without showing it. The panel is the workspace's surface or docked
/// panel; while a surface hook answers for `P` and there is neither, the
/// surface is made hidden; with no hook and no docked panel, the panel is
/// loaded with `load` and added to the docks (unless one was added meanwhile)
/// first, unshown. Nothing runs when the panel cannot be had.
pub fn with_panel<P, F, Fut>(
    workspace: &mut Workspace,
    load: F,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    f: impl FnOnce(&mut Workspace, Entity<P>, &mut Window, &mut Context<Workspace>) + 'static,
) where
    P: crate::Panel,
    F: FnOnce(WeakEntity<Workspace>, AsyncWindowContext) -> Fut + 'static,
    Fut: Future<Output = anyhow::Result<Entity<P>>> + 'static,
{
    if let Some(panel) = ensure_surface::<P>(workspace, window, cx) {
        f(workspace, panel, window, cx);
        return;
    }
    if has_surface_hook::<P>(cx) {
        return;
    }
    load_panel(load, window, cx, f);
}

/// Loads the panel of type `P` with `load`, adds it to the docks unless one was
/// added meanwhile, and runs `f` with the docked panel.
fn load_panel<P, F, Fut>(
    load: F,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    f: impl FnOnce(&mut Workspace, Entity<P>, &mut Window, &mut Context<Workspace>) + 'static,
) where
    P: crate::Panel,
    F: FnOnce(WeakEntity<Workspace>, AsyncWindowContext) -> Fut + 'static,
    Fut: Future<Output = anyhow::Result<Entity<P>>> + 'static,
{
    cx.spawn_in(window, async move |workspace, cx| {
        let loaded = load(workspace.clone(), cx.clone()).await?;
        workspace.update_in(cx, |workspace, window, cx| {
            // Another load may have added a panel first.
            let panel = match workspace.panel::<P>(cx) {
                Some(panel) => panel,
                None => {
                    workspace.add_panel(loaded.clone(), window, cx);
                    loaded
                }
            };
            f(workspace, panel, window, cx);
        })
    })
    .detach_and_log_err(cx);
}

/// Shows the surface of type `V`, focusing it when `focus` is set. Without a
/// hook this opens the dock holding the panel of that type.
pub fn show_surface<V: 'static>(
    workspace: &mut Workspace,
    focus: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Option<Entity<V>> {
    match surface_hook::<V>(cx) {
        Some(hook) => (hook.show)(workspace, focus, window, cx)?
            .downcast::<V>()
            .ok(),
        None => workspace.show_dock_view::<V>(focus, window, cx),
    }
}

/// Whether a surface hook answers for `V`, so `surface`, `show_surface` and
/// `close_surface` do not read the docks.
pub fn has_surface_hook<V: 'static>(cx: &App) -> bool {
    surface_hook::<V>(cx).is_some()
}

/// Shows and focuses the panel of type `P` for a workspace whose docks may
/// hold none, as when the workspace was made while a surface stood in for
/// the panel. A docked panel is focused; otherwise, while a surface hook
/// answers for `P`, its surface is shown and focused; otherwise the panel is
/// loaded with `load`, added to the docks unless one was added meanwhile, and
/// focused.
pub fn focus_or_load_panel<P, F, Fut>(
    workspace: &mut Workspace,
    load: F,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) where
    P: crate::Panel,
    F: FnOnce(WeakEntity<Workspace>, AsyncWindowContext) -> Fut + 'static,
    Fut: Future<Output = anyhow::Result<Entity<P>>> + 'static,
{
    if workspace.panel::<P>(cx).is_some() {
        workspace.focus_panel::<P>(window, cx);
        return;
    }
    if has_surface_hook::<P>(cx) {
        show_surface::<P>(workspace, true, window, cx);
        return;
    }
    load_panel(load, window, cx, |workspace, _: Entity<P>, window, cx| {
        workspace.focus_panel::<P>(window, cx);
    });
}

/// Closes the surface of type `V`. Without a hook this closes the dock
/// holding the panel of that type.
pub fn close_surface<V: 'static>(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    match surface_hook::<V>(cx) {
        Some(hook) => (hook.close)(workspace, window, cx),
        None => workspace.close_dock_view::<V>(window, cx),
    }
}

#[cfg(test)]
mod surface_tests {
    use super::*;
    use crate::{DockPosition, dock::test::TestPanel};
    use fs::FakeFs;
    use gpui::{AppContext as _, TestAppContext, VisualTestContext};
    use project::Project;
    use std::cell::Cell;

    struct Undocked;

    impl gpui::Render for Undocked {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
            gpui::div()
        }
    }

    async fn workspace_with_panel(
        cx: &mut TestAppContext,
    ) -> (Entity<Workspace>, Entity<TestPanel>, &mut VisualTestContext) {
        crate::tests::init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));
        let panel = workspace.update_in(cx, |workspace, window, cx| {
            let panel = cx.new(|cx| TestPanel::new(DockPosition::Right, 100, cx));
            workspace.add_panel(panel.clone(), window, cx);
            panel
        });
        (workspace, panel, cx)
    }

    #[gpui::test]
    async fn test_surface_finds_docked_panel(cx: &mut TestAppContext) {
        let (workspace, panel, cx) = workspace_with_panel(cx).await;
        let found = workspace.read_with(cx, |workspace, cx| surface::<TestPanel>(workspace, cx));
        assert_eq!(found, Some(panel));
    }

    #[gpui::test]
    async fn test_show_surface_opens_and_focuses_dock(cx: &mut TestAppContext) {
        let (workspace, panel, cx) = workspace_with_panel(cx).await;
        let shown = workspace.update_in(cx, |workspace, window, cx| {
            show_surface::<TestPanel>(workspace, true, window, cx)
        });
        assert_eq!(shown, Some(panel.clone()));
        workspace.update_in(cx, |workspace, window, cx| {
            assert!(workspace.right_dock().read(cx).is_open());
            assert!(panel.read(cx).focus_handle.contains_focused(window, cx));
        });
    }

    #[gpui::test]
    async fn test_close_surface_closes_dock(cx: &mut TestAppContext) {
        let (workspace, _panel, cx) = workspace_with_panel(cx).await;
        workspace.update_in(cx, |workspace, window, cx| {
            show_surface::<TestPanel>(workspace, false, window, cx);
            assert!(workspace.right_dock().read(cx).is_open());
            close_surface::<TestPanel>(workspace, window, cx);
            assert!(!workspace.right_dock().read(cx).is_open());
        });
    }

    #[gpui::test]
    async fn test_surface_hook_answers_without_reading_docks(cx: &mut TestAppContext) {
        let (workspace, panel, cx) = workspace_with_panel(cx).await;
        let other = cx.new(|cx| TestPanel::new(DockPosition::Left, 101, cx));
        let closes = Rc::new(Cell::new(0));
        cx.update(|_, cx| {
            let find_other = other.clone();
            let show_other = other.clone();
            let closes = closes.clone();
            set_surface_hook::<TestPanel>(
                SurfaceHook {
                    find: Rc::new(move |_, _| Some(find_other.clone().into())),
                    ensure: Rc::new(|_, _, _| None),
                    show: Rc::new(move |_, _, _, _| Some(show_other.clone().into())),
                    close: Rc::new(move |_, _, _| closes.set(closes.get() + 1)),
                },
                cx,
            );
        });
        workspace.update_in(cx, |workspace, window, cx| {
            assert_eq!(surface::<TestPanel>(workspace, cx), Some(other.clone()));
            assert_ne!(surface::<TestPanel>(workspace, cx), Some(panel.clone()));
            let shown = show_surface::<TestPanel>(workspace, true, window, cx);
            assert_eq!(shown, Some(other.clone()));
            assert!(!workspace.right_dock().read(cx).is_open());
            close_surface::<TestPanel>(workspace, window, cx);
        });
        assert_eq!(closes.get(), 1);
        cx.update(|_, cx| clear_surface_hook::<TestPanel>(cx));
        let found = workspace.read_with(cx, |workspace, cx| surface::<TestPanel>(workspace, cx));
        assert_eq!(found, Some(panel));
    }

    #[gpui::test]
    async fn test_surface_falls_back_to_docks_and_ensure_makes_one(cx: &mut TestAppContext) {
        let (workspace, panel, cx) = workspace_with_panel(cx).await;
        let made = cx.new(|cx| TestPanel::new(DockPosition::Left, 102, cx));
        let surface_made = Rc::new(Cell::new(false));
        cx.update(|_, cx| {
            let (find_made, ensure_made) = (made.clone(), made.clone());
            let (find_flag, ensure_flag) = (surface_made.clone(), surface_made.clone());
            set_surface_hook::<TestPanel>(
                SurfaceHook {
                    find: Rc::new(move |_, _| {
                        find_flag.get().then(|| find_made.clone().into())
                    }),
                    ensure: Rc::new(move |_, _, _| {
                        ensure_flag.set(true);
                        Some(ensure_made.clone().into())
                    }),
                    show: Rc::new(|_, _, _, _| None),
                    close: Rc::new(|_, _, _| {}),
                },
                cx,
            );
        });
        workspace.update_in(cx, |workspace, window, cx| {
            // No surface yet: the docked panel answers, and ensuring makes nothing.
            assert_eq!(surface::<TestPanel>(workspace, cx), Some(panel.clone()));
            assert_eq!(
                ensure_surface::<TestPanel>(workspace, window, cx),
                Some(panel.clone())
            );
            assert!(!surface_made.get());
            workspace.remove_panel(&panel, window, cx);
            // Neither a surface nor a docked panel: ensuring makes the surface.
            assert_eq!(surface::<TestPanel>(workspace, cx), None);
            assert_eq!(
                ensure_surface::<TestPanel>(workspace, window, cx),
                Some(made.clone())
            );
            assert_eq!(surface::<TestPanel>(workspace, cx), Some(made.clone()));
        });
        cx.update(|_, cx| clear_surface_hook::<TestPanel>(cx));
    }

    #[gpui::test]
    async fn test_with_panel_loads_one_docked_panel_without_a_hook(cx: &mut TestAppContext) {
        crate::tests::init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));
        let runs = Rc::new(Cell::new(0));
        workspace.update_in(cx, |workspace, window, cx| {
            for _ in 0..2 {
                let runs = runs.clone();
                with_panel(
                    workspace,
                    |workspace, mut cx| async move {
                        workspace.update_in(&mut cx, |_, _, cx| {
                            cx.new(|cx| TestPanel::new(DockPosition::Right, 100, cx))
                        })
                    },
                    window,
                    cx,
                    move |_, _: Entity<TestPanel>, _, _| runs.set(runs.get() + 1),
                );
            }
        });
        cx.run_until_parked();
        assert_eq!(runs.get(), 2);
        workspace.update_in(cx, |workspace, window, cx| {
            assert!(workspace.panel::<TestPanel>(cx).is_some());
            assert!(!workspace.right_dock().read(cx).is_open(), "loaded unshown");
            let panel = workspace.panel::<TestPanel>(cx).expect("the loaded panel");
            workspace.remove_panel(&panel, window, cx);
            assert!(workspace.panel::<TestPanel>(cx).is_none(), "one panel was added");
        });
    }

    #[gpui::test]
    async fn test_surface_of_undocked_type_is_none(cx: &mut TestAppContext) {
        let (workspace, _panel, cx) = workspace_with_panel(cx).await;
        workspace.update_in(cx, |workspace, window, cx| {
            assert!(surface::<Undocked>(workspace, cx).is_none());
            assert!(show_surface::<Undocked>(workspace, true, window, cx).is_none());
        });
    }
}

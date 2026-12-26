//! Hooks that let a buffer layer decide how pane items are closed.
//!
//! Panes never prompt when an item is closed: a closed tab is only hidden, and the buffer layer's
//! registry keeps the item and its unsaved changes. Quitting, and closing the last window, ask
//! about unsaved changes. Every hook is optional.

use std::{any::TypeId, collections::HashMap, path::Path, rc::Rc};

use gpui::{AnyView, App, Context, Entity, Global, SharedString, Window};
use project::Worktree;

use crate::{Workspace, item::ItemHandle};

type HideHook = Rc<dyn Fn(&dyn ItemHandle, &mut App) -> bool>;
type HiddenDirtyHook = Rc<dyn Fn(&App) -> Vec<Box<dyn ItemHandle>>>;

struct GlobalHideHook(HideHook);

impl Global for GlobalHideHook {}

struct GlobalHiddenDirtyHook(HiddenDirtyHook);

impl Global for GlobalHiddenDirtyHook {}

/// Installs the hook that says which items the buffer layer keeps alive after
/// a pane drops them (closing a tab hides, whatever the answer), so closing a
/// window leaves their unsaved changes to the buffer layer instead of asking.
/// Replaces any hook set before.
pub fn set_hide_hook(hook: impl Fn(&dyn ItemHandle, &mut App) -> bool + 'static, cx: &mut App) {
    cx.set_global(GlobalHideHook(Rc::new(hook)));
}

/// Removes the hide hook.
pub fn clear_hide_hook(cx: &mut App) {
    if cx.has_global::<GlobalHideHook>() {
        cx.remove_global::<GlobalHideHook>();
    }
}

/// Whether the buffer layer keeps `item` alive when its pane drops it.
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

type UnviewableDirtyHook = Rc<dyn Fn(&App) -> Vec<SharedString>>;

struct GlobalUnviewableDirtyHook(UnviewableDirtyHook);

impl Global for GlobalUnviewableDirtyHook {}

/// Installs the hook that names the buffers with unsaved changes that have no view in any
/// window (their kind could make none), so the quit, which cannot save them, says it loses them.
/// Replaces any hook set before.
pub fn set_unviewable_dirty_hook(hook: impl Fn(&App) -> Vec<SharedString> + 'static, cx: &mut App) {
    cx.set_global(GlobalUnviewableDirtyHook(Rc::new(hook)));
}

/// The names of the buffers with unsaved changes no window can show, as reported by the
/// unviewable dirty hook. Empty when no hook is set.
pub fn unviewable_dirty_buffers(cx: &App) -> Vec<SharedString> {
    match cx.try_global::<GlobalUnviewableDirtyHook>() {
        Some(hook) => (hook.0.clone())(cx),
        None => Vec::new(),
    }
}

type RootLabelHook = Rc<dyn Fn(&Path, &App) -> Option<SharedString>>;

struct GlobalRootLabelHook(RootLabelHook);

impl Global for GlobalRootLabelHook {}

/// Installs the hook that names a worktree root for the window title and the title bar, given the
/// root's absolute path: `None` keeps the folder name. Replaces any hook set before.
pub fn set_root_label_hook(
    cx: &mut App,
    hook: impl Fn(&Path, &App) -> Option<SharedString> + 'static,
) {
    cx.set_global(GlobalRootLabelHook(Rc::new(hook)));
}

/// The name shown for the root of `worktree`: the root label hook's answer for its path, else the
/// folder name.
pub fn root_label(worktree: &Worktree, cx: &App) -> SharedString {
    let hooked = cx
        .try_global::<GlobalRootLabelHook>()
        .and_then(|hook| (hook.0.clone())(worktree.abs_path().as_ref(), cx));
    hooked.unwrap_or_else(|| SharedString::from(worktree.root_name_str().to_string()))
}

type TitleLabelHook = Rc<dyn Fn(&Workspace, &App) -> Option<SharedString>>;

struct GlobalTitleLabelHook(TitleLabelHook);

impl Global for GlobalTitleLabelHook {}

/// Installs the hook that names a whole workspace for the window title and the title bar, in
/// place of its worktree root names: `None` keeps them. Replaces any hook set before.
pub fn set_title_label_hook(
    hook: impl Fn(&Workspace, &App) -> Option<SharedString> + 'static,
    cx: &mut App,
) {
    cx.set_global(GlobalTitleLabelHook(Rc::new(hook)));
}

/// Removes the title label hook.
pub fn clear_title_label_hook(cx: &mut App) {
    if cx.has_global::<GlobalTitleLabelHook>() {
        cx.remove_global::<GlobalTitleLabelHook>();
    }
}

/// The name the title label hook gives `workspace`. `None` when no hook is set or it answers
/// `None`.
pub fn title_label(workspace: &Workspace, cx: &App) -> Option<SharedString> {
    let hook = cx.try_global::<GlobalTitleLabelHook>()?.0.clone();
    hook(workspace, cx)
}

/// What a view shown as a surface asks of whoever shows it: to be shown (revealing an entry,
/// say) or to be closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceEvent {
    Show,
    Close,
}

type FindSurface = Rc<dyn Fn(&Workspace, &App) -> Option<AnyView>>;
type ShowSurface =
    Rc<dyn Fn(&mut Workspace, bool, &mut Window, &mut Context<Workspace>) -> Option<AnyView>>;
type CloseSurface = Rc<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)>;

/// How a buffer layer finds, shows and closes the surface of one view type.
/// The answers are type-erased; `surface`, `show_surface` and `close_surface`
/// downcast them to the view type the hook was set for.
#[derive(Clone)]
pub struct SurfaceHook {
    pub find: FindSurface,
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

/// Removes the surface hook for `V`.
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

/// The view of type `V` the workspace shows as a surface, as the hook set for `V` answers.
/// `None` without a hook.
pub fn surface<V: 'static>(workspace: &Workspace, cx: &App) -> Option<Entity<V>> {
    let hook = surface_hook::<V>(cx)?;
    (hook.find)(workspace, cx)?.downcast::<V>().ok()
}

/// Shows the surface of type `V`, focusing it when `focus` is set. Does nothing and answers
/// `None` without a hook.
pub fn show_surface<V: 'static>(
    workspace: &mut Workspace,
    focus: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Option<Entity<V>> {
    let hook = surface_hook::<V>(cx)?;
    (hook.show)(workspace, focus, window, cx)?
        .downcast::<V>()
        .ok()
}

/// Whether a surface hook answers for `V`.
pub fn has_surface_hook<V: 'static>(cx: &App) -> bool {
    surface_hook::<V>(cx).is_some()
}

/// Closes the surface of type `V`. Does nothing without a hook.
pub fn close_surface<V: 'static>(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(hook) = surface_hook::<V>(cx) {
        (hook.close)(workspace, window, cx);
    }
}

/// Tests that need a surface view painted in the window show it in a center pane of its own.
#[cfg(any(test, feature = "test-support"))]
pub mod test {
    use super::*;
    use crate::{Pane, item::Item};
    use gpui::{
        AppContext as _, EventEmitter, FocusHandle, Focusable, IntoElement, ParentElement as _,
        Render, SharedString, Styled as _, div,
    };

    /// A center pane item that paints a view the app shows as a surface.
    pub struct CenterSurface {
        view: AnyView,
        focus_handle: FocusHandle,
        name: SharedString,
    }

    impl EventEmitter<()> for CenterSurface {}

    impl Focusable for CenterSurface {
        fn focus_handle(&self, _: &App) -> FocusHandle {
            self.focus_handle.clone()
        }
    }

    impl Render for CenterSurface {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.view.clone())
        }
    }

    impl Item for CenterSurface {
        type Event = ();

        fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
            self.name.clone()
        }
    }

    /// The pane and item of `workspace` that show the view of type `V`.
    fn find<V: 'static>(
        workspace: &Workspace,
        cx: &App,
    ) -> Option<(Entity<Pane>, Entity<CenterSurface>)> {
        workspace.panes().iter().find_map(|pane| {
            pane.read(cx).items().find_map(|item| {
                let item = item.downcast::<CenterSurface>()?;
                let shows_v = item.read(cx).view.clone().downcast::<V>().is_ok();
                shows_v.then(|| (pane.clone(), item))
            })
        })
    }

    /// Shows `view` in an item of a new dedicated pane along the bottom of the center of
    /// `workspace`, keeping the active pane active, so opened files go elsewhere, and answers the
    /// surface calls for `V` from such items: `surface::<V>` finds the view a workspace shows,
    /// `show_surface::<V>` activates its item and focuses the view when asked, and
    /// `close_surface::<V>` keeps it. The view's `SurfaceEvent::Show` shows and focuses it, as
    /// the app's surfaces do. Returns the new pane.
    pub fn show_in_center<V: Render + Focusable + EventEmitter<SurfaceEvent>>(
        workspace: &mut Workspace,
        view: Entity<V>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Pane> {
        set_surface_hook::<V>(
            SurfaceHook {
                find: Rc::new(|workspace, cx| {
                    find::<V>(workspace, cx).map(|(_, item)| item.read(cx).view.clone())
                }),
                show: Rc::new(|workspace, focus, window, cx| {
                    let (pane, item) = find::<V>(workspace, cx)?;
                    pane.update(cx, |pane, cx| {
                        if let Some(ix) = pane.index_for_item(&item) {
                            pane.activate_item(ix, false, false, window, cx);
                        }
                    });
                    if focus {
                        let focus_handle = item.read(cx).focus_handle.clone();
                        window.focus(&focus_handle, cx);
                    }
                    Some(item.read(cx).view.clone())
                }),
                close: Rc::new(|_, _, _| {}),
            },
            cx,
        );
        cx.subscribe_in(
            &view,
            window,
            |workspace, _, event: &SurfaceEvent, window, cx| match event {
                SurfaceEvent::Show => {
                    show_surface::<V>(workspace, true, window, cx);
                }
                SurfaceEvent::Close => close_surface::<V>(workspace, window, cx),
            },
        )
        .detach();
        let focus_handle = view.focus_handle(cx);
        let name = SharedString::from(std::any::type_name::<V>());
        let item = cx.new(|_| CenterSurface {
            view: view.into(),
            focus_handle,
            name,
        });
        let active_pane = workspace.active_pane().clone();
        let pane = workspace.split_pane_at_edge(crate::SplitDirection::Down, 0.3, window, cx);
        pane.update(cx, |pane, cx| {
            pane.add_item(Box::new(item), false, false, None, window, cx);
            pane.set_dedicated(true, cx);
        });
        workspace.set_active_pane(&active_pane, window, cx);
        window.focus(&active_pane.focus_handle(cx), cx);
        pane
    }
}

#[cfg(test)]
mod surface_tests {
    use super::*;
    use fs::FakeFs;
    use gpui::{AppContext as _, TestAppContext, VisualTestContext};
    use project::Project;
    use std::cell::Cell;

    struct TestSurface;

    impl gpui::Render for TestSurface {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
            gpui::div()
        }
    }

    async fn test_workspace(
        cx: &mut TestAppContext,
    ) -> (Entity<Workspace>, &mut VisualTestContext) {
        crate::tests::init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx))
    }

    #[gpui::test]
    async fn test_surface_hook_answers(cx: &mut TestAppContext) {
        let (workspace, cx) = test_workspace(cx).await;
        let surface_view = cx.new(|_| TestSurface);
        let closes = Rc::new(Cell::new(0));
        cx.update(|_, cx| {
            let find_view = surface_view.clone();
            let show_view = surface_view.clone();
            let closes = closes.clone();
            set_surface_hook::<TestSurface>(
                SurfaceHook {
                    find: Rc::new(move |_, _| Some(find_view.clone().into())),
                    show: Rc::new(move |_, _, _, _| Some(show_view.clone().into())),
                    close: Rc::new(move |_, _, _| closes.set(closes.get() + 1)),
                },
                cx,
            );
        });
        workspace.update_in(cx, |workspace, window, cx| {
            assert!(has_surface_hook::<TestSurface>(cx));
            assert_eq!(
                surface::<TestSurface>(workspace, cx),
                Some(surface_view.clone())
            );
            let shown = show_surface::<TestSurface>(workspace, true, window, cx);
            assert_eq!(shown, Some(surface_view.clone()));
            close_surface::<TestSurface>(workspace, window, cx);
        });
        assert_eq!(closes.get(), 1);
        cx.update(|_, cx| clear_surface_hook::<TestSurface>(cx));
        let found = workspace.read_with(cx, |workspace, cx| surface::<TestSurface>(workspace, cx));
        assert!(found.is_none());
    }

    #[gpui::test]
    async fn test_surface_without_hook_is_none(cx: &mut TestAppContext) {
        let (workspace, cx) = test_workspace(cx).await;
        workspace.update_in(cx, |workspace, window, cx| {
            assert!(!has_surface_hook::<TestSurface>(cx));
            assert!(surface::<TestSurface>(workspace, cx).is_none());
            assert!(show_surface::<TestSurface>(workspace, true, window, cx).is_none());
            close_surface::<TestSurface>(workspace, window, cx);
        });
    }
}

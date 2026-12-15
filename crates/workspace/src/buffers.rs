//! Hooks that let a buffer layer decide how pane items are closed.
//!
//! Every hook is optional. With no hook set, panes close and save items
//! exactly as they always have.

use std::rc::Rc;

use gpui::{App, Global};

use crate::item::ItemHandle;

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

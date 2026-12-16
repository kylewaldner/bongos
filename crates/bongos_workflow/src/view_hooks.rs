//! The seam between the engine and the views of workflows. The engine reports that runs changed,
//! that the open run views must read again, and that the focus must be watched; the views, when
//! their init installed [`ViewHooks`], do the drawing side of each. With none installed (the
//! headless binary installs none) each call does nothing.

use std::rc::Rc;

use gpui::{App, Global};

use crate::engine::WorkflowEngine;

/// The callbacks of the views. A field left `None` is a no-op.
#[derive(Default, Clone)]
pub struct ViewHooks {
    /// Called after the engine bumped the status revision.
    pub changed: Option<Rc<dyn Fn(&mut App)>>,
    /// Called when every open run view must read its run again.
    pub refresh_views: Option<Rc<dyn Fn(&mut App)>>,
    /// Called once the engine exists, to watch the focused task.
    pub observe_focus: Option<Rc<dyn Fn(&WorkflowEngine, &mut App)>>,
}

impl Global for ViewHooks {}

impl ViewHooks {
    /// Installs `hooks`, replacing any installed before.
    pub fn install(hooks: Self, cx: &mut App) {
        cx.set_global(hooks);
    }

    /// Whether any hooks are installed.
    pub fn is_installed(cx: &App) -> bool {
        cx.has_global::<Self>()
    }

    pub(crate) fn call_changed(cx: &mut App) {
        let hook = cx
            .try_global::<Self>()
            .and_then(|hooks| hooks.changed.clone());
        if let Some(hook) = hook {
            hook(cx);
        }
    }

    pub(crate) fn call_refresh_views(cx: &mut App) {
        let hook = cx
            .try_global::<Self>()
            .and_then(|hooks| hooks.refresh_views.clone());
        if let Some(hook) = hook {
            hook(cx);
        }
    }

    pub(crate) fn call_observe_focus(engine: &WorkflowEngine, cx: &mut App) {
        let hook = cx
            .try_global::<Self>()
            .and_then(|hooks| hooks.observe_focus.clone());
        if let Some(hook) = hook {
            hook(engine, cx);
        }
    }
}

/// The view half's init: installs the hooks that refresh the run views and watch the focus. When
/// the engine already exists, the focus is watched at once. Does nothing when hooks are installed.
pub(crate) fn install_views(cx: &mut App) {
    if ViewHooks::is_installed(cx) {
        return;
    }
    ViewHooks::install(
        ViewHooks {
            changed: None,
            refresh_views: Some(Rc::new(crate::run_view::refresh_open_views)),
            observe_focus: Some(Rc::new(crate::run_view::watch_focus)),
        },
        cx,
    );
    if let Some(engine) = cx.try_global::<WorkflowEngine>().cloned() {
        ViewHooks::call_observe_focus(&engine, cx);
    }
}

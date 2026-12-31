//! The seam between the engine and the views of workflows. The engine reports that runs changed,
//! that the open run views must read again, that the focus must be watched, and each event it
//! publishes; the views, when their init installed [`ViewHooks`], do the drawing side of each.
//! With none installed (the headless binary installs none) each call does nothing.

use std::rc::Rc;

use gpui::App;

use crate::engine::WorkflowEngine;
use crate::extensions::EngineExtensions;
use crate::lifecycle::WorkflowEvent;

/// The callbacks of the views. A field left `None` is a no-op.
#[derive(Default, Clone)]
pub struct ViewHooks {
    /// Called after the engine bumped the status revision.
    pub changed: Option<Rc<dyn Fn(&mut App)>>,
    /// Called when every open run view must read its run again.
    pub refresh_views: Option<Rc<dyn Fn(&mut App)>>,
    /// Called once the engine exists, to watch the focused task.
    pub observe_focus: Option<Rc<dyn Fn(&WorkflowEngine, &mut App)>>,
    /// Called for each event the engine publishes, before the status revision is bumped.
    pub on_event: Option<Rc<dyn Fn(&WorkflowEngine, &WorkflowEvent, &mut App)>>,
}

impl ViewHooks {
    /// Installs `hooks`, replacing any installed before.
    pub fn install(hooks: Self, cx: &mut App) {
        EngineExtensions::update(cx, |extensions| extensions.view_hooks.set(Rc::new(hooks)));
    }

    /// Whether any hooks are installed.
    pub fn is_installed(cx: &App) -> bool {
        EngineExtensions::try_read(cx)
            .is_some_and(|extensions| extensions.view_hooks.get().is_some())
    }

    pub(crate) fn call_changed(cx: &mut App) {
        let hook = EngineExtensions::try_read(cx)
            .and_then(|extensions| extensions.view_hooks.get())
            .and_then(|hooks| hooks.changed.clone());
        if let Some(hook) = hook {
            hook(cx);
        }
    }

    pub(crate) fn call_refresh_views(cx: &mut App) {
        let hook = EngineExtensions::try_read(cx)
            .and_then(|extensions| extensions.view_hooks.get())
            .and_then(|hooks| hooks.refresh_views.clone());
        if let Some(hook) = hook {
            hook(cx);
        }
    }

    pub(crate) fn call_observe_focus(engine: &WorkflowEngine, cx: &mut App) {
        let hook = EngineExtensions::try_read(cx)
            .and_then(|extensions| extensions.view_hooks.get())
            .and_then(|hooks| hooks.observe_focus.clone());
        if let Some(hook) = hook {
            hook(engine, cx);
        }
    }

    pub(crate) fn call_on_event(engine: &WorkflowEngine, event: &WorkflowEvent, cx: &mut App) {
        let hook = EngineExtensions::try_read(cx)
            .and_then(|extensions| extensions.view_hooks.get())
            .and_then(|hooks| hooks.on_event.clone());
        if let Some(hook) = hook {
            hook(engine, event, cx);
        }
    }
}

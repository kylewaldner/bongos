//! The seam between the engine and the views of workflows. The engine reports that runs changed,
//! that the open run views must read again, that the focus must be watched, and each event it
//! publishes; the views, when their init installed [`ViewHooks`], do the drawing side of each.
//! With none installed (the headless binary installs none) each call does nothing.

use std::rc::Rc;

use gpui::{App, Global};

use crate::engine::WorkflowEngine;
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

impl Global for ViewHooks {}

/// What [`crate::init`] installs for an engine built later: called right after the engine is
/// set up and before the focus is watched, to register its needs-you source and event observer.
/// Separate from [`ViewHooks`], which the views install after `init` and replace as a whole.
#[derive(Clone)]
pub(crate) struct EngineSetup(pub(crate) fn(&WorkflowEngine, &mut App));

impl Global for EngineSetup {}

impl EngineSetup {
    pub(crate) fn call(engine: &WorkflowEngine, cx: &mut App) {
        let setup = cx.try_global::<Self>().cloned();
        if let Some(Self(setup)) = setup {
            setup(engine, cx);
        }
    }
}

/// Bumped whenever the engine reports a change, so the status item refreshes.
#[derive(Default)]
pub struct Revision(u64);

impl Global for Revision {}

/// How many times the engine reported a change.
#[cfg(test)]
pub(crate) fn revision(cx: &App) -> u64 {
    cx.try_global::<Revision>().map_or(0, |revision| revision.0)
}

impl ViewHooks {
    /// Installs `hooks`, replacing any installed before.
    pub fn install(hooks: Self, cx: &mut App) {
        cx.set_global(hooks);
    }

    /// Whether any hooks are installed.
    pub fn is_installed(cx: &App) -> bool {
        cx.has_global::<Self>()
    }

    /// Bumps the status revision (with or without hooks installed), then calls the `changed` hook.
    pub(crate) fn call_changed(cx: &mut App) {
        let next = cx.default_global::<Revision>().0 + 1;
        cx.set_global(Revision(next));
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

    pub(crate) fn call_on_event(engine: &WorkflowEngine, event: &WorkflowEvent, cx: &mut App) {
        let hook = cx
            .try_global::<Self>()
            .and_then(|hooks| hooks.on_event.clone());
        if let Some(hook) = hook {
            hook(engine, event, cx);
        }
    }
}

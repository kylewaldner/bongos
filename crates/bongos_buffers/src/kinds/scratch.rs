//! Scratch buffers on the live buffer registry: every scratch buffer of feature 71's registry is
//! mirrored as an entry of the live registry. Closing a tab hides
//! the buffer; only a kill drops it, and a kill asks nothing and frees the name.
//!
//! A pane or window emptied by a hide or a move shows `*scratch*` while `scratch_buffers.enabled`
//! is on.

use std::{collections::HashMap, rc::Rc};

use anyhow::Result;
use bongos_buffers_core::{
    live::{self, BufferKind, LiveBuffers},
    modes::{Mode, ModeKind, ModeRegistry},
};
use bongos_buffers_model::{BufferId, KillCheck, ModeName, RestoreRecord, ShowRule, names};
use editor::Editor;
use gpui::{
    App, Context, Entity, EntityId, Global, SharedString, Subscription, Task, WeakEntity, Window,
};
use language::BufferEvent;
use project::Project;
use settings::Settings as _;
use util::ResultExt as _;
use workspace::{Workspace, item::ItemHandle};

use crate::ScratchBuffersSettings;
use crate::registry::{Origin, ScratchBuffers};

/// The major mode name of a scratch buffer.
pub const SCRATCH_MODE: &str = "scratch-mode";

/// The model of a scratch buffer on the live registry. The text and the editors stay with
/// feature 71's registry, looked up by name.
pub struct ScratchBuffer {
    name: SharedString,
}

impl BufferKind for ScratchBuffer {
    fn kind_name(&self) -> &'static str {
        "scratch"
    }

    fn name(&self, _cx: &App) -> SharedString {
        self.name.clone()
    }

    fn major_mode(&self, _cx: &App) -> ModeName {
        ModeName::new(SCRATCH_MODE)
    }

    fn show_rule(&self) -> ShowRule {
        ShowRule::Twice
    }

    fn new_view(
        &self,
        workspace: &Entity<Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Box<dyn ItemHandle>> {
        let editor = ScratchBuffers::view_for(&self.name, workspace, window, cx)?;
        Some(Box::new(editor))
    }

    fn kill_check(&self, _cx: &App) -> KillCheck {
        KillCheck::Clean
    }

    fn kill(&self, _window: &mut Window, cx: &mut App) -> Task<Result<()>> {
        ScratchBuffers::kill(&self.name, cx);
        Task::ready(Ok(()))
    }

    fn has_live_process(&self, _cx: &App) -> bool {
        false
    }

    fn watch(&self, changed: Rc<dyn Fn(&mut App)>, cx: &mut App) -> Option<Subscription> {
        let buffer = ScratchBuffers::global(cx)?
            .read(cx)
            .get(&self.name)?
            .buffer
            .clone();
        Some(
            cx.subscribe(&buffer, move |_, event: &BufferEvent, cx| {
                if matches!(event, BufferEvent::DirtyChanged) {
                    changed(cx);
                }
            }),
        )
    }

    fn restore_record(&self, _cx: &App) -> Option<RestoreRecord> {
        Some(RestoreRecord::Scratch {
            name: self.name.to_string(),
        })
    }
}

/// The live entry of every mirrored scratch buffer, by name.
#[derive(Default)]
struct ScratchLive {
    ids: HashMap<String, BufferId>,
}

impl Global for ScratchLive {}

/// The live entry of the scratch buffer that holds `buffer`, once it is mirrored.
pub(crate) fn id_of(buffer: &Entity<language::Buffer>, cx: &App) -> Option<BufferId> {
    let registry = ScratchBuffers::global(cx)?;
    let name = registry.read(cx).name_of(buffer)?;
    cx.try_global::<ScratchLive>()?.ids.get(name).copied()
}

/// Registers `scratch-mode`, mirrors scratch buffers into the live registry as they are shown,
/// and installs the empty window fallback.
pub(crate) fn init(cx: &mut App) {
    cx.set_global(ScratchLive::default());
    register_mode(cx);
    live::set_empty_window_fallback(show_scratch, cx);
    cx.observe_new(
        |_: &mut Workspace, window: Option<&mut Window>, cx: &mut Context<Workspace>| {
            let Some(window) = window else {
                return;
            };
            let workspace = cx.entity();
            cx.subscribe_in(
                &workspace,
                window,
                |workspace, entity, event, window, cx| {
                    if let workspace::Event::ItemAdded { item } = event {
                        item_added(workspace, entity, item.as_ref(), window, cx);
                    }
                },
            )
            .detach();
        },
    )
    .detach();
}

/// Registers `scratch-mode` in the mode registry, once.
fn register_mode(cx: &mut App) {
    let registry = cx.default_global::<ModeRegistry>();
    let name = ModeName::new(SCRATCH_MODE);
    if !registry.contains(&name) {
        registry
            .register(Mode::new(
                name,
                ModeKind::Major,
                "A buffer that belongs to no file",
            ))
            .log_err();
    }
}

/// Shows `*scratch*` in the active pane of a workspace whose pane a hide or a move emptied.
fn show_scratch(workspace: &Entity<Workspace>, window: &mut Window, cx: &mut App) {
    if !ScratchBuffersSettings::get_global(cx).enabled {
        return;
    }
    workspace.update(cx, |workspace, cx| {
        if ScratchBuffers::create(workspace, names::DEFAULT, Origin::User, window, cx).is_none() {
            return;
        }
        let pane = workspace.active_pane().clone();
        ScratchBuffers::reveal(names::DEFAULT, workspace, &pane, window, cx);
    });
}

/// Mirrors scratch buffer `name` into the live registry, unless it is mirrored already, and makes the editors that panes of `window` show its held views.
pub(crate) fn mirror(
    name: &str,
    buffer_id: EntityId,
    project: WeakEntity<Project>,
    window: Option<&Window>,
    cx: &mut App,
) -> Option<BufferId> {
    if cx.try_global::<ScratchLive>().is_none() {
        return None;
    }
    let known = cx.global::<ScratchLive>().ids.get(name).copied();
    let id = match known {
        Some(id)
            if LiveBuffers::global(cx).is_some_and(|live| live.read(cx).kind(id).is_some()) =>
        {
            id
        }
        _ => {
            let kind = Rc::new(ScratchBuffer {
                name: name.to_string().into(),
            });
            let id = live::register(kind, Some(project), cx)?;
            cx.global_mut::<ScratchLive>()
                .ids
                .insert(name.to_string(), id);
            id
        }
    };
    if let Some(window) = window {
        // The panes are read once the update the caller may be in ends.
        let handle = window.window_handle();
        cx.defer(move |cx| {
            let Some(registry) = ScratchBuffers::global(cx) else {
                return;
            };
            let views = registry.read(cx).pane_views(buffer_id, cx);
            handle
                .update(cx, |_, window, cx| {
                    for (workspace, pane, view_window, editor) in views {
                        if view_window == handle {
                            live::adopt_view(id, &workspace, &pane, Box::new(editor), window, cx);
                        }
                    }
                })
                .ok();
        });
    }
    Some(id)
}

/// Makes an editor of a scratch buffer a view of its live entry when a pane gets it.
fn item_added(
    workspace: &Workspace,
    entity: &Entity<Workspace>,
    item: &dyn ItemHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(editor) = item.downcast::<Editor>() else {
        return;
    };
    let Some(buffer) = editor.read(cx).buffer().read(cx).as_singleton() else {
        return;
    };
    let Some(registry) = ScratchBuffers::global(cx) else {
        return;
    };
    let (name, project) = {
        let registry = registry.read(cx);
        let Some(name) = registry.name_of(&buffer) else {
            return;
        };
        let Some(entry) = registry.get(name) else {
            return;
        };
        (name.to_string(), entry.project.clone())
    };
    let Some(id) = mirror(&name, buffer.entity_id(), project, None, cx) else {
        return;
    };
    let Some(pane) = workspace
        .panes()
        .iter()
        .find(|pane| {
            pane.read(cx)
                .items()
                .any(|held| held.item_id() == item.item_id())
        })
        .cloned()
    else {
        return;
    };
    live::adopt_view(id, entity, &pane, item.boxed_clone(), window, cx);
}

/// Drops the live entry of scratch buffer `name`, as the scratch registry dropped the buffer.
pub(crate) fn forget(name: &str, cx: &mut App) {
    if !cx.has_global::<ScratchLive>() {
        return;
    }
    let Some(id) = cx.global_mut::<ScratchLive>().ids.remove(name) else {
        return;
    };
    live::remove(id, cx);
}

/// [`forget`] once the current update ends, for a caller inside an update of the scratch
/// registry.
pub(crate) fn forget_later(name: &str, cx: &mut App) {
    let name = name.to_string();
    cx.defer(move |cx| {
        // The name may be taken again by a new scratch buffer meanwhile.
        let taken = ScratchBuffers::global(cx)
            .is_some_and(|registry| registry.read(cx).get(&name).is_some());
        if !taken {
            forget(&name, cx);
        }
    });
}

#[cfg(test)]
#[path = "scratch_tests.rs"]
mod tests;

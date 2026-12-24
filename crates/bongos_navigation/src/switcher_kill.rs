//! Killing the highlighted buffer from the switcher.
//!
//! The buffer is killed through the live buffer registry, which asks what the kill of that buffer
//! calls for: the switcher stays open for a buffer that asks nothing, and otherwise closes and
//! reopens around the question, with its input and selected row kept. The kept input and row live
//! only in the reopened session.

use std::collections::HashMap;

use bongos_buffers_core::live::{self, LiveBuffers};
use bongos_buffers_model::{BufferId, KillCheck};
use bongos_minibuffer::{SessionHandle, message};
use gpui::{App, Context, Entity, EntityId, Global, WeakEntity, Window};
use util::ResultExt as _;
use workspace::{MinibufferMessageKind, MinibufferRouting, Workspace};

use crate::preview::{Preview, PreviewSession};
use crate::registry::NO_PICKER;
use crate::switcher;

/// What the echo area says when the highlighted row is not an open buffer.
pub const NOT_A_BUFFER: &str = "Not an open buffer";

/// The input and the selected row of a switcher that a kill closed, for the one that replaces it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Kept {
    pub(crate) input: String,
    pub(crate) selection: usize,
}

/// The open switcher of a workspace: its session and the preview that follows its highlight.
#[derive(Clone)]
pub(crate) struct Active {
    pub(crate) handle: SessionHandle,
    /// Weak: the open session owns the preview, and a strong handle here would keep the project of a
    /// closed window alive.
    preview: WeakEntity<PreviewSession>,
}

#[derive(Default)]
struct Switchers {
    by_workspace: HashMap<EntityId, Active>,
}

impl Global for Switchers {}

/// Records `handle` as the switcher of `workspace`, replacing any earlier one. The entry goes when
/// the workspace does: the session's preview handler holds the preview, which holds the project.
pub(crate) fn register(
    cx: &mut App,
    workspace: &Entity<Workspace>,
    handle: SessionHandle,
    preview: Entity<PreviewSession>,
) {
    let id = workspace.entity_id();
    let earlier = cx.default_global::<Switchers>().by_workspace.insert(
        id,
        Active {
            handle,
            preview: preview.downgrade(),
        },
    );
    if earlier.is_none() {
        cx.observe_release(workspace, move |_, cx| {
            if cx.has_global::<Switchers>() {
                cx.global_mut::<Switchers>().by_workspace.remove(&id);
            }
        })
        .detach();
    }
}

pub(crate) fn current(cx: &App, workspace: EntityId) -> Option<Active> {
    cx.try_global::<Switchers>()?
        .by_workspace
        .get(&workspace)
        .filter(|active| active.handle.is_open())
        .cloned()
}

/// Kills the highlighted buffer.
pub fn kill(_: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(active) = current(cx, cx.entity_id()) else {
        MinibufferRouting::message(window, cx, NO_PICKER, MinibufferMessageKind::Message);
        return;
    };
    let Some(value) = active.handle.selected(cx) else {
        return;
    };
    if let Some(target) = value.downcast_ref::<switcher::LiveTarget>() {
        kill_live(&active, target.id, window, cx);
        return;
    }
    message(window, cx, NOT_A_BUFFER);
}

/// Kills live buffer `id` through the registry. A buffer whose kill asks a question closes the
/// switcher first, keeping where it was, and reopens it once the kill is done; otherwise the
/// switcher stays and lists the items again.
fn kill_live(active: &Active, id: BufferId, window: &mut Window, cx: &mut Context<Workspace>) {
    let asks = LiveBuffers::global(cx)
        .and_then(|registry| registry.read(cx).kind(id))
        .is_some_and(|kind| kind.kill_check(cx) != KillCheck::Clean);
    let kept = asks.then(|| Kept {
        input: active.handle.input(cx).unwrap_or_default(),
        selection: active.handle.selected_index(cx).unwrap_or(0),
    });
    if asks {
        active.handle.close(window, cx);
    }
    let this = cx.entity();
    let killing = live::kill_many(vec![id], &this, window, cx);
    let active = active.clone();
    cx.spawn_in(window, async move |workspace, cx| {
        killing.await.log_err();
        match kept {
            Some(kept) => {
                cx.update(|window, cx| {
                    if let Some(workspace) = workspace.upgrade() {
                        switcher::start_with(&workspace, Some(kept), window, cx);
                    }
                })
                .ok();
            }
            None => {
                workspace
                    .update_in(cx, |workspace, window, cx| {
                        refresh(&active, workspace, window, cx)
                    })
                    .ok();
            }
        }
    })
    .detach();
}

/// Lists the rows again in the open switcher, which keeps its input and row.
fn refresh(active: &Active, workspace: &Workspace, window: &mut Window, cx: &mut App) {
    let rows = switcher::candidates(workspace, cx);
    if rows.is_empty() {
        if let Some(preview) = active.preview.upgrade() {
            preview.update(cx, |preview, cx| {
                preview.update(Preview::NoCandidate, window, cx)
            });
        }
    }
    active.handle.set_candidates(rows, window, cx);
}

#[cfg(test)]
#[path = "switcher_kill_tests.rs"]
mod tests;

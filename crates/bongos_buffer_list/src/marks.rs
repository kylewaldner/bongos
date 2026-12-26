//! Running the marks of the buffer list (`x`).
//!
//! Every save mark runs first, one save at a time, then one kill of every buffer marked to kill
//! other than the list, in list order, so the kill asks once per modified buffer and once per live
//! process and stops at a cancel. The list's own kill mark runs last, and only when no other mark
//! is left, since killing the list drops its marks. A mark is cleared when its action succeeded
//! or its buffer is gone; a cancelled or failed one stays. One run at a time.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

use anyhow::{Context as _, Result};
use bongos_buffer_list_model::Mark;
use bongos_buffers::save::save_buffer;
use bongos_buffers_core::live;
use bongos_buffers_model::BufferId;
use gpui::{AnyWindowHandle, App, AsyncApp, Entity, FocusHandle, Task, WeakEntity, Window};
use util::ResultExt as _;
use workspace::Workspace;

use crate::kind::{BufferListModel, list_buffer_id};
use crate::view::rows_in_list_order;

/// Echoed by `x` when no buffer is marked.
pub const NO_MARKS: &str = "No marks";
/// Echoed by `x` while an earlier `x` still runs.
pub const MARKS_RUNNING: &str = "Marks are running";

/// Echoed by `x` when it keeps the list open because other marks remain.
pub const LIST_KEPT: &str = "Buffer list kept: other marks remain";

/// Clears the running flag when the run ends, however it ends.
struct Running(Rc<Cell<bool>>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

/// What one run does, in order.
struct Plan {
    saves: Vec<BufferId>,
    kills: Vec<BufferId>,
    list: Option<BufferId>,
}

/// Runs the marks of `model`, asking in `window` of `workspace`. Returns the run, or `None` when
/// nothing runs (no marks, or a run is under way; both are echoed). `current` is the root of the
/// list's current project, so the marks run in the order the list shows them.
pub(crate) fn execute(
    model: &Entity<BufferListModel>,
    workspace: &Entity<Workspace>,
    current: Option<PathBuf>,
    focus: FocusHandle,
    window: &mut Window,
    cx: &mut App,
) -> Option<Task<()>> {
    let running = model.read(cx).running.clone();
    if running.get() {
        bongos_minibuffer::message(window, cx, MARKS_RUNNING);
        return None;
    }
    model.update(cx, |model, cx| model.prune_marks(cx));
    let state = model.read(cx).state().clone();
    if state.marks.is_empty() {
        bongos_minibuffer::message(window, cx, NO_MARKS);
        return None;
    }
    let order = rows_in_list_order(&state, current, cx);
    let list = list_buffer_id(cx);
    let marked = |wanted: Mark| -> Vec<BufferId> {
        order
            .iter()
            .filter(|id| state.marks.get(id) == Some(&wanted))
            .copied()
            .collect()
    };
    let plan = Plan {
        saves: marked(Mark::Save),
        kills: marked(Mark::Kill)
            .into_iter()
            .filter(|id| Some(*id) != list)
            .collect(),
        list: list.filter(|id| state.marks.get(id) == Some(&Mark::Kill)),
    };
    running.set(true);
    let guard = Running(running);
    let model = model.downgrade();
    let workspace = workspace.downgrade();
    let window = window.window_handle();
    Some(cx.spawn(async move |cx| {
        let _guard = guard;
        run(plan, &model, &workspace, focus, window, cx)
            .await
            .log_err();
    }))
}

/// Whether buffer `id` is live and still has `mark` in `model`.
fn still_marked(model: &WeakEntity<BufferListModel>, id: BufferId, mark: Mark, cx: &App) -> bool {
    live::row(id, cx).is_some()
        && model
            .upgrade()
            .is_some_and(|model| model.read(cx).state().marks.get(&id) == Some(&mark))
}

async fn run(
    plan: Plan,
    model: &WeakEntity<BufferListModel>,
    workspace: &WeakEntity<Workspace>,
    focus: FocusHandle,
    window: AnyWindowHandle,
    cx: &mut AsyncApp,
) -> Result<()> {
    for id in plan.saves {
        let saving = cx.update(|cx| -> Result<Option<Task<Result<bool>>>> {
            if !still_marked(model, id, Mark::Save, cx) {
                // Killed elsewhere (its mark went with it) or unmarked meanwhile.
                return Ok(None);
            }
            if live::row(id, cx).is_some_and(|row| !row.dirty) {
                // Nothing to save.
                model.update(cx, |model, cx| model.drop_mark(id, cx))?;
                return Ok(None);
            }
            let workspace = workspace.upgrade().context("the workspace is closed")?;
            let saving =
                window.update(cx, |_, window, cx| save_buffer(id, &workspace, window, cx))?;
            Ok(Some(saving))
        })?;
        let Some(saving) = saving else {
            continue;
        };
        // A failed save is echoed by the save and keeps its mark; the run goes on.
        if saving.await.unwrap_or(false) {
            cx.update(|cx| model.update(cx, |model, cx| model.drop_mark(id, cx)))?;
        }
    }

    let killing = cx.update(|cx| -> Result<Option<Task<Result<()>>>> {
        let ids: Vec<BufferId> = plan
            .kills
            .iter()
            .copied()
            .filter(|id| still_marked(model, *id, Mark::Kill, cx))
            .collect();
        if ids.is_empty() {
            return Ok(None);
        }
        let workspace = workspace.upgrade().context("the workspace is closed")?;
        let killing = window.update(cx, |_, window, cx| {
            live::kill_many(ids, &workspace, window, cx)
        })?;
        Ok(Some(killing))
    })?;
    if let Some(killing) = killing {
        // A buffer kept by a cancel or a failure (echoed by the kill) keeps its mark.
        killing.await.log_err();
        // Killing a buffer moves the focus to its pane; the list stays the place `x` was typed.
        // Deferred, so it lands after the focus changes the kill and the answered prompt queued.
        window
            .update(cx, |_, window, cx| {
                window.defer(cx, move |window, cx| window.focus(&focus, cx))
            })
            .log_err();
    }
    cx.update(|cx| model.update(cx, |model, cx| model.prune_marks(cx)))?;

    let Some(list) = plan.list else {
        return Ok(());
    };
    let killing = cx.update(|cx| -> Result<Option<Task<Result<()>>>> {
        let Some(model) = model.upgrade() else {
            return Ok(None);
        };
        let marks = &model.read(cx).state().marks;
        // Killing the list would drop the marks still kept.
        if marks.len() != 1 || marks.get(&list) != Some(&Mark::Kill) {
            window.update(cx, |_, window, cx| {
                bongos_minibuffer::message(window, cx, LIST_KEPT)
            })?;
            return Ok(None);
        }
        let workspace = workspace.upgrade().context("the workspace is closed")?;
        let killing =
            window.update(cx, |_, window, cx| live::kill(list, &workspace, window, cx))?;
        Ok(Some(killing))
    })?;
    if let Some(killing) = killing {
        killing.await?;
    }
    Ok(())
}

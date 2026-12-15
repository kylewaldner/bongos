//! Killing buffers: `buffer: kill buffer` and the kill handler of the live buffer registry.
//!
//! Each buffer is asked about by what killing it would lose: a modified buffer asks save, discard
//! or cancel (cancel is the default), a buffer with a live process asks yes or no (no is the
//! default), and a clean buffer asks nothing. Killing many buffers asks once per buffer, in order,
//! and stops at the first cancel: only the buffers answered before it are killed.
//!
//! Each buffer is checked again just before its views close, as an edit or a process may have
//! started since it was answered for. One that would now lose more than was answered for is asked
//! about again, and a cancel then keeps it, so a buffer is never killed with changes nobody
//! agreed to lose. A buffer answered with save is written first and checked the same way after.
//!
//! A killed buffer's views close in every pane of every OS window, without asking again. Each
//! pane that showed it shows the most recent other buffer instead, preferring one its window does
//! not show already, else `*scratch*`. The registry drops the buffer only once its kind has
//! killed the model; a kind that fails to kill, or that no open window can kill in, keeps its
//! entry, hidden, and the error is echoed. A view that fails to close is echoed too.
//!
//! While `buffers.enabled` is off, `buffer: kill buffer` closes the active item, as
//! `pane::CloseActiveItem`.

use std::rc::Rc;

use anyhow::{Result, anyhow};
use bongos_buffers_core::live::{self, BufferKind, LiveBuffers};
use bongos_buffers_model::{Answer, BufferId, KillCheck, KillPlan, KillPrompt, ShowRule, names};
use bongos_minibuffer::{ReadKey, read_key, yes_or_no};
use futures::channel::oneshot;
use gpui::{
    Action as _, AnyWindowHandle, App, AsyncApp, Context, Entity, EntityId, Task, WeakEntity,
    Window,
};
use workspace::{CloseActiveItem, Pane, SaveIntent, Workspace, item::SaveOptions};

use crate::actions::KillBuffer;
use crate::registry::{Origin, ScratchBuffers};

/// The minibuffer host of the kill questions.
pub const HOST: &str = "kill_buffer";

/// The key that saves the changes and kills the buffer.
pub const SAVE_KEY: char = 's';
/// The key that discards the changes and kills the buffer.
pub const DISCARD_KEY: char = 'd';
/// The key that keeps the buffer, and the question's default.
pub const CANCEL_KEY: char = 'c';

/// The question asked before killing a buffer with unsaved changes.
pub fn modified_question(name: &str) -> String {
    format!("{name} has unsaved changes; kill it? ")
}

/// Installs [`kill_many`] as the registry's kill handler.
pub(crate) fn init(cx: &mut App) {
    live::set_kill_handler(kill_many, cx);
}

pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &KillBuffer, window, cx| {
        kill_active(workspace, window, cx)
    });
}

/// Kills the buffer of the active item. While `buffers.enabled` is off, or when the active item
/// is not a buffer of the registry, closes the active item instead.
fn kill_active(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let id = workspace
        .active_item(cx)
        .and_then(|item| live::id_for_item(item.as_ref(), cx))
        .filter(|_| live::enabled(cx));
    match id {
        Some(id) => {
            let this = cx.entity();
            live::kill(id, &this, window, cx).detach();
        }
        None => window.dispatch_action(CloseActiveItem::default().boxed_clone(), cx),
    }
}

fn kind_of(id: BufferId, cx: &App) -> Option<Rc<dyn BufferKind>> {
    LiveBuffers::global(cx)?.read(cx).kind(id)
}

/// The name of buffer `id`, or `None` once its kind is gone.
fn name_of(id: BufferId, cx: &App) -> Option<String> {
    kind_of(id, cx).map(|kind| kind.name(cx).to_string())
}

/// Whether a buffer that checks `now` would lose more than what was answered for when it checked
/// `answered`: unsaved changes it did not have then, or a live process it did not have then. A
/// buffer whose changes were discarded may change further; their loss was agreed to.
fn loses_more(answered: &KillCheck, now: &KillCheck) -> bool {
    match now {
        KillCheck::Clean => false,
        KillCheck::Modified => *answered != KillCheck::Modified,
        KillCheck::Live(_) => !matches!(answered, KillCheck::Live(_)),
    }
}

/// Kills `ids`, asking first as each needs, in the window of `workspace`. Ids that are unknown or
/// already being killed are ignored. The task ends once every answered buffer is killed or kept.
pub fn kill_many(
    ids: Vec<BufferId>,
    workspace: &Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<()>> {
    let mut claimed = Vec::new();
    for id in ids {
        if !claimed.contains(&id) && live::begin_kill(id, cx) {
            claimed.push(id);
        }
    }
    if claimed.is_empty() {
        return Task::ready(Ok(()));
    }
    let workspace = workspace.downgrade();
    let window = window.window_handle();
    cx.spawn(async move |cx| {
        let result = run(&claimed, &workspace, window, cx).await;
        // Every kill ends, whatever happened on the way.
        cx.update(|cx| {
            for id in &claimed {
                live::end_kill(*id, cx);
            }
        });
        result
    })
}

async fn run(
    ids: &[BufferId],
    workspace: &WeakEntity<Workspace>,
    window: AnyWindowHandle,
    cx: &mut AsyncApp,
) -> Result<()> {
    let checks: Vec<(BufferId, KillCheck)> = cx.update(|cx| {
        ids.iter()
            .filter_map(|id| Some((*id, kind_of(*id, cx)?.kill_check(cx))))
            .collect()
    });
    let mut plan = KillPlan::for_buffers(checks.clone());
    while let Some((id, prompt)) = plan.next_question() {
        let answer = ask(id, prompt, workspace, window, cx).await;
        plan.answer(answer);
    }
    let killed = plan.killed().to_vec();
    let to_save = plan.to_save().to_vec();
    // The buffers kept end their kill now, so a show that waited for them runs.
    cx.update(|cx| {
        for id in ids.iter().filter(|id| !killed.contains(id)) {
            live::end_kill(*id, cx);
        }
    });
    for id in killed {
        let answered = checks
            .iter()
            .find(|(checked, _)| *checked == id)
            .map_or(KillCheck::Clean, |(_, check)| check.clone());
        finish(id, answered, to_save.contains(&id), workspace, window, cx).await;
        cx.update(|cx| live::end_kill(id, cx));
    }
    Ok(())
}

/// Kills buffer `id`, answered for when it checked `answered`, saving it first when `save_first`.
/// Checks it again just before its views close: a buffer that would now lose more than was
/// answered for is asked about again, and a cancel keeps it.
async fn finish(
    id: BufferId,
    mut answered: KillCheck,
    mut save_first: bool,
    workspace: &WeakEntity<Workspace>,
    window: AnyWindowHandle,
    cx: &mut AsyncApp,
) {
    loop {
        if save_first {
            if !save(id, window, cx).await {
                return;
            }
            answered = KillCheck::Clean;
            save_first = false;
        }
        let Some(now) = cx.update(|cx| Some(kind_of(id, cx)?.kill_check(cx))) else {
            // Gone already: nothing is left to kill.
            return;
        };
        if !loses_more(&answered, &now) {
            // No await between the check and the first close, so nothing lands in between.
            kill_one(id, &answered, window, cx).await;
            return;
        }
        match ask(id, now.prompt(), workspace, window, cx).await {
            Answer::Cancel => return,
            Answer::Yes => save_first = now == KillCheck::Modified,
            Answer::Discard => {}
        }
        answered = now;
    }
}

/// Asks `prompt` about buffer `id` in `workspace` and waits for the answer. A question that ends
/// without an answer, or cannot be asked, is a cancel. A buffer gone before it is asked about has
/// nothing left to lose and is not asked about: the answer is a discard.
async fn ask(
    id: BufferId,
    prompt: KillPrompt,
    workspace: &WeakEntity<Workspace>,
    window: AnyWindowHandle,
    cx: &mut AsyncApp,
) -> Answer {
    let Some(name) = cx.update(|cx| name_of(id, cx)) else {
        return Answer::Discard;
    };
    let (answer_tx, answer_rx) = oneshot::channel();
    let workspace = workspace.clone();
    let asked = window.update(cx, move |_, window, cx| {
        workspace.update(cx, |workspace, cx| match prompt {
            KillPrompt::None => {
                answer_tx.send(Answer::Discard).ok();
            }
            KillPrompt::SaveDiscardCancel => {
                let prompt = ReadKey::new(HOST, modified_question(&name))
                    .inline()
                    .key(SAVE_KEY, "save")
                    .key(DISCARD_KEY, "discard")
                    .key(CANCEL_KEY, "cancel")
                    .default(CANCEL_KEY)
                    .on_answer(move |key, _, _| {
                        let answer = match key {
                            SAVE_KEY => Answer::Yes,
                            DISCARD_KEY => Answer::Discard,
                            _ => Answer::Cancel,
                        };
                        answer_tx.send(answer).ok();
                    });
                read_key(workspace, prompt, window, cx);
            }
            KillPrompt::YesOrNo { text } => yes_or_no(
                workspace,
                HOST,
                text,
                false,
                move |yes, _, _| {
                    let answer = if yes { Answer::Yes } else { Answer::Cancel };
                    answer_tx.send(answer).ok();
                },
                window,
                cx,
            ),
        })
    });
    if !matches!(asked, Ok(Ok(()))) {
        return Answer::Cancel;
    }
    // A question replaced or closed without an answer drops its sender.
    answer_rx.await.unwrap_or(Answer::Cancel)
}

/// Echoes `text` as an error in `window`, or logs it when the window is gone.
fn echo_error(window: AnyWindowHandle, text: String, cx: &mut App) {
    let shown = window
        .update(cx, |_, window, cx| {
            bongos_minibuffer::error(window, cx, text.clone())
        })
        .is_ok();
    if !shown {
        log::error!("{text}");
    }
}

/// Saves buffer `id` through one of its views, the invoking window's first. Returns whether it
/// saved; otherwise echoes why it is kept. A buffer gone already is not saved.
async fn save(id: BufferId, invoking: AnyWindowHandle, cx: &mut AsyncApp) -> bool {
    let Some((name, saving)) = cx.update(|cx| {
        let name = name_of(id, cx)?;
        let views = live::views_of(id, cx);
        let view = views
            .iter()
            .find(|(window, _, _)| *window == invoking)
            .or_else(|| views.first());
        let saving = view.and_then(|(window, workspace, item)| {
            let project = LiveBuffers::global(cx)
                .and_then(|registry| registry.read(cx).project(id))
                .and_then(|project| project.upgrade())
                .or_else(|| Some(workspace.upgrade()?.read(cx).project().clone()))?;
            window
                .update(cx, |_, window, cx| {
                    item.save(SaveOptions::default(), project, window, cx)
                })
                .ok()
        });
        Some((name, saving))
    }) else {
        return false;
    };
    let saved = match saving {
        Some(saving) => saving.await,
        None => Err(anyhow!("no view to save it from")),
    };
    match saved {
        Ok(()) => true,
        Err(error) => {
            cx.update(|cx| echo_error(invoking, format!("Could not save {name}: {error:#}"), cx));
            false
        }
    }
}

/// Closes every view of buffer `id`, then kills its model and drops it from the registry. A
/// buffer that would lose more than `answered` once its views are closed, or that no open window
/// can kill in, or whose kind fails to kill, keeps its entry, hidden, and the reason is echoed.
async fn kill_one(
    id: BufferId,
    answered: &KillCheck,
    invoking: AnyWindowHandle,
    cx: &mut AsyncApp,
) {
    let Some((name, closing)) = cx.update(|cx| Some((name_of(id, cx)?, close_everywhere(id, cx))))
    else {
        return;
    };
    for close in closing {
        if let Err(error) = close.await {
            cx.update(|cx| echo_error(invoking, format!("Could not close {name}: {error:#}"), cx));
        }
    }
    let killing = cx.update(|cx| {
        // Gone already: nothing is left to kill.
        let kind = kind_of(id, cx)?;
        // Checked again: an edit may have landed while the views closed.
        let failure = if loses_more(answered, &kind.kill_check(cx)) {
            format!("{name} changed meanwhile; not killed")
        } else {
            // The kind kills in the invoking window, or in any open one when that has closed.
            let killing = std::iter::once(invoking)
                .chain(cx.windows())
                .find_map(|window| {
                    window
                        .update(cx, |_, window, cx| kind.kill(window, cx))
                        .ok()
                });
            match killing {
                Some(killing) => return Some(killing),
                None => format!("Could not kill {name}: no open window to kill it in"),
            }
        };
        echo_error(invoking, failure, cx);
        None
    });
    let Some(killing) = killing else {
        return;
    };
    let killed = killing.await;
    cx.update(|cx| match killed {
        Ok(()) => {
            live::remove(id, cx);
        }
        Err(error) => echo_error(invoking, format!("Could not kill {name}: {error:#}"), cx),
    });
}

/// Closes, without asking, every view of buffer `id` in every pane of every OS window, showing
/// another buffer first in each pane where one was active. Returns the closing tasks.
fn close_everywhere(id: BufferId, cx: &mut App) -> Vec<Task<Result<()>>> {
    // The buffers by recency as the kill found them: the shows below make each buffer they show
    // the most recent, which must not change what the next window picks.
    let recency: Vec<BufferId> = live::list(cx).into_iter().map(|row| row.id).collect();
    let views = live::views_of(id, cx);
    let item_ids: Vec<EntityId> = views.iter().map(|(_, _, item)| item.item_id()).collect();
    let mut windows: Vec<(AnyWindowHandle, Entity<Workspace>)> = Vec::new();
    for (window, workspace, _) in &views {
        let Some(workspace) = workspace.upgrade() else {
            continue;
        };
        if !windows
            .iter()
            .any(|(seen, shown)| seen == window && *shown == workspace)
        {
            windows.push((*window, workspace));
        }
    }
    let mut closing = Vec::new();
    for (window, workspace) in windows {
        window
            .update(cx, |_, window, cx| {
                let panes: Vec<Entity<Pane>> = workspace
                    .read(cx)
                    .panes()
                    .iter()
                    .filter(|pane| {
                        pane.read(cx)
                            .items()
                            .any(|item| item_ids.contains(&item.item_id()))
                    })
                    .cloned()
                    .collect();
                for pane in panes {
                    let active = pane
                        .read(cx)
                        .active_item()
                        .is_some_and(|item| item_ids.contains(&item.item_id()));
                    if active {
                        show_other(id, &recency, &workspace, &pane, window, cx);
                    }
                    let here: Vec<EntityId> = pane
                        .read(cx)
                        .items()
                        .map(|item| item.item_id())
                        .filter(|item_id| item_ids.contains(item_id))
                        .collect();
                    for item_id in here {
                        closing.push(pane.update(cx, |pane, cx| {
                            pane.close_item_by_id(item_id, SaveIntent::Skip, window, cx)
                        }));
                    }
                }
            })
            .ok();
    }
    closing
}

/// Shows in `pane` the most recent buffer, by `recency`, other than `id` and not being killed,
/// preferring one this window does not show already; with none, `*scratch*`.
fn show_other(
    id: BufferId,
    recency: &[BufferId],
    workspace: &Entity<Workspace>,
    pane: &Entity<Pane>,
    window: &mut Window,
    cx: &mut App,
) {
    let window_handle = window.window_handle();
    let mut rows: Vec<_> = live::list(cx)
        .into_iter()
        .filter(|row| row.id != id && !live::is_killing(row.id, cx))
        .collect();
    // A buffer added since the kill began comes first, as the most recent.
    rows.sort_by_key(|row| recency.iter().position(|known| *known == row.id));
    // A buffer shown here already moves out of its pane unless it may be shown twice.
    let other = rows
        .iter()
        .find(|row| !row.shown_in.contains(&window_handle))
        .or_else(|| {
            rows.iter().find(|row| {
                kind_of(row.id, cx).is_some_and(|kind| kind.show_rule() == ShowRule::Twice)
            })
        })
        .map(|row| row.id);
    if let Some(other) = other {
        live::show(other, workspace, pane, window, cx);
        let replaced = pane
            .read(cx)
            .active_item()
            .is_some_and(|item| live::id_for_item(item.as_ref(), cx) == Some(other));
        if replaced {
            return;
        }
    }
    workspace.update(cx, |workspace, cx| {
        ScratchBuffers::create(workspace, names::DEFAULT, Origin::User, window, cx)?;
        ScratchBuffers::reveal(names::DEFAULT, workspace, pane, window, cx)
    });
}

#[cfg(test)]
#[path = "kill_tests.rs"]
mod tests;

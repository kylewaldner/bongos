//! `attach_wait_settled`: waits until a window stops redrawing and the work attach calls started
//! is done, or until a timeout passes.
//!
//! The server serves one call at a time (see [`crate::server`]), so a settle call holds the queue
//! for at most its timeout, [`MAX_TIMEOUT_MS`] at most; a call that arrives while it waits is
//! answered after it.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use bongos_attach_model::{AttachSettleOutput, AttachWaitSettledInput};
use gpui::{App, AppContext as _, Global, Task};
use serde_json::Value;

use crate::describe::json_answer;
use crate::input::{WINDOW_NOT_FOUND, arguments, resolve_window};
use crate::server::{AttachServer, ToolOutcome};

/// The timeout of a call that gives none.
pub const DEFAULT_TIMEOUT_MS: u64 = 5_000;
/// The longest a call may wait; a longer timeout is cut to this.
pub const MAX_TIMEOUT_MS: u64 = 30_000;
/// The time between two looks at the window.
pub const POLL: Duration = Duration::from_millis(50);

/// The number of tasks attach calls started that are still running.
#[derive(Default)]
struct AttachWork(Rc<Cell<usize>>);

impl Global for AttachWork {}

fn work_counter(cx: &mut App) -> Rc<Cell<usize>> {
    cx.default_global::<AttachWork>().0.clone()
}

/// Counts one running attach task for as long as it is held.
pub struct WorkGuard(Rc<Cell<usize>>);

impl Drop for WorkGuard {
    fn drop(&mut self) {
        self.0.set(self.0.get().saturating_sub(1));
    }
}

/// Starts counting one attach task as running, until the guard is dropped.
pub fn start_work(cx: &mut App) -> WorkGuard {
    let counter = work_counter(cx);
    counter.set(counter.get() + 1);
    WorkGuard(counter)
}

/// The number of attach tasks still running.
pub fn running_work(cx: &App) -> usize {
    cx.try_global::<AttachWork>().map_or(0, |work| work.0.get())
}

/// `task`, counted as running attach work until it finishes or is dropped.
pub fn track(task: Task<ToolOutcome>, cx: &mut App) -> Task<ToolOutcome> {
    let guard = start_work(cx);
    cx.spawn(async move |_| {
        let _guard = guard;
        task.await
    })
}

/// `attach_wait_settled { window?, timeout_ms? }`. Every [`POLL`] it draws the window if it is
/// dirty (a window that never drew is drawn by the first look) and answers settled once two
/// looks in a row found nothing to draw, the same draw count and no attach work running. It
/// sends no input and does not mark the window agent-driven.
pub fn wait_settled(input: Value, cx: &mut App) -> Task<ToolOutcome> {
    let input: AttachWaitSettledInput = match arguments(input) {
        Ok(input) => input,
        Err(error) => return Task::ready(Err(error)),
    };
    let window = match resolve_window(input.window, cx) {
        Ok(window) => window,
        Err(error) => return Task::ready(Err(error)),
    };
    let timeout = Duration::from_millis(
        input
            .timeout_ms
            .unwrap_or(DEFAULT_TIMEOUT_MS)
            .min(MAX_TIMEOUT_MS),
    );
    let work = work_counter(cx);
    let executor = cx.background_executor().clone();
    cx.spawn(async move |cx| {
        let started = executor.now();
        // The draw count at the last look that found the window quiet.
        let mut quiet_at = None;
        loop {
            let (drew, count) = cx
                .update_window(window, |_, window, cx| {
                    (window.draw_if_dirty(cx), window.draw_count())
                })
                .map_err(|_| WINDOW_NOT_FOUND.to_string())?;
            let quiet = !drew && work.get() == 0;
            let elapsed = executor.now().saturating_duration_since(started);
            let settled = quiet && quiet_at == Some(count);
            if settled || elapsed >= timeout {
                return json_answer(&AttachSettleOutput {
                    settled,
                    waited_ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
                });
            }
            quiet_at = quiet.then_some(count);
            executor.timer(POLL.min(timeout - elapsed)).await;
        }
    })
}

/// Registers the settle handler on `server`.
pub fn register(server: &mut AttachServer) {
    server.register_handler("attach_wait_settled", wait_settled);
}

#[cfg(test)]
#[path = "settle_tests.rs"]
mod tests;

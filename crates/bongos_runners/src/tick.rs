//! The model's one-second tick: it only advances `now`, so a running bar grows, and it runs only
//! while a view of the buffer paints. Each paint marks the model; a tick that finds no mark since
//! the previous one stops (a hidden buffer paints nothing), and the next paint starts it again.

use std::time::Duration;

use gpui::{Context, Task};

use super::RunnersModel;

/// How often the chart moves with the clock.
pub const TICK: Duration = Duration::from_secs(1);

/// The tick's state, owned by the model and dropped with it.
pub(crate) struct Ticker {
    /// Whether a view painted since the previous tick.
    painted: bool,
    running: bool,
    ticks: usize,
    task: Task<()>,
}

impl Default for Ticker {
    fn default() -> Self {
        Self {
            painted: false,
            running: false,
            ticks: 0,
            task: Task::ready(()),
        }
    }
}

impl RunnersModel {
    /// A view painted the page: the tick runs on. Sets a mark only, so it notifies no one.
    pub(crate) fn painted(&mut self, cx: &mut Context<Self>) {
        self.ticker.painted = true;
        self.ensure_ticking(cx);
    }

    /// Starts the tick unless it runs.
    pub(crate) fn ensure_ticking(&mut self, cx: &mut Context<Self>) {
        if self.ticker.running {
            return;
        }
        self.ticker.running = true;
        self.ticker.task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let more = this.update(cx, |this, cx| this.tick(cx)).unwrap_or(false);
                if !more {
                    break;
                }
            }
        });
    }

    /// One tick: re-lays out at the new `now` when a view painted since the last one, else stops.
    fn tick(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.ticker.painted {
            self.ticker.running = false;
            return false;
        }
        self.ticker.painted = false;
        self.ticker.ticks += 1;
        self.redraw(cx);
        // The views paint again even when the text is the same, which keeps the tick going.
        cx.notify();
        true
    }

    /// Whether the tick runs.
    pub fn ticking(&self) -> bool {
        self.ticker.running
    }

    /// How many ticks re-laid the page out.
    pub fn ticks(&self) -> usize {
        self.ticker.ticks
    }
}

use std::time::Duration;

use crate::event::{Event, Source, Target};
use crate::notification::Notification;

/// How long a burst collects events after the first one.
pub const BURST_WINDOW: Duration = Duration::from_secs(3);

const SOURCES: [Source; 3] = [Source::Inbox, Source::LaneGates, Source::Runs];

#[derive(Debug)]
struct Window {
    source: Source,
    deadline: Duration,
    events: Vec<Event>,
}

/// Collapses events of one source arriving close together into one
/// notification.
#[derive(Debug, Default)]
pub struct Burst {
    windows: Vec<Window>,
}

impl Burst {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, event: Event, now: Duration) {
        match self.windows.iter_mut().find(|w| w.source == event.source) {
            Some(window) => window.events.push(event),
            None => self.windows.push(Window {
                source: event.source,
                deadline: now.saturating_add(BURST_WINDOW),
                events: vec![event],
            }),
        }
    }

    /// The earliest open deadline, if any window is open.
    pub fn next_deadline(&self) -> Option<Duration> {
        self.windows.iter().map(|w| w.deadline).min()
    }

    /// Close every window whose deadline has passed and build its notification.
    pub fn due(&mut self, now: Duration, sound: bool) -> Vec<Notification> {
        let mut closed = Vec::new();
        for source in SOURCES {
            let due = self
                .windows
                .iter()
                .position(|w| w.source == source && w.deadline <= now);
            if let Some(at) = due {
                closed.push(self.windows.remove(at));
            }
        }
        closed
            .into_iter()
            .filter_map(|window| notification_for(window, sound))
            .collect()
    }
}

fn notification_for(window: Window, sound: bool) -> Option<Notification> {
    let count = window.events.len();
    if count == 1 {
        let event = window.events.first()?;
        return Some(Notification::from_event(event, sound));
    }
    let (body, target) = match window.source {
        Source::Inbox => (format!("{count} new inbox items"), Some(Target::Inbox)),
        Source::LaneGates => (format!("{count} lanes need you"), Some(Target::Lanes)),
        Source::Runs => {
            let failed = window
                .events
                .iter()
                .filter(|e| matches!(e.kind.as_deref(), Some("run-failed" | "run_failed")))
                .count();
            let body = if failed > 0 {
                format!("{count} runs finished, {failed} failed")
            } else {
                format!("{count} runs finished")
            };
            (body, None)
        }
    };
    let summary = Event {
        source: window.source,
        kind: None,
        title: "bongos".to_string(),
        body,
        target,
        key: format!("burst:{:?}", window.source),
    };
    Some(Notification::from_event(&summary, sound))
}

#[cfg(test)]
#[path = "burst_tests.rs"]
mod tests;

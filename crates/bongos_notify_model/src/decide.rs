use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use crate::event::{Event, Source};

/// Which inbox event kinds may notify.
#[derive(Debug, Clone, PartialEq)]
pub struct InboxKinds {
    pub decision_default: bool,
    pub workflow_healed: bool,
    pub manual_check: bool,
    pub run_finished: bool,
    pub run_failed: bool,
    pub run_waiting: bool,
    pub diagram_binding_stale: bool,
    pub rebase_needed: bool,
    pub pr_closed_outside: bool,
    pub other: bool,
}

impl Default for InboxKinds {
    fn default() -> Self {
        Self {
            decision_default: true,
            workflow_healed: true,
            manual_check: true,
            run_finished: true,
            run_failed: true,
            run_waiting: true,
            diagram_binding_stale: true,
            rebase_needed: true,
            pr_closed_outside: true,
            other: true,
        }
    }
}

impl InboxKinds {
    /// Whether `kind` (hyphenated or underscored) may notify. Unknown kinds
    /// follow `other`.
    pub fn kind_enabled(&self, kind: &str) -> bool {
        match kind.replace('_', "-").as_str() {
            "decision-default" => self.decision_default,
            "workflow-healed" => self.workflow_healed,
            "manual-check" => self.manual_check,
            "run-finished" => self.run_finished,
            "run-failed" => self.run_failed,
            "run-waiting" => self.run_waiting,
            "diagram-binding-stale" => self.diagram_binding_stale,
            "rebase-needed" => self.rebase_needed,
            "pr-closed-outside" => self.pr_closed_outside,
            _ => self.other,
        }
    }
}

/// A snapshot of the notification settings.
#[derive(Debug, Clone, PartialEq)]
pub struct Policy {
    pub enabled: bool,
    pub lane_gates: bool,
    pub inbox: bool,
    pub runs: bool,
    pub inbox_kinds: InboxKinds,
    pub sound: bool,
    pub when_focused: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            enabled: false,
            lane_gates: true,
            inbox: false,
            runs: false,
            inbox_kinds: InboxKinds::default(),
            sound: false,
            when_focused: false,
        }
    }
}

/// Where this process sits relative to the user's windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    Host { window_clients: usize },
    Window { focused: bool },
    Detached,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    Off,
    SourceOff,
    KindOff,
    Focused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Drop(Why),
    Forward,
    Deliver,
}

pub fn decide(policy: &Policy, event: &Event, presence: Presence) -> Decision {
    if !policy.enabled {
        return Decision::Drop(Why::Off);
    }
    let source_on = match event.source {
        Source::Inbox => policy.inbox,
        Source::LaneGates => policy.lane_gates,
        Source::Runs => policy.runs,
    };
    if !source_on {
        return Decision::Drop(Why::SourceOff);
    }
    if event.source == Source::Inbox {
        let kind_on = match event.kind.as_deref() {
            Some(kind) => policy.inbox_kinds.kind_enabled(kind),
            None => policy.inbox_kinds.other,
        };
        if !kind_on {
            return Decision::Drop(Why::KindOff);
        }
    }
    match presence {
        Presence::Host { window_clients } if window_clients > 0 => Decision::Forward,
        Presence::Host { .. } | Presence::Detached => Decision::Deliver,
        Presence::Window { focused } => {
            if focused && !policy.when_focused {
                Decision::Drop(Why::Focused)
            } else {
                Decision::Deliver
            }
        }
    }
}

/// How long a key is remembered.
pub const DEDUPE_WINDOW: Duration = Duration::from_secs(10 * 60);
/// How many keys are remembered.
pub const DEDUPE_CAPACITY: usize = 512;

/// Drops events whose key was seen recently.
#[derive(Debug, Default)]
pub struct Dedupe {
    seen: HashMap<String, Duration>,
    order: VecDeque<String>,
}

impl Dedupe {
    pub fn new() -> Self {
        Self::default()
    }

    /// True when the event is fresh (and is now recorded); false for a
    /// duplicate, whose stamp is left alone.
    pub fn check(&mut self, key: &str, now: Duration) -> bool {
        if let Some(&stamp) = self.seen.get(key) {
            if now.saturating_sub(stamp) < DEDUPE_WINDOW {
                return false;
            }
            self.seen.remove(key);
            self.order.retain(|k| k != key);
        }
        while self.order.len() >= DEDUPE_CAPACITY {
            match self.order.pop_front() {
                Some(oldest) => {
                    self.seen.remove(&oldest);
                }
                None => break,
            }
        }
        self.seen.insert(key.to_string(), now);
        self.order.push_back(key.to_string());
        true
    }
}

#[cfg(test)]
#[path = "decide_tests.rs"]
mod tests;

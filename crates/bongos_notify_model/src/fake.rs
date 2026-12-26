use std::sync::{Arc, Mutex};

use crate::notification::Notification;
use crate::sink::{NotificationSink, Undelivered};

#[derive(Default)]
struct State {
    delivered: Vec<Notification>,
    failure: Option<Undelivered>,
}

/// A sink that records what it was given. Clones share the same record.
#[derive(Clone, Default)]
pub struct FakeSink {
    state: Arc<Mutex<State>>,
}

impl FakeSink {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn delivered(&self) -> Vec<Notification> {
        self.lock().delivered.clone()
    }

    /// Make every later delivery return `failure` without recording it, or
    /// pass `None` to deliver normally again.
    pub fn fail_with(&self, failure: Option<Undelivered>) {
        self.lock().failure = failure;
    }
}

impl NotificationSink for FakeSink {
    fn deliver(&self, n: &Notification) -> Result<(), Undelivered> {
        let mut state = self.lock();
        if let Some(failure) = state.failure.clone() {
            return Err(failure);
        }
        state.delivered.push(n.clone());
        Ok(())
    }
}

#[cfg(test)]
#[path = "fake_tests.rs"]
mod tests;

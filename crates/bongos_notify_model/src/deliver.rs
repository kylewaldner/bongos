use std::sync::Arc;

use crate::notification::Notification;
use crate::sink::{NotificationSink, Undelivered};

/// Tries each sink in order; the first success wins.
pub struct Chain(Vec<Arc<dyn NotificationSink>>);

impl Chain {
    pub fn new(sinks: Vec<Arc<dyn NotificationSink>>) -> Self {
        Chain(sinks)
    }
}

/// The one line logged when no sink could show the notification.
pub(crate) fn log_line(n: &Notification) -> String {
    format!("notifications: {}: {}", n.title(), n.body())
}

impl NotificationSink for Chain {
    fn deliver(&self, n: &Notification) -> Result<(), Undelivered> {
        self.deliver_noted(n).map(|_| ())
    }

    fn deliver_noted(&self, n: &Notification) -> Result<Option<Undelivered>, Undelivered> {
        let mut first: Option<Undelivered> = None;
        for sink in &self.0 {
            match sink.deliver(n) {
                Ok(()) => return Ok(first),
                Err(reason) => {
                    first.get_or_insert(reason);
                }
            }
        }
        log::info!("{}", log_line(n));
        Err(first.unwrap_or_else(|| Undelivered::Failed("no sink".into())))
    }
}

#[cfg(test)]
#[path = "deliver_tests.rs"]
mod tests;

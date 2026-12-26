use std::fmt;

use crate::notification::{Notification, is_invisible};

/// Something that can show a notification to the user.
pub trait NotificationSink: Send + Sync {
    fn deliver(&self, n: &Notification) -> Result<(), Undelivered>;

    /// Like [`deliver`](Self::deliver), but a success carries the reason an earlier sink failed
    /// when a later fallback delivered instead.
    fn deliver_noted(&self, n: &Notification) -> Result<Option<Undelivered>, Undelivered> {
        self.deliver(n).map(|()| None)
    }
}

/// Why a notification could not be delivered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Undelivered {
    /// The `notifications.enabled` master switch is off.
    Off,
    NoSessionBus,
    NoDaemon,
    PermissionDenied,
    NotBundled,
    CommandMissing,
    Failed(String),
}

impl Undelivered {
    /// One plain line describing the failure, with no newline.
    pub fn reason(&self) -> String {
        match self {
            Undelivered::Off => "Notifications are off (notifications.enabled)".to_string(),
            Undelivered::NoSessionBus => "No desktop session bus is running".to_string(),
            Undelivered::NoDaemon => "No notification service is running".to_string(),
            Undelivered::PermissionDenied => {
                "Notifications for bongos are off in System Settings".to_string()
            }
            Undelivered::NotBundled => {
                "This build is not an app bundle, so notifications use the script fallback"
                    .to_string()
            }
            Undelivered::CommandMissing => "The notification command is not installed".to_string(),
            Undelivered::Failed(message) => {
                let cleaned: String = message
                    .chars()
                    .filter_map(|c| match c {
                        '\n' | '\r' => Some(c),
                        '\t' => Some(' '),
                        c if c.is_control() || is_invisible(c) => None,
                        c => Some(c),
                    })
                    .collect();
                let first_line = cleaned
                    .split(['\n', '\r'])
                    .map(str::trim)
                    .find(|line| !line.is_empty());
                match first_line {
                    Some(line) => format!("Delivery failed: {line}"),
                    None => "Delivery failed".to_string(),
                }
            }
        }
    }
}

impl fmt::Display for Undelivered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason())
    }
}

#[cfg(test)]
#[path = "sink_tests.rs"]
mod tests;

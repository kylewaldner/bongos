//! What the alert router calls out to. Each is a seam: the application installs the real one, a
//! test a fake. All of them may be called from a background thread.

use bongos_supervision_model::router::AlertRow;
use bongos_supervision_model::snapshot::Timestamp;

/// The inbox item kind of an alert for the person.
pub const INBOX_KIND: &str = "supervision-alert";

/// Takes an alert the router handed to the healer (healing is on for the run).
pub trait HealAlertSink: Send + Sync {
    fn alert(&self, project: &str, row: &AlertRow);
}

/// A sink that only logs, until a healer takes the alerts.
pub struct LoggingHealSink;

impl HealAlertSink for LoggingHealSink {
    fn alert(&self, project: &str, row: &AlertRow) {
        log::info!(
            "supervision: alert for the healer in {project}: {} ({})",
            row.line.text,
            row.line.key
        );
    }
}

/// Takes an alert about the environment: it waits for the environment and wakes nobody. Never
/// the healer.
pub trait EnvironmentSink: Send + Sync {
    fn alert(&self, project: &str, row: &AlertRow);
}

/// Whether healing is on for a run: the effective `[heal] enabled` of the run's workflow. A run
/// whose workflow cannot be resolved is off.
pub trait HealingPolicy: Send + Sync {
    fn healing_on(&self, project: &str, run_id: &str) -> bool;
}

/// Healing is off for every run.
pub struct HealingOff;

impl HealingPolicy for HealingOff {
    fn healing_on(&self, _project: &str, _run_id: &str) -> bool {
        false
    }
}

/// Whether a client window of the project is attached (and so shows toasts).
pub trait ClientPresence: Send + Sync {
    fn client_attached(&self, project: &str) -> bool;
}

/// Shows one desktop notification.
pub trait DesktopNotifier: Send + Sync {
    fn notify(&self, title: &str, body: &str);
}

/// One inbox item for the person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxAlert {
    /// Always [`INBOX_KIND`].
    pub kind: &'static str,
    /// `run:<id>` for an alert about a run, else `project:<id>`.
    pub target: String,
    pub summary: String,
    pub body: String,
    pub at: Timestamp,
}

/// Delivers an inbox item. A failure is logged by the router and never fails a pass.
pub trait InboxSink: Send + Sync {
    fn deliver(&self, project: &str, item: &InboxAlert) -> Result<(), String>;
}

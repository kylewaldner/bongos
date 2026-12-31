//! What the alert router calls out to. Each is a seam: the application installs the real one, a
//! test a fake. All of them may be called from a background thread.

use bongos_hosted_model::healing::{Filed, StopFacts, StopFired};
use bongos_supervision_model::snapshot::Timestamp;

use crate::core::heal_error::HealError;

/// The inbox item kind of an alert for the person.
pub(crate) const INBOX_KIND: &str = "supervision-alert";

/// Whether a client window of the project is attached (and so shows toasts).
pub trait ClientPresence: Send + Sync {
    fn client_attached(&self, project: &str) -> bool;
}

/// Shows one desktop notification for an alert for the person. `kind` is the alert's inbox item
/// kind and `key` the key of its inbox item (the alert's key), which the notifier dedupes by.
pub trait DesktopNotifier: Send + Sync {
    fn notify(&self, kind: &str, key: &str, title: &str, body: &str);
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
    fn deliver(&self, project: &str, item: &InboxAlert) -> Result<(), HealError>;
}

/// The fix queue the router files watcher stops in while self-healing is on (D13). The
/// application's filer wraps the hosted stop sink; a test's dedupes by signature.
pub trait FixQueueFiler: Send + Sync {
    /// The fix queue's name while self-healing is on for `project` and a sink can file there;
    /// `None` while self-healing is off, and then the router routes as it did before the fix
    /// queue existed.
    fn fix_queue(&self, project: &str) -> Option<String>;
    /// Files `stop` of `project`; a stop filed before with the same signature answers the same
    /// item. Blocks until filed (it may reach a remote authority), so the router calls it off
    /// the UI thread and with its lock released ([`crate::router::alert_router::run_pass`]): the UI
    /// thread takes the router's lock and must never wait on a filing.
    fn file(&self, project: &str, stop: &StopFacts) -> Result<Filed, HealError>;
    /// Fires the project's halt and alert triggers for the alert `stop` of `project`, whether or
    /// not self-healing is on; what they pushed. Blocks like [`Self::file`]. By default the
    /// project declares none.
    fn fire_triggers(
        &self,
        _project: &str,
        _stop: &StopFacts,
    ) -> Result<Vec<StopFired>, HealError> {
        Ok(Vec::new())
    }
}

/// Self-healing is off: there is no fix queue and nothing is filed.
#[cfg(test)]
pub(crate) struct FixQueueOff;

#[cfg(test)]
impl FixQueueFiler for FixQueueOff {
    fn fix_queue(&self, _project: &str) -> Option<String> {
        None
    }

    fn file(&self, _project: &str, _stop: &StopFacts) -> Result<Filed, HealError> {
        Err(HealError::SelfHealingOff)
    }
}

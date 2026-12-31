//! Which alerts a client window still has to toast. Pure: the window's glue feeds it the alert
//! rows it reads when a `StateEvent::Changed` names the `supervision` namespace
//! ([`ToastTracker::concerns`]) and shows one toast per [`AlertToast`] it returns.
//!
//! Alert rows come in two numberings (a watcher-host `seq` and the router's own `router-<n>`),
//! so each has its own last-shown number. The tracker starts at the newest of each, so a window
//! attaching later toasts nothing old.

use bongos_supervision_model::router::{AlertKey, AlertRow, AlertState, RoutedTo, parse_alert_key};

use crate::router::router_store::SUPERVISION_NAMESPACE;

/// One toast to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AlertToast {
    pub key: String,
    pub text: String,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ToastTracker {
    file: u64,
    synthetic: u64,
}

impl ToastTracker {
    /// A tracker for a window attaching now: everything in `rows` counts as shown.
    pub fn attach(rows: &[(String, AlertRow)]) -> Self {
        let mut tracker = Self::default();
        tracker.advance(rows);
        tracker
    }

    /// Whether a state change with these `namespaces` can carry new alert rows.
    pub fn concerns(namespaces: &[String]) -> bool {
        namespaces.iter().any(|name| name == SUPERVISION_NAMESPACE)
    }

    /// Takes the alert rows as they are now; returns the toasts for the rows above the last shown
    /// that woke the person (state `Woke`, routed to the person), oldest first.
    pub fn feed(&mut self, rows: &[(String, AlertRow)]) -> Vec<AlertToast> {
        let mut fresh: Vec<(AlertKey, &String, &AlertRow)> = rows
            .iter()
            .filter_map(|(key, row)| Some((parse_alert_key(key)?, key, row)))
            .filter(|(parsed, _, _)| match parsed {
                AlertKey::File(seq) => *seq > self.file,
                AlertKey::Synthetic(n) => *n > self.synthetic,
            })
            .collect();
        fresh.sort_by_key(|(parsed, _, _)| *parsed);
        let toasts = fresh
            .iter()
            .filter(|(_, _, row)| {
                row.state == AlertState::Woke && row.routed_to == RoutedTo::Person
            })
            .map(|(_, key, row)| AlertToast {
                key: (*key).clone(),
                text: row.line.text.clone(),
            })
            .collect();
        self.advance(rows);
        toasts
    }

    fn advance(&mut self, rows: &[(String, AlertRow)]) {
        for (key, _) in rows {
            match parse_alert_key(key) {
                Some(AlertKey::File(seq)) => self.file = self.file.max(seq),
                Some(AlertKey::Synthetic(n)) => self.synthetic = self.synthetic.max(n),
                None => {}
            }
        }
    }
}

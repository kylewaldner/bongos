//! Notices without the inbox bridge (PRD 42). Supervision tells the person three things: an
//! alert (the router), a heal notice (a heal that ended or a trigger handed to a person) and a
//! promotion. Each must reach the view's data, a desktop notification and `notices.md` even when
//! the inbox is off.
//!
//! The alert router already records each alert as a row, shows a desktop notification and
//! rewrites `notices.md`. [`NoticeFanout`] gives the other two the same path: it is the
//! [`InboxSink`] of the heal coordinator and of promotions, and for each notice it records a
//! `Woke`/`Person` alert row (what the view lists and `notices.md` is rendered from), shows a
//! desktop notification when no client window is attached, rewrites `notices.md`, and passes the
//! notice on to the inbox when there is one. [`InboxOff`] is the inbox's stand-in while it is off.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bongos_supervision_model::alert::{ALERT_SCHEMA, AlertLine};
use bongos_supervision_model::router::{
    AlertKey, AlertRow, AlertState, RoutedTo, parse_alert_key, synthetic_alert_key,
};
use bongos_supervision_model::router_delivery::render_notices;
use bongos_supervision_model::snapshot::Timestamp;
use bongos_supervision_model::watchers::{Severity, Target, To};

use crate::alert_router::notices_path;
use crate::router_seams::{ClientPresence, DesktopNotifier, InboxAlert, InboxSink};
use crate::router_store::{RouterCommit, RouterStore};
use crate::watcher_host::write_atomic;

/// The inbox item kind of a promotion notice.
pub const PROMOTION_KIND: &str = "supervision-promotion";
/// The watcher name on the row of a heal notice.
pub const HEAL_NOTICE_WATCHER: &str = "heal";
/// The watcher name on the row of a promotion notice.
pub const PROMOTION_NOTICE_WATCHER: &str = "promote";

/// The notice a promotion (`heal: promote` copied or patched a definition) tells the person.
pub fn promotion_notice(target: &str, summary: &str, body: &str, at: Timestamp) -> InboxAlert {
    InboxAlert {
        kind: PROMOTION_KIND,
        target: target.to_string(),
        summary: summary.to_string(),
        body: body.to_string(),
        at,
    }
}

/// The inbox while it is off: every item is refused, so the callers log it and nothing else
/// changes.
pub struct InboxOff;

impl InboxSink for InboxOff {
    fn deliver(&self, _project: &str, _item: &InboxAlert) -> Result<(), String> {
        Err("the inbox is off".to_string())
    }
}

/// Delivers heal and promotion notices to the view data, the desktop and `notices.md`, and to the
/// inbox when there is one.
pub struct NoticeFanout {
    state_dir: PathBuf,
    store: Arc<dyn RouterStore>,
    presence: Arc<dyn ClientPresence>,
    desktop: Arc<dyn DesktopNotifier>,
    inbox: Option<Arc<dyn InboxSink>>,
    lock: Mutex<()>,
}

impl NoticeFanout {
    /// A fan-out for the project whose state folder is `state_dir`; `inbox` is `None` while the
    /// inbox is off.
    pub fn new(
        state_dir: &Path,
        store: Arc<dyn RouterStore>,
        presence: Arc<dyn ClientPresence>,
        desktop: Arc<dyn DesktopNotifier>,
        inbox: Option<Arc<dyn InboxSink>>,
    ) -> Self {
        Self {
            state_dir: state_dir.to_path_buf(),
            store,
            presence,
            desktop,
            inbox,
            lock: Mutex::new(()),
        }
    }
}

fn watcher_of(kind: &str) -> &'static str {
    if kind == PROMOTION_KIND {
        PROMOTION_NOTICE_WATCHER
    } else {
        HEAL_NOTICE_WATCHER
    }
}

fn target_of(target: &str) -> Target {
    match target.strip_prefix("run:") {
        Some(run) => Target::Run(run.to_string()),
        None => Target::Project,
    }
}

impl InboxSink for NoticeFanout {
    fn deliver(&self, project: &str, item: &InboxAlert) -> Result<(), String> {
        let _guard = self.lock.lock().unwrap_or_else(|error| error.into_inner());
        let rows = self.store.load()?;
        let n = rows
            .alerts
            .iter()
            .filter_map(|(key, _)| match parse_alert_key(key) {
                Some(AlertKey::Synthetic(n)) => Some(n),
                _ => None,
            })
            .max()
            .unwrap_or(0)
            + 1;
        let row = AlertRow {
            line: AlertLine {
                schema: ALERT_SCHEMA.into(),
                seq: n,
                at: item.at,
                watcher: watcher_of(item.kind).into(),
                kind: Severity::Alert,
                key: format!("{}:{n}", item.kind),
                target: target_of(&item.target),
                severity: Severity::Alert,
                to: To::Person,
                text: item.summary.clone(),
                late: false,
                again: false,
                notified: false,
            },
            state: AlertState::Woke,
            routed_to: RoutedTo::Person,
            at: item.at,
        };
        let key = synthetic_alert_key(n);
        self.store.commit(&RouterCommit {
            puts: vec![(key, row.clone())],
            ..RouterCommit::default()
        })?;
        if !self.presence.client_attached(project) {
            self.desktop.notify("bongos", &item.summary);
        }
        let mut all: Vec<AlertRow> = rows.alerts.into_iter().map(|(_, row)| row).collect();
        all.push(row);
        if let Err(error) = write_atomic(
            &notices_path(&self.state_dir),
            render_notices(&all).as_bytes(),
        ) {
            log::error!("supervision: writing the notices of {project}: {error}");
        }
        match &self.inbox {
            Some(inbox) => inbox.deliver(project, item),
            None => Ok(()),
        }
    }
}

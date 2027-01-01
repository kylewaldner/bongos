//! Notices without the inbox bridge (PRD 42). Supervision tells the person three things: an
//! alert (the router), a heal notice (a heal that ended or a trigger handed to a person) and a
//! promotion. Each must reach the view's data, a desktop notification and `notices.md` even when
//! the inbox is off.
//!
//! Every notice reaches the person by one path, [`PersonRoute`]: a desktop notification through
//! the app's `bongos_notify` handle when no client window is attached, then an inbox item. The
//! alert router records each alert as a row, rewrites `notices.md` and tells the person through
//! it. [`NoticeRoute`] gives the other two the same path: it is the [`InboxSink`] of the heal
//! coordinator and of promotions, and for each notice it records a `Woke`/`Person` alert row
//! (what the view lists and `notices.md` is rendered from), rewrites `notices.md`, and then tells
//! the person. An inbox that is `None` is off. Supervision keeps no dedupe of desktop notices:
//! `bongos_notify` drops a repeat of an `inbox:<key>` event.
//!
//! # The fix queue (self-healing on)
//!
//! An alert the router routed to the fix queue ([`RoutedTo::FixQueue`]) is not a notice: the
//! router hands its row to [`file_alert`], which files it through the project port as a
//! [`StopSource::Watcher`] stop with the alert's run and the task its key names (none otherwise:
//! a stop with no task links nothing), and [`row_after_filing`] says what the row becomes. No
//! person row, inbox item or desktop notice is written, unless the filed item is person-only
//! ([`Filed::person`]): then the row becomes today's person row and gets today's person delivery,
//! as the person route would have under the wake mode. The stop's signature is made of the
//! alert's key and watcher, so a repeat of the same alert, or the same alert from two engines,
//! folds into one item. A halt alert of a run whose stop the engine read when the run failed
//! ([`record_run_stop`]) files that stop instead, the one the hosted give-back files for the same
//! halt, so the two fold into one item. A filing that fails leaves the row owed (`Shown`, `FixQueue`): it is not
//! marked filed, and the router files it again on its next pass.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bongos_hosted_model::healing::{Filed, StopFacts, StopFired, StopSource};
use bongos_notify::{Event, Notifier, Source, Target as NotifyTarget};
use bongos_supervision_model::alert::{ALERT_SCHEMA, AlertLine};
use bongos_supervision_model::router::{
    AlertKey, AlertRow, AlertState, RoutedTo, WakeMode, fix_queue_filed, fix_queue_person,
    parse_alert_key, synthetic_alert_key,
};
use bongos_supervision_model::router_delivery::render_notices;
#[cfg(test)]
use bongos_supervision_model::snapshot::Timestamp;
use bongos_supervision_model::watchers::{Severity, Target, To};

use crate::core::heal_error::HealError;
use crate::core::ports::ProjectPort;
use crate::router::alert_router::notices_path;
use crate::router::router_seams::{InboxAlert, InboxSink};
use crate::router::router_store::{RouterCommit, RouterStore};
use crate::watch::watcher_host::write_atomic;

/// The inbox item kind of a promotion notice.
pub(crate) const PROMOTION_KIND: &str = "supervision-promotion";
/// The watcher name on the row of a heal notice.
pub(crate) const HEAL_NOTICE_WATCHER: &str = "heal";
/// The watcher name on the row of a promotion notice.
pub(crate) const PROMOTION_NOTICE_WATCHER: &str = "promote";

/// The notice a promotion (`heal: promote` copied or patched a definition) tells the person.
#[cfg(test)]
pub(crate) fn promotion_notice(
    target: &str,
    summary: &str,
    body: &str,
    at: Timestamp,
) -> InboxAlert {
    InboxAlert {
        kind: PROMOTION_KIND,
        target: target.to_string(),
        summary: summary.to_string(),
        body: body.to_string(),
        at,
    }
}

/// Delivers `item` through `inbox`; while the inbox is off (`None`) every item is refused, so the
/// callers log it and nothing else changes.
pub(crate) fn deliver_to_inbox(
    inbox: Option<&dyn InboxSink>,
    project: &str,
    item: &InboxAlert,
) -> Result<(), HealError> {
    match inbox {
        Some(inbox) => inbox.deliver(project, item),
        None => Err(HealError::InboxOff),
    }
}

/// The notification event of a notice for the person: an inbox event of the notice's `kind`,
/// keyed by the key of its inbox item. `bongos_notify` drops a repeat of the same key, the one
/// place a desktop notice is deduped.
pub(crate) fn alert_event(kind: &str, key: &str, title: &str, body: &str) -> Event {
    Event {
        source: Source::Inbox,
        kind: Some(kind.to_string()),
        title: title.to_string(),
        body: body.to_string(),
        target: Some(NotifyTarget::Inbox),
        key: format!("inbox:{key}"),
    }
}

/// The one path a notice reaches the person by: a desktop notice through the app's [`Notifier`]
/// while no client window is attached, then an inbox item. Where this process sits is fixed when
/// the route is built: a window process is its own client (it shows toasts instead), and a
/// process built without a window (an engine host) is detached. It may be used from any thread.
#[derive(Clone)]
pub(crate) struct PersonRoute {
    window: bool,
    inbox: Option<Arc<dyn InboxSink>>,
    notifier: Notifier,
}

impl PersonRoute {
    /// The route of a process that is a window (`window`) or not; `inbox` is `None` while the
    /// inbox is off.
    pub(crate) fn new(window: bool, inbox: Option<Arc<dyn InboxSink>>, notifier: Notifier) -> Self {
        Self {
            window,
            inbox,
            notifier,
        }
    }

    /// Tells the person `item` of `project`: a desktop notice keyed `key` when no client window
    /// is attached, then the inbox item. The notice is sent first, so a failed inbox delivery
    /// never loses it; the inbox's answer is returned (`InboxOff` while it is off).
    pub(crate) fn tell(
        &self,
        project: &str,
        key: &str,
        item: &InboxAlert,
    ) -> Result<(), HealError> {
        if !self.window {
            self.notifier
                .send(alert_event(item.kind, key, "bongos", &item.summary));
        }
        deliver_to_inbox(self.inbox.as_deref(), project, item)
    }
}

/// Delivers heal and promotion notices to the view data and `notices.md`, then to the person
/// through its [`PersonRoute`]: the desktop when no window is attached, and the inbox when there
/// is one.
pub struct NoticeRoute {
    state_dir: PathBuf,
    store: Arc<dyn RouterStore>,
    person: PersonRoute,
    /// Held while a notice's row is numbered and written, released before the person is told.
    lock: Mutex<()>,
}

impl NoticeRoute {
    /// The route of the project whose state folder is `state_dir`.
    pub(crate) fn new(state_dir: &Path, store: Arc<dyn RouterStore>, person: PersonRoute) -> Self {
        Self {
            state_dir: state_dir.to_path_buf(),
            store,
            person,
            lock: Mutex::new(()),
        }
    }

    /// Records `item` as a `Woke`/`Person` row and rewrites `notices.md`, under the lock; the key
    /// of its inbox item.
    fn record(&self, project: &str, item: &InboxAlert) -> Result<String, HealError> {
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
        let item_key = format!("{}:{n}", item.kind);
        let row = AlertRow {
            line: AlertLine {
                schema: ALERT_SCHEMA.into(),
                seq: n,
                at: item.at,
                watcher: watcher_of(item.kind).into(),
                kind: Severity::Alert,
                key: item_key.clone(),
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
        self.store.commit(&RouterCommit {
            puts: vec![(synthetic_alert_key(n), row.clone())],
            ..RouterCommit::default()
        })?;
        let mut all: Vec<AlertRow> = rows.alerts.into_iter().map(|(_, row)| row).collect();
        all.push(row);
        if let Err(error) = write_atomic(
            &notices_path(&self.state_dir),
            render_notices(&all).as_bytes(),
        ) {
            log::error!("supervision: writing the notices of {project}: {error}");
        }
        Ok(item_key)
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

impl InboxSink for NoticeRoute {
    /// The row first, then the person, with the lock released. An inbox that is off is not a
    /// failure here: the row and `notices.md` keep the notice.
    fn deliver(&self, project: &str, item: &InboxAlert) -> Result<(), HealError> {
        let key = self.record(project, item)?;
        match self.person.tell(project, &key, item) {
            Err(HealError::InboxOff) => Ok(()),
            told => told,
        }
    }
}

/// The task an alert key names: `stuck:<task>:<held>` (a stuck holder) and
/// `waiting:check:<task>` (a check waiting in its pool). Other alerts name none.
fn key_task(key: &str) -> Option<String> {
    let task = if let Some(rest) = key.strip_prefix("waiting:check:") {
        rest
    } else if let Some(rest) = key.strip_prefix("stuck:") {
        rest.rsplit_once(':').map(|(task, _)| task)?
    } else {
        return None;
    };
    (!task.is_empty()).then(|| task.to_string())
}

/// How many runs' halt stops [`record_run_stop`] keeps; the oldest run ids go first.
const RUN_STOPS_KEPT: usize = 256;

/// The stop each failed run ended on, as the engine read it when the run failed, by run id.
static RUN_STOPS: Mutex<std::collections::BTreeMap<String, StopFacts>> =
    Mutex::new(std::collections::BTreeMap::new());

/// Records `stop`, the stop run `run` failed on as the hosted give-back reads it, so the halt
/// alert of that run files the same stop ([`watcher_stop`]) and the two fold into one item.
pub(crate) fn record_run_stop(run: &str, stop: StopFacts) {
    let mut stops = RUN_STOPS.lock().unwrap_or_else(|error| error.into_inner());
    stops.insert(run.to_string(), stop);
    while stops.len() > RUN_STOPS_KEPT {
        stops.pop_first();
    }
}

fn run_stop(run: &str) -> Option<StopFacts> {
    RUN_STOPS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(run)
        .cloned()
}

/// The stop a fix-queue row files. A halt alert of a run whose stop was recorded
/// ([`record_run_stop`]) files that stop, the hosted give-back's for the same halt; any other
/// alert files the stop of its watcher, about its run (if it targets one) and the task its key
/// names, its reason the alert's key and its class the watcher, so the same alert always has the
/// same signature.
pub(crate) fn watcher_stop(row: &AlertRow) -> StopFacts {
    let line = &row.line;
    let run = match &line.target {
        Target::Run(id) => Some(id.as_str()),
        _ => None,
    };
    alert_stop(run, &line.key, &line.watcher)
}

/// The stop of an alert of `watcher` with key `key`, about run `run`, as [`watcher_stop`] files
/// it: what a heal of the same failure files too, so the two fold into one fix-queue item.
pub(crate) fn alert_stop(run: Option<&str>, key: &str, watcher: &str) -> StopFacts {
    if watcher == bongos_supervision_model::router::HALT_WATCHER
        && let Some(stop) = run.and_then(run_stop)
    {
        return stop;
    }
    StopFacts {
        run: run.map(str::to_string),
        workflow: None,
        task: key_task(key),
        reason: key.to_string(),
        class: watcher.to_string(),
        source: StopSource::Watcher(watcher.to_string()),
        evidence: None,
        extra: bongos_hosted_model::healing::StopExtra::default(),
    }
}

/// Fires the project's halt and alert triggers for the alert `row`, whether or not self-healing is
/// on and before the row's route is applied; what they pushed. An end that heals by itself is never
/// a stop, so it fires nothing. A failure is logged and never fails the pass.
pub(crate) fn fire_alert_triggers(
    filer: &dyn ProjectPort,
    project: &str,
    row: &AlertRow,
) -> Vec<StopFired> {
    let stop = watcher_stop(row);
    // A job's end notice is not a watcher's alert.
    if row.line.watcher == bongos_supervision_model::router::JOBS_WATCHER
        || StopFacts::is_automatic(&stop.reason)
    {
        return Vec::new();
    }
    filer.fire_triggers(project, &stop).unwrap_or_else(|error| {
        log::warn!(
            "supervision: the alert triggers of {project} for {}: {error}",
            row.line.key
        );
        Vec::new()
    })
}

/// What filing a fix-queue row gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FixQueueOutcome {
    /// Filed (or folded into the item already filed for the same signature).
    Filed(Filed),
    /// The filing failed; the row stays owed and is filed again next pass.
    Owed(String),
    /// An end that heals by itself (a halt of a lost runner, say): never a stop, so never filed.
    NotAStop,
}

/// Files the fix-queue row `row` of `project` through `filer`.
pub(crate) fn file_alert(
    filer: &dyn ProjectPort,
    project: &str,
    row: &AlertRow,
) -> FixQueueOutcome {
    let stop = watcher_stop(row);
    if StopFacts::is_automatic(&stop.reason) {
        return FixQueueOutcome::NotAStop;
    }
    match filer.file_stop(project, &stop) {
        Ok(filed) => FixQueueOutcome::Filed(filed),
        Err(error) => FixQueueOutcome::Owed(error.to_string()),
    }
}

/// The row `row` becomes after `outcome` under the wake mode `wake`, and whether it gets today's
/// person delivery (a person-only item while alerts wake the person). `None` while the row is
/// still owed: nothing is written, so it stays owed. A filed row is `Woke`, `FixQueue`; a
/// person-only one is today's person row (`Woke`, `Person`), or only shown in the wake modes that
/// do not wake for alerts, as today's person route; a row that is not a stop is only shown.
pub(crate) fn row_after_filing(
    row: &AlertRow,
    outcome: &FixQueueOutcome,
    wake: WakeMode,
) -> Option<(AlertRow, bool)> {
    match outcome {
        FixQueueOutcome::Owed(_) => None,
        FixQueueOutcome::Filed(filed) if filed.person => Some(match wake {
            WakeMode::Alerts => (fix_queue_person(row), true),
            WakeMode::Jobs | WakeMode::Never => (shown(row), false),
        }),
        FixQueueOutcome::Filed(_) => Some((fix_queue_filed(row), false)),
        FixQueueOutcome::NotAStop => Some((shown(row), false)),
    }
}

fn shown(row: &AlertRow) -> AlertRow {
    AlertRow {
        state: AlertState::Shown,
        routed_to: RoutedTo::Shown,
        ..row.clone()
    }
}

//! Triggers that did not fire and lanes that did not start because the project profile did not
//! verify (feature 53, D3 and D20).
//!
//! Of the project profile's refusals ([`ProfileEvent::Refused`]) only two scopes are taken here:
//! a lane's refusal reaches unattended runs only through the lanes' wait handler, and a run's
//! only through the start refusal policy, so none is listed twice.
//!
//! - `Trigger(name)`: the firing failed and started nothing. The row
//!   `trigger-wait/<trigger>` (`{ slot, since, problems }`, kv namespace `unattended`) says
//!   "Waiting on environment: trigger <name> did not fire at <slot>: <first problem>; fires once
//!   the profile verifies". It is rechecked every `wait.recheck_seconds` and at `wait: probe
//!   now`: a preflight of the trigger that still fails keeps the row; one that passes re-reads the
//!   trigger's declaration at the verified commit and drops the row as "trigger removed" when it
//!   is gone (when the declaration cannot be read, the row stays), else fires the trigger once by
//!   hand (`Firing::Manual`, by "environment handler"), whose claim keeps it from running twice,
//!   and drops the row. A firing by this handler after the wait started is found in the
//!   trigger's history, so a crash between the firing and the row's removal does not fire it
//!   again; a firing that could not be made keeps the row. When the trigger fires by itself
//!   meanwhile (its next slot), the row is dropped as "superseded by the <slot> firing". A trigger
//!   with no next slot (not a timer) is handed to a person after `wait.long_hours`, and stays
//!   listed until a person fires or dismisses it.
//! - `Dispatcher`: the row `dispatcher-wait` says "lanes did not start: <first problem>" until
//!   the lanes run again or a recheck of the dispatcher's preflight passes.
//!
//! Each wait has one notice when it starts and one when it is handed to a person
//! (`notified/trigger/<name>`, `notified/dispatcher/lanes`).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::Result;
use bongos_lanes::Problem;
use bongos_pools::{FireOutcome, FiringKind, FiringResult, TriggerRecord};
use bongos_project_profile::{PreflightScope, ProfileEvent, ProjectProfiles};
use bongos_project_repo::StateWriter;
use bongos_unattended_model::usage::{parse_time, rfc3339};
use bongos_unattended_model::waits::{
    TriggerCheck, TriggerStep, WaitSettings, dispatcher_text, trigger_step, trigger_wait_text,
};
use chrono::{DateTime, Utc};
use futures::StreamExt as _;
use gpui::{App, Global, Task};
use serde::{Deserialize, Serialize};
use settings::Settings as _;

use crate::UnattendedRunsSettings;
use crate::lane_waits::UNATTENDED_NAMESPACE;
use crate::wait_keeping::{NOTIFIED_PREFIX, delete_row, notice_once, put_row, read_row};

/// The prefix of a trigger's wait row (`trigger-wait/<trigger>`).
pub const TRIGGER_WAIT_PREFIX: &str = "trigger-wait/";
/// The key of the dispatcher's wait row.
pub const DISPATCHER_WAIT_KEY: &str = "dispatcher-wait";
/// Who fires a trigger whose profile verifies again.
pub const FIRED_BY: &str = "environment handler";
/// The outcome of a wait whose trigger this handler fired already.
const FIRED_ALREADY: &str = "fired once already by the environment handler";
/// The run part of the notice rows of trigger and dispatcher waits and of changes waiting for a
/// person, which have no run; the waiting list keeps the rows of the changes.
pub const NOTICE_RUNS: [&str; 3] = ["trigger", "dispatcher", "change"];

/// What is kept of a trigger that did not fire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriggerWaitRow {
    /// The slot that did not fire (RFC 3339), or when the firing was refused for a trigger with
    /// no slot.
    pub slot: String,
    /// When the wait started (RFC 3339).
    pub since: String,
    /// The preflight's problems, one line each.
    #[serde(default)]
    pub problems: Vec<String>,
    /// What a person reads.
    pub text: String,
    /// Set once the wait is handed to a person: it is no longer rechecked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<String>,
}

/// What is kept of lanes that did not start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatcherWaitRow {
    pub since: String,
    #[serde(default)]
    pub problems: Vec<String>,
    /// "lanes did not start: <first problem>".
    pub text: String,
}

/// The key of `trigger`'s wait row.
pub fn trigger_wait_key(trigger: &str) -> String {
    format!("{TRIGGER_WAIT_PREFIX}{trigger}")
}

/// What the trigger waits read and ask of others; [`SystemTriggerSources`] in the app.
pub trait TriggerSources {
    fn now(&self) -> DateTime<Utc>;
    fn writer(&self, project: &str, cx: &App) -> Option<Arc<StateWriter>>;
    fn preflight(
        &self,
        project: &str,
        scope: PreflightScope,
        cx: &mut App,
    ) -> Task<Result<(), Vec<Problem>>>;
    /// The record of trigger `name`.
    fn record(&self, project: &str, name: &str, cx: &App) -> Option<TriggerRecord>;
    /// Whether trigger `name` has a next scheduled slot.
    fn has_next_slot(&self, project: &str, name: &str, cx: &App) -> bool;
    /// Whether trigger `name` is declared at the verified commit, read afresh; `None` when that
    /// cannot be known now (no verified commit, or its triggers file could not be read).
    fn declared(&self, project: &str, name: &str, cx: &mut App) -> Task<Option<bool>>;
    /// Fires trigger `name` once by hand, by `by`; what came of the claim.
    fn fire(&self, project: &str, name: &str, by: &str, cx: &mut App) -> Result<String, String>;
    /// Whether the lanes of `project` run in this process now.
    fn dispatcher_running(&self, project: &str, cx: &App) -> bool;
    fn notify(&self, title: &str, body: &str, cx: &mut App);
}

struct Inner {
    sources: Rc<dyn TriggerSources>,
    /// What the last recheck of each target came to, for `probe now`.
    outcomes: RefCell<BTreeMap<(String, String), String>>,
}

/// The waits of triggers and of the dispatcher (see the module documentation).
#[derive(Clone)]
pub struct TriggerWaits(Rc<Inner>);

struct Installed(TriggerWaits);

impl Global for Installed {}

/// The trigger waits of this process, once unattended runs turned on.
pub fn trigger_waits(cx: &App) -> Option<TriggerWaits> {
    cx.try_global::<Installed>()
        .map(|installed| installed.0.clone())
}

/// Makes `waits` this process's, following the project profile's refusals from now on.
pub fn install(waits: TriggerWaits, cx: &mut App) {
    let first = cx.try_global::<Installed>().is_none();
    cx.set_global(Installed(waits));
    if !first {
        return;
    }
    let Some(profiles) = ProjectProfiles::try_global(cx).cloned() else {
        return;
    };
    let mut events = profiles.events();
    cx.spawn(async move |cx| {
        while let Some(event) = events.next().await {
            cx.update(|cx| {
                if crate::is_enabled(cx)
                    && let Some(waits) = trigger_waits(cx)
                {
                    waits.on_event(&event, cx);
                }
            });
        }
    })
    .detach();
}

fn wait_settings(cx: &App) -> WaitSettings {
    UnattendedRunsSettings::try_get(cx)
        .map_or_else(WaitSettings::default, |settings| settings.waits)
}

fn lines(problems: &[Problem]) -> Vec<String> {
    problems
        .iter()
        .map(|problem| match &problem.hint {
            Some(hint) => format!("{} ({hint})", problem.message),
            None => problem.message.clone(),
        })
        .collect()
}

fn first_problem(problems: &[String]) -> &str {
    problems
        .first()
        .map_or("the project profile does not verify", String::as_str)
}

/// The slot the refused firing of `record` was for: its last history entry's slot, else when it
/// was claimed.
fn refused_slot(record: Option<&TriggerRecord>, now: DateTime<Utc>) -> String {
    record
        .and_then(|record| record.history.last())
        .and_then(|entry| entry.slot.clone().or_else(|| Some(entry.at.clone())))
        .unwrap_or_else(|| rfc3339(now))
}

/// The firing of trigger that started something by itself after `since`: its slot, or who fired
/// it by hand (a person, not this handler).
fn fired_since(record: Option<&TriggerRecord>, since: DateTime<Utc>) -> Option<String> {
    record?.history.iter().rev().find_map(|entry| {
        let at = parse_time(&entry.at)?;
        let started = matches!(
            entry.result,
            Some(FiringResult::Started { .. } | FiringResult::Pushed { .. })
                | Some(FiringResult::StartedDispatcher)
        );
        if at <= since || !started {
            return None;
        }
        match entry.firing {
            FiringKind::Scheduled => entry.slot.clone().or_else(|| Some(entry.at.clone())),
            FiringKind::Manual if entry.by.as_deref() != Some(FIRED_BY) => Some(format!(
                "manual ({})",
                entry.by.as_deref().unwrap_or("by hand")
            )),
            FiringKind::Event => Some(format!("event {}", entry.key.as_deref().unwrap_or(""))),
            _ => None,
        }
    })
}

/// Whether this handler fired the trigger by hand after `since`, whatever came of it: its one
/// firing for the wait, made already (a crash came before the row went).
fn handler_fired_since(record: Option<&TriggerRecord>, since: DateTime<Utc>) -> bool {
    record.is_some_and(|record| {
        record.history.iter().any(|entry| {
            entry.firing == FiringKind::Manual
                && entry.by.as_deref() == Some(FIRED_BY)
                && parse_time(&entry.at).is_some_and(|at| at > since)
        })
    })
}

impl TriggerWaits {
    pub fn new(sources: Rc<dyn TriggerSources>) -> Self {
        Self(Rc::new(Inner {
            sources,
            outcomes: RefCell::default(),
        }))
    }

    pub fn system() -> Self {
        Self::new(Rc::new(SystemTriggerSources))
    }

    fn outcome(&self, project: &str, target: &str, text: String) {
        log::info!("unattended: {project}: {target}: {text}");
        self.0
            .outcomes
            .borrow_mut()
            .insert((project.to_string(), target.to_string()), text);
    }

    /// What the last recheck of `target` (`trigger <name>` or `dispatcher`) came to.
    pub fn status(&self, project: &str, target: &str) -> Option<String> {
        self.0
            .outcomes
            .borrow()
            .get(&(project.to_string(), target.to_string()))
            .cloned()
    }

    fn notify(
        &self,
        writer: &StateWriter,
        notice: &str,
        since: &str,
        asked: bool,
        body: &str,
        cx: &mut App,
    ) {
        match notice_once(writer, &format!("{NOTIFIED_PREFIX}{notice}"), since, asked) {
            Ok(Some(title)) => self.0.sources.notify(title, body, cx),
            Ok(None) => {}
            Err(error) => log::error!("unattended: recording a notice: {error:#}"),
        }
    }

    /// Takes a refusal of the project profile: only the `Trigger` and `Dispatcher` scopes.
    pub fn on_event(&self, event: &ProfileEvent, cx: &mut App) {
        let ProfileEvent::Refused {
            project,
            scope,
            problems,
        } = event
        else {
            return;
        };
        match scope {
            PreflightScope::Trigger(name) => self.trigger_refused(project, name, problems, cx),
            PreflightScope::Dispatcher => self.dispatcher_refused(project, problems, cx),
            // A lane's refusal comes through the lanes' wait handler, a run's through the start
            // refusal policy.
            PreflightScope::Lane(_) | PreflightScope::Run => {}
        }
    }

    fn trigger_refused(&self, project: &str, name: &str, problems: &[Problem], cx: &mut App) {
        let Some(writer) = self.0.sources.writer(project, cx) else {
            return;
        };
        let now = self.0.sources.now();
        let record = self.0.sources.record(project, name, cx);
        let key = trigger_wait_key(name);
        let problems = lines(problems);
        let written = writer.transact(|tx| {
            let existing: Option<TriggerWaitRow> = tx
                .kv(UNATTENDED_NAMESPACE)
                .get(&key)?
                .map(|value| value.try_into())
                .transpose()?;
            let row = match existing {
                // Still refused: the row keeps its slot and start, with the latest problems.
                Some(row) => TriggerWaitRow {
                    text: trigger_wait_text(name, &row.slot, first_problem(&problems)),
                    problems: problems.clone(),
                    ..row
                },
                None => {
                    let slot = refused_slot(record.as_ref(), now);
                    TriggerWaitRow {
                        text: trigger_wait_text(name, &slot, first_problem(&problems)),
                        slot,
                        since: rfc3339(now),
                        problems: problems.clone(),
                        ask: None,
                    }
                }
            };
            put_row(tx, &key, &row)?;
            Ok(row)
        });
        match written {
            Ok(row) => {
                let notice = format!("trigger/{name}");
                self.notify(&writer, &notice, &row.since, false, &row.text, cx);
            }
            Err(error) => {
                log::error!("unattended: recording the wait of trigger {name}: {error:#}")
            }
        }
    }

    fn dispatcher_refused(&self, project: &str, problems: &[Problem], cx: &mut App) {
        let Some(writer) = self.0.sources.writer(project, cx) else {
            return;
        };
        let now = self.0.sources.now();
        let problems = lines(problems);
        let written = writer.transact(|tx| {
            let since = tx
                .kv(UNATTENDED_NAMESPACE)
                .get(DISPATCHER_WAIT_KEY)?
                .and_then(|value| value.try_into::<DispatcherWaitRow>().ok())
                .map_or_else(|| rfc3339(now), |row| row.since);
            let row = DispatcherWaitRow {
                since,
                text: dispatcher_text(first_problem(&problems)),
                problems: problems.clone(),
            };
            put_row(tx, DISPATCHER_WAIT_KEY, &row)?;
            Ok(row)
        });
        match written {
            Ok(row) => {
                self.notify(
                    &writer,
                    "dispatcher/lanes",
                    &row.since,
                    false,
                    &row.text,
                    cx,
                );
            }
            Err(error) => log::error!("unattended: recording the dispatcher's wait: {error:#}"),
        }
    }

    /// Drops trigger `name`'s wait, as a person dismissing it does.
    pub fn dismiss(&self, project: &str, name: &str, cx: &App) {
        if let Some(writer) = self.0.sources.writer(project, cx) {
            delete_row(&writer, &trigger_wait_key(name));
            delete_row(&writer, &format!("{NOTIFIED_PREFIX}trigger/{name}"));
        }
    }

    fn drop_trigger(&self, writer: &StateWriter, project: &str, name: &str, why: String) {
        delete_row(writer, &trigger_wait_key(name));
        delete_row(writer, &format!("{NOTIFIED_PREFIX}trigger/{name}"));
        self.outcome(project, &format!("trigger {name}"), why);
    }

    /// Rechecks the wait of trigger `name`; resolves once what it found is recorded.
    pub fn recheck_trigger(&self, project: &str, name: &str, cx: &mut App) -> Task<()> {
        let Some(writer) = self.0.sources.writer(project, cx) else {
            return Task::ready(());
        };
        let key = trigger_wait_key(name);
        let row: Option<TriggerWaitRow> = match read_row(&writer, &key) {
            Ok(row) => row,
            Err(error) => {
                log::error!("unattended: {error:#}");
                return Task::ready(());
            }
        };
        let target = format!("trigger {name}");
        let Some(row) = row else {
            self.outcome(project, &target, "no longer waits".to_string());
            return Task::ready(());
        };
        let since = parse_time(&row.since).unwrap_or_else(|| self.0.sources.now());
        let record = self.0.sources.record(project, name, cx);
        if handler_fired_since(record.as_ref(), since) {
            self.drop_trigger(&writer, project, name, FIRED_ALREADY.to_string());
            return Task::ready(());
        }
        let mut check = TriggerCheck {
            fired_since: fired_since(record.as_ref(), since),
            passed: false,
            declared: true,
            has_next_slot: self.0.sources.has_next_slot(project, name, cx),
            asked: row.ask.is_some(),
        };
        let settings = wait_settings(cx);
        if check.fired_since.is_some() {
            // Fired by itself, or by a person (also once the wait was handed to one).
            let step = trigger_step(name, &check, since, self.0.sources.now(), &settings);
            if let TriggerStep::Drop(why) = step {
                self.drop_trigger(&writer, project, name, why);
            }
            return Task::ready(());
        }
        if let Some(ask) = row.ask.clone() {
            // Handed to a person: neither preflighted nor fired again; it waits for them to fire
            // or dismiss it, and goes when the trigger is removed.
            let declared = self.0.sources.declared(project, name, cx);
            let this = self.clone();
            let project = project.to_string();
            let name = name.to_string();
            return cx.spawn(async move |cx| {
                let removed = declared.await == Some(false);
                cx.update(|_| {
                    if removed {
                        this.drop_trigger(&writer, &project, &name, "trigger removed".to_string());
                    } else {
                        this.outcome(&project, &target, ask);
                    }
                });
            });
        }
        let verify =
            self.0
                .sources
                .preflight(project, PreflightScope::Trigger(name.to_string()), cx);
        let this = self.clone();
        let project = project.to_string();
        let name = name.to_string();
        cx.spawn(async move |cx| {
            let verified = verify.await;
            if let Err(problems) = &verified {
                let problems = lines(problems);
                cx.update(|cx| {
                    let now = this.0.sources.now();
                    match trigger_step(&name, &check, since, now, &settings) {
                        TriggerStep::Ask(text) => {
                            let row = TriggerWaitRow {
                                ask: Some(text.clone()),
                                problems,
                                ..row
                            };
                            if let Err(error) = writer.transact(|tx| put_row(tx, &key, &row)) {
                                log::error!("unattended: {error:#}");
                            }
                            let notice = format!("trigger/{name}");
                            let body = format!("trigger {name}: {text}");
                            this.notify(&writer, &notice, &row.since, true, &body, cx);
                            this.outcome(&project, &target, text);
                        }
                        _ => {
                            let text =
                                trigger_wait_text(&name, &row.slot, first_problem(&problems));
                            let row = TriggerWaitRow {
                                text: text.clone(),
                                problems,
                                ..row
                            };
                            if let Err(error) = writer.transact(|tx| put_row(tx, &key, &row)) {
                                log::error!("unattended: {error:#}");
                            }
                            this.outcome(&project, &target, text);
                        }
                    }
                });
                return;
            }
            check.passed = true;
            let declared = cx.update(|cx| this.0.sources.declared(&project, &name, cx));
            let Some(declared) = declared.await else {
                // Not known (no verified commit, or its triggers could not be read): kept, and
                // read again at the next recheck.
                cx.update(|_| {
                    this.outcome(
                        &project,
                        &target,
                        "the trigger's declaration could not be read; rechecked later".to_string(),
                    )
                });
                return;
            };
            check.declared = declared;
            cx.update(|cx| {
                let now = this.0.sources.now();
                match trigger_step(&name, &check, since, now, &settings) {
                    TriggerStep::Fire => {
                        // Read again just before: another recheck may have fired it meanwhile.
                        let record = this.0.sources.record(&project, &name, cx);
                        if handler_fired_since(record.as_ref(), since) {
                            this.drop_trigger(&writer, &project, &name, FIRED_ALREADY.to_string());
                            return;
                        }
                        // A firing that claimed anything is in the trigger's history, so a crash
                        // before the row goes does not fire it twice (see above). One that could
                        // not be made keeps the row, to be tried at the next recheck.
                        match this.0.sources.fire(&project, &name, FIRED_BY, cx) {
                            Ok(text) => this.drop_trigger(
                                &writer,
                                &project,
                                &name,
                                format!("fired once: {text}"),
                            ),
                            Err(why) => this.outcome(
                                &project,
                                &target,
                                format!("not fired: {why}; tried again at the next recheck"),
                            ),
                        }
                    }
                    TriggerStep::Drop(why) => this.drop_trigger(&writer, &project, &name, why),
                    TriggerStep::Ask(_) | TriggerStep::Keep => {}
                }
            });
        })
    }

    /// Rechecks the dispatcher's wait; resolves once what it found is recorded.
    pub fn recheck_dispatcher(&self, project: &str, cx: &mut App) -> Task<()> {
        let Some(writer) = self.0.sources.writer(project, cx) else {
            return Task::ready(());
        };
        let row: Option<DispatcherWaitRow> = match read_row(&writer, DISPATCHER_WAIT_KEY) {
            Ok(row) => row,
            Err(error) => {
                log::error!("unattended: {error:#}");
                return Task::ready(());
            }
        };
        let Some(row) = row else {
            self.outcome(project, "dispatcher", "no longer waits".to_string());
            return Task::ready(());
        };
        if self.0.sources.dispatcher_running(project, cx) {
            self.drop_dispatcher(&writer, project, "the lanes started".to_string());
            return Task::ready(());
        }
        let verify = self
            .0
            .sources
            .preflight(project, PreflightScope::Dispatcher, cx);
        let this = self.clone();
        let project = project.to_string();
        cx.spawn(async move |cx| {
            let verified = verify.await;
            cx.update(|_| match verified {
                Ok(()) => this.drop_dispatcher(&writer, &project, "the profile verifies".into()),
                Err(problems) => {
                    let problems = lines(&problems);
                    let row = DispatcherWaitRow {
                        text: dispatcher_text(first_problem(&problems)),
                        problems,
                        ..row
                    };
                    if let Err(error) = writer.transact(|tx| put_row(tx, DISPATCHER_WAIT_KEY, &row))
                    {
                        log::error!("unattended: {error:#}");
                    }
                    this.outcome(&project, "dispatcher", row.text);
                }
            });
        })
    }

    fn drop_dispatcher(&self, writer: &StateWriter, project: &str, why: String) {
        delete_row(writer, DISPATCHER_WAIT_KEY);
        delete_row(writer, &format!("{NOTIFIED_PREFIX}dispatcher/lanes"));
        self.outcome(project, "dispatcher", why);
    }
}

/// What a firing by hand came to, for [`TriggerSources::fire`]: a firing that wrote nothing
/// because it was refused or its claim could not be written is an error, so the wait's row is
/// kept and tried again at the next recheck; any other outcome is in the trigger's record (or
/// leaves nothing to fire) and drops the row.
pub(crate) fn fire_result(outcome: FireOutcome) -> Result<String, String> {
    match outcome {
        FireOutcome::Refused { why } => Err(format!("refused: {why}")),
        FireOutcome::Failed { why } => Err(format!("the claim could not be written: {why}")),
        FireOutcome::NothingToTake
        | FireOutcome::Duplicate
        | FireOutcome::Skipped { .. }
        | FireOutcome::Claimed { .. } => Ok(format!("{outcome:?}")),
    }
}

/// The project profile, the triggers and the lanes of this process.
pub struct SystemTriggerSources;

fn triggers(project: &str, cx: &App) -> Option<bongos_pools::Triggers> {
    bongos_pools::trigger_book(cx)?.get(project)
}

impl TriggerSources for SystemTriggerSources {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }

    fn writer(&self, project: &str, cx: &App) -> Option<Arc<StateWriter>> {
        crate::env::repo_writer(project, cx)
    }

    fn preflight(
        &self,
        project: &str,
        scope: PreflightScope,
        cx: &mut App,
    ) -> Task<Result<(), Vec<Problem>>> {
        use crate::env::EnvSources as _;
        crate::env::SystemSources.preflight(project, scope, cx)
    }

    fn record(&self, project: &str, name: &str, cx: &App) -> Option<TriggerRecord> {
        triggers(project, cx)?.record(name).ok().flatten()
    }

    fn has_next_slot(&self, project: &str, name: &str, cx: &App) -> bool {
        triggers(project, cx).is_some_and(|triggers| triggers.next_slot(name).is_some())
    }

    fn declared(&self, project: &str, name: &str, cx: &mut App) -> Task<Option<bool>> {
        let Some(repo) = crate::engine_waits::repo_of(project, cx) else {
            return Task::ready(None);
        };
        let commit = match repo.verified_commit() {
            Ok(Some(commit)) => commit,
            Ok(None) => return Task::ready(None),
            Err(error) => {
                log::warn!("unattended: reading the verified commit of {project}: {error:#}");
                return Task::ready(None);
            }
        };
        let name = name.to_string();
        let background = cx.background_executor().clone();
        cx.spawn(async move |_| {
            let pin = match repo.materialize(&commit.0).await {
                Ok(pin) => pin,
                Err(error) => {
                    log::warn!(
                        "unattended: reading the triggers at {}: {error:#}",
                        commit.0
                    );
                    return None;
                }
            };
            let file = pin
                .path()
                .join(bongos_project_repo_model::layout::DEFINITIONS_DIR)
                .join(bongos_pools::TRIGGERS_FILE);
            let text = background
                .spawn(async move {
                    match std::fs::read_to_string(file) {
                        Ok(text) => Ok(text),
                        // No triggers file at the commit: no trigger is declared there.
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                            Ok(String::new())
                        }
                        Err(error) => Err(error),
                    }
                })
                .await;
            drop(pin);
            let text = match text {
                Ok(text) => text,
                Err(error) => {
                    log::warn!(
                        "unattended: reading the triggers at {}: {error:#}",
                        commit.0
                    );
                    return None;
                }
            };
            match bongos_pools_model::parse_triggers(&text) {
                Ok(parsed) => Some(parsed.decls.iter().any(|decl| decl.name == name)),
                Err(error) => {
                    log::warn!(
                        "unattended: parsing the triggers at {}: {error:?}",
                        commit.0
                    );
                    None
                }
            }
        })
    }

    fn fire(&self, project: &str, name: &str, by: &str, cx: &mut App) -> Result<String, String> {
        let triggers = triggers(project, cx)
            .ok_or_else(|| format!("the triggers of {project} do not run here"))?;
        let outcome = triggers.fire(
            name,
            bongos_pools::Firing::Manual { by: by.to_string() },
            cx,
        );
        fire_result(outcome)
    }

    fn dispatcher_running(&self, project: &str, cx: &App) -> bool {
        let Some(lanes) = cx
            .try_global::<bongos_lanes::WindowLanes>()
            .and_then(|lanes| lanes.0.clone())
        else {
            return false;
        };
        if lanes.parts.host.project_id() != project {
            return false;
        }
        lanes.status().is_ok_and(|status| {
            matches!(status.phase, Some(bongos_lanes::DispatcherPhase::Running))
        })
    }

    fn notify(&self, title: &str, body: &str, cx: &mut App) {
        crate::wait_keeping::notify(title, body, cx);
    }
}

/// `Result` of a store read, for the tests.
#[cfg(test)]
pub(crate) fn read_trigger_row(writer: &StateWriter, name: &str) -> Result<Option<TriggerWaitRow>> {
    read_row(writer, &trigger_wait_key(name))
}

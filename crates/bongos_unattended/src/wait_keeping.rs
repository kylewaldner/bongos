//! What the environment handler keeps of each run's environment wait beside the run's log
//! (feature 53, D4): its pools, its notices and its `long` mark. Every row is in the project's
//! state store, `kv` namespace `unattended`:
//!
//! - Pools: as a wait starts, the run lets go at once of its holds of pools declared
//!   `releasable` (its own and its lane job's); once it has waited `wait.hold_limit_minutes`, of
//!   all of them. What it let go is appended to `released/<run id>/<wait key>` (never to the run
//!   log), after the release returned. When the wait's recheck finds the environment fine, the
//!   holds are asked for again, in line behind the requests that waited meanwhile, and the wait
//!   clears only once they are held again (its reading says "waiting for pool <name>"
//!   meanwhile); the row then goes. A crash between the release and the row loses nothing: the
//!   pools release a dead holder's holds themselves, and a missing row means nothing to ask for
//!   again beyond what the next node asks for. A gate's wait (not an environment wait) never
//!   comes here, so a lane job keeps its holds through a gate.
//! - Notices: one notice when a wait starts and one when it is handed to a person (a toast in a
//!   window, else a desktop notification), recorded in `notified/<run id>/<wait key>` with the
//!   wait's start, so a restarted writer and every later recheck stay quiet.
//! - Long: a wait past `wait.long_hours` is marked in `long/<run id>/<wait key>` with its age.
//!   It never fails or heals for that.
//!
//! The rows of a wait that is gone are removed at the next sweep; held pools whose wait a
//! person cleared are asked for again then.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use bongos_pools::{ReleaseFilter, ReleasedHold};
use bongos_project_repo::StateWriter;
use bongos_unattended_model::usage::parse_time;
use bongos_unattended_model::waits::{
    HoldRelease, WaitSettings, hold_release, long_age, long_text,
};
use bongos_workflow_model::{EnvWait, NodeKey, RunState, WaitAction, WaitKey};
use chrono::{DateTime, Utc};
use gpui::{App, AppContext as _, Global, Task};
use serde::{Deserialize, Serialize};
use settings::Settings as _;

use crate::UnattendedRunsSettings;
use crate::lane_waits::UNATTENDED_NAMESPACE;

/// How this process tells a person something, set by a process with windows (see
/// [`set_notifier`]).
#[derive(Clone, Copy)]
struct Notifier(fn(&str, &str, &mut App));

impl Global for Notifier {}

/// Sets how [`notify`] tells a person: a process with windows shows a toast in one of them.
pub fn set_notifier(notify: fn(&str, &str, &mut App), cx: &mut App) {
    cx.set_global(Notifier(notify));
}

/// Tells a person through the notifier a process with windows set, else with a desktop
/// notification through `bongos_notify` as a lane gate event (nothing while the master switch or
/// `notifications.lane_gates` is off).
pub fn notify(title: &str, body: &str, cx: &mut App) {
    match cx.try_global::<Notifier>().copied() {
        Some(Notifier(notify)) => notify(title, body, cx),
        None => {
            desktop(title, body, cx);
        }
    }
}

/// The desktop notification of a wait notice; whether it was handed on.
pub fn desktop(title: &str, body: &str, cx: &mut App) -> bool {
    bongos_lanes::notify::lane_notice(&format!("wait:{title}:{body}"), title, body, cx)
}

/// The prefix of the rows of released holds (`released/<run id>/<wait key>`).
pub const RELEASED_PREFIX: &str = "released/";
/// The prefix of the notice rows (`notified/<run id>/<wait key>`).
pub const NOTIFIED_PREFIX: &str = "notified/";
/// The prefix of the long marks (`long/<run id>/<wait key>`).
pub const LONG_PREFIX: &str = "long/";

/// The wait key as a row key names it: the node key, or `run` for a wait of the whole run.
pub fn key_text(key: &WaitKey) -> String {
    key.as_ref()
        .map_or_else(|| "run".to_string(), ToString::to_string)
}

/// `<prefix><run id>/<wait key>`.
pub fn row_key(prefix: &str, run: &str, key: &WaitKey) -> String {
    format!("{prefix}{run}/{}", key_text(key))
}

/// The holds a waiting run let go, to ask for again when its wait clears.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleasedRow {
    #[serde(default)]
    pub holds: Vec<ReleasedHold>,
    /// Every hold was released (the hold limit passed), not only the releasable ones.
    #[serde(default)]
    pub all: bool,
}

/// The notices sent for one wait.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoticeRow {
    /// The start of the wait they were sent for; a later wait at the same key starts afresh.
    pub since: String,
    /// The notice of its start was sent.
    #[serde(default)]
    pub started: bool,
    /// The notice of its hand-over to a person was sent.
    #[serde(default)]
    pub asked: bool,
}

/// A wait past `wait.long_hours`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LongRow {
    pub since: String,
    /// "long: waiting 6 h 5 min", as of the last check.
    pub age: String,
}

/// What the keeper reads and asks of others; [`SystemKeeperSources`] in the app, fakes in tests.
pub trait KeeperSources {
    fn now(&self) -> DateTime<Utc>;
    /// The project's state writer, where the rows are.
    fn writer(&self, project: &str, cx: &App) -> Option<Arc<StateWriter>>;
    /// Releases the holds of `run` that `filter` names, its lane job's too when `with_job`.
    fn release(
        &self,
        project: &str,
        run: &str,
        filter: ReleaseFilter,
        with_job: bool,
        cx: &mut App,
    ) -> Vec<ReleasedHold>;
    /// Asks for `released` again for `run`; resolves once all are held, or why not.
    fn reacquire(
        &self,
        project: &str,
        run: &str,
        released: Vec<ReleasedHold>,
        cx: &mut App,
    ) -> Task<Result<(), String>>;
    /// Whether `run` is live (loaded and not over) in this process's engine.
    fn run_live(&self, project: &str, run: &str, cx: &App) -> bool;
    /// Tells a person: a toast in a window, else a desktop notification.
    fn notify(&self, title: &str, body: &str, cx: &mut App);
}

/// How an asking-again of a wait's released holds stands.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Reacquire {
    Asking,
    Held,
    /// It cannot be asked here now (the writer moves): asked again at the next recheck.
    Retry,
    /// The wait of `project` was let clear at `at`: until the engine removes it, a tick lets go
    /// of nothing for it (a later wait at the same key starts after `at`).
    Cleared {
        project: String,
        at: DateTime<Utc>,
    },
}

/// What an asking-again came to.
enum Asked {
    /// Held again, for a run still live.
    Held,
    /// The run ended meanwhile: whatever was granted is let go again, and nothing is held.
    Ended,
    /// Refused, for a run still live: asked again later.
    Refused(String),
}

struct Inner {
    sources: Rc<dyn KeeperSources>,
    /// The asking-again of released holds, by run and wait key.
    reacquiring: RefCell<BTreeMap<(String, String), Reacquire>>,
}

/// The keeper of the pools, notices and long marks of run waits (see the module documentation).
#[derive(Clone)]
pub struct WaitKeeper(Rc<Inner>);

struct Installed(WaitKeeper);

impl Global for Installed {}

/// The keeper of this process, once unattended runs turned on.
pub fn keeper(cx: &App) -> Option<WaitKeeper> {
    cx.try_global::<Installed>()
        .map(|installed| installed.0.clone())
}

/// Makes `keeper` this process's.
pub fn install(keeper: WaitKeeper, cx: &mut App) {
    cx.set_global(Installed(keeper));
}

fn wait_settings(cx: &App) -> WaitSettings {
    UnattendedRunsSettings::try_get(cx)
        .map_or_else(WaitSettings::default, |settings| settings.waits)
}

pub(crate) fn read_row<T: for<'de> Deserialize<'de>>(
    writer: &StateWriter,
    key: &str,
) -> Result<Option<T>> {
    writer.read(|read| {
        read.kv(UNATTENDED_NAMESPACE)
            .get(key)?
            .map(|value| {
                value
                    .try_into::<T>()
                    .with_context(|| format!("reading {key}"))
            })
            .transpose()
    })
}

pub(crate) fn put_row<T: Serialize>(
    tx: &mut bongos_project_repo::StateTx,
    key: &str,
    row: &T,
) -> Result<()> {
    let value = toml::Value::try_from(row).with_context(|| format!("serializing {key}"))?;
    tx.kv(UNATTENDED_NAMESPACE).put(key, value)
}

impl WaitKeeper {
    pub fn new(sources: Rc<dyn KeeperSources>) -> Self {
        Self(Rc::new(Inner {
            sources,
            reacquiring: RefCell::default(),
        }))
    }

    /// The keeper over the pools, the windows and the desktop of this process.
    pub fn system() -> Self {
        Self::new(Rc::new(SystemKeeperSources))
    }

    pub fn sources(&self) -> &Rc<dyn KeeperSources> {
        &self.0.sources
    }

    /// Keeps the wait of `run` at `key`: releases what its age calls for, sends the notice it
    /// has not had, and marks it long when it is. Called as the wait starts and at every tick.
    pub fn keep(&self, project: &str, run: &str, key: &WaitKey, wait: &EnvWait, cx: &mut App) {
        let Some(writer) = self.0.sources.writer(project, cx) else {
            return;
        };
        let now = self.0.sources.now();
        let since = parse_time(&wait.since).unwrap_or(now);
        let settings = wait_settings(cx);
        self.release(&writer, project, run, key, since, now, &settings, cx);
        self.notice(&writer, run, key, wait, cx);
        self.mark_long(&writer, run, key, &wait.since, since, now, &settings);
    }

    /// Keeps the prerequisite wait of `run` at `key`, since `since` (RFC 3339): its pools go by
    /// the rule of environment waits (releasable ones at once, all after
    /// `wait.hold_limit_minutes`), and it is marked long when it is. It sends no notice.
    pub fn keep_parked(&self, project: &str, run: &str, key: &WaitKey, since: &str, cx: &mut App) {
        let Some(writer) = self.0.sources.writer(project, cx) else {
            return;
        };
        let now = self.0.sources.now();
        let started = parse_time(since).unwrap_or(now);
        let settings = wait_settings(cx);
        self.release(&writer, project, run, key, started, now, &settings, cx);
        self.mark_long(&writer, run, key, since, started, now, &settings);
    }

    /// Tells a person, once, that `run`'s wait at `key` since `since` needs them, saying `text`
    /// (a prerequisite that cannot arrive). The notice row keeps it to one, across restarts too;
    /// one that cannot be recorded now is sent at a later call.
    pub fn notice_person(
        &self,
        project: &str,
        run: &str,
        key: &WaitKey,
        since: &str,
        text: &str,
        cx: &mut App,
    ) {
        let Some(writer) = self.0.sources.writer(project, cx) else {
            return;
        };
        let row_key = row_key(NOTIFIED_PREFIX, run, key);
        match notice_once(&writer, &row_key, since, true) {
            Ok(Some(title)) => {
                let body = format!("Run {}: {text}", bongos_lanes_model::short_run(run));
                self.0.sources.notify(title, &body, cx);
            }
            Ok(None) => {}
            Err(error) => log::error!("unattended: recording the notice of run {run}: {error:#}"),
        }
    }

    /// Asks again for the holds `run` released for its wait at `key`, at once: resolves `Ok`
    /// once all are held again (or there were none) and the row is gone, else with why not, and
    /// the wait's pools then go by the rule again. Nothing is let go for the wait meanwhile, nor
    /// after, until the engine removes it.
    pub fn reacquire_now(
        &self,
        project: &str,
        run: &str,
        key: &WaitKey,
        cx: &mut App,
    ) -> Task<Result<(), String>> {
        let Some(writer) = self.0.sources.writer(project, cx) else {
            return Task::ready(Ok(()));
        };
        let row_key = row_key(RELEASED_PREFIX, run, key);
        let id = (run.to_string(), key_text(key));
        let cleared = |sources: &Rc<dyn KeeperSources>| Reacquire::Cleared {
            project: project.to_string(),
            at: sources.now(),
        };
        let row: Option<ReleasedRow> = match read_row(&writer, &row_key) {
            Ok(row) => row,
            Err(error) => {
                log::error!("unattended: {error:#}");
                None
            }
        };
        let Some(row) = row.filter(|row| !row.holds.is_empty()) else {
            self.0
                .reacquiring
                .borrow_mut()
                .insert(id, cleared(&self.0.sources));
            return Task::ready(Ok(()));
        };
        self.0
            .reacquiring
            .borrow_mut()
            .insert(id.clone(), Reacquire::Asking);
        let asking = self.ask_again(project, run, row.holds, cx);
        let this = self.clone();
        let project = project.to_string();
        cx.spawn(async move |_| {
            let asked = asking.await;
            let mut reacquiring = this.0.reacquiring.borrow_mut();
            match asked {
                Asked::Held => {
                    delete_row(&writer, &row_key);
                    reacquiring.insert(
                        id,
                        Reacquire::Cleared {
                            project,
                            at: this.0.sources.now(),
                        },
                    );
                    Ok(())
                }
                Asked::Ended => {
                    delete_row(&writer, &row_key);
                    reacquiring.remove(&id);
                    Err("the run ended".to_string())
                }
                Asked::Refused(why) => {
                    reacquiring.remove(&id);
                    Err(why)
                }
            }
        })
    }

    /// Keeps every environment wait of `run` in `state` (see [`Self::keep`]) and returns their
    /// ids (run, wait key text). A gate open in `state` is not an environment wait: nothing is
    /// let go for it, so the run and its lane job keep their holds through a gate.
    pub fn keep_run_state(
        &self,
        project: &str,
        run: &str,
        state: &RunState,
        cx: &mut App,
    ) -> Vec<(String, String)> {
        let mut ids: Vec<(String, String)> = state
            .env_waits
            .iter()
            .map(|(key, wait)| {
                self.keep(project, run, key, wait, cx);
                (run.to_string(), key_text(key))
            })
            .collect();
        for (key, wait) in &state.prereq_waits {
            let key = Some(key.clone());
            self.keep_parked(project, run, &key, &wait.since, cx);
            ids.push((run.to_string(), key_text(&key)));
        }
        if let Some((key, since, text)) = judge_halt_notice(state) {
            self.notice_person(project, run, &key, &since, &text, cx);
            ids.push((run.to_string(), key_text(&key)));
        }
        // The notice row of the run's other attention (a question, a stop) is the waiting list's.
        ids.push((run.to_string(), "attention".to_string()));
        ids
    }

    #[allow(clippy::too_many_arguments)]
    fn release(
        &self,
        writer: &StateWriter,
        project: &str,
        run: &str,
        key: &WaitKey,
        since: DateTime<Utc>,
        now: DateTime<Utc>,
        settings: &WaitSettings,
        cx: &mut App,
    ) {
        let id = (run.to_string(), key_text(key));
        // Holds asked for again are not let go once more while the wait clears; a recheck that
        // finds the environment failing again ends that ([`Self::not_clear`]). A wait let clear
        // lets go of nothing until the engine removes it; a later wait at the same key does.
        {
            let mut reacquiring = self.0.reacquiring.borrow_mut();
            match reacquiring.get(&id) {
                Some(Reacquire::Cleared { at, .. }) if since > *at => {
                    reacquiring.remove(&id);
                }
                Some(_) => return,
                None => {}
            }
        }
        let filter = match hold_release(since, now, settings) {
            HoldRelease::Releasable => ReleaseFilter::Releasable,
            HoldRelease::All => ReleaseFilter::All,
        };
        // Only environment waits come here (see [`Self::keep_run_state`]): they let the lane
        // job's holds go too.
        let released = self.0.sources.release(project, run, filter, true, cx);
        let row_key = row_key(RELEASED_PREFIX, run, key);
        let all = filter == ReleaseFilter::All;
        if released.is_empty() {
            if all {
                // Marked so the row says every hold is let go, when there is a row.
                let marked = writer.transact(|tx| {
                    let Some(value) = tx.kv(UNATTENDED_NAMESPACE).get(&row_key)? else {
                        return Ok(());
                    };
                    let mut row: ReleasedRow = value.try_into()?;
                    if !row.all {
                        row.all = true;
                        put_row(tx, &row_key, &row)?;
                    }
                    Ok(())
                });
                if let Err(error) = marked {
                    log::error!("unattended: marking {row_key}: {error:#}");
                }
            }
            return;
        }
        let written = writer.transact(|tx| {
            let mut row: ReleasedRow = tx
                .kv(UNATTENDED_NAMESPACE)
                .get(&row_key)?
                .map(|value| value.try_into())
                .transpose()?
                .unwrap_or_default();
            row.holds.extend(released.iter().cloned());
            row.all |= all;
            put_row(tx, &row_key, &row)
        });
        if let Err(error) = written {
            // The holds are gone already: the run's next node asks for what it needs.
            log::error!("unattended: recording the pools run {run} released: {error:#}");
        }
    }

    fn notice(&self, writer: &StateWriter, run: &str, key: &WaitKey, wait: &EnvWait, cx: &mut App) {
        let row_key = row_key(NOTIFIED_PREFIX, run, key);
        let asked = wait.action == WaitAction::Ask;
        let sent = notice_once(writer, &row_key, &wait.since, asked);
        match sent {
            Ok(Some(title)) => {
                let body = format!(
                    "Run {}: {}",
                    bongos_lanes_model::short_run(run),
                    wait.text(key.as_ref())
                );
                self.0.sources.notify(title, &body, cx);
            }
            Ok(None) => {}
            Err(error) => log::error!("unattended: recording the notice of run {run}: {error:#}"),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn mark_long(
        &self,
        writer: &StateWriter,
        run: &str,
        key: &WaitKey,
        since_text: &str,
        since: DateTime<Utc>,
        now: DateTime<Utc>,
        settings: &WaitSettings,
    ) {
        let Some(age) = long_age(since, now, settings) else {
            return;
        };
        let row = LongRow {
            since: since_text.to_string(),
            age: long_text(age),
        };
        let row_key = row_key(LONG_PREFIX, run, key);
        if let Err(error) = writer.transact(|tx| put_row(tx, &row_key, &row)) {
            log::error!("unattended: marking the wait of run {run} long: {error:#}");
        }
    }

    /// Whether the wait of `run` at `key`, whose environment is fine again, may clear now: `None`
    /// once every hold it released is held again (or it released none), else what it waits for
    /// meanwhile ("waiting for pool <name>"); the asking-again starts at the first call.
    pub fn before_clear(
        &self,
        project: &str,
        run: &str,
        key: &WaitKey,
        cx: &mut App,
    ) -> Option<String> {
        let writer = self.0.sources.writer(project, cx)?;
        let row_key = row_key(RELEASED_PREFIX, run, key);
        let id = (run.to_string(), key_text(key));
        let row: Option<ReleasedRow> = match read_row(&writer, &row_key) {
            Ok(row) => row,
            Err(error) => {
                log::error!("unattended: {error:#}");
                None
            }
        };
        // Let clear: the entry stays, so a tick before the engine removes the wait does not let
        // go of the holds just held again (see [`Self::release`]).
        let cleared = Reacquire::Cleared {
            project: project.to_string(),
            at: self.0.sources.now(),
        };
        let Some(row) = row.filter(|row| !row.holds.is_empty()) else {
            self.0.reacquiring.borrow_mut().insert(id, cleared);
            return None;
        };
        let waiting = format!("waiting for pool {}", row.holds[0].need.pool);
        let state = self.0.reacquiring.borrow().get(&id).cloned();
        match state {
            Some(Reacquire::Asking) => Some(waiting),
            Some(Reacquire::Held | Reacquire::Cleared { .. }) => {
                self.0.reacquiring.borrow_mut().insert(id, cleared);
                delete_row(&writer, &row_key);
                None
            }
            Some(Reacquire::Retry) | None => {
                self.start_reacquire(writer, project, run, row_key, id, row.holds, cx);
                Some(waiting)
            }
        }
    }

    /// The recheck of the wait of `run` at `key` found the environment failing again: holds held
    /// again (or an asking-again refused) no longer keep the wait's pools from being let go. An
    /// asking-again still in flight stays; the recheck after its answer ends it.
    pub fn not_clear(&self, run: &str, key: &WaitKey) {
        let id = (run.to_string(), key_text(key));
        let mut reacquiring = self.0.reacquiring.borrow_mut();
        if reacquiring
            .get(&id)
            .is_some_and(|state| *state != Reacquire::Asking)
        {
            reacquiring.remove(&id);
        }
    }

    /// Asks for `holds` again for `run`. Once answered, a run that ended meanwhile lets go again
    /// of whatever was granted, since nothing else would: its end released its holds before.
    fn ask_again(
        &self,
        project: &str,
        run: &str,
        holds: Vec<ReleasedHold>,
        cx: &mut App,
    ) -> Task<Asked> {
        let asking = self.0.sources.reacquire(project, run, holds, cx);
        let sources = self.0.sources.clone();
        let project = project.to_string();
        let run = run.to_string();
        cx.spawn(async move |cx| {
            let found = asking.await;
            cx.update(|cx| {
                if !sources.run_live(&project, &run, cx) {
                    let dropped = sources.release(&project, &run, ReleaseFilter::All, true, cx);
                    if !dropped.is_empty() {
                        log::info!(
                            "unattended: run {run} ended while its pools were asked for again; \
                             let go of {} hold(s)",
                            dropped.len()
                        );
                    }
                    return Asked::Ended;
                }
                match found {
                    Ok(()) => Asked::Held,
                    Err(why) => Asked::Refused(why),
                }
            })
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn start_reacquire(
        &self,
        writer: Arc<StateWriter>,
        project: &str,
        run: &str,
        row_key: String,
        id: (String, String),
        holds: Vec<ReleasedHold>,
        cx: &mut App,
    ) {
        self.0
            .reacquiring
            .borrow_mut()
            .insert(id.clone(), Reacquire::Asking);
        let asking = self.ask_again(project, run, holds, cx);
        let this = self.clone();
        cx.spawn(async move |_| {
            let state = match asking.await {
                Asked::Held => {
                    // Held again: the row goes now, so a crash before the clear asks nothing twice.
                    delete_row(&writer, &row_key);
                    Some(Reacquire::Held)
                }
                Asked::Ended => {
                    delete_row(&writer, &row_key);
                    None
                }
                Asked::Refused(why) => {
                    log::warn!("unattended: asking again for {row_key}: {why}");
                    Some(Reacquire::Retry)
                }
            };
            let mut reacquiring = this.0.reacquiring.borrow_mut();
            // A sweep that found the wait gone meanwhile forgot it: nothing to keep then.
            match (reacquiring.get_mut(&id), state) {
                (Some(entry), Some(state)) => *entry = state,
                (Some(_), None) => {
                    reacquiring.remove(&id);
                }
                (None, _) => {}
            }
        })
        .detach();
    }

    /// Removes the rows of `project`'s run waits not in `live` (by run and wait key text). Holds
    /// a run still live released for a wait a person cleared are asked for again first; those of
    /// a run that ended are not (its end let go of everything it held). Called only once the
    /// engine has loaded its runs, so the waits of runs not loaded yet are not taken for gone.
    pub fn sweep(&self, project: &str, live: &BTreeSet<(String, String)>, cx: &mut App) {
        let Some(writer) = self.0.sources.writer(project, cx) else {
            return;
        };
        let rows = writer.read(|read| {
            let kv = read.kv(UNATTENDED_NAMESPACE);
            let mut rows = Vec::new();
            for prefix in [RELEASED_PREFIX, NOTIFIED_PREFIX, LONG_PREFIX] {
                for (key, value) in kv.scan(prefix)? {
                    rows.push((prefix, key, value));
                }
            }
            Ok(rows)
        });
        let rows = match rows {
            Ok(rows) => rows,
            Err(error) => {
                log::error!("unattended: reading the wait rows of {project}: {error:#}");
                return;
            }
        };
        for (prefix, key, value) in rows {
            let Some((run, wait_key)) = key
                .strip_prefix(prefix)
                .and_then(|rest| rest.split_once('/'))
            else {
                continue;
            };
            // Trigger and dispatcher rows are kept by the trigger waits.
            if crate::trigger_waits::NOTICE_RUNS.contains(&run) {
                continue;
            }
            let id = (run.to_string(), wait_key.to_string());
            if live.contains(&id) {
                continue;
            }
            if prefix == RELEASED_PREFIX
                && let Ok(row) = value.try_into::<ReleasedRow>()
                && !row.holds.is_empty()
                && !self.0.reacquiring.borrow().contains_key(&id)
                && self.0.sources.run_live(project, run, cx)
            {
                let asking = self.ask_again(project, run, row.holds, cx);
                cx.spawn(async move |_| {
                    if let Asked::Refused(why) = asking.await {
                        log::warn!(
                            "unattended: asking again for the pools of a cleared wait: {why}"
                        );
                    }
                })
                .detach();
            }
            self.0.reacquiring.borrow_mut().remove(&id);
            delete_row(&writer, &key);
        }
        // The waits let clear that the engine removed since.
        self.0.reacquiring.borrow_mut().retain(|id, state| {
            !matches!(state, Reacquire::Cleared { project: of, .. } if of == project && !live.contains(id))
        });
    }
}

/// The notice a run its judge halted is owed, while it stays halted: its row's key (the key of
/// the checks before the advance, where the judge ran), what tells this halt from a later one of
/// the same run (the tries it had finished when halted; a new halt comes only after more work),
/// and its text, the run's attention.
pub fn judge_halt_notice(state: &RunState) -> Option<(WaitKey, String, String)> {
    let judgment = state.judge_halt()?;
    Some((
        Some(NodeKey::verify_pre()),
        format!("judged after {} tries", state.finished.len()),
        judgment.halt_text(),
    ))
}

/// Records in the notice row `row_key` the notice a wait since `since` is due, asked of a person
/// (`asked`) or not: the title of the notice to send, or `None` when it was sent before. One
/// notice when the wait starts and one when it is handed to a person; a wait that starts asked
/// has one notice.
pub(crate) fn notice_once(
    writer: &StateWriter,
    row_key: &str,
    since: &str,
    asked: bool,
) -> Result<Option<&'static str>> {
    writer.transact(|tx| {
        let row: Option<NoticeRow> = tx
            .kv(UNATTENDED_NAMESPACE)
            .get(row_key)?
            .map(|value| value.try_into())
            .transpose()?;
        let mut row = row
            .filter(|row| row.since == since)
            .unwrap_or_else(|| NoticeRow {
                since: since.to_string(),
                ..NoticeRow::default()
            });
        let send = if !row.started {
            row.started = true;
            row.asked = asked;
            Some(if asked {
                "Needs you"
            } else {
                "Waiting on environment"
            })
        } else if asked && !row.asked {
            row.asked = true;
            Some("Needs you")
        } else {
            None
        };
        if send.is_some() {
            put_row(tx, row_key, &row)?;
        }
        Ok(send)
    })
}

pub(crate) fn delete_row(writer: &StateWriter, key: &str) {
    if let Err(error) = writer.transact(|tx| tx.kv(UNATTENDED_NAMESPACE).delete(key)) {
        log::error!("unattended: removing {key}: {error:#}");
    }
}

/// The pools, windows and desktop of this process.
pub struct SystemKeeperSources;

impl KeeperSources for SystemKeeperSources {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }

    fn writer(&self, project: &str, cx: &App) -> Option<Arc<StateWriter>> {
        crate::env::repo_writer(project, cx)
    }

    fn release(
        &self,
        project: &str,
        run: &str,
        filter: ReleaseFilter,
        with_job: bool,
        cx: &mut App,
    ) -> Vec<ReleasedHold> {
        bongos_pools::release_run(project, run, filter, with_job, cx)
    }

    fn reacquire(
        &self,
        project: &str,
        run: &str,
        released: Vec<ReleasedHold>,
        cx: &mut App,
    ) -> Task<Result<(), String>> {
        let asking = bongos_pools::reacquire_run(project, run, released, cx);
        cx.background_spawn(async move { asking.await.map_err(|refused| refused.to_string()) })
    }

    fn run_live(&self, _project: &str, run: &str, cx: &App) -> bool {
        cx.try_global::<bongos_workflow::WorkflowEngine>()
            .and_then(|engine| engine.read(|view| view.state(run)))
            .is_some_and(|state| !state.is_over())
    }

    fn notify(&self, title: &str, body: &str, cx: &mut App) {
        notify(title, body, cx);
    }
}

/// Tells a person through this process's keeper (so a test sees what was told), else through
/// [`notify`].
pub(crate) fn tell(title: &str, body: &str, cx: &mut App) {
    match keeper(cx) {
        Some(keeper) => keeper.0.sources.notify(title, body, cx),
        None => notify(title, body, cx),
    }
}

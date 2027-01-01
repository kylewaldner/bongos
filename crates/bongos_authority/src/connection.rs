//! Whether this engine can reach a project's remote authority, and what that allows.
//!
//! A [`ConnectionControl`] follows the refreshes of a project's [`Cache`] and says which of
//! three states the connection is in ([`Connection`]):
//!
//! - `Reachable`: the last refresh succeeded; remote writes go through.
//! - `Unreachable`: no refresh succeeded yet, or the last fetch failed. The cache is shown with
//!   its age, new work is held back in every [`ActivitySource`], and remote writes fail at once
//!   with [`StateError::RemoteUnreachable`]. A controller starts here: until a fetch succeeds,
//!   nothing says the remote is reachable.
//! - `Stopped`: the project's definitions name a higher handoff number than this engine's, so
//!   the authority was handed over and this machine now follows it. Work stays held and writes
//!   fail with [`StateError::HandedOver`]. The stop is kept in the `authority` namespace (key
//!   [`STOPPED_KEY`]), so it survives a restart, and is cleared only once the definitions name
//!   this engine's handoff number again; reachability changes never end it. A forged flip
//!   ([`crate::flip`]) stops the connection too, with the commit named in the reason
//!   ([`forged_flip_reason`]) and writes failing with [`StateError::Stopped`]; that stop is not
//!   stored, since each good fetch derives it again from the remote main.
//!
//! New work is held exactly while the state is not `Reachable` or a restore runs
//! ([`ConnectionControl::hold_for_restore`]): the sources are told to hold when the first of
//! those begins and to release when the last ends, once each. Both are decided and called under
//! one lock, so racing callers never hold or release twice, and a restore and the connection
//! never end each other's hold. The hold lives in memory only; a new controller derives it
//! again, and a controller dropped while holding gives up its hold.
//!
//! Several controllers of one project can be alive at once (a replaced one lingers until its
//! last clone is dropped), and the sources keep no count of their own, so the holds are counted
//! here, per project and source, across all controllers: a source is told to hold when the
//! first controller holds and to release when the last one stops holding. A controller that
//! goes away therefore never ends the hold of another.
//!
//! Remote writes go through [`ConnectionControl::write`], which also keeps the write budget: at
//! most `max_writes_per_minute` writes of this engine start in any sliding minute. A write over
//! the budget waits (through the injected [`BudgetWaiter`]) until the oldest write of the minute
//! ages out, and is then written exactly once; when the connection leaves `Reachable` meanwhile,
//! the wait ends and the write fails at once without taking a slot.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use anyhow::{Context as _, Result};
use bongos_project_repo::{
    ActivitySource, DEFAULT_MAX_WRITES_PER_MINUTE, ProjectHooks, StateError, StateWriter,
};
use bongos_project_repo_model::authority::UnixSeconds;
use futures::channel::oneshot;
use gpui::{BackgroundExecutor, Task};
use serde::{Deserialize, Serialize};

use crate::cache::{Cache, CacheRefresh, ExecutorTimer, unix_seconds};
use bongos_core::time::{Clock, SystemClock};

/// The key, in the `authority` namespace, of the retained `Stopped` marker.
pub const STOPPED_KEY: &str = "connection/stopped";

/// The holds of new work of every controller alive, per project and source (by address): how
/// many controllers hold that source for that project now.
static HOLDS: parking_lot::Mutex<Option<HashMap<(String, usize), u32>>> =
    parking_lot::Mutex::new(None);

/// The length of the write budget's sliding window, in seconds.
const BUDGET_WINDOW_SECONDS: u64 = 60;

/// The status shown while a write waits for the budget.
const BUDGET_WAITING: &str = "write budget reached, waiting";

/// The state of the connection to the remote authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Connection {
    Reachable,
    Unreachable {
        /// When the remote stopped answering (or the controller started without a good fetch).
        since: UnixSeconds,
        /// When the last fetch succeeded, `None` when none did since this controller started.
        last_good: Option<UnixSeconds>,
    },
    Stopped {
        /// Why, in words.
        reason: String,
    },
}

/// Waits for the write budget to free a slot. Injected so tests wait on events, never on time.
pub trait BudgetWaiter: Send + Sync + 'static {
    /// Resolves once `duration` has passed.
    fn wait(&self, duration: Duration) -> Task<()>;
}

impl BudgetWaiter for ExecutorTimer {
    fn wait(&self, duration: Duration) -> Task<()> {
        self.0.timer(duration)
    }
}

/// What a [`ConnectionControl`] works on.
#[derive(Clone)]
pub struct ConnectionConfig {
    /// The project, as the activity sources are told.
    pub project_id: String,
    /// This engine's handoff number, the one its remote store was opened for.
    pub handoff: u64,
    /// The store that keeps the `Stopped` marker.
    pub writer: Arc<StateWriter>,
    /// The sources whose new work is held while the remote cannot be used.
    pub sources: Vec<Arc<dyn ActivitySource>>,
    /// The project hooks whose activity sources are held too, read when a hold starts.
    pub hooks: Arc<ProjectHooks>,
    pub clock: Arc<dyn Clock>,
    pub waiter: Arc<dyn BudgetWaiter>,
    /// How many remote writes may start in any sliding minute; 0 counts as 1.
    pub max_writes_per_minute: u32,
}

impl ConnectionConfig {
    /// A controller for `project_id` at `handoff`, with the activity sources of `hooks`,
    /// the wall clock, the executor's timer and the default write budget.
    pub fn new(
        project_id: impl Into<String>,
        handoff: u64,
        writer: Arc<StateWriter>,
        hooks: Arc<ProjectHooks>,
        executor: BackgroundExecutor,
    ) -> Self {
        ConnectionConfig {
            project_id: project_id.into(),
            handoff,
            writer,
            sources: Vec::new(),
            hooks,
            clock: Arc::new(SystemClock),
            waiter: Arc::new(ExecutorTimer(executor)),
            max_writes_per_minute: DEFAULT_MAX_WRITES_PER_MINUTE,
        }
    }
}

/// The retained `Stopped` marker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct StoppedMarker {
    /// The engine's handoff number when it stopped.
    ours: u64,
    /// The higher handoff number the definitions named.
    theirs: u64,
}

/// Follows the connection to a project's remote authority. Cloning shares the controller.
#[derive(Clone)]
pub struct ConnectionControl {
    inner: Arc<Inner>,
}

struct Inner {
    config: ConnectionConfig,
    state: parking_lot::Mutex<State>,
    /// Held across a refresh and the transition it causes, so two refreshes apply in order.
    refreshing: futures::lock::Mutex<()>,
    /// Held by the one write that is reserving a slot of the budget (waiting for it if need
    /// be), so writes over the budget take their slots one at a time.
    reserving: futures::lock::Mutex<()>,
    /// The same for progress writes, which queue among themselves here and not behind priority
    /// writes, so a waiting progress write never holds up a priority one.
    progress_reserving: futures::lock::Mutex<()>,
    /// How many remote writes may start in any sliding minute now; at least 1.
    budget: AtomicU32,
    /// The sources the current hold went to, so the release reaches the same ones.
    held_sources: parking_lot::Mutex<Vec<Arc<dyn ActivitySource>>>,
}

struct State {
    /// The higher handoff number the authority was handed over to, while stopped.
    stopped: Option<u64>,
    /// When the remote stopped answering; `None` while it answers.
    unreachable_since: Option<UnixSeconds>,
    last_good: Option<UnixSeconds>,
    /// Whether the activity sources were told to hold new work.
    held: bool,
    /// The start times of this engine's remote writes in the current window, oldest first.
    writes: VecDeque<UnixSeconds>,
    /// How many writes wait for the budget (or for a priority write that does).
    budget_waiting: u32,
    /// How many priority writes are between asking for a slot and taking it. Progress writes take
    /// no slot meanwhile.
    priority_waiting: u32,
    /// Wakes the writes waiting for the budget when the connection leaves `Reachable`.
    left_reachable: Vec<oneshot::Sender<()>>,
    /// The main commit that changed `[authority]` without a handoff ref, while one stops the
    /// connection (see [`crate::flip`]). Kept in memory only.
    forged: Option<String>,
    /// Whether the remote main still waits for its first adoption that decided whether a forged
    /// flip stops writes (see [`crate::flip`]). Set only when an adoption hook is registered
    /// ([`ConnectionControl::await_flip_check`]); while set, writes fail as unreachable and new
    /// work is held, so nothing is written between the first good fetch and that adoption.
    flip_unchecked: bool,
    /// Whether storing the last change of `stopped` failed, so the next observation of the
    /// definitions stores it again.
    marker_unsaved: bool,
    /// How many restores hold new work now.
    restoring: u32,
}

impl State {
    fn connection(&self) -> Connection {
        if let Some(theirs) = self.stopped {
            Connection::Stopped {
                reason: handed_over_reason(theirs),
            }
        } else if let Some(commit) = &self.forged {
            Connection::Stopped {
                reason: forged_flip_reason(commit),
            }
        } else if let Some(since) = self.unreachable_since {
            Connection::Unreachable {
                since,
                last_good: self.last_good,
            }
        } else {
            Connection::Reachable
        }
    }
}

fn handed_over_reason(theirs: u64) -> String {
    format!("this project was handed over (handoff {theirs}); this machine now follows it")
}

/// Why the connection is stopped while main commit `commit` changed the project's authority
/// without a handoff: "main commit abc1234 changed the project's authority without a handoff;
/// writes stopped".
pub fn forged_flip_reason(commit: &str) -> String {
    let short = commit.get(..7).unwrap_or(commit);
    format!("main commit {short} changed the project's authority without a handoff; writes stopped")
}

fn unreachable() -> StateError {
    StateError::RemoteUnreachable("remote unreachable".to_string())
}

/// The age between `at` and `now`, worded as [`bongos_project_repo_model::authority::Provenance`]
/// labels word it ("4 s", "4 min", "2 h", "3 d").
fn age(at: UnixSeconds, now: UnixSeconds) -> String {
    let seconds = now.saturating_sub(at);
    match seconds {
        0..=59 => format!("{seconds} s"),
        60..=3599 => format!("{} min", seconds / 60),
        3600..=86399 => format!("{} h", seconds / 3600),
        _ => format!("{} d", seconds / 86400),
    }
}

impl ConnectionControl {
    #[cfg(test)]
    pub(crate) fn config(&self) -> &ConnectionConfig {
        &self.inner.config
    }

    /// Starts the controller: `Stopped` when a marker of this engine's handoff number is
    /// stored, otherwise `Unreachable` until a refresh succeeds. Either way new work is held in
    /// every source from here. A marker of another handoff number is a leftover and is deleted.
    pub fn open(config: ConnectionConfig) -> Result<ConnectionControl> {
        let handoff = config.handoff;
        let stopped = config.writer.transact(|tx| {
            let Some(value) = tx.authority_kv().get(STOPPED_KEY)? else {
                return Ok(None);
            };
            match value.try_into::<StoppedMarker>() {
                Ok(marker) if marker.ours == handoff => Ok(Some(marker.theirs)),
                Ok(marker) => {
                    log::info!(
                        "discarding the stopped marker of handoff {} (this is {handoff})",
                        marker.ours
                    );
                    tx.authority_kv().delete(STOPPED_KEY)?;
                    Ok(None)
                }
                Err(error) => {
                    log::warn!("discarding an unreadable stopped marker: {error}");
                    tx.authority_kv().delete(STOPPED_KEY)?;
                    Ok(None)
                }
            }
        })?;
        let now = unix_seconds(config.clock.as_ref());
        let budget = AtomicU32::new(config.max_writes_per_minute.max(1));
        let control = ConnectionControl {
            inner: Arc::new(Inner {
                budget,
                config,
                state: parking_lot::Mutex::new(State {
                    stopped,
                    unreachable_since: Some(now),
                    last_good: None,
                    held: false,
                    writes: VecDeque::new(),
                    budget_waiting: 0,
                    priority_waiting: 0,
                    left_reachable: Vec::new(),
                    forged: None,
                    flip_unchecked: false,
                    marker_unsaved: false,
                    restoring: 0,
                }),
                refreshing: futures::lock::Mutex::new(()),
                reserving: futures::lock::Mutex::new(()),
                held_sources: parking_lot::Mutex::new(Vec::new()),
                progress_reserving: futures::lock::Mutex::new(()),
            }),
        };
        control.inner.settle(&mut control.inner.state.lock());
        Ok(control)
    }

    /// The state of the connection now.
    pub fn state(&self) -> Connection {
        self.inner.state.lock().connection()
    }

    /// The status line to show at `now`, `None` while the remote is reachable and no write
    /// waits for the budget.
    pub fn status_text(&self, now: UnixSeconds) -> Option<String> {
        let state = self.inner.state.lock();
        match state.connection() {
            Connection::Stopped { reason } => Some(reason),
            Connection::Unreachable {
                last_good: Some(at),
                ..
            } => Some(format!(
                "remote unreachable, showing cache from {} ago",
                age(at, now)
            )),
            Connection::Unreachable {
                last_good: None, ..
            } => Some("remote unreachable, no fetch succeeded yet".to_string()),
            Connection::Reachable if state.budget_waiting > 0 => Some(BUDGET_WAITING.to_string()),
            Connection::Reachable => None,
        }
    }

    /// Refreshes `cache` and moves the connection with the result.
    ///
    /// A failed fetch (the error is a [`StateError`]) makes the connection `Unreachable`,
    /// keeping the time it first became so. A failed import reached the remote, so it changes
    /// nothing here; its error is returned all the same. After a good refresh,
    /// `definitions_handoff` is asked for the handoff number of the just fetched definitions
    /// (`None` when it cannot tell), which stops or un-stops the controller (see
    /// [`Self::observe_handoff`]); then the connection is `Reachable` unless stopped.
    pub async fn refresh(
        &self,
        cache: &Cache,
        definitions_handoff: impl FnOnce() -> Option<u64>,
    ) -> Result<CacheRefresh> {
        self.refresh_with(cache, false, definitions_handoff).await
    }

    /// [`Self::refresh`] through [`Cache::refresh_whole`]: every record of the remote imported.
    pub async fn refresh_whole(
        &self,
        cache: &Cache,
        definitions_handoff: impl FnOnce() -> Option<u64>,
    ) -> Result<CacheRefresh> {
        self.refresh_with(cache, true, definitions_handoff).await
    }

    /// Holds new work in every source until the answer is dropped, on top of (never instead
    /// of) the connection's own hold: the sources are released only once neither holds.
    pub fn hold_for_restore(&self) -> RestoreHold {
        let mut state = self.inner.state.lock();
        state.restoring += 1;
        self.inner.settle(&mut state);
        RestoreHold {
            inner: self.inner.clone(),
        }
    }

    /// Whether this controller holds new work in the activity sources now.
    pub fn holding_new_work(&self) -> bool {
        self.inner.state.lock().held
    }

    /// Changes the write budget; 0 counts as 1. A write waiting for a slot now keeps its wait,
    /// and the next reservation counts with the new budget.
    pub fn set_max_writes_per_minute(&self, max_writes_per_minute: u32) {
        self.inner
            .budget
            .store(max_writes_per_minute.max(1), Ordering::SeqCst);
    }

    /// The write budget now: how many remote writes may start in any sliding minute.
    pub fn max_writes_per_minute(&self) -> u32 {
        self.inner.budget.load(Ordering::SeqCst)
    }

    async fn refresh_with(
        &self,
        cache: &Cache,
        whole: bool,
        definitions_handoff: impl FnOnce() -> Option<u64>,
    ) -> Result<CacheRefresh> {
        let _refreshing = self.inner.refreshing.lock().await;
        let refreshed = if whole {
            cache.refresh_whole().await
        } else {
            cache.refresh().await
        };
        let now = unix_seconds(self.inner.config.clock.as_ref());
        match refreshed {
            Ok(refreshed) => {
                let definitions = definitions_handoff();
                let mut state = self.inner.state.lock();
                state.unreachable_since = None;
                state.last_good = Some(now);
                if let Some(definitions) = definitions {
                    self.inner.observe(&mut state, definitions);
                }
                self.inner.settle(&mut state);
                Ok(refreshed)
            }
            Err(error) => {
                if error.downcast_ref::<StateError>().is_some() {
                    self.inner.mark_unreachable(now);
                }
                Err(error)
            }
        }
    }

    /// Compares the handoff number the project's definitions name with this engine's: a
    /// higher one stops the controller (and stores the marker), an equal one clears a stop.
    /// [`Self::refresh`] calls it after each good refresh; call it on open with the definitions
    /// as read.
    pub fn observe_handoff(&self, definitions: u64) {
        let mut state = self.inner.state.lock();
        self.inner.observe(&mut state, definitions);
        self.inner.settle(&mut state);
    }

    /// Stops the connection for the forged flip `commit` (replacing the one before, if any), or
    /// ends that stop with `None`. Called by [`crate::flip::FlipDetector`] after each adoption
    /// that decided; a handover stop is not touched.
    pub fn set_forged_flip(&self, commit: Option<String>) {
        let mut state = self.inner.state.lock();
        if state.forged == commit {
            return;
        }
        state.forged = commit;
        self.inner.settle(&mut state);
    }

    /// The commit of the forged flip that stops the connection now, if one does.
    pub fn forged_flip(&self) -> Option<String> {
        self.inner.state.lock().forged.clone()
    }

    /// Refuses writes (as unreachable) and holds new work until [`Self::flip_checked`]: called
    /// once, when the hook that adopts the remote main and checks it for a forged flip is
    /// registered, so a good fetch alone does not open writes before that adoption decided.
    pub fn await_flip_check(&self) {
        let mut state = self.inner.state.lock();
        state.flip_unchecked = true;
        self.inner.settle(&mut state);
    }

    /// Ends the wait of [`Self::await_flip_check`]: an adoption of the remote main decided.
    pub fn flip_checked(&self) {
        let mut state = self.inner.state.lock();
        if !state.flip_unchecked {
            return;
        }
        state.flip_unchecked = false;
        self.inner.settle(&mut state);
    }

    /// Whether the first check for a forged flip has not decided yet.
    pub fn flip_check_pending(&self) -> bool {
        self.inner.state.lock().flip_unchecked
    }

    /// Runs the remote write `op`, unless the remote cannot be used now.
    ///
    /// While `Unreachable` it answers [`StateError::RemoteUnreachable`] and while `Stopped`
    /// [`StateError::HandedOver`] (for a forged flip [`StateError::Stopped`]) at once, without
    /// calling `op` or taking a budget slot.
    /// Otherwise it takes a slot of the write budget, waiting for one when the minute's budget
    /// is spent. A wait ends early when the connection leaves `Reachable`, and the write then
    /// fails at once with the error above, as do the writes queued behind it. The check and the
    /// slot are taken together under one lock and `op` starts right after, outside it, so a
    /// transition that lands between the reservation and the start of `op` does not stop `op`;
    /// the remote's own answer decides that write. An `op` that fails with `RemoteUnreachable`
    /// makes the connection `Unreachable`.
    pub async fn write<T, F, Fut>(&self, op: F) -> Result<T, StateError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T, StateError>>,
    {
        self.reserve().await?;
        self.run(op).await
    }

    /// Runs the remote write `op` like [`Self::write`], but as a progress write: bookkeeping
    /// that may wait, such as a ledger row, and must not hold up the writes that move work.
    /// It shares the one minute's budget with `write`, yet takes a slot only while no priority
    /// write waits for one and one slot of the budget stays free after it, so a priority write
    /// finds a slot at once however many progress writes are queued. With a budget of 1 no
    /// headroom is possible, so a progress write may take the only slot when it is free and no
    /// priority write waits. Fails at once while the connection is not `Reachable`, as `write` does.
    pub async fn write_progress<T, F, Fut>(&self, op: F) -> Result<T, StateError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T, StateError>>,
    {
        self.reserve_progress().await?;
        self.run(op).await
    }

    async fn run<T, F, Fut>(&self, op: F) -> Result<T, StateError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T, StateError>>,
    {
        let result = op().await;
        if let Err(StateError::RemoteUnreachable(_)) = &result {
            self.inner
                .mark_unreachable(unix_seconds(self.inner.config.clock.as_ref()));
        }
        result
    }

    /// Whether a write asked now would wait for the budget: the minute's budget is spent, or a
    /// write is already waiting for a slot. Takes no slot.
    pub fn budget_spent(&self) -> bool {
        let inner = &self.inner;
        if inner.reserving.try_lock().is_none() {
            return true;
        }
        let budget = inner.budget.load(Ordering::SeqCst).max(1) as usize;
        let now = unix_seconds(inner.config.clock.as_ref());
        let state = inner.state.lock();
        state
            .writes
            .iter()
            .filter(|start| **start + BUDGET_WINDOW_SECONDS > now)
            .count()
            >= budget
    }

    /// Takes a slot of the write budget for a write starting now, waiting for one if need be.
    ///
    /// Fails at once while the connection is not `Reachable`, both before queueing behind
    /// another reserving write and after each wait; a wait races the signal that the
    /// connection left `Reachable`, so it ends as soon as that happens.
    async fn reserve(&self) -> Result<(), StateError> {
        let inner = &self.inner;
        inner.usable(&inner.state.lock())?;
        let _priority = PriorityWaiting::new(inner);
        let _reserving = inner.reserving.lock().await;
        loop {
            let budget = inner.budget.load(Ordering::SeqCst).max(1) as usize;
            let (wait, left) = {
                let mut state = inner.state.lock();
                inner.usable(&state)?;
                let now = unix_seconds(inner.config.clock.as_ref());
                while state
                    .writes
                    .front()
                    .is_some_and(|start| start + BUDGET_WINDOW_SECONDS <= now)
                {
                    state.writes.pop_front();
                }
                match state.writes.front().copied() {
                    Some(oldest) if state.writes.len() >= budget => {
                        state.budget_waiting += 1;
                        // Registered under the state lock, after the check, so a transition
                        // away from `Reachable` cannot slip between the two unseen.
                        let (sender, receiver) = oneshot::channel();
                        state.left_reachable.retain(|sender| !sender.is_canceled());
                        state.left_reachable.push(sender);
                        (
                            Duration::from_secs(oldest + BUDGET_WINDOW_SECONDS - now),
                            receiver,
                        )
                    }
                    _ => {
                        state.writes.push_back(now);
                        return Ok(());
                    }
                }
            };
            let _waiting = BudgetWaiting(inner);
            // Either way the loop checks the connection again before taking a slot.
            futures::future::select(inner.config.waiter.wait(wait), left).await;
        }
    }

    /// Takes a slot of the write budget for a progress write (see [`Self::write_progress`]).
    ///
    /// A progress write that cannot take a slot now waits for the oldest write of the window to
    /// expire, or, while a priority write waits, for that write to take its slot (it holds
    /// `reserving` until then); it never holds `reserving` while waiting for the budget, so a
    /// priority write that arrives meanwhile is served first. Both waits end early when the
    /// connection leaves `Reachable`.
    async fn reserve_progress(&self) -> Result<(), StateError> {
        let inner = &self.inner;
        inner.usable(&inner.state.lock())?;
        let _reserving = inner.progress_reserving.lock().await;
        loop {
            let budget = inner.budget.load(Ordering::SeqCst).max(1) as usize;
            // One slot stays free for a priority write, unless the budget has only one.
            let headroom = if budget > 1 { 1 } else { 0 };
            enum Wait {
                Window(Duration),
                Priority,
            }
            let (wait, left, counted) = {
                let mut state = inner.state.lock();
                inner.usable(&state)?;
                let now = unix_seconds(inner.config.clock.as_ref());
                while state
                    .writes
                    .front()
                    .is_some_and(|start| start + BUDGET_WINDOW_SECONDS <= now)
                {
                    state.writes.pop_front();
                }
                let wait = if state.priority_waiting > 0 {
                    Wait::Priority
                } else if state.writes.len() + headroom >= budget {
                    match state.writes.front().copied() {
                        Some(oldest) => {
                            Wait::Window(Duration::from_secs(oldest + BUDGET_WINDOW_SECONDS - now))
                        }
                        None => {
                            state.writes.push_back(now);
                            return Ok(());
                        }
                    }
                } else {
                    state.writes.push_back(now);
                    return Ok(());
                };
                let counted = matches!(wait, Wait::Window(_));
                if counted {
                    state.budget_waiting += 1;
                }
                let (sender, receiver) = oneshot::channel();
                state.left_reachable.retain(|sender| !sender.is_canceled());
                state.left_reachable.push(sender);
                (wait, receiver, counted)
            };
            let _waiting = counted.then(|| BudgetWaiting(inner));
            match wait {
                Wait::Window(duration) => {
                    futures::future::select(inner.config.waiter.wait(duration), left).await;
                }
                Wait::Priority => {
                    // The priority write holds `reserving` until it has its slot.
                    futures::future::select(Box::pin(inner.reserving.lock()), left).await;
                }
            }
        }
    }
}

/// Counts a priority write as waiting from its request until it has a slot, or fails or is
/// dropped.
struct PriorityWaiting<'a>(&'a Inner);

impl<'a> PriorityWaiting<'a> {
    fn new(inner: &'a Inner) -> Self {
        inner.state.lock().priority_waiting += 1;
        Self(inner)
    }
}

impl Drop for PriorityWaiting<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock();
        state.priority_waiting = state.priority_waiting.saturating_sub(1);
    }
}

/// New work held for a restore; dropping it ends this restore's hold.
pub struct RestoreHold {
    inner: Arc<Inner>,
}

impl Drop for RestoreHold {
    fn drop(&mut self) {
        let mut state = self.inner.state.lock();
        state.restoring = state.restoring.saturating_sub(1);
        self.inner.settle(&mut state);
    }
}

impl Drop for Inner {
    /// A controller that goes away while holding new work gives up its hold, so no source stays
    /// held by a controller nobody can settle any more; a source another controller still holds
    /// stays held.
    fn drop(&mut self) {
        let state = self.state.get_mut();
        if !state.held {
            return;
        }
        state.held = false;
        self.apply_hold(false);
    }
}

/// Ends this wait's share of the budget status when the wait ends, or is dropped.
struct BudgetWaiting<'a>(&'a Inner);

impl Drop for BudgetWaiting<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock();
        state.budget_waiting = state.budget_waiting.saturating_sub(1);
    }
}

impl Inner {
    /// The error a write gets in `state`, if any.
    fn usable(&self, state: &State) -> Result<(), StateError> {
        if let Some(theirs) = state.stopped {
            Err(StateError::HandedOver {
                ours: self.config.handoff,
                theirs,
            })
        } else if let Some(commit) = &state.forged {
            Err(StateError::Stopped {
                commit: commit.clone(),
            })
        } else if state.unreachable_since.is_some() || state.flip_unchecked {
            Err(unreachable())
        } else {
            Ok(())
        }
    }

    fn mark_unreachable(&self, now: UnixSeconds) {
        let mut state = self.state.lock();
        if state.unreachable_since.is_none() {
            state.unreachable_since = Some(now);
        }
        self.settle(&mut state);
    }

    /// Stops on a higher handoff number, un-stops on this engine's own, and stores the change.
    ///
    /// The in-memory state changes even when storing fails, so writes stop at once; the
    /// failure is logged and the next observation (the next good refresh) stores it again. Until
    /// then a restart would not know about the stop.
    fn observe(&self, state: &mut State, definitions: u64) {
        let ours = self.config.handoff;
        let stopped = if definitions > ours {
            Some(definitions)
        } else if definitions == ours {
            None
        } else {
            log::warn!(
                "the definitions of project {} name handoff {definitions}, below this engine's {ours}",
                self.config.project_id
            );
            return;
        };
        if state.stopped == stopped && !state.marker_unsaved {
            return;
        }
        state.stopped = stopped;
        let stored = self.config.writer.transact(|tx| match stopped {
            Some(theirs) => {
                let marker = toml::Value::try_from(StoppedMarker { ours, theirs })
                    .context("serializing the stopped marker")?;
                tx.authority_kv().put(STOPPED_KEY, marker)
            }
            None => tx.authority_kv().delete(STOPPED_KEY),
        });
        state.marker_unsaved = stored.is_err();
        if let Err(error) = stored {
            log::error!(
                "storing the stop of project {} failed, retrying on the next refresh: {error:#}",
                self.config.project_id
            );
        }
    }

    /// Holds new work in every source when the state left `Reachable`, releases it when it
    /// came back; does nothing otherwise. Sources are called under the state lock, so they
    /// must not call back into the controller.
    fn settle(&self, state: &mut State) {
        let hold = state.connection() != Connection::Reachable
            || state.restoring > 0
            || state.flip_unchecked;
        if hold == state.held {
            return;
        }
        state.held = hold;
        if hold {
            for sender in state.left_reachable.drain(..) {
                sender.send(()).ok();
            }
        }
        self.apply_hold(hold);
    }

    /// Adds this controller's hold to (or takes it from) the count of each source; see
    /// [`count_hold`].
    fn apply_hold(&self, hold: bool) {
        let mut held = self.held_sources.lock();
        if hold {
            *held = sources_with_hooks(&self.config.sources, &self.config.hooks);
            count_hold(&self.config.project_id, &held, true);
        } else {
            let sources = std::mem::take(&mut *held);
            count_hold(&self.config.project_id, &sources, false);
        }
    }
}

/// `sources` followed by the activity sources of `hooks` now that are not among them.
pub fn sources_with_hooks(
    sources: &[Arc<dyn ActivitySource>],
    hooks: &ProjectHooks,
) -> Vec<Arc<dyn ActivitySource>> {
    let mut all = sources.to_vec();
    bongos_project_repo::extend_unique(&mut all, &hooks.activity_sources.snapshot());
    all
}

/// New work held in some activity sources of a project by [`hold_new_work`]; dropping it ends
/// this hold (the sources are released once nothing else holds them).
pub struct NewWorkHold {
    project_id: String,
    sources: Vec<Arc<dyn ActivitySource>>,
}

impl Drop for NewWorkHold {
    fn drop(&mut self) {
        count_hold(&self.project_id, &self.sources, false);
    }
}

/// Holds new work of `project_id` in every one of `sources` until the answer is dropped, on top
/// of (never instead of) the holds of the connection controllers: it is counted with theirs, so
/// a source is released only once nothing holds it. A handoff holds work this way, with or
/// without a controller of the project alive.
pub fn hold_new_work(project_id: &str, sources: Vec<Arc<dyn ActivitySource>>) -> NewWorkHold {
    count_hold(project_id, &sources, true);
    NewWorkHold {
        project_id: project_id.to_string(),
        sources,
    }
}

/// Adds one hold to (or takes one from) the count of each source of `project`, telling a source
/// to hold only when its count leaves 0 and to release only when it comes back to 0. The sources
/// are called under the count's lock, so holds and releases reach them in the order they were
/// counted. That lock is one for the whole process, shared by every project, so a source must
/// answer quickly.
fn count_hold(project: &str, sources: &[Arc<dyn ActivitySource>], hold: bool) {
    let mut holds = HOLDS.lock();
    let holds = holds.get_or_insert_with(HashMap::new);
    for source in sources {
        let key = (
            project.to_string(),
            Arc::as_ptr(source).cast::<()>() as usize,
        );
        let count = holds.entry(key.clone()).or_insert(0);
        let edge = if hold {
            *count += 1;
            *count == 1
        } else if *count > 0 {
            *count -= 1;
            *count == 0
        } else {
            false
        };
        if *count == 0 {
            holds.remove(&key);
        }
        if !edge {
            continue;
        }
        let called = std::panic::catch_unwind(AssertUnwindSafe(|| {
            if hold {
                source.hold_new_work(project);
            } else {
                source.release_new_work(project);
            }
        }));
        if called.is_err() {
            log::error!(
                "the activity source {} panicked when asked to {} new work",
                source.name(),
                if hold { "hold" } else { "release" }
            );
        }
    }
}

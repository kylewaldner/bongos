//! The landing queue of one project: FIFO rows in the state store's `landing_queue` table, and
//! the queue's holder, who takes `flock` on `state/landing.lock` so the lock dies with its
//! process. Waiters in this process wake on a [`Signal`].

use std::fs::{File, OpenOptions};
use std::io::{Seek as _, SeekFrom, Write as _};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::future::BoxFuture;
use parking_lot::Mutex;

use crate::state::StateWriter;

/// Wakes everything that waits on it: a queue that moved, a change that landed or was
/// abandoned, a split master that was resolved.
#[derive(Default)]
pub(crate) struct Signal {
    waiters: Mutex<Vec<oneshot::Sender<()>>>,
}

impl Signal {
    /// A receiver that resolves on the next [`Self::notify`]. Take it before checking the
    /// condition waited for, so a notification between the check and the wait is not lost.
    pub(crate) fn listen(&self) -> oneshot::Receiver<()> {
        let (sender, receiver) = oneshot::channel();
        self.waiters.lock().push(sender);
        receiver
    }

    pub(crate) fn notify(&self) {
        for waiter in self.waiters.lock().drain(..) {
            waiter.send(()).ok();
        }
    }
}

/// `state/landing.lock`, held. Dropping it, or the death of the process, releases it.
pub(crate) struct LandingLock {
    _file: File,
}

/// Why the landing lock could not be taken.
pub(crate) enum LockRefused {
    /// Another process holds it.
    HeldBy(Option<u32>),
    Failed(anyhow::Error),
}

impl LandingLock {
    /// Takes the lock at `path` without waiting.
    #[cfg(unix)]
    pub(crate) fn try_take(path: &Path) -> Result<Self, LockRefused> {
        use std::os::fd::AsRawFd as _;

        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .with_context(|| format!("opening {}", path.display()))
            .map_err(LockRefused::Failed)?;
        // SAFETY: the descriptor is open for the duration of the call.
        let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if result != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EWOULDBLOCK) {
                return Err(LockRefused::HeldBy(crate::state::read_holder_pid(
                    &mut file,
                )));
            }
            return Err(LockRefused::Failed(
                anyhow::Error::new(error).context(format!("locking {}", path.display())),
            ));
        }
        let wrote = file
            .set_len(0)
            .and_then(|()| file.seek(SeekFrom::Start(0)).map(|_| ()))
            .and_then(|()| writeln!(file, "{}", std::process::id()))
            .and_then(|()| file.flush());
        wrote
            .with_context(|| format!("writing the pid into {}", path.display()))
            .map_err(LockRefused::Failed)?;
        Ok(Self { _file: file })
    }

    #[cfg(not(unix))]
    pub(crate) fn try_take(path: &Path) -> Result<Self, LockRefused> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .with_context(|| format!("opening {}", path.display()))
            .map_err(LockRefused::Failed)?;
        Ok(Self { _file: file })
    }
}

/// The change holding the landing lock in this process, and the lock.
pub(crate) struct Holder {
    pub(crate) change_id: String,
    _lock: LandingLock,
}

impl Holder {
    pub(crate) fn new(change_id: &str, lock: LandingLock) -> Self {
        Self {
            change_id: change_id.to_string(),
            _lock: lock,
        }
    }
}

/// Resolves once the duration has passed: what bounds the in-queue checks and a script check.
/// The tests replace it with one they fire themselves.
pub(crate) type Timer = Arc<dyn Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync>;

/// The timer of a running app: [`crate::landing::backoff`]'s.
pub(crate) fn real_timer() -> Timer {
    Arc::new(|duration| crate::landing::backoff(duration).boxed())
}

/// The wall clock a landing reads when it judges approval again after a wait. The tests replace
/// it with one they move themselves.
pub(crate) type Clock = Arc<dyn Fn() -> chrono::DateTime<chrono::Utc> + Send + Sync>;

/// The landing machinery one project shares across the clones of its `ProjectRepo`.
#[derive(Default)]
pub(crate) struct Engine {
    pub(crate) holder: Mutex<Option<Holder>>,
    pub(crate) signal: Signal,
    pub(crate) landing_events:
        Mutex<Vec<futures::channel::mpsc::UnboundedSender<(String, crate::LandingEvent)>>>,
    pub(crate) repo_events: Mutex<Vec<futures::channel::mpsc::UnboundedSender<crate::RepoEvent>>>,
    /// The checks registered and the rules installed in the app, as the last `land` with an app
    /// saw them.
    pub(crate) registered: Mutex<crate::landing_checks::Registered>,
    /// The checks added to this project only.
    pub(crate) local: Mutex<crate::landing_checks::CheckRegistry>,
    /// The definition rules added to this project only (folders and check kinds).
    pub(crate) local_rules: Mutex<crate::DefinitionRuleSet>,
    pub(crate) options: Mutex<crate::LandOptions>,
    /// Where person approvals are signed and verified, (verification is always enforced).
    pub(crate) integrity: Mutex<crate::integrity::IntegritySources>,
    /// The last landing event of each change in this process, which the landing view shows as
    /// the change's state (in queue, checking, waiting, failed).
    pub(crate) last_events:
        Mutex<std::collections::HashMap<String, (crate::LandingEvent, Option<crate::LandingEnd>)>>,
    /// The changes a `land` or `check` of this process is working on.
    pub(crate) landing: Mutex<std::collections::HashMap<String, crate::landing::LandMode>>,
    /// The quick edits of this process made and not yet through their landing: from before
    /// their row is written until `land_quick_edit` returns.
    pub(crate) quick_edits_to_land: Mutex<std::collections::HashSet<String>>,
    /// The quick edits of windows of other processes waiting for the person's signed approval,
    /// by token. Kept in memory only: a restart forgets them.
    pub(crate) quick_edit_approvals: Mutex<crate::quick_edit::AwaitingApprovals>,
    /// The timer of the deadlines; the real one unless a test set its own.
    pub(crate) timer: Mutex<Option<Timer>>,
    /// The clock of the approval judgments after a wait; the real one unless a test set its own.
    pub(crate) clock: Mutex<Option<Clock>>,
    /// Snapshots, pushes, thinning and the run record copy.
    pub(crate) backup: crate::backup::BackupEngine,
    /// The authority system last opened for this project ([`crate::ProjectRepo::authority`]),
    /// which the backup asks before it snapshots or pushes.
    pub(crate) authority: Mutex<Option<std::sync::Arc<dyn crate::AuthoritySystem>>>,
    #[cfg(test)]
    pub(crate) probe: Mutex<Option<crate::landing::Probe>>,
}

impl Engine {
    /// Announces an event that is not an end: a landing that goes on, or ended landed, in
    /// conflict or refused. Ends go through [`Engine::end`].
    pub(crate) fn emit(&self, change_id: &str, event: crate::LandingEvent) {
        debug_assert!(
            !matches!(event, crate::LandingEvent::Ended { .. }),
            "an Ended event goes through Engine::end"
        );
        self.send(change_id, event, None);
    }

    /// Announces that the landing of `change_id` ended with `end`: the one way an `Ended` event
    /// is emitted. The event and its end are kept together under one lock.
    pub(crate) fn end(&self, change_id: &str, end: crate::LandingEnd) {
        debug_assert!(
            !matches!(end, crate::LandingEnd::Refused(_)),
            "a refusal is a Refused event, not an end"
        );
        let event = crate::LandingEvent::Ended {
            reason: end.to_string(),
        };
        self.send(change_id, event, Some(end));
    }

    fn send(&self, change_id: &str, event: crate::LandingEvent, end: Option<crate::LandingEnd>) {
        self.last_events
            .lock()
            .insert(change_id.to_string(), (event.clone(), end));
        self.landing_events.lock().retain(|subscriber| {
            subscriber
                .unbounded_send((change_id.to_string(), event.clone()))
                .is_ok()
        });
    }

    pub(crate) fn emit_repo(&self, event: crate::RepoEvent) {
        self.repo_events
            .lock()
            .retain(|subscriber| subscriber.unbounded_send(event.clone()).is_ok());
    }

    pub(crate) fn timer(&self) -> Timer {
        self.timer.lock().clone().unwrap_or_else(real_timer)
    }

    /// The time a landing that started at `started` judges approval at after a wait: the
    /// clock's, never earlier than `started`, so a key retired while the change waited no
    /// longer verifies.
    pub(crate) fn judged_at(
        &self,
        started: chrono::DateTime<chrono::Utc>,
    ) -> chrono::DateTime<chrono::Utc> {
        let clock = self.clock.lock().clone();
        let now = match clock {
            Some(clock) => clock(),
            None => chrono::Utc::now(),
        };
        started.max(now)
    }

    /// The clock's time when one was set, else `now` (the caller's reading of the real clock).
    pub(crate) fn clock_or(
        &self,
        now: chrono::DateTime<chrono::Utc>,
    ) -> chrono::DateTime<chrono::Utc> {
        let clock = self.clock.lock().clone();
        match clock {
            Some(clock) => clock(),
            None => now,
        }
    }

    /// The change holding the landing lock in this process.
    pub(crate) fn holder_id(&self) -> Option<String> {
        self.holder
            .lock()
            .as_ref()
            .map(|holder| holder.change_id.clone())
    }

    /// Marks `change_id` as being landed or checked by this process; while another `land` or
    /// `check` of it runs, the mode of that one instead. Dropping the guard unmarks it and wakes
    /// the [`Signal`]'s waiters.
    pub(crate) fn start_landing(
        self: &Arc<Self>,
        change_id: &str,
        mode: crate::landing::LandMode,
    ) -> Result<LandingGuard, crate::landing::LandMode> {
        match self.landing.lock().entry(change_id.to_string()) {
            std::collections::hash_map::Entry::Occupied(running) => return Err(*running.get()),
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(mode);
            }
        }
        Ok(LandingGuard {
            engine: self.clone(),
            change_id: change_id.to_string(),
        })
    }

    /// Whether a `land` of `change_id` runs in this process; a running `check` is not one, since
    /// it never reports the end of a landing.
    pub(crate) fn is_landing(&self, change_id: &str) -> bool {
        self.landing.lock().get(change_id) == Some(&crate::landing::LandMode::Land)
    }

    /// Releases the lock if `change_id` holds it.
    pub(crate) fn release(&self, change_id: &str) {
        let mut holder = self.holder.lock();
        if holder
            .as_ref()
            .is_some_and(|held| held.change_id == change_id)
        {
            *holder = None;
        }
    }
}

/// A change a `land` or `check` of this process is working on.
pub(crate) struct LandingGuard {
    engine: Arc<Engine>,
    change_id: String,
}

impl Drop for LandingGuard {
    fn drop(&mut self) {
        self.engine.landing.lock().remove(&self.change_id);
        self.engine.signal.notify();
    }
}

/// A change's place at the head of the queue, holding the lock. Dropping it releases the lock,
/// takes the change out of the queue and wakes the next one, unless [`Self::keep`] was called
/// (a split master keeps the lock; a simulated crash leaves everything as a dead process would).
pub(crate) struct QueueSlot {
    engine: Arc<Engine>,
    writer: Arc<StateWriter>,
    change_id: String,
    keep: bool,
}

impl QueueSlot {
    pub(crate) fn new(engine: Arc<Engine>, writer: Arc<StateWriter>, change_id: &str) -> Self {
        Self {
            engine,
            writer,
            change_id: change_id.to_string(),
            keep: false,
        }
    }

    /// Keeps the lock held after the slot is dropped.
    pub(crate) fn keep(mut self) {
        self.keep = true;
    }
}

impl Drop for QueueSlot {
    fn drop(&mut self) {
        if self.keep {
            return;
        }
        self.engine.release(&self.change_id);
        if let Err(error) = self.writer.transact(|tx| tx.queue_remove(&self.change_id)) {
            log::error!(
                "taking {} out of the landing queue: {error:#}",
                self.change_id
            );
        }
        self.engine.signal.notify();
    }
}

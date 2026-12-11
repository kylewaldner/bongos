//! The writer participant of supervision: while this process holds a project's writer and
//! `supervision.enabled` is on, it writes the project's watch snapshot every
//! `supervision.watch.interval_seconds` and keeps the project's watcher host running (see
//! [`crate::snapshot_writer`]).
//!
//! - `started`: the first snapshot, a live watcher host adopted or, while a run or lane is live,
//!   one started; then the snapshot timer.
//! - `drain` (the writer moves to another process): the snapshot with the true `live` and the
//!   `handover` mark, then the timer stops. The watcher host is left running for the next writer.
//! - `undrain`: the timer starts again (with a fresh snapshot).
//! - A clean quit: one last snapshot with `live: false`.
//!
//! With `supervision.enabled` off nothing runs: no timer, no host started, nothing written. A
//! settings change starts or stops the timers of the projects already started.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use bongos_engine_host::{EngineHostProcess, WriterParticipant, WriterParticipants};
use bongos_supervision_model::snapshot::Timestamp;
use gpui::{App, Task};
use settings::{Settings as _, SettingsStore};

use bongos_supervision_model::router::WakeMode;

use crate::alert_router::{Router, RouterConfig, RouterSeams};
use crate::router_store::RouterStore;
use crate::snapshot_writer::{
    Observed, ProgramHostSpawner, SnapshotWriter, SystemLiveness, WriterConfig, WriterIdentity,
    WriterSeams,
};
use crate::{SupervisionSettings, Wake};

/// What the participant reads of a project in this process.
pub trait SnapshotSource {
    /// The project's state folder (`<project folder>/state`); `None` when this process does not
    /// know the project.
    fn state_dir(&self, project: &str, cx: &App) -> Option<PathBuf>;
    /// The project's runs, lanes, waits, locations and drives as they are now.
    fn observe(&self, project: &str, cx: &App) -> Observed;
}

/// The clock, in Unix milliseconds.
pub type Clock = Arc<dyn Fn() -> Timestamp + Send + Sync>;

/// Makes the seams of each project's writer.
pub type SeamsFactory = Box<dyn Fn() -> WriterSeams>;

/// The system clock.
pub fn system_clock() -> Clock {
    Arc::new(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as Timestamp)
    })
}

/// How long a watcher host just started has to write its `host.json`, at least.
const MIN_START_GRACE: Duration = Duration::from_secs(30);

struct Entry {
    writer: Arc<Mutex<SnapshotWriter>>,
    timer: Option<Task<()>>,
    /// The alert router of the project, when the router is installed.
    router: Option<Arc<Mutex<Router>>>,
    router_timer: Option<Task<()>>,
    drained: bool,
}

impl Entry {
    /// Stops the timers; the router's passes in flight go stale.
    fn stop(&mut self) {
        self.timer = None;
        self.router_timer = None;
        if let Some(router) = &self.router {
            lock_router(router).seal();
        }
    }
}

/// The state store of a project's writer, for its router; `None` when this process does not
/// hold the project's writer.
pub type StoreFactory = Rc<dyn Fn(&str, &App) -> Option<Arc<dyn RouterStore>>>;

/// What installs the alert router in a participant.
#[derive(Clone)]
pub struct RouterWiring {
    pub seams: RouterSeams,
    pub store_for: StoreFactory,
}

struct Inner {
    source: Rc<dyn SnapshotSource>,
    seams: SeamsFactory,
    clock: Clock,
    router: RefCell<Option<RouterWiring>>,
    projects: RefCell<BTreeMap<String, Entry>>,
}

/// Writes the watch snapshot of each project this process holds the writer of.
pub struct SupervisionParticipant {
    inner: Rc<Inner>,
}

impl SupervisionParticipant {
    /// The participant over `source`, starting `bongos --watcher-host` from this executable and
    /// reading the system's processes and clock.
    pub fn new(source: Rc<dyn SnapshotSource>) -> Self {
        Self::with_seams(
            source,
            Box::new(|| WriterSeams {
                spawner: match ProgramHostSpawner::current_exe() {
                    Ok(spawner) => Box::new(spawner),
                    Err(error) => Box::new(FailingSpawner(error)),
                },
                liveness: Box::new(SystemLiveness),
            }),
            system_clock(),
        )
    }

    /// The participant with the seams `seams` makes and the clock `clock`.
    pub fn with_seams(source: Rc<dyn SnapshotSource>, seams: SeamsFactory, clock: Clock) -> Self {
        Self {
            inner: Rc::new(Inner {
                source,
                seams,
                clock,
                router: RefCell::default(),
                projects: RefCell::default(),
            }),
        }
    }

    /// Installs the alert router: from now on the projects started here route their alerts.
    /// Call before the projects start.
    pub fn with_router(self, wiring: RouterWiring) -> Self {
        *self.inner.router.borrow_mut() = Some(wiring);
        self
    }

    /// A run of `project` changed to Failed: a halt alert for the healer, `key` the failure's key.
    /// The application calls it from its `WorkflowEvent::Changed` observer when `state` is
    /// `Failed`. `at` is when the run failed: the same failure reported twice alerts once, a
    /// later failure of the same run id (a rerun) alerts again.
    pub fn on_run_failed(
        &self,
        project: &str,
        run_id: &str,
        key: &str,
        text: &str,
        at: Timestamp,
        cx: &mut App,
    ) {
        if let Some(router) = self.router_of(project) {
            lock_router(&router).run_failed(run_id, key, text, at);
            self.poke(project, cx);
        }
    }

    /// A job of `project` ended (a lane's job, or a hand-started run): one notice when the wake
    /// mode is `jobs`. The application calls it where it sees the job end.
    pub fn on_job_ended(&self, project: &str, job_id: &str, text: &str, cx: &mut App) {
        if let Some(router) = self.router_of(project) {
            let now = (self.inner.clock)();
            lock_router(&router).job_ended(job_id, text, now);
            self.poke(project, cx);
        }
    }

    /// Runs a router pass of `project` now, besides the timer's: for a file watch on the alert
    /// log or any other trigger.
    pub fn poke(&self, project: &str, cx: &mut App) {
        let Some(router) = self.router_of(project) else {
            return;
        };
        if !enabled(cx) {
            return;
        }
        let epoch = lock_router(&router).epoch();
        let source = self.inner.source.clone();
        let live = source.observe(project, cx).is_live();
        let now = (self.inner.clock)();
        let project = project.to_string();
        cx.background_executor()
            .spawn(async move {
                if let Err(error) = lock_router(&router).pass(epoch, now, live) {
                    log::error!("supervision: routing the alerts of {project}: {error}");
                }
            })
            .detach();
    }

    fn router_of(&self, project: &str) -> Option<Arc<Mutex<Router>>> {
        self.inner.projects.borrow().get(project)?.router.clone()
    }

    /// Registers the participant as a writer participant, writes the last snapshots at a clean
    /// quit, and follows `supervision.enabled`.
    pub fn register(self, cx: &mut App) -> Rc<SupervisionParticipant> {
        let participant = Rc::new(self);
        WriterParticipants::register(participant.clone(), cx);
        let weak = Rc::downgrade(&participant.inner);
        cx.on_app_quit(move |cx| {
            if let Some(inner) = weak.upgrade() {
                quit_all(&inner, cx);
            }
            async {}
        })
        .detach();
        let weak = Rc::downgrade(&participant.inner);
        cx.observe_global::<SettingsStore>(move |cx| {
            if let Some(inner) = weak.upgrade() {
                follow_setting(&inner, cx);
            }
        })
        .detach();
        participant
    }

    /// Writes the last snapshot (`live: false`) of every project written here: a clean quit.
    pub fn quit_all(&self, cx: &mut App) {
        quit_all(&self.inner, cx);
    }

    /// Where each project started here stands, by project id.
    pub fn projects(&self) -> Vec<ProjectStatus> {
        self.inner
            .projects
            .borrow()
            .iter()
            .map(|(project, entry)| ProjectStatus {
                project: project.clone(),
                writing: entry.timer.is_some(),
                routing: entry.router_timer.is_some(),
                router: entry.router.is_some(),
                drained: entry.drained,
            })
            .collect()
    }
}

/// Where one project of the participant stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectStatus {
    pub project: String,
    /// The snapshot timer runs.
    pub writing: bool,
    /// The router timer runs.
    pub routing: bool,
    /// The alert router is installed for the project.
    pub router: bool,
    /// The writer moved to another process.
    pub drained: bool,
}

fn enabled(cx: &App) -> bool {
    SupervisionSettings::try_get(cx).is_some_and(|settings| settings.enabled)
}

fn identity(cx: &App) -> WriterIdentity {
    let pid = std::process::id();
    WriterIdentity {
        pid,
        start_time: bongos_workflow::process::start_time(pid).unwrap_or(0) as i64,
        mode: if EngineHostProcess::is_running(cx) {
            "host"
        } else {
            "window"
        }
        .to_string(),
    }
}

/// Starts the timer of `project` when supervision is on, the project is not drained and no timer
/// runs: the first snapshot (and the host) at once, then one every interval.
fn resume(inner: &Rc<Inner>, project: &str, cx: &mut App) {
    if !enabled(cx) {
        return;
    }
    let mut projects = inner.projects.borrow_mut();
    let Some(entry) = projects.get_mut(project) else {
        return;
    };
    if entry.drained || entry.timer.is_some() {
        return;
    }
    let interval = SupervisionSettings::get_global(cx).watch.interval;
    let writer = entry.writer.clone();
    let project_name = project.to_string();
    // Opened here, before the timer exists, so a pass of an earlier timer still waiting for the
    // lock is stale, and a later drain or quit makes this timer's passes stale too.
    let epoch = lock(&writer).open();
    let source = inner.source.clone();
    let clock = inner.clock.clone();
    let project = project.to_string();
    entry.timer = Some(cx.spawn(async move |cx| {
        let mut first = true;
        loop {
            if !first {
                cx.background_executor().timer(interval).await;
            }
            let observed = cx.update(|cx| enabled(cx).then(|| source.observe(&project, cx)));
            let Some(observed) = observed else {
                first = false;
                continue;
            };
            let writer = writer.clone();
            let now = clock();
            let project = project.clone();
            cx.background_executor()
                .spawn(async move {
                    let result = lock(&writer).pass(epoch, first, &observed, now);
                    if let Err(error) = result {
                        log::error!("watchers: writing the snapshot of {project}: {error}");
                    }
                })
                .await;
            first = false;
        }
    }));
    drop(projects);
    resume_router(inner, &project_name, cx);
}

/// Starts the router timer of `project`: a pass at once, then one every interval.
fn resume_router(inner: &Rc<Inner>, project: &str, cx: &mut App) {
    let Some(wiring) = inner.router.borrow().clone() else {
        return;
    };
    let mut projects = inner.projects.borrow_mut();
    let Some(entry) = projects.get_mut(project) else {
        return;
    };
    let Some(router) = entry.router.clone() else {
        return;
    };
    if entry.drained || entry.router_timer.is_some() {
        return;
    }
    let Some(store) = (wiring.store_for)(project, cx) else {
        log::info!("supervision: no state store for project {project}; alerts not routed");
        return;
    };
    let interval = SupervisionSettings::get_global(cx).watch.interval;
    let epoch = {
        let mut guard = lock_router(&router);
        guard.set_store(Some(store));
        guard.open()
    };
    let source = inner.source.clone();
    let clock = inner.clock.clone();
    let project = project.to_string();
    entry.router_timer = Some(cx.spawn(async move |cx| {
        loop {
            let live = cx.update(|cx| enabled(cx).then(|| source.observe(&project, cx).is_live()));
            if let Some(live) = live {
                let router = router.clone();
                let now = clock();
                let project = project.clone();
                cx.background_executor()
                    .spawn(async move {
                        if let Err(error) = lock_router(&router).pass(epoch, now, live) {
                            log::error!("supervision: routing the alerts of {project}: {error}");
                        }
                    })
                    .await;
            }
            cx.background_executor().timer(interval).await;
        }
    }));
}

fn lock_router(router: &Mutex<Router>) -> std::sync::MutexGuard<'_, Router> {
    router.lock().unwrap_or_else(|error| error.into_inner())
}

fn follow_setting(inner: &Rc<Inner>, cx: &mut App) {
    let on = enabled(cx);
    let projects: Vec<String> = inner.projects.borrow().keys().cloned().collect();
    for project in projects {
        if on {
            resume(inner, &project, cx);
        } else if let Some(entry) = inner.projects.borrow_mut().get_mut(&project) {
            entry.stop();
        }
    }
}

fn lock(writer: &Mutex<SnapshotWriter>) -> std::sync::MutexGuard<'_, SnapshotWriter> {
    writer.lock().unwrap_or_else(|error| error.into_inner())
}

fn quit_all(inner: &Rc<Inner>, cx: &mut App) {
    if !enabled(cx) {
        return;
    }
    let now = (inner.clock)();
    let projects: Vec<(String, Arc<Mutex<SnapshotWriter>>)> = inner
        .projects
        .borrow_mut()
        .iter_mut()
        .filter(|(_, entry)| !entry.drained)
        .map(|(project, entry)| {
            entry.stop();
            (project.clone(), entry.writer.clone())
        })
        .collect();
    for (project, writer) in projects {
        let observed = inner.source.observe(&project, cx);
        if let Err(error) = lock(&writer).quit(&observed, now) {
            log::error!("watchers: writing the last snapshot of {project}: {error}");
        }
    }
}

impl WriterParticipant for SupervisionParticipant {
    /// Remembers `project` (also while supervision is off, so turning it on starts the project)
    /// and starts its timer when supervision is on.
    fn started(&self, project: &str, cx: &mut App) {
        let known = self.inner.projects.borrow().contains_key(project);
        if !known {
            let Some(entry) = self.entry(project, cx) else {
                log::info!("watchers: no state folder for project {project}; no snapshot");
                return;
            };
            self.inner
                .projects
                .borrow_mut()
                .insert(project.to_string(), entry);
        }
        if let Some(entry) = self.inner.projects.borrow_mut().get_mut(project) {
            entry.drained = false;
        }
        resume(&self.inner, project, cx);
    }

    fn drain(&self, project: &str, cx: &mut App) -> Task<()> {
        let writer = {
            let mut projects = self.inner.projects.borrow_mut();
            let Some(entry) = projects.get_mut(project) else {
                return Task::ready(());
            };
            entry.stop();
            entry.drained = true;
            entry.writer.clone()
        };
        // Sealed here, before the drain snapshot is written, so no pass of the stopped timer can
        // write after it, and an undrain that comes first makes the drain snapshot stale.
        let epoch = lock(&writer).seal();
        if !enabled(cx) {
            return Task::ready(());
        }
        let observed = self.inner.source.observe(project, cx);
        let now = (self.inner.clock)();
        let project = project.to_string();
        cx.background_executor().spawn(async move {
            if let Err(error) = lock(&writer).drain_pass(epoch, &observed, now) {
                log::error!("watchers: writing the handover snapshot of {project}: {error}");
            }
        })
    }

    fn undrain(&self, project: &str, cx: &mut App) -> Result<()> {
        if let Some(entry) = self.inner.projects.borrow_mut().get_mut(project) {
            entry.drained = false;
        }
        resume(&self.inner, project, cx);
        Ok(())
    }
}

impl SupervisionParticipant {
    fn entry(&self, project: &str, cx: &App) -> Option<Entry> {
        let state_dir = self.inner.source.state_dir(project, cx)?;
        let settings = SupervisionSettings::get_global(cx);
        let config = WriterConfig {
            project_id: project.to_string(),
            identity: identity(cx),
            host_restarts_per_hour: settings.watch.host_restarts_per_hour,
            start_grace_ms: (settings.watch.interval * 2)
                .max(MIN_START_GRACE)
                .as_millis() as Timestamp,
        };
        let writer = SnapshotWriter::new(&state_dir, config, (self.inner.seams)());
        let offset_cell = writer.alerts_offset_cell();
        let seq_cell = writer.alerts_seq_cell();
        let router = self.inner.router.borrow().as_ref().map(|wiring| {
            let mut router = Router::new(
                &state_dir,
                RouterConfig {
                    project: project.to_string(),
                    heartbeat_minutes: settings.watch.heartbeat_minutes,
                    debounce_seconds: settings.watch.debounce.as_secs(),
                    repeat_minutes: settings.watch.repeat_minutes,
                    retention_days: settings.watch.alert_retention_days,
                    initial_wake: match settings.watch.wake {
                        Wake::Alerts => WakeMode::Alerts,
                        Wake::Jobs => WakeMode::Jobs,
                        Wake::Never => WakeMode::Never,
                    },
                },
                wiring.seams.clone(),
            );
            router.set_offset_cell(offset_cell);
            router.set_seq_cell(seq_cell);
            Arc::new(Mutex::new(router))
        });
        Some(Entry {
            writer: Arc::new(Mutex::new(writer)),
            timer: None,
            router,
            router_timer: None,
            drained: false,
        })
    }
}

/// A spawner that only says why it cannot start a host.
struct FailingSpawner(String);

impl crate::snapshot_writer::HostSpawner for FailingSpawner {
    fn spawn(&self, _project_id: &str) -> Result<(), String> {
        Err(self.0.clone())
    }
}

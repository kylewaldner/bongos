//! The app's wiring of the writer side of supervision: the [`SupervisionParticipant`] over the
//! projects open in this process ([`EngineSnapshotSource`]), with the alert router installed (its
//! healer and healing policy the heal coordinators of [`crate::heal::heal_wiring`]), and
//! the workflow-run lifecycle events that feed the router (`on_run_failed`, `on_job_ended`).
//!
//! [`init_writer`] is called by the window app and by the engine host, never by the watcher host.
//! The participant is registered whatever `supervision.enabled` says, so turning it on later
//! starts the projects already held; while it is off every hook is inert (no snapshot, no watcher
//! host, no alert routed).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use bongos_core::time::Clock;
use bongos_engine_host::WriterParticipant as _;
use bongos_hosted_model::HostedSettings;
use bongos_hosted_model::healing::{Filed, StopFacts, StopFired, StopSink, StopTriggers};
use bongos_inbox_model::format::{Item, SUPPORTED_VERSION};
use bongos_inbox_model::maildir;
use bongos_lanes::status_from_read;
use bongos_lanes_model::{LaneState as LanesLaneState, OwnerState as LanesOwnerState};
use bongos_notify::{Event, Source, Target as NotifyTarget};
use bongos_project_repo::ProjectRepo;
use bongos_supervision_model::alert::AlertLine;
use bongos_supervision_model::estimate::{DISMISSED_PREFIX, dismissed_runs};
use bongos_supervision_model::router::AlertRow;
use bongos_supervision_model::snapshot::{
    ArrivalEntry, Attention, CycleEntry, Drive, Failure, Lane, LaneState, Lifecycle, Location,
    Node, NodeWaiting, Owner, OwnerState, Timestamp, UncountedWait, Wait,
};
use bongos_supervision_model::watchers::Target;
use bongos_unattended::waiting::waiting_in;
use bongos_unattended::{AlertTarget, EnvAlert};
use bongos_unattended_model::waiting::WaitingKind;
use bongos_wait_graph_model::{ChainEnd, GraphSnapshot, ItemRef, WaitArrival};
use bongos_work::OpenProjectRepos;
use bongos_workflow::runtime::EVENTS_FILE;
use bongos_workflow::{RunStatus, WorkflowEngine, WorkflowEvent};
use bongos_workflow_model::record::{Attention as RunAttention, EndState};
use bongos_workflow_model::{FailureReason, RunState};
use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::{App, Global};
use settings::Settings as _;

use crate::core::heal_error::HealError;
use crate::core::heal_hub::{HealHub, HealHubGlobal};
use crate::core::heal_store::StateWriterHealStore;
use crate::core::roll_notices::INBOX_SOURCE;
use crate::heal::estimate_writer::read_entries;
use crate::heal::heal_wiring::{HealContext, HealPorts, MainQueue};
use crate::router::alert_router::RouterSeams;
use crate::router::router_seams::{
    ClientPresence, DesktopNotifier, FixQueueFiler, InboxAlert, InboxSink,
};
use crate::router::router_store::{RouterStore, SUPERVISION_NAMESPACE, StateWriterStore};
use crate::watch::host_port::RealHostPort;
use crate::watch::snapshot_writer::{Observed, ObservedRun};
use crate::watch::supervision_participant::{RouterWiring, SupervisionParticipant, system_clock};

/// The open project repository `project`, when this process has it open.
fn repo_of(project: &str, cx: &App) -> Option<ProjectRepo> {
    OpenProjectRepos::listed(cx)
        .into_iter()
        .map(|loaded| loaded.repo().clone())
        .find(|repo| repo.location().id == project)
}

/// The state folder of the open project `project`.
pub fn state_dir_of(project: &str, cx: &App) -> Option<PathBuf> {
    repo_of(project, cx).map(|repo| repo.location().state.clone())
}

/// What the participant reads of a project: its runs from the workflow engine, its lanes and
/// waits from its state store, and its folders from its location record.
pub(crate) struct EngineSnapshotSource;

impl EngineSnapshotSource {
    /// The project's state folder; `None` when this process does not know the project.
    pub(crate) fn state_dir(&self, project: &str, cx: &App) -> Option<PathBuf> {
        state_dir_of(project, cx)
    }

    /// The project's runs, lanes, waits, locations and drives as they are now.
    pub(crate) fn observe(&self, project: &str, cx: &App) -> Observed {
        let repo = repo_of(project, cx);
        let dismissed = repo
            .as_ref()
            .and_then(|repo| repo.state())
            .and_then(|state| {
                state
                    .read(|read| read.kv(SUPERVISION_NAMESPACE).scan(DISMISSED_PREFIX))
                    .ok()
            })
            .map(|rows| dismissed_runs(rows.iter().map(|(key, _)| key.as_str())))
            .unwrap_or_default();
        let mut observed = Observed {
            runs: observe_runs(project, &dismissed, &wait_bounds(cx), cx),
            ..Observed::default()
        };
        if let Some(handler) = bongos_unattended::env::handler(cx) {
            observed.drives = handler
                .sources()
                .drives(project, cx)
                .into_iter()
                .map(|drive| Drive {
                    name: drive.name,
                    mount: drive.mount.to_string_lossy().into_owned(),
                })
                .collect();
        }
        if let Some(graph) = bongos_wait_graph::WaitGraph::snapshot(project, cx) {
            (observed.arrivals, observed.cycles) = wait_graph_entries(&graph);
        }
        let Some(repo) = repo else {
            return observed;
        };
        let location = repo.location();
        observed.locations = vec![
            folder_location("repository", &location.repository),
            folder_location("state", &location.state),
        ];
        if let Some(writer) = repo.state().and_then(|state| state.writer()) {
            match read_entries(&StateWriterHealStore(writer.clone())) {
                Ok(estimates) => observed.estimates = estimates,
                Err(error) => log::warn!("watchers: reading the estimates of {project}: {error}"),
            }
        }
        let Some(state) = repo.state() else {
            return observed;
        };
        match state.read(bongos_lanes::read_state) {
            Ok(lanes) => observed.owners = owners_of(&lanes),
            Err(error) => log::warn!("watchers: reading the owners of {project}: {error:#}"),
        }
        match state.read(status_from_read) {
            Ok(status) => {
                observed.stop_requested = status.lanes.iter().any(|lane| lane.stop_requested);
                observed.lanes = status
                    .lanes
                    .iter()
                    .map(|lane| Lane {
                        id: lane.id.to_string(),
                        state: lane_state(lane.state),
                        halt_reason: matches!(lane.state, LanesLaneState::Halted)
                            .then(|| lane.reason.as_ref().map(|reason| format!("{reason:?}")))
                            .flatten(),
                        stopped_by_request: lane.stop_requested,
                        ..Lane::default()
                    })
                    .collect();
            }
            Err(error) => log::warn!("watchers: reading the lanes of {project}: {error:#}"),
        }
        match state.read(waiting_in) {
            Ok(rows) => {
                observed.waits = rows
                    .iter()
                    .filter_map(|row| {
                        let reason = match row.kind {
                            WaitingKind::Environment => "environment",
                            WaitingKind::Prerequisite => "prerequisite",
                            _ => return None,
                        };
                        Some(Wait {
                            run: row.run.clone(),
                            reason: reason.to_string(),
                            since: rfc3339_ms(&row.since).unwrap_or(0),
                            long: false,
                        })
                    })
                    .collect();
            }
            Err(error) => log::warn!("watchers: reading the waits of {project}: {error:#}"),
        }
        observed
    }
}

/// The snapshot's arrivals (the items that wait on something recorded) and cycles of `graph`.
pub(crate) fn wait_graph_entries(graph: &GraphSnapshot) -> (Vec<ArrivalEntry>, Vec<CycleEntry>) {
    let arrivals = graph
        .items
        .iter()
        .filter(|(_, verdict)| {
            !(matches!(verdict.chain.end, ChainEnd::Nothing) && verdict.chain.links.len() <= 1)
        })
        .map(|(item, verdict)| {
            let (value, reason) = match &verdict.arrival {
                WaitArrival::WillArrive { next } => ("will-arrive", next.clone()),
                WaitArrival::NeedsYou { who, what } if who.is_empty() => {
                    ("needs-you", what.clone())
                }
                WaitArrival::NeedsYou { who, what } => ("needs-you", format!("{what} for {who}")),
                WaitArrival::CannotArrive { reason } => ("cannot-arrive", reason.clone()),
            };
            let links = &verdict.chain.links;
            let mut tasks: Vec<String> = Vec::new();
            for linked in std::iter::once(item).chain(links.iter().map(|link| &link.item)) {
                if let ItemRef::Task(id) = linked {
                    if !tasks.contains(id) {
                        tasks.push(id.clone());
                    }
                }
            }
            ArrivalEntry {
                item: item.key(),
                label: links
                    .first()
                    .map(|link| link.label.clone())
                    .filter(|label| !label.is_empty())
                    .unwrap_or_else(|| item.key()),
                value: value.to_string(),
                reason,
                chain: links.iter().map(|link| link.label.clone()).collect(),
                since: verdict.since,
                tasks,
            }
        })
        .collect();
    let cycles = graph
        .cycles
        .iter()
        .map(|cycle| CycleEntry {
            key: cycle.key.clone(),
            chain: cycle.links.iter().map(|link| link.label.clone()).collect(),
            breakers: cycle.breakers.clone(),
        })
        .collect();
    (arrivals, cycles)
}

fn folder_location(name: &str, path: &std::path::Path) -> Location {
    Location {
        name: name.to_string(),
        path: path.to_string_lossy().into_owned(),
        floor: None,
    }
}

fn rfc3339_ms(text: &str) -> Option<Timestamp> {
    chrono::DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|at| at.timestamp_millis())
}

fn lane_state(state: LanesLaneState) -> LaneState {
    match state {
        LanesLaneState::Running => LaneState::Running,
        LanesLaneState::Idle => LaneState::Idle,
        LanesLaneState::Paused => LaneState::Paused,
        LanesLaneState::Stopped => LaneState::Stopped,
        LanesLaneState::Halted => LaneState::Halted,
        LanesLaneState::Waiting => LaneState::Waiting,
    }
}

/// The snapshot's lifecycle and attention of a run that shows `status`. A run waiting on a
/// person or paused does not move by itself, so it counts as halted.
pub fn lifecycle_of(status: RunStatus, attention: Option<&RunAttention>) -> (Lifecycle, Attention) {
    let attention = match attention {
        Some(RunAttention::WaitingOnWork(_)) => Attention::Prerequisite,
        Some(RunAttention::WaitingOnYou(_) | RunAttention::WaitingOnEnvironment(_)) => {
            Attention::Waiting
        }
        None => Attention::None,
    };
    match status {
        RunStatus::Queued => (Lifecycle::Queued, attention),
        RunStatus::Running | RunStatus::Pausing => (Lifecycle::Running, attention),
        RunStatus::Paused | RunStatus::Halted | RunStatus::WaitingOnYou => {
            (Lifecycle::Halted, attention)
        }
        RunStatus::Failed => (Lifecycle::Failed, Attention::Failure),
        RunStatus::Succeeded | RunStatus::Cancelled => (Lifecycle::Done, Attention::None),
    }
}

/// The owner records of the lanes' tasks the `stuck-holder` watcher reads: the active, halted and
/// stopped ones (the others hold no lane).
pub(crate) fn owners_of(lanes: &bongos_lanes_model::LanesState) -> Vec<Owner> {
    lanes
        .owners
        .iter()
        .filter_map(|(task, owner)| {
            let state = match owner.state {
                LanesOwnerState::Active => OwnerState::Active,
                LanesOwnerState::Halted => OwnerState::Halted,
                LanesOwnerState::Stopped => OwnerState::Stopped,
                _ => return None,
            };
            Some(Owner {
                task: task.to_string(),
                lane: owner
                    .lane
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_default(),
                state,
                since: rfc3339_ms(&owner.since).unwrap_or(0),
            })
        })
        .collect()
}

/// The bounds of the two waits that state one (D8): `wait.cleanup_tries` for a disk below its
/// floor and `wait.max_resumes` for a usage limit.
#[derive(Debug, Clone, Copy, Default)]
pub struct WaitBounds {
    pub cleanup_tries: Option<u32>,
    pub max_resumes: Option<u32>,
}

fn wait_bounds(cx: &App) -> WaitBounds {
    bongos_unattended::unattended_settings::UnattendedRunsSettings::try_get(cx).map_or_else(
        WaitBounds::default,
        |settings| WaitBounds {
            cleanup_tries: Some(settings.cleanup_tries),
            max_resumes: Some(settings.usage.max_resumes),
        },
    )
}

/// The modification time of `path`, in Unix milliseconds.
fn modified_ms(path: &Path) -> Option<Timestamp> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(modified.duration_since(UNIX_EPOCH).ok()?.as_millis() as Timestamp)
}

/// When `dir` was made (its modification time where the system keeps no birth time), in Unix
/// milliseconds.
fn made_ms(dir: &Path) -> Option<Timestamp> {
    let metadata = std::fs::metadata(dir).ok()?;
    let made = metadata.created().or_else(|_| metadata.modified()).ok()?;
    Some(made.duration_since(UNIX_EPOCH).ok()?.as_millis() as Timestamp)
}

/// The output files of a try, newest last written first.
const OUTPUT_FILES: [&str; 2] = [
    bongos_workflow::runner_claude::STREAM_FILE,
    bongos_workflow::runner_program::STDOUT_FILE,
];

/// The snapshot's nodes of a run: one per running try, with its process, when the try started
/// (its folder was made) and last wrote output, what it waits on, and its uncounted wait with
/// count and bound where one states both (D8): the cleanups of a disk-below-floor wait against
/// `wait.cleanup_tries`, the session resumes of a usage wait against `wait.max_resumes`.
pub fn nodes_of(state: &RunState, attempt: Option<&Path>, bounds: &WaitBounds) -> Vec<Node> {
    state
        .running
        .iter()
        .map(|(key, running)| {
            let dir = attempt.map(|attempt| {
                bongos_workflow::run_view::try_dir(attempt, key, running.try_number)
            });
            let last_output_at = dir.as_ref().and_then(|dir| {
                OUTPUT_FILES
                    .iter()
                    .filter_map(|file| modified_ms(&dir.join(file)))
                    .max()
            });
            let env_wait = state.env_waits.get(&Some(key.clone()));
            let waiting = if state.open_gates.contains_key(key) {
                NodeWaiting::Gate
            } else if env_wait.is_some() {
                NodeWaiting::Environment
            } else {
                NodeWaiting::None
            };
            let uncounted_wait = env_wait.and_then(|wait| match wait.reason {
                FailureReason::DiskBelowFloor => Some(UncountedWait {
                    reason: wait.reason.label().to_string(),
                    count: state.env_cleanups.get(&Some(key.clone())).copied(),
                    bound: bounds.cleanup_tries,
                }),
                FailureReason::UsageLimit => Some(UncountedWait {
                    reason: wait.reason.label().to_string(),
                    count: state.resumes.get(key).copied(),
                    bound: bounds.max_resumes,
                }),
                _ => None,
            });
            Node {
                key: key.to_string(),
                attempt: Some(running.try_number),
                pid: Some(running.pid),
                start_time: i64::try_from(running.pid_start_time).ok(),
                last_output_at,
                try_started_at: dir.as_deref().and_then(made_ms),
                waiting,
                process_gone: false,
                uncounted_wait,
            }
        })
        .collect()
}

/// When the run last made progress: the newest finish of a try that succeeded, as the time its
/// folder was last written. `None` before any try succeeded.
fn progress_at(state: &RunState, attempt: &Path) -> Option<Timestamp> {
    state
        .finished
        .iter()
        .filter(|finished| finished.succeeded())
        .filter_map(|finished| {
            modified_ms(&bongos_workflow::run_view::try_dir(
                attempt,
                &finished.key,
                finished.try_number,
            ))
        })
        .max()
}

/// The active runs of `project` (a failed run stays active until it is closed).
fn observe_runs(
    project: &str,
    dismissed: &BTreeSet<String>,
    bounds: &WaitBounds,
    cx: &App,
) -> Vec<ObservedRun> {
    let Some(engine) = cx.try_global::<WorkflowEngine>() else {
        return Vec::new();
    };
    let active = engine.lifecycle().active_runs();
    let ids: Vec<String> = active
        .into_iter()
        .filter(|run| engine.run_project_id(run).as_deref() == Some(project))
        .collect();
    let lifecycle = engine.lifecycle();
    ids.iter()
        .filter_map(|run| {
            let definition = lifecycle.record(run)?.clone();
            let state = lifecycle.state(run)?;
            let status = RunStatus::of(&state);
            let (lifecycle_state, attention) = lifecycle_of(status, state.attention().as_ref());
            let failure = match &state.ended {
                Some((EndState::Failed, Some(failure))) => Some(Failure {
                    class: failure.class.label().to_string(),
                    reason: failure.reason.label().to_string(),
                    key: failure.key.clone(),
                }),
                _ => None,
            };
            let attempt = lifecycle.current_attempt_dir(run);
            let log_at = attempt
                .as_ref()
                .and_then(|dir| modified_ms(&dir.join(EVENTS_FILE)));
            let nodes = nodes_of(&state, attempt.as_deref(), bounds);
            // The latest agent event: the run log's last write or the newest output of a node, so
            // a streaming agent is not reported as silent.
            let last_event_at = nodes
                .iter()
                .filter_map(|node| node.last_output_at)
                .chain(log_at)
                .max();
            let failed_at = failure.as_ref().and(last_event_at);
            Some(ObservedRun {
                definition,
                lifecycle: lifecycle_state,
                attention,
                failure,
                failed_at,
                // The run log keeps no time per event: the last write of the log is when the event
                // that raised the attention (the newest one) happened.
                attention_since: (attention != Attention::None)
                    .then_some(last_event_at)
                    .flatten(),
                // `started_at` falls back to the record's `created` in the writer.
                started_at: None,
                progress_at: attempt.as_deref().and_then(|dir| progress_at(&state, dir)),
                last_event_at,
                checked: state.finished.iter().any(|finished| finished.succeeded()),
                time_limit_at: None,
                overrun_dismissed: dismissed.contains(run),
                nodes,
            })
        })
        .collect()
}

/// When the run log of the attempt in `attempt_dir` was last written, in Unix milliseconds: the
/// time of its last event, the same across reloads of the run.
fn events_modified(attempt_dir: PathBuf) -> Option<Timestamp> {
    let modified = std::fs::metadata(attempt_dir.join(EVENTS_FILE))
        .ok()?
        .modified()
        .ok()?;
    Some(modified.duration_since(UNIX_EPOCH).ok()?.as_millis() as Timestamp)
}

/// Takes an alert about the environment to the environment handler of unattended runs, on the
/// main thread (through `queue`): a run's or a lane's wait is rechecked now, a location's mounts
/// and floor are read now. They wake nobody; the router keeps their rows and `notices.md` either
/// way. Without a handler (unattended runs are off here) the alert is only logged.
pub(crate) fn hand_environment_alert(queue: &MainQueue, project: &str, row: &AlertRow) {
    log::info!(
        "supervision: environment alert in {project}: {} ({})",
        row.line.text,
        row.line.key
    );
    let project = project.to_string();
    let line = row.line.clone();
    queue.run(move |cx| forward_environment_alert(&project, &line, cx));
}

/// The reason an environment alert gives the handler, from the alert's key: `drive:<name>` is a
/// missing mount, `disk:<name>` and any other a disk below its floor.
pub(crate) fn environment_reason(key: &str) -> FailureReason {
    if key.starts_with("drive:") {
        FailureReason::MountMissing
    } else {
        FailureReason::DiskBelowFloor
    }
}

/// The handler's alert of `line`. A location is named in the line; `path_of` gives its path (a
/// snapshot location's path or a drive's mount). `None` for a line about the whole project or a
/// location with no known path.
pub(crate) fn environment_alert(
    line: &AlertLine,
    path_of: impl Fn(&str) -> Option<PathBuf>,
) -> Option<EnvAlert> {
    let target = match &line.target {
        Target::Run(run) => AlertTarget::Run(run.clone()),
        Target::Lane(lane) => AlertTarget::Lane(lane.clone()),
        Target::Location(name) => AlertTarget::Location(path_of(name)?),
        Target::Project => return None,
    };
    Some(EnvAlert {
        target,
        reason: environment_reason(&line.key),
    })
}

/// The path of the location or drive `name` of `project`, as the snapshot reads them.
fn location_path(observed: &Observed, name: &str) -> Option<PathBuf> {
    observed
        .locations
        .iter()
        .find(|location| location.name == name)
        .map(|location| PathBuf::from(&location.path))
        .or_else(|| {
            observed
                .drives
                .iter()
                .find(|drive| drive.name == name)
                .map(|drive| PathBuf::from(&drive.mount))
        })
}

/// Hands `line` to the environment handler of this process. Main thread.
fn forward_environment_alert(project: &str, line: &AlertLine, cx: &mut App) {
    let Some(handler) = bongos_unattended::env::handler(cx) else {
        log::info!(
            "supervision: no environment handler runs here; {} stays in notices.md",
            line.key
        );
        return;
    };
    let observed = match &line.target {
        Target::Location(_) => EngineSnapshotSource.observe(project, cx),
        _ => Observed::default(),
    };
    let Some(alert) = environment_alert(line, |name| location_path(&observed, name)) else {
        log::info!(
            "supervision: environment alert {} of {project} names nothing the handler checks",
            line.key
        );
        return;
    };
    let task = handler.alert(project, alert, cx);
    let (project, key) = (project.to_string(), line.key.clone());
    cx.spawn(async move |_| match task.await {
        Ok(message) => log::info!("supervision: {key} of {project} checked: {message}"),
        Err(error) => log::warn!("supervision: checking {key} of {project}: {error:#}"),
    })
    .detach();
}

/// Whether a client window shows toasts: a window process is its own client; an engine host
/// shows a desktop notification instead.
pub(crate) struct ProcessPresence {
    pub window: bool,
}

impl ClientPresence for ProcessPresence {
    fn client_attached(&self, _project: &str) -> bool {
        self.window
    }
}

/// The notification event of an alert for the person: an inbox event of the alert's `kind`, keyed
/// by the key of its inbox item.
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

/// The desktop's notifications, through `bongos_notify`. The router calls from a background
/// thread with no `App`, so the events go through a channel to one task on the main thread.
pub(crate) struct SystemDesktop {
    events: mpsc::UnboundedSender<Event>,
}

impl SystemDesktop {
    /// A notifier whose events one foreground task of `cx` hands to `bongos_notify`.
    pub fn new(cx: &mut App) -> Self {
        let (events, mut receiver) = mpsc::unbounded::<Event>();
        cx.spawn(async move |cx| {
            while let Some(event) = receiver.next().await {
                cx.update(|cx| bongos_notify::notify(event, cx));
            }
        })
        .detach();
        Self { events }
    }
}

impl DesktopNotifier for SystemDesktop {
    fn notify(&self, kind: &str, key: &str, title: &str, body: &str) {
        if self
            .events
            .unbounded_send(alert_event(kind, key, title, body))
            .is_err()
        {
            log::warn!("supervision: the main thread stopped taking desktop notifications");
        }
    }
}

/// The sink of one project's fix queue.
struct ProjectSink {
    queue: String,
    sink: Arc<Mutex<Box<dyn StopSink + Send>>>,
}

/// The fix queue the router files watcher stops in (D13), by project: the hosted stop sink
/// (`bongos_lanes::github_host::stop_sink`) made on the main thread from the project's hosted
/// settings each time they are read, only with `[self_healing] enabled` and a queue named. A
/// project with none has self-healing off, so its router routes as before. Filing blocks (the
/// sink may reach a remote authority); the router calls it from its pass, off the UI thread.
#[derive(Default)]
pub(crate) struct HostedFixQueue {
    sinks: Mutex<BTreeMap<String, ProjectSink>>,
    /// The halt and alert triggers of each project, made on every refresh whether or not
    /// self-healing is on.
    triggers: Mutex<BTreeMap<String, Arc<Mutex<Box<dyn StopTriggers + Send>>>>>,
}

impl HostedFixQueue {
    /// Remakes the sink of `project` from its hosted `settings` (`None`: no hosted settings).
    pub fn refresh(&self, project: &str, settings: Option<&HostedSettings>, cx: &mut App) {
        let unattended_approvals = settings.is_some_and(|settings| settings.approvals.unattended);
        let made = settings
            .map(|settings| &settings.self_healing)
            .filter(|self_healing| self_healing.enabled)
            .and_then(|self_healing| {
                let queue = self_healing.queue.clone()?;
                let sink = bongos_lanes::github_host::stop_sink(
                    project,
                    self_healing,
                    unattended_approvals,
                    cx,
                )?;
                Some(ProjectSink {
                    queue,
                    sink: Arc::new(Mutex::new(sink)),
                })
            });
        let triggers = bongos_lanes::github_host::stop_triggers(project, cx);
        self.triggers
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(project.to_string(), Arc::new(Mutex::new(triggers)));
        let mut sinks = self.sinks.lock().unwrap_or_else(|error| error.into_inner());
        match made {
            Some(sink) => {
                sinks.insert(project.to_string(), sink);
            }
            None => {
                sinks.remove(project);
            }
        }
    }

    /// Remakes the sink of every project open here from its hosted settings as last read.
    pub fn refresh_open(&self, cx: &mut App) {
        let projects: Vec<String> = OpenProjectRepos::listed(cx)
            .into_iter()
            .map(|loaded| loaded.repo().location().id.clone())
            .collect();
        for project in projects {
            let settings = bongos_lanes::github_host::last_hosted_settings(&project, cx);
            self.refresh(&project, settings.as_ref(), cx);
        }
    }
}

impl FixQueueFiler for HostedFixQueue {
    fn fix_queue(&self, project: &str) -> Option<String> {
        let sinks = self.sinks.lock().unwrap_or_else(|error| error.into_inner());
        sinks.get(project).map(|sink| sink.queue.clone())
    }

    fn file(&self, project: &str, stop: &StopFacts) -> Result<Filed, HealError> {
        let sink = {
            let sinks = self.sinks.lock().unwrap_or_else(|error| error.into_inner());
            sinks.get(project).map(|sink| sink.sink.clone())
        };
        let Some(sink) = sink else {
            return Err(HealError::SelfHealingOffFor {
                project: project.to_string(),
            });
        };
        let mut sink = sink.lock().unwrap_or_else(|error| error.into_inner());
        sink.file(stop).map_err(HealError::StopRefused)
    }

    fn fire_triggers(&self, project: &str, stop: &StopFacts) -> Result<Vec<StopFired>, HealError> {
        let triggers = {
            let triggers = self
                .triggers
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            triggers.get(project).cloned()
        };
        let Some(triggers) = triggers else {
            return Ok(Vec::new());
        };
        let mut triggers = triggers.lock().unwrap_or_else(|error| error.into_inner());
        triggers.fire(stop).map_err(HealError::StopRefused)
    }
}

/// The inbox item of a supervision notice of `project`: grouped by its run when it is about one.
pub(crate) fn inbox_item(project: &str, alert: &InboxAlert) -> Item {
    let run = alert.target.strip_prefix("run:").map(str::to_string);
    Item {
        version: SUPPORTED_VERSION,
        kind: alert.kind.to_string(),
        created: chrono::DateTime::from_timestamp_millis(alert.at).unwrap_or_default(),
        source: INBOX_SOURCE.to_string(),
        group: run.clone(),
        target: run.map(|run| format!("run:{run}")),
        summary: alert.summary.clone(),
        actions: Vec::new(),
        extra: vec![("project".to_string(), project.to_string())],
        body: alert.body.clone(),
        body_loaded: true,
    }
}

/// Delivers supervision notices into the inbox while it is on; while it is off the notice stays
/// in the alert rows and `notices.md`, which are written anyway.
pub(crate) struct MaildirInbox {
    /// The inbox's root while it is on.
    pub root: Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>,
}

impl InboxSink for MaildirInbox {
    fn deliver(&self, project: &str, item: &InboxAlert) -> Result<(), HealError> {
        let Some(root) = (self.root)() else {
            log::debug!(
                "supervision: the inbox is off; {} of {project} kept in notices.md",
                item.summary
            );
            return Ok(());
        };
        maildir::ensure_layout(&root)
            .and_then(|()| maildir::deliver(&root, &inbox_item(project, item)))
            .map(|_| ())
            .map_err(HealError::InboxDelivery)
    }
}

/// The inbox of the heal wiring `context`: its root as the main thread last read it.
pub(crate) fn context_inbox(context: &Arc<HealContext>) -> Arc<MaildirInbox> {
    let context = context.clone();
    Arc::new(MaildirInbox {
        root: Arc::new(move || context.inbox_root()),
    })
}

/// The router's seams of this process. `window`: this process is a window (its own client);
/// `fix_queue`: where watcher stops are filed while self-healing is on; `hub`: the heal
/// coordinators that answer the healer's alerts and the healing policy.
pub(crate) fn router_seams(
    window: bool,
    context: &Arc<HealContext>,
    fix_queue: Arc<dyn FixQueueFiler>,
    hub: Arc<HealHub>,
) -> RouterSeams {
    RouterSeams {
        project: Arc::new(
            HealPorts::new(context.clone())
                .with_hub(hub)
                .with_fix_queue(fix_queue),
        ),
        presence: Arc::new(ProcessPresence { window }),
        desktop: context.desktop().clone(),
        inbox: Some(context_inbox(context)),
    }
}

/// The state store of `project`'s writer, when this process holds it.
fn store_of(project: &str, cx: &App) -> Option<Arc<dyn RouterStore>> {
    let writer = repo_of(project, cx)?.state()?.writer()?.clone();
    Some(Arc::new(StateWriterStore(writer)))
}

/// The participant this process registered.
pub struct SupervisionWriter(pub Rc<SupervisionParticipant>);

impl Global for SupervisionWriter {}

impl SupervisionWriter {
    pub fn get(cx: &App) -> Option<Rc<SupervisionParticipant>> {
        cx.try_global::<Self>().map(|writer| writer.0.clone())
    }
}

/// Registers the writer participant of supervision (snapshot, watcher host, alert router) over
/// the projects open here, starts it for the projects whose writer this process already holds,
/// and feeds the router from the workflow-run lifecycle events. Once per process; `window`: this
/// process is a window rather than an engine host. `clock` stamps the snapshots.
pub fn init_writer(window: bool, clock: Arc<dyn Clock>, cx: &mut App) {
    if cx.has_global::<SupervisionWriter>() {
        return;
    }
    // The heal coordinators of the held projects answer the router's healer and healing policy;
    // their roll coordinators answer the lanes, `roll:` commands and heal reruns
    // (`crate::roll::roll_wiring`), installed before any lanes are made.
    // The window flag is set before `install`, whose background coordinator build reads it once.
    crate::heal::heal_wiring::HealContext::global(cx).set_window(window);
    crate::install_roll_wiring(cx);
    let context = crate::heal::heal_wiring::install(cx);
    // The fix queue follows the hosted settings: remade each time they are read (and differ).
    let fix_queue = Arc::new(HostedFixQueue::default());
    fix_queue.refresh_open(cx);
    let observed = fix_queue.clone();
    bongos_lanes::github_host::on_hosted_settings(
        Rc::new(move |_, cx| observed.refresh_open(cx)),
        cx,
    );
    // A hosted job keeps a halted lane busy while its run has a heal in flight; `github healing`
    // asks only while self-healing is on, so off nothing is read here.
    bongos_lanes::github_host::set_healing_probe(Rc::new(healing_probe), cx);
    let wiring = RouterWiring {
        seams: router_seams(window, &context, fix_queue, HealHubGlobal::get(cx)),
        store_for: Rc::new(store_of),
    };
    let participant = SupervisionParticipant::new(Arc::new(RealHostPort::for_writer()), clock)
        .with_router(wiring)
        .register(cx);
    cx.set_global(SupervisionWriter(participant.clone()));
    let writers: Vec<String> = OpenProjectRepos::listed(cx)
        .into_iter()
        .map(|loaded| loaded.repo().clone())
        .filter(|repo| repo.state().and_then(|state| state.writer()).is_some())
        .map(|repo| repo.location().id.clone())
        .collect();
    for project in writers {
        participant.started(&project, cx);
    }
    if window {
        crate::router::toast_wiring::attach_open_projects(cx);
    }
    WorkflowEngine::observe(cx, |event, cx| {
        let WorkflowEvent::Changed { run, state, .. } = event;
        if !matches!(
            state,
            RunStatus::Failed | RunStatus::Succeeded | RunStatus::Cancelled
        ) {
            return;
        }
        let (run, state) = (run.clone(), *state);
        // After the engine's publish, like the other observers of run ends.
        cx.defer(move |cx| run_ended(&run, state, cx));
    });
}

/// Whether the heal coordinator of `project` has a heal of any of `runs` in progress; `false`
/// when this process holds no coordinator for it.
pub fn healing_probe(project: &str, runs: &[String], cx: &mut App) -> bool {
    HealHubGlobal::get(cx)
        .coordinator_of::<crate::heal::heal_coordinator::Coordinator>(project)
        .is_some_and(|coordinator| coordinator.heal_in_flight(runs))
}

/// What the router hears of a run that ended as `state`: a halt alert when it failed, and a job
/// notice in every case.
pub fn run_ended(run: &str, state: RunStatus, cx: &mut App) {
    let Some(participant) = SupervisionWriter::get(cx) else {
        return;
    };
    let Some(ended) = ended_run(run, state, cx) else {
        return;
    };
    if let Some((key, text, at)) = &ended.failure {
        // The halt alert files the stop the lane's give-back files for this run: one item.
        if let Some(stop) = bongos_lanes::github_host::run_stop_facts(run, cx) {
            crate::router::notices::record_run_stop(run, stop);
        }
        participant.on_run_failed(&ended.project, run, key, text, *at, cx);
    }
    participant.on_job_ended(&ended.project, run, &ended.text, cx);
}

struct EndedRun {
    project: String,
    text: String,
    /// The failure's key, text and time when the run failed.
    failure: Option<(String, String, Timestamp)>,
}

fn ended_run(run: &str, state: RunStatus, cx: &App) -> Option<EndedRun> {
    let engine = cx.try_global::<WorkflowEngine>()?;
    let project = engine.run_project_id(run)?;
    let lifecycle = engine.lifecycle();
    let workflow = lifecycle
        .record(run)
        .map(|record| record.workflow.clone())
        .unwrap_or_default();
    let text = format!("Run {run} of {workflow} {}", state.label());
    let failure = if state == RunStatus::Failed {
        let ended = lifecycle.state(run).and_then(|state| state.ended);
        let (key, detail) = match ended {
            Some((EndState::Failed, Some(failure))) => {
                let detail = if failure.detail.is_empty() {
                    failure.reason.label().to_string()
                } else {
                    format!("{}: {}", failure.reason.label(), failure.detail)
                };
                (failure.key, detail)
            }
            _ => (String::new(), "no failure recorded".to_string()),
        };
        let at = lifecycle
            .current_attempt_dir(run)
            .and_then(events_modified)
            .unwrap_or_else(|| system_clock()());
        Some((key, format!("{text}: {detail}"), at))
    } else {
        None
    };
    Some(EndedRun {
        project,
        text,
        failure,
    })
}

//! The stop-first rollout: what happens once a person agrees to stop every lane for a change.
//!
//! - Agreement comes only from a person at a window of this process (the keyboard marker) or a
//!   trusted window client; the command-line client is refused and no setting agrees.
//! - Then, as the agreeing person: every lane is asked to stop (`Lanes::stop(LaneTarget::All)`).
//!   A running lane finishes its job first, a lane at a gate waits for its answer, a halted or
//!   paused lane keeps its state and task; no job is killed. A lane that asks for a job meanwhile
//!   is answered stop-first.
//! - When every lane is at rest and the dispatcher's run ended, the ask is `Applied` and the fleet
//!   commit moves to master in one transaction; the dispatcher starts again with the stopped one's
//!   bound and unattended choice; then the heals' rerun rows are worked through.
//! - With no dispatcher running the ask is `Applied` at once: the next start takes the change.
//!
//! Every step is read back from the rows and the dispatcher record, so a crash anywhere resumes
//! without a second stop or start.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use bongos_lanes::{
    Dispatcher, DispatcherRecord, LaneEvent, LaneTarget, Lanes, RecordedBound, StartLanes,
};
use bongos_lanes_model::{Author as LaneAuthor, PickBound, TaskId};
use bongos_project_repo::PeerIdentity;
use bongos_supervision_model::roll::{
    NO_LANE_RUNNING, Restart, RestartBound, WAITING_FOR_A_HELD_JOB,
};
use bongos_work_model::AuthorKind;
use bongos_work_model::commands::Context as WorkContext;
use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::{App, AsyncApp, Task};

use crate::core::roll_error::AGREE_NEEDS_A_WINDOW;
use crate::roll::roll_coordinator::RollCoordinator;

/// Who agrees to a stop.
pub enum Agreement<'a> {
    /// A command run in this process; agrees only when it holds the keyboard marker of a person.
    Keyboard(&'a mut WorkContext),
    /// A request that came over the project's socket, naming its person; agrees only when the
    /// peer is a trusted window client.
    Client {
        person: &'a str,
        peer: &'a PeerIdentity,
    },
}

impl Agreement<'_> {
    /// The person agreeing, or why the agreement is refused. Uses up a keyboard marker.
    pub fn person(self) -> Result<String, String> {
        match self {
            Agreement::Keyboard(context) => {
                let person = context.author.kind() == AuthorKind::Person;
                if person && context.take_attestation().is_some() {
                    Ok(context.author.name.clone())
                } else {
                    Err(AGREE_NEEDS_A_WINDOW.to_string())
                }
            }
            Agreement::Client { person, peer } => {
                if peer.may_attest_person() && !person.trim().is_empty() {
                    Ok(person.to_string())
                } else {
                    Err(AGREE_NEEDS_A_WINDOW.to_string())
                }
            }
        }
    }
}

/// What the rollout drives of the lanes (what it reads of them comes through the engine port).
/// Main thread.
pub trait RolloutLanes {
    /// Asks every lane to stop at its job boundary, as `by`.
    fn stop_all(&self, by: &str, cx: &mut App) -> Result<(), String>;
    /// Starts the dispatcher again with `restart`'s values, as its person.
    fn start(&self, restart: &Restart, cx: &mut App) -> Task<Result<(), String>>;
    /// The lanes' events (`DispatcherEnded`).
    fn events(&self) -> mpsc::UnboundedReceiver<LaneEvent>;
}

/// The lanes of a project as the rollout drives them. It keeps the dispatcher it starts again
/// alive.
pub struct LanesRollout {
    pub lanes: Rc<Lanes>,
    restarted: Rc<RefCell<Option<Dispatcher>>>,
}

impl LanesRollout {
    pub fn new(lanes: Rc<Lanes>) -> Self {
        Self {
            lanes,
            restarted: Rc::default(),
        }
    }

    /// The dispatcher the rollout started again, while it is the last one it started.
    pub fn restarted(&self) -> Option<Dispatcher> {
        self.restarted.borrow().clone()
    }
}

impl RolloutLanes for LanesRollout {
    fn stop_all(&self, by: &str, cx: &mut App) -> Result<(), String> {
        self.lanes
            .stop(LaneTarget::All, LaneAuthor::Person(by.to_string()), cx)
            .map_err(|error| format!("{error:#}"))
    }

    fn start(&self, restart: &Restart, cx: &mut App) -> Task<Result<(), String>> {
        let bound = restart.bound.as_ref().map(|bound| match bound {
            RestartBound::Until(task) => PickBound::Until(TaskId(task.clone())),
            RestartBound::Within(task) => PickBound::Within(TaskId(task.clone())),
        });
        let request = StartLanes {
            bound,
            max_jobs: None,
            unattended: restart.unattended,
            only_kind: None,
            by: LaneAuthor::Person(restart.by.clone()),
        };
        let started = self.lanes.start(request, cx);
        let restarted = self.restarted.clone();
        cx.spawn(async move |_| {
            let started = started.await.map_err(|error| format!("{error:#}"))?;
            if let Some(dispatcher) = started.dispatcher {
                *restarted.borrow_mut() = Some(dispatcher);
            }
            Ok(())
        })
    }

    fn events(&self) -> mpsc::UnboundedReceiver<LaneEvent> {
        self.lanes.subscribe()
    }
}

/// The values the restart keeps from the running dispatcher `record`, for the person `by`.
fn restart_of(record: &DispatcherRecord, by: &str) -> Restart {
    Restart {
        stopped_run: record.run_id.clone(),
        by: by.to_string(),
        bound: record.bound.as_ref().map(|bound| match bound {
            RecordedBound::Until(task) => RestartBound::Until(task.0.clone()),
            RecordedBound::Within(task) => RestartBound::Within(task.0.clone()),
        }),
        unattended: record.unattended.map(|choice| choice.value),
        restarted: false,
    }
}

/// The dispatcher record of the coordinator's project, through the engine port.
fn dispatcher(coordinator: &RollCoordinator) -> Result<Option<DispatcherRecord>, String> {
    coordinator
        .engine()
        .dispatcher(coordinator.project())
        .map_err(|error| error.to_string())
}

/// Whether every lane of the coordinator's project is stopped, halted or paused.
fn at_rest(coordinator: &RollCoordinator) -> Result<bool, String> {
    coordinator
        .engine()
        .lanes_at_rest(coordinator.project())
        .map_err(|error| error.to_string())
}

/// Starts the rollout: it resumes what a crash left half done, then acts on every agreement and
/// every lane event. Dropping the task stops it.
pub(crate) fn install_rollout(
    coordinator: Arc<RollCoordinator>,
    lanes: Rc<dyn RolloutLanes>,
    cx: &mut App,
) -> Task<()> {
    let events = lanes.events().map(|_| ());
    let agreed = coordinator.wakes();
    let mut wakes = futures::stream::select(events, agreed);
    cx.spawn(async move |cx| {
        advance(&coordinator, lanes.as_ref(), true, cx).await;
        while wakes.next().await.is_some() {
            advance(&coordinator, lanes.as_ref(), false, cx).await;
        }
    })
}

async fn advance(
    coordinator: &RollCoordinator,
    lanes: &dyn RolloutLanes,
    resuming: bool,
    cx: &mut AsyncApp,
) {
    if !coordinator.is_enabled() {
        return;
    }
    let rolled = match step(coordinator, lanes, cx).await {
        Ok(rolled) => rolled,
        Err(error) => {
            log::error!(
                "supervision: the rollout of {}: {error}",
                coordinator.project()
            );
            return;
        }
    };
    if (rolled || resuming)
        && let Err(error) = coordinator.rerun_after_rollout()
    {
        log::error!(
            "supervision: the reruns after the rollout of {}: {error}",
            coordinator.project()
        );
    }
}

/// Moves the rollout as far as it goes now. Whether a rollout was applied.
async fn step(
    coordinator: &RollCoordinator,
    lanes: &dyn RolloutLanes,
    cx: &mut AsyncApp,
) -> Result<bool, String> {
    let mut rolled = false;
    loop {
        if let Some(row) = coordinator
            .pending_restart()
            .map_err(|error| error.to_string())?
        {
            let restart = row.restart.clone().unwrap_or_default();
            let record = dispatcher(coordinator)?;
            let ours = record
                .as_ref()
                .is_some_and(|record| record.run_id == restart.stopped_run);
            if ours {
                let started = cx.update(|cx| lanes.start(&restart, cx));
                started.await?;
            }
            // Otherwise a dispatcher started since: nothing to start again.
            coordinator
                .restarted(row.seq)
                .map_err(|error| error.to_string())?;
            rolled = true;
            continue;
        }
        let Some(row) = coordinator
            .agreed_stop()
            .map_err(|error| error.to_string())?
        else {
            return Ok(rolled);
        };
        let by = row.agreed_by().unwrap_or_default().to_string();
        let record = dispatcher(coordinator)?;
        match &row.restart {
            None => match record.filter(|record| record.ended.is_none()) {
                None => {
                    coordinator
                        .applied(row.seq, NO_LANE_RUNNING)
                        .map_err(|error| error.to_string())?;
                    rolled = true;
                }
                Some(record) => {
                    coordinator
                        .stopping(row.seq, restart_of(&record, &by))
                        .map_err(|error| error.to_string())?;
                    cx.update(|cx| lanes.stop_all(&by, cx))?;
                }
            },
            Some(restart) => match record.filter(|record| record.run_id == restart.stopped_run) {
                Some(record) if record.ended.is_none() => {
                    if record.stopped_by.is_none() {
                        // The stop was recorded here but never reached the lanes.
                        cx.update(|cx| lanes.stop_all(&by, cx))?;
                        continue;
                    }
                    if at_rest(coordinator)? {
                        coordinator
                            .waiting(row.seq, WAITING_FOR_A_HELD_JOB)
                            .map_err(|error| error.to_string())?;
                    }
                    return Ok(rolled);
                }
                Some(_) => {
                    if !at_rest(coordinator)? {
                        return Ok(rolled);
                    }
                    coordinator
                        .applied(row.seq, "")
                        .map_err(|error| error.to_string())?;
                    rolled = true;
                }
                None => {
                    // Another dispatcher run started since the stop: the change is in it.
                    coordinator
                        .applied(row.seq, "")
                        .map_err(|error| error.to_string())?;
                    coordinator
                        .restarted(row.seq)
                        .map_err(|error| error.to_string())?;
                    rolled = true;
                }
            },
        }
    }
}

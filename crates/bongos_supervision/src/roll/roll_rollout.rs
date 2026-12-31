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
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use bongos_inbox_model::format::{Item, SUPPORTED_VERSION};
use bongos_lanes::{
    Dispatcher, DispatcherRecord, LaneEvent, LaneTarget, Lanes, RecordedBound, StartLanes,
};
use bongos_lanes_model::{Author as LaneAuthor, LaneState, PickBound, TaskId};
use bongos_project_repo::{PeerIdentity, StateWriter};
use bongos_supervision_model::roll::{
    NO_LANE_RUNNING, RerunRow, Restart, RestartBound, StopRow, WAITING_FOR_A_HELD_JOB,
};
use bongos_work_model::AuthorKind;
use bongos_work_model::commands::Context as WorkContext;
use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::{App, AsyncApp, Task};

use crate::roll::roll_coordinator::{RollCoordinator, RollNotices};

/// Why an agreement from anywhere but a person at a window is refused.
pub const AGREE_NEEDS_A_WINDOW: &str =
    "agreeing to stop every lane needs a person at a bongos window";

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

/// What the rollout drives of the lanes. Main thread.
pub trait RolloutLanes {
    /// The dispatcher record; `None` when no dispatcher was ever started.
    fn dispatcher(&self) -> Result<Option<DispatcherRecord>, String>;
    /// Whether every lane is stopped, halted or paused.
    fn at_rest(&self) -> Result<bool, String>;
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
    fn dispatcher(&self) -> Result<Option<DispatcherRecord>, String> {
        self.lanes
            .parts
            .writer
            .transact(bongos_lanes::dispatcher_record)
            .map_err(|error| format!("{error:#}"))
    }

    fn at_rest(&self) -> Result<bool, String> {
        let status = self.lanes.status().map_err(|error| format!("{error:#}"))?;
        Ok(status.lanes.iter().all(|lane| {
            matches!(
                lane.state,
                LaneState::Stopped | LaneState::Halted | LaneState::Paused
            )
        }))
    }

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
            let record = lanes.dispatcher()?;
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
        let record = lanes.dispatcher()?;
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
                    if lanes.at_rest()? {
                        coordinator
                            .waiting(row.seq, WAITING_FOR_A_HELD_JOB)
                            .map_err(|error| error.to_string())?;
                    }
                    return Ok(rolled);
                }
                Some(_) => {
                    if !lanes.at_rest()? {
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

/// Logs each ask and rerun note.
pub struct LogNotices;

impl RollNotices for LogNotices {
    fn ask(&self, project: &str, row: &StopRow) {
        log::info!("supervision: {}", ask_summary(project, row));
    }

    fn rerun_note(&self, project: &str, row: &RerunRow, note: &str) {
        log::info!(
            "supervision: {project}: {} ({}): {note}",
            row.run,
            row.heal_id
        );
    }

    fn waiting(&self, project: &str, row: &StopRow) {
        log::info!(
            "supervision: {project}: the stop for change {} waits: {}",
            row.seq,
            row.note
        );
    }
}

/// The inbox's source and kind of an ask.
pub const INBOX_SOURCE: &str = "supervision";
pub(crate) const INBOX_KIND_STOP: &str = "roll-stop-first";

fn ask_summary(project: &str, row: &StopRow) -> String {
    format!(
        "{project}: change {} ({}) needs every lane stopped: {}",
        row.seq, row.commit, row.reason
    )
}

/// The inbox item of the ask `row` of `project`.
pub(crate) fn ask_item(project: &str, row: &StopRow) -> Item {
    let mut body = format!(
        "Change {} ({}) needs every lane stopped before it applies: {}\n\
         Until a person agrees every lane keeps taking jobs on the commit before it.\n\
         A stop lets each running lane finish its job; no job is killed.\n\
         A person agrees to the stop from a bongos window.\n",
        row.seq, row.commit, row.reason
    );
    if !row.hand_started.is_empty() {
        body.push_str(&format!(
            "Hand-started runs the stop does not touch: {}\n",
            row.hand_started.join(", ")
        ));
    }
    Item {
        version: SUPPORTED_VERSION,
        kind: INBOX_KIND_STOP.to_string(),
        created: chrono::DateTime::from_timestamp_millis(row.asked_at).unwrap_or_default(),
        source: INBOX_SOURCE.to_string(),
        group: Some(format!("roll:{project}")),
        target: None,
        summary: ask_summary(project, row),
        actions: Vec::new(),
        extra: vec![
            ("project".to_string(), project.to_string()),
            ("change".to_string(), row.seq.to_string()),
        ],
        body,
        body_loaded: true,
    }
}

/// Posts each ask to the inbox once (when it is on), and logs each rerun note.
pub struct InboxNotices {
    pub writer: Arc<StateWriter>,
    /// The inbox's root while it is on.
    pub root: Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>,
}

impl RollNotices for InboxNotices {
    fn ask(&self, project: &str, row: &StopRow) {
        LogNotices.ask(project, row);
        let Some(root) = (self.root)() else {
            return;
        };
        let mark = format!(
            "{}roll-stop/{project}/{}",
            bongos_unattended::inbox_bridge::POSTED_PREFIX,
            row.seq
        );
        let since = row.asked_at.to_string();
        if let Err(error) = bongos_unattended::inbox_bridge::post_once(
            &self.writer,
            &mark,
            &since,
            &root,
            &ask_item(project, row),
        ) {
            log::error!(
                "supervision: posting the ask of change {} to the inbox: {error:#}",
                row.seq
            );
        }
    }

    fn rerun_note(&self, project: &str, row: &RerunRow, note: &str) {
        LogNotices.rerun_note(project, row, note);
    }

    fn waiting(&self, project: &str, row: &StopRow) {
        LogNotices.waiting(project, row);
    }
}

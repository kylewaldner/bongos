//! [`GraphEdits`], the graph edit sink (D4, per-step path): one request is one `graph_edits` field
//! of a finished try. In order: resolve the target project; refuse "graph edits not declared" or
//! "outside the declared scope" with nothing written; read master's definitions; `apply` the
//! batch; make a working copy as the workflow, write the definition ops there and the row
//! `graph/submitted/<change id>` in the run's project state; then land it. The receipt says
//! `Landed` only once 46's landing reported it. A refused, conflicting or check-failed landing
//! is abandoned first, so no working copy remains, and the receipt carries the cause; the engine
//! never retries it. A landing with no verdict is neither: the change stays open and the key held
//! ("landing: no verdict: <reason>") until a later landing of it ends.
//!
//! A run that lands at its end (`land_at = "run-end"`) only stages each field: the batch is
//! checked on master after the run's earlier batches and nothing is written; the receipt gives
//! the ids its creates got. At the run's success end, `before_end` builds one change from the
//! staged batches of the latest try of each key and lands it, idempotent by run (`run_end`).
//! The batches stay in the tries' recorded results and the ids in `GraphEditsStaged`, so the
//! working copy is never the only copy of the run's edits.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use anyhow::{Context as _, Result};
use bongos_graph_model::{ApplyCtx, EditRefusal, GraphEditBatch, GraphOp, apply};
use bongos_project_repo::{
    AbandonRefused, ChangeFilter, ChangeRow, ChangeState, LandMode, LandRequest, LandingEvent,
    LandingRefusal, LandingResult, LandingWait, ProjectRepo, RepoError, TreeRef, WorkingCopy,
};
use bongos_project_repo_model::{ChangeMeta, DefinitionTree};
use bongos_work_model::{Author, new_id};
use bongos_workflow::graph_edits::{
    GraphEditReceipt, GraphEditRequest, GraphEditSink, RUN_END_HANDED_OVER, RUN_END_STOPPED,
    RunEndRequest, SubmittedChange,
};
use bongos_workflow_model::NodeKey;
use bongos_workflow_model::definition::{GraphEditsDecl, LandAt, Scope};
use chrono::{DateTime, Utc};
use futures::FutureExt as _;
use futures::StreamExt as _;
use futures::future::{AbortHandle, Abortable, Shared};
use gpui::{App, AppContext as _, AsyncApp, Task};
use serde_json::json;

use crate::facts::RepoFacts;
use crate::ops_writer::write_ops;

/// The `kv` namespace of the run's project state where `GraphEdits` records its changes.
pub const GRAPH_NAMESPACE: &str = "graph";

/// The key of the row recording the change `change_id` as submitted by the graph edit engine.
pub fn submitted_key(change_id: &str) -> String {
    format!("submitted/{change_id}")
}

/// An open project repository and its title.
#[derive(Clone)]
pub struct OpenProject {
    pub repo: ProjectRepo,
    pub title: String,
}

impl OpenProject {
    pub fn id(&self) -> &str {
        &self.repo.location().id
    }

    /// Whether `name` (a title or an id) names this project.
    pub fn is_named(&self, name: &str) -> bool {
        self.id() == name || self.title == name
    }
}

/// The open project repositories, read when a request comes in.
pub type ProjectList = Rc<dyn Fn(&App) -> Vec<OpenProject>>;

/// The open projects of the app: `OpenProjectRepos` with the title of each one's shown definitions.
pub fn app_projects() -> ProjectList {
    Rc::new(|cx: &App| {
        bongos_work_engine::project_repos::OpenProjectRepos::listed(cx)
            .into_iter()
            .map(|loaded| OpenProject {
                repo: loaded.repo().clone(),
                title: loaded
                    .definitions()
                    .project
                    .as_ref()
                    .map(|project| project.title.clone())
                    .unwrap_or_default(),
            })
            .collect()
    })
}

/// A field whose change is landing now.
#[derive(Clone)]
pub struct PendingLanding {
    pub repo: ProjectRepo,
    pub project_title: String,
    pub change_id: String,
    /// The run's task; empty for a run with no task.
    pub task_id: String,
    /// The change of a run's end (`before_end`): the run shows the wait as its own reason, so
    /// the `graph` needs-you source does not repeat it.
    pub run_end: bool,
    /// Set once the sink asked to abandon the change because its run stopped (a cancel or a
    /// restart): an abandoned landing is then the run's own doing, not a person's.
    pub stopped: Rc<Cell<bool>>,
}

impl PendingLanding {
    /// The line the run view shows under the held key, from the landing's last event.
    pub fn status_line(&self) -> String {
        let project = &self.project_title;
        match self.repo.landing_status(&self.change_id) {
            Some(LandingEvent::Waiting {
                reason: LandingWait::Approval { .. },
                ..
            }) => approval_wait_line(project),
            Some(LandingEvent::Waiting {
                reason: LandingWait::MasterSplit,
                ..
            }) => format!("landing: master is split in {project}"),
            Some(LandingEvent::Waiting { reason, .. }) => format!("landing: {reason}"),
            Some(LandingEvent::Queued { .. }) => {
                format!("landing: in the landing queue of {project}")
            }
            // The landing gave no verdict: the change waits for a later landing of it.
            Some(LandingEvent::Ended { reason }) => format!("landing: no verdict: {reason}"),
            _ => bongos_workflow::graph_edits::LANDING_GRAPH_EDITS.to_string(),
        }
    }

    /// Whether the landing waits for a person's approval.
    pub fn waits_for_approval(&self) -> bool {
        matches!(
            self.repo.landing_status(&self.change_id),
            Some(LandingEvent::Waiting {
                reason: LandingWait::Approval { .. },
                ..
            })
        )
    }
}

/// The status line and needs-you reason of a landing that waits for a person's approval.
pub fn approval_wait_line(project: &str) -> String {
    format!("landing: waits for approval in {project}")
}

/// Why a run-end landing ended when `person` abandoned its change (`project: abandon`) while the
/// run waited at its end.
pub fn landing_abandoned_by(person: &str) -> String {
    format!("landing abandoned by {person}")
}

/// The person at this process, who runs `project: abandon` here: the OS user name, else
/// "a person". 46 records no name with an abandon, so this is the best name the sink has.
pub fn person_name() -> String {
    ["USER", "LOGNAME"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok())
        .find(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "a person".to_string())
}

/// The fields whose change is landing, by run, key and field (empty for a run-end change): two
/// fields of one key landing at once each keep their own entry.
pub type PendingLandings = Rc<RefCell<BTreeMap<(String, NodeKey, String), PendingLanding>>>;

/// The key of a run-end landing in [`PendingLandings`].
pub(crate) const RUN_END_FIELD: &str = "";

/// The run-end landings in flight, by run and attempt: a second `before_end` of an attempt joins
/// the first, and one of a later attempt (after a restart) waits for the earlier attempt's to end
/// before it starts, so two attempts of one run never land at once.
type RunEnds = Rc<RefCell<BTreeMap<(String, u32), Shared<Task<std::result::Result<(), String>>>>>>;

/// The run-end changes `run_stopped` asked to abandon, by run: once the landings of the earlier
/// attempts ended, a later attempt checks whether one landed anyway (it held the landing lock).
type StoppedChanges = Rc<RefCell<BTreeMap<String, Vec<(ProjectRepo, String)>>>>;

/// The graph edit sink.
pub struct GraphEdits {
    projects: ProjectList,
    pending: PendingLandings,
    now: Rc<dyn Fn() -> DateTime<Utc>>,
    ending: RunEnds,
    /// How to drop each run-end landing in flight, by run and attempt (a handover drops them).
    aborts: Rc<RefCell<BTreeMap<(String, u32), AbortHandle>>>,
    stopped: StoppedChanges,
    /// The attempts that found an earlier attempt's change landed after it was stopped, with
    /// the cause: a retry of that attempt fails the same way; only a new attempt lands.
    superseded: Rc<RefCell<BTreeMap<(String, u32), String>>>,
}

impl GraphEdits {
    pub fn new(projects: ProjectList) -> Self {
        Self {
            projects,
            pending: PendingLandings::default(),
            now: Rc::new(Utc::now),
            ending: RunEnds::default(),
            aborts: Rc::default(),
            stopped: StoppedChanges::default(),
            superseded: Rc::default(),
        }
    }

    /// The same sink, reading the time from `now`.
    pub fn with_clock(mut self, now: Rc<dyn Fn() -> DateTime<Utc>>) -> Self {
        self.now = now;
        self
    }

    /// The landings in flight, shared with the needs-you and run view sources.
    pub fn pending(&self) -> PendingLandings {
        self.pending.clone()
    }
}

impl GraphEditSink for GraphEdits {
    fn submit(&self, request: GraphEditRequest, cx: &mut App) -> Task<GraphEditReceipt> {
        let projects = (self.projects)(cx);
        let pending = self.pending.clone();
        let now = (self.now)();
        cx.spawn(async move |cx| {
            let key = (
                request.run_id.clone(),
                request.node.clone(),
                request.field.clone(),
            );
            let receipt = submit(request, &projects, &pending, now, cx).await;
            pending.borrow_mut().remove(&key);
            cx.update(|cx| {
                bongos_work_engine::registry_engine::NeedsYouRegistry::changed(cx);
                bongos_workflow::NodeStatusSources::changed(cx);
            });
            receipt
        })
    }

    fn before_end(
        &self,
        request: RunEndRequest,
        cx: &mut App,
    ) -> Task<std::result::Result<(), String>> {
        let key = (request.run_id.clone(), request.attempt);
        let running = self.ending.borrow().get(&key).cloned();
        if let Some(running) = running {
            return cx.spawn(async move |_| running.await);
        }
        let earlier: Vec<_> = self
            .ending
            .borrow()
            .iter()
            .filter(|((run, attempt), _)| *run == key.0 && *attempt < key.1)
            .map(|(_, landing)| landing.clone())
            .collect();
        let projects = (self.projects)(cx);
        let pending = self.pending.clone();
        let now = (self.now)();
        let ending = self.ending.clone();
        let aborts = self.aborts.clone();
        let stopped = self.stopped.clone();
        let superseded = self.superseded.clone();
        let ended = key.clone();
        let (abort, registration) = AbortHandle::new_pair();
        let landing = cx
            .spawn(async move |cx| {
                let landing = async {
                    // An earlier attempt's landing ends first (`run_stopped` abandoned its change).
                    for landing in earlier {
                        landing.await.ok();
                    }
                    // One that held the landing lock may have landed all the same: this attempt's
                    // batches were staged without it, so no second change is built on top.
                    if let Some(cause) = superseded_cause(&request, &stopped, &superseded) {
                        return Err(cause);
                    }
                    if request.verified.is_some() {
                        crate::rebalance_land::run(request, &projects, &pending, now, cx).await
                    } else {
                        run_end(request, &projects, &pending, now, cx).await
                    }
                };
                // A handover drops the landing here, leaving the change to the other process; it
                // removed this landing's entries itself, and a later landing of the run (the run
                // came back) may stand under the same key.
                let Ok(result) = Abortable::new(landing, registration).await else {
                    return Err(RUN_END_HANDED_OVER.to_string());
                };
                ending.borrow_mut().remove(&ended);
                aborts.borrow_mut().remove(&ended);
                cx.update(|cx| {
                    bongos_work_engine::registry_engine::NeedsYouRegistry::changed(cx);
                    bongos_workflow::NodeStatusSources::changed(cx);
                });
                result
            })
            .shared();
        self.ending
            .borrow_mut()
            .insert(key.clone(), landing.clone());
        self.aborts.borrow_mut().insert(key, abort);
        cx.spawn(async move |_| landing.await)
    }

    /// Abandons every change still landing for the run, per step or at its end: their waits end
    /// with the change abandoned. A change 46 no longer lets go (it holds the landing lock or
    /// landed) is left to its landing; a later attempt of the run that reaches its end finds it
    /// landed and fails instead of building a second change. A run-end landing still building its
    /// change finds the attempt no longer current (`RunEndRequest::current`) and abandons it
    /// before it lands.
    fn run_stopped(&self, run_id: &str, cx: &mut App) {
        let open: Vec<PendingLanding> = self
            .pending
            .borrow()
            .iter()
            .filter(|((run, _, _), _)| run == run_id)
            .map(|(_, landing)| landing.clone())
            .collect();
        for landing in open {
            landing.stopped.set(true);
            if landing.run_end {
                self.stopped
                    .borrow_mut()
                    .entry(run_id.to_string())
                    .or_default()
                    .push((landing.repo.clone(), landing.change_id.clone()));
            }
            let task = landing.repo.abandon(&landing.change_id, cx);
            let change_id = landing.change_id.clone();
            cx.background_spawn(async move {
                if let Err(error) = task.await {
                    log::warn!("graph edits: change {change_id} of a stopped run stays: {error}");
                }
            })
            .detach();
        }
    }

    /// Drops the run's run-end landings in this process without touching their change: the
    /// process the run was handed to re-enters `before_end` and lands it (path (a) or (b)), or
    /// abandons and rebuilds a change never asked to land (path (c)).
    fn run_handed_over(&self, run_id: &str, _cx: &mut App) {
        let keys: Vec<(String, u32)> = self
            .aborts
            .borrow()
            .keys()
            .filter(|(run, _)| run == run_id)
            .cloned()
            .collect();
        for key in keys {
            if let Some(abort) = self.aborts.borrow_mut().remove(&key) {
                abort.abort();
            }
            self.ending.borrow_mut().remove(&key);
        }
        self.pending
            .borrow_mut()
            .retain(|(run, _, _), landing| run != run_id || !landing.run_end);
        self.stopped.borrow_mut().remove(run_id);
    }
}

/// When an earlier attempt of the request's run was stopped while its run-end change held the
/// landing lock and that change landed all the same: the cause this attempt fails with, also on
/// a retry of it. Only a new attempt (`workflow: restart`, which reruns every node on the master
/// that holds those edits) lands again.
fn superseded_cause(
    request: &RunEndRequest,
    stopped: &StoppedChanges,
    superseded: &Rc<RefCell<BTreeMap<(String, u32), String>>>,
) -> Option<String> {
    let key = (request.run_id.clone(), request.attempt);
    if let Some(cause) = superseded.borrow().get(&key) {
        return Some(cause.clone());
    }
    let changes = stopped
        .borrow_mut()
        .remove(&request.run_id)
        .unwrap_or_default();
    let landed = changes.into_iter().find(|(repo, change_id)| {
        !request.earlier_changes.contains(change_id)
            && repo
                .change(change_id)
                .ok()
                .flatten()
                .is_some_and(|row| row.state == ChangeState::Landed)
    })?;
    let cause = format!(
        "the graph edits of an earlier attempt of the run landed as change {} after it was \
         stopped; workflow: restart re-runs every node",
        landed.1
    );
    superseded.borrow_mut().insert(key, cause.clone());
    Some(cause)
}

fn refused(cause: impl Into<String>) -> GraphEditReceipt {
    GraphEditReceipt::Refused {
        change: None,
        cause: cause.into(),
    }
}

/// What picking a batch's project reads of its run.
struct RunFacts<'a> {
    scope: Scope,
    decl: Option<&'a GraphEditsDecl>,
    run_project: Option<&'a str>,
    run_task: &'a str,
}

impl<'a> RunFacts<'a> {
    fn of(request: &'a GraphEditRequest) -> Self {
        Self {
            scope: request.scope(),
            decl: request.decl.as_ref(),
            run_project: request.run_project.as_deref(),
            run_task: &request.run_task,
        }
    }

    fn of_end(request: &'a RunEndRequest) -> Self {
        Self {
            scope: request.scope(),
            decl: request.decl.as_ref(),
            run_project: request.run_project.as_deref(),
            run_task: &request.run_task,
        }
    }
}

/// Picks the project the batch edits, before anything is read: the batch's `project` (a title
/// or an id), else the run's. Under `projects` it must be one of the declared projects; under
/// `own-subtree` and `own-project` it must be the run's own.
fn target_project(
    run: &RunFacts<'_>,
    batch: &GraphEditBatch,
    projects: &[OpenProject],
) -> std::result::Result<OpenProject, String> {
    let scope = run.scope;
    let run_project = run
        .run_project
        .and_then(|id| projects.iter().find(|project| project.id() == id));
    let outside = |name: &str| {
        EditRefusal::OutsideScope {
            task: format!("project {name}"),
            scope,
            run_task: run.run_task.to_string(),
            project: run.run_project.unwrap_or_default().to_string(),
        }
        .to_string()
    };
    let named = |name: &str| -> std::result::Result<OpenProject, String> {
        let mut found = projects.iter().filter(|project| project.is_named(name));
        match (found.next(), found.next()) {
            (Some(project), None) => Ok(project.clone()),
            (Some(_), Some(_)) => Err(format!("project name {name} is ambiguous")),
            (None, _) => Err(outside(name)),
        }
    };
    match scope {
        Scope::None => Err(EditRefusal::NotDeclared.to_string()),
        Scope::OwnSubtree | Scope::OwnProject => {
            let run_project = run_project
                .ok_or_else(|| "the run's project is not an open project repository".to_string())?;
            match &batch.project {
                Some(name) if !run_project.is_named(name) => Err(outside(name)),
                _ => Ok(run_project.clone()),
            }
        }
        Scope::Projects => {
            let target = match &batch.project {
                Some(name) => named(name)?,
                None => run_project.cloned().ok_or_else(|| {
                    "the run's project is not an open project repository".to_string()
                })?,
            };
            let declared = run.decl.is_some_and(|decl| {
                decl.projects
                    .iter()
                    .any(|name| target.is_named(&name.value))
            });
            if declared {
                Ok(target)
            } else {
                Err(outside(&target.title))
            }
        }
    }
}

/// The subject of the change: "graph: <n> created, <m> changed by <workflow>".
fn subject(batch: &GraphEditBatch, touched: usize, workflow: &str) -> String {
    let created = batch
        .ops
        .iter()
        .filter(|op| matches!(op, GraphOp::Create { .. }))
        .count();
    let changed = touched.saturating_sub(created);
    format!("graph: {created} created, {changed} changed by {workflow}")
}

/// The batch as TOML for the change's body; JSON when TOML cannot hold it.
fn body(batch: &GraphEditBatch) -> String {
    toml::to_string(batch)
        .unwrap_or_else(|_| serde_json::to_string_pretty(batch).unwrap_or_default())
}

/// `run-<short id>-<step>`: the name of a working copy of run `run_id` at `step` before
/// [`working_copy`] makes it free.
pub(crate) fn copy_base(run_id: &str, step: &str) -> String {
    let short: String = run_id
        .chars()
        .rev()
        .filter(char::is_ascii_alphanumeric)
        .take(8)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("run-{short}-{step}")
}

/// Whether `name` is a working copy name [`working_copy`] gives for `base`: `base` itself, or
/// `base` with a `-<n>` it was made free with.
pub(crate) fn named_after(name: &str, base: &str) -> bool {
    match name.strip_prefix(base) {
        Some("") => true,
        Some(rest) => rest
            .strip_prefix('-')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|byte| byte.is_ascii_digit())),
        None => false,
    }
}

/// `run-<short id>-<step>`, made free with `-2`, `-3` and on when an earlier copy kept the name.
pub(crate) async fn working_copy(
    repo: &ProjectRepo,
    run_id: &str,
    step: &str,
    author: &Author,
    now: DateTime<Utc>,
) -> Result<WorkingCopy> {
    working_copy_named(repo, &copy_base(run_id, step), author, now).await
}

/// A working copy named `base`, made free with `-2`, `-3` and on when an earlier copy kept the
/// name.
pub(crate) async fn working_copy_named(
    repo: &ProjectRepo,
    base: &str,
    author: &Author,
    now: DateTime<Utc>,
) -> Result<WorkingCopy> {
    let prefix = repo.land_options().branch_prefix;
    let mut last = None;
    for attempt in 1..=20 {
        let name = if attempt == 1 {
            base.to_string()
        } else {
            format!("{base}-{attempt}")
        };
        match repo.create_working_copy(&name, &prefix, author, now).await {
            Ok(copy) => return Ok(copy),
            // An earlier copy of the same step kept the name: take the next one.
            // `downcast_ref` sees the value through `.context` layers, but not through `{e:#}`
            // text. On this path `create_working_copy` and `create_working_copy_as` add no
            // context around it, so the typed error arrives as the root.
            Err(error)
                if matches!(
                    error.downcast_ref::<RepoError>(),
                    Some(RepoError::WorkingCopyExists { .. })
                ) =>
            {
                last = Some(error);
            }
            Err(error) => return Err(error),
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("no free working copy name for {base}")))
}

/// The step part of the working copy name of `key`'s change: the node, then each fan-out level
/// and a pass after the first, so fan-out siblings making their copies at once never race for
/// one name.
fn copy_step(key: &NodeKey) -> String {
    let mut step = key.node.clone();
    for (fan, index) in &key.branch {
        step.push_str(&format!("-{fan}-{index}"));
    }
    if key.pass > 1 {
        step.push_str(&format!("-pass-{}", key.pass));
    }
    step
}

/// What `graph/submitted/<change id>` says of the change's run.
pub(crate) struct SubmittedRow<'a> {
    pub(crate) run_id: &'a str,
    pub(crate) node: &'a str,
    pub(crate) decl: Option<&'a GraphEditsDecl>,
    pub(crate) definition_hash: &'a str,
    pub(crate) layer: &'a str,
    /// What a per-step submission is of; `None` for a run-end change.
    pub(crate) submission: Option<StepSubmission<'a>>,
}

/// The node key, run attempt and output field a per-step change was submitted for, with the ids
/// its creates got: what a re-submission of the field matches, and what it records when the
/// change landed already.
pub(crate) struct StepSubmission<'a> {
    pub(crate) key: &'a NodeKey,
    pub(crate) attempt: u32,
    pub(crate) field: &'a str,
    pub(crate) created: &'a BTreeMap<String, String>,
}

impl<'a> SubmittedRow<'a> {
    fn of(request: &'a GraphEditRequest, created: &'a BTreeMap<String, String>) -> Self {
        Self {
            run_id: &request.run_id,
            node: &request.node.node,
            decl: request.decl.as_ref(),
            definition_hash: &request.definition_hash,
            layer: &request.layer,
            submission: Some(StepSubmission {
                key: &request.node,
                attempt: request.attempt,
                field: &request.field,
                created,
            }),
        }
    }
}

/// The `graph/submitted` row of `change_id` in `run_repo`, `None` when it has none. A state that
/// cannot be read is an error, never "no row".
pub(crate) fn submitted_row(
    run_repo: &ProjectRepo,
    change_id: &str,
) -> std::result::Result<Option<toml::Value>, String> {
    run_repo
        .state()
        .context("the run's project state is not open")
        .and_then(|state| {
            state.read(|read| read.kv(GRAPH_NAMESPACE).get(&submitted_key(change_id)))
        })
        .map_err(|error| format!("reading the submitted row of change {change_id}: {error:#}"))
}

/// Whether `row` (a `graph/submitted` row) records a per-step submission of exactly the key,
/// attempt and field of `request`.
fn submitted_as(row: &toml::Value, request: &GraphEditRequest) -> bool {
    let key = request.node.to_string();
    row.get("key").and_then(toml::Value::as_str) == Some(key.as_str())
        && row.get("attempt").and_then(toml::Value::as_integer) == Some(i64::from(request.attempt))
        && row.get("field").and_then(toml::Value::as_str) == Some(request.field.as_str())
}

/// The ids by ref the creates of the change of `row` got, as its submission recorded them.
fn row_created(row: &toml::Value) -> BTreeMap<String, String> {
    row.get("created")
        .and_then(toml::Value::as_table)
        .map(|created| {
            created
                .iter()
                .filter_map(|(name, id)| Some((name.clone(), id.as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

/// Writes `graph/submitted/<change id>` in the run's project state.
pub(crate) fn write_submitted_row(
    run_repo: &ProjectRepo,
    change_id: &str,
    request: SubmittedRow<'_>,
    target: &str,
) -> Result<()> {
    let writer = run_repo
        .state()
        .and_then(|state| state.writer())
        .context("the run's project is open in another bongos process")?;
    let decl_digest = request.decl.map(|decl| decl.digest()).unwrap_or_default();
    let mut row = json!({
        "run_id": request.run_id,
        "node": request.node,
        "target_project": target,
        "decl_digest": decl_digest,
        "definition_hash": request.definition_hash,
        "layer": request.layer,
    });
    if let Some(submission) = request.submission {
        row["key"] = json!(submission.key.to_string());
        row["attempt"] = json!(submission.attempt);
        row["field"] = json!(submission.field);
        row["created"] = json!(submission.created);
    }
    let value: toml::Value =
        toml::Value::try_from(row).context("the submitted row is not a TOML value")?;
    writer.transact(|tx| tx.kv(GRAPH_NAMESPACE).put(&submitted_key(change_id), value))
}

/// The cause of a landing that did not land.
pub(crate) fn landing_cause(result: &Result<LandingResult>) -> String {
    match result {
        Ok(LandingResult::Refused { reasons }) => reasons
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("; "),
        Ok(LandingResult::Conflict { files }) => format!("conflict in {}", files.join(", ")),
        Ok(LandingResult::NoVerdict { reason }) => format!("no verdict: {reason}"),
        Ok(LandingResult::Abandoned) => bongos_project_repo::LANDING_ABANDONED.to_string(),
        Ok(LandingResult::NotRequested | LandingResult::Checked { .. }) => {
            "the landing did not run".to_string()
        }
        Ok(LandingResult::Landed { .. }) => String::new(),
        Err(error) => format!("{error:#}"),
    }
}

/// The next end of a landing of `change_id` heard on `events`, as a landing result: an end with
/// no verdict (or a failed landing) is `NoVerdict`, an abandoned change `Abandoned`.
pub(crate) async fn next_end(
    events: &mut futures::channel::mpsc::UnboundedReceiver<(String, LandingEvent)>,
    change_id: &str,
) -> Result<LandingResult> {
    while let Some((id, event)) = events.next().await {
        if id != change_id {
            continue;
        }
        match landing_end(event) {
            Some(result) => return Ok(result),
            None => continue,
        }
    }
    Err(anyhow::anyhow!("the landing events of the project ended"))
}

/// The landing result a landing event ends with; `None` for an event of a landing that goes on.
fn landing_end(event: LandingEvent) -> Option<LandingResult> {
    match event {
        LandingEvent::Landed { commit } => Some(LandingResult::Landed { commit }),
        LandingEvent::Refused { reasons } => Some(LandingResult::Refused {
            reasons: reasons.into_iter().map(LandingRefusal::relayed).collect(),
        }),
        LandingEvent::Conflict { files } => Some(LandingResult::Conflict { files }),
        LandingEvent::Ended { .. }
            if bongos_project_repo::LandingEnd::of_event(&event)
                == Some(bongos_project_repo::LandingEnd::Abandoned) =>
        {
            Some(LandingResult::Abandoned)
        }
        LandingEvent::Ended { reason } => Some(LandingResult::NoVerdict {
            reason: bongos_project_repo::LandingWait::relayed(reason),
        }),
        LandingEvent::Queued { .. } | LandingEvent::Checking | LandingEvent::Waiting { .. } => None,
    }
}

/// Abandons `change_id`, so no working copy remains. A refusal to abandon is logged.
pub(crate) async fn abandon(repo: &ProjectRepo, change_id: &str, cx: &mut AsyncApp) {
    let task = cx.update(|cx| repo.abandon(change_id, cx));
    if let Err(error) = task.await {
        log::error!("graph edits: abandoning change {change_id}: {error}");
    }
}

/// Master's definitions of `target`, with its live facts.
async fn master(
    target: &OpenProject,
    cx: &mut AsyncApp,
) -> std::result::Result<(DefinitionTree, RepoFacts), String> {
    let repo = &target.repo;
    let tree = async {
        let commit = repo.shown_commit().await?;
        cx.update(|cx| repo.definition_tree(TreeRef::Commit(commit), cx))
            .await
    }
    .await
    .map_err(|error| format!("reading the definitions of {}: {error:#}", target.title))?;
    let ids: Vec<String> = tree
        .nodes()
        .iter()
        .map(|node| node.definition.id.clone())
        .collect();
    let live = repo
        .live_facts_for(&ids)
        .map_err(|error| format!("reading the live facts of {}: {error:#}", target.title))?;
    let facts = RepoFacts {
        live,
        files: repo.location().files.clone(),
    };
    Ok((tree, facts))
}

/// Lands the change `change_id` of `repo` with `meta` and awaits its end: a landing with no
/// verdict (or one already running) is waited through until a later landing of it ends. While it
/// lands, every landing event of the change refreshes the views that show it.
pub(crate) async fn land_change(
    repo: &ProjectRepo,
    change_id: &str,
    meta: ChangeMeta,
    cx: &mut AsyncApp,
) -> Result<LandingResult> {
    land_change_with(repo, change_id, meta, NoVerdictPolicy::AwaitLater, cx).await
}

/// What [`land_change_with`] does with a landing that ends with no verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoVerdictPolicy {
    /// Waits until a later landing of the change (by `c` or a stamp change) ends.
    AwaitLater,
    /// Lands it again, up to this many landings in all, then gives the last no verdict back.
    /// A landing already running elsewhere is awaited, and its end counts as one landing.
    Retry(usize),
}

/// [`land_change`], with `policy` deciding what a landing with no verdict does.
pub(crate) async fn land_change_with(
    repo: &ProjectRepo,
    change_id: &str,
    meta: ChangeMeta,
    policy: NoVerdictPolicy,
    cx: &mut AsyncApp,
) -> Result<LandingResult> {
    let mut events = repo.landing_events();
    let watched = change_id.to_string();
    let watch = cx.spawn(async move |cx| {
        while let Some((change_id, _)) = events.next().await {
            if change_id == watched {
                cx.update(|cx| {
                    bongos_work_engine::registry_engine::NeedsYouRegistry::changed(cx);
                    bongos_workflow::NodeStatusSources::changed(cx);
                });
            }
        }
    });
    let land = |meta: ChangeMeta| LandRequest {
        meta,
        mode: LandMode::Land,
    };
    let result = match policy {
        NoVerdictPolicy::AwaitLater => {
            // Taken before the landing starts, so no end of a later landing of the change is
            // missed.
            let mut ends = repo.landing_events();
            let mut result = cx.update(|cx| repo.land(change_id, land(meta), cx)).await;
            // No verdict (or another landing of it runs) is neither landed nor refused: the
            // change stays open and the wait goes on, until a later landing of it (by `c` or a
            // stamp change) ends.
            while let Ok(LandingResult::NoVerdict { .. }) = &result {
                result = next_end(&mut ends, change_id).await;
            }
            result
        }
        NoVerdictPolicy::Retry(landings) => {
            let mut result = Ok(LandingResult::NoVerdict {
                reason: bongos_project_repo::LandingWait::relayed(
                    "the landing did not run".to_string(),
                ),
            });
            for _ in 0..landings.max(1) {
                // Taken before each landing starts, so only an end after it is heard.
                let mut ends = repo.landing_events();
                result = cx
                    .update(|cx| repo.land(change_id, land(meta.clone()), cx))
                    .await;
                if matches!(
                    &result,
                    Ok(LandingResult::NoVerdict {
                        reason: bongos_project_repo::LandingWait::AlreadyLanding
                    })
                ) {
                    result = next_end(&mut ends, change_id).await;
                }
                if !matches!(&result, Ok(LandingResult::NoVerdict { .. })) {
                    break;
                }
            }
            result
        }
    };
    drop(watch);
    result
}

/// The author of a change of `workflow`'s run `run_id` at `step`.
pub(crate) fn workflow_author(workflow: &str, run_id: &str, step: &str) -> Author {
    let mut author = Author::workflow(workflow.to_string());
    author.run = Some(run_id.to_string());
    author.step = Some(step.to_string());
    author
}

async fn submit(
    mut request: GraphEditRequest,
    projects: &[OpenProject],
    pending: &PendingLandings,
    now: DateTime<Utc>,
    cx: &mut AsyncApp,
) -> GraphEditReceipt {
    let mut batch: GraphEditBatch = match serde_json::from_value(request.batch.clone()) {
        Ok(batch) => batch,
        Err(error) => return refused(format!("invalid graph edits: {error}")),
    };
    let target = match target_project(&RunFacts::of(&request), &batch, projects) {
        Ok(target) => target,
        Err(cause) => return refused(cause),
    };
    if request.land_at == LandAt::RunEnd {
        return stage(&request, batch, &target, projects, cx).await;
    }
    let project_id = target.id().to_string();
    batch.project = Some(project_id.clone());
    let repo = target.repo.clone();
    let run_repo = run_repo(request.run_project.as_deref(), projects, &repo);
    match let_go_of_earlier_submissions(&repo, &run_repo, &request, pending, cx).await {
        Ok(None) => {}
        // It landed before the engine recorded it: recorded now, never applied a second time.
        Ok(Some(landed)) => {
            return GraphEditReceipt::Landed {
                project: project_id,
                change_id: landed.change_id,
                commit: landed.commit,
                created: landed.created,
            };
        }
        Err(cause) => return refused(cause),
    }

    let (tree, facts) = match master(&target, cx).await {
        Ok(master) => master,
        Err(cause) => return refused(cause),
    };
    let new_task_id = || new_id();
    let ctx = ApplyCtx {
        project_id: project_id.clone(),
        run_task: request.run_task.clone(),
        scope: request.scope(),
        live: &facts,
        new_id: &new_task_id,
        refs: &request.refs,
        edge_scope: crate::edge_scope::edge_scope(),
    };
    let applied = match apply(&tree, &batch, &ctx) {
        Ok(applied) => applied,
        Err(refusal) => return refused(refusal.to_string()),
    };
    let created: BTreeMap<String, String> = applied.created.iter().cloned().collect();

    let author = workflow_author(&request.workflow, &request.run_id, &request.node.node);
    let step = copy_step(&request.node);
    let copy = match working_copy(&repo, &request.run_id, &step, &author, now).await {
        Ok(copy) => copy,
        Err(error) => return refused(format!("making the working copy: {error:#}")),
    };
    let change = SubmittedChange {
        project: project_id.clone(),
        change_id: copy.change_id.clone(),
    };
    let refuse_change = |cause: String| GraphEditReceipt::Refused {
        change: Some(change.clone()),
        cause,
    };
    let staged = write_ops(&copy.path, &applied.ops).and_then(|()| {
        write_submitted_row(
            &run_repo,
            &copy.change_id,
            SubmittedRow::of(&request, &created),
            &project_id,
        )
    });
    if let Err(error) = staged {
        abandon(&repo, &copy.change_id, cx).await;
        return refuse_change(format!("{error:#}"));
    }

    let landing = PendingLanding {
        repo: repo.clone(),
        project_title: target.title.clone(),
        change_id: copy.change_id.clone(),
        task_id: request.run_task.clone(),
        run_end: false,
        stopped: Rc::default(),
    };
    pending.borrow_mut().insert(
        (
            request.run_id.clone(),
            request.node.clone(),
            request.field.clone(),
        ),
        landing,
    );
    // Landed only once the record names it, so a crash in between always finds it as submitted.
    if let Err(cause) = request.tell_submitted(change.clone()).await {
        abandon(&repo, &copy.change_id, cx).await;
        return refuse_change(cause);
    }

    let meta = ChangeMeta {
        body: body(&batch),
        ..ChangeMeta::new(
            subject(&batch, applied.touched.len(), &request.workflow),
            author,
        )
    };
    match land_change(&repo, &copy.change_id, meta, cx).await {
        Ok(LandingResult::Landed { commit }) => GraphEditReceipt::Landed {
            project: project_id,
            change_id: copy.change_id,
            commit,
            created,
        },
        // Abandoned by a person: whoever abandoned it removes what is left of it.
        Ok(LandingResult::Abandoned) => {
            refuse_change(bongos_project_repo::LANDING_ABANDONED.to_string())
        }
        other => {
            let cause = landing_cause(&other);
            abandon(&repo, &copy.change_id, cx).await;
            refuse_change(cause)
        }
    }
}

/// Before a node's field is submitted again (a resume after a crash left its key interrupted
/// while its change was open or asked to land, and no landing of it runs now), every earlier
/// change submitted for exactly the same key (node, branch and pass), attempt and field that is
/// still open or requested is abandoned, so one submission never leaves two changes; so is an
/// open change of the key's working copy name with no submitted row (a crash between making the
/// copy and writing its row). One that holds the landing lock is waited for.
///
/// One of them that landed (before the crash, with its landing never recorded, or while it was
/// waited for) is the submission's landing: it is given back, and the batch is not applied a
/// second time. A landed change counts only when the record names it as submitted since the
/// key's last finish ([`GraphEditRequest::submitted_since_finish`]), landed or not, so a landing of
/// an earlier finished try (a retry of the step) is never taken again, while one of a try rerun
/// after a crash is. A change of another key, attempt or field (a loop's next pass, a fan-out
/// sibling, a restart) is never touched. A run state that cannot be read refuses.
async fn let_go_of_earlier_submissions(
    repo: &ProjectRepo,
    run_repo: &ProjectRepo,
    request: &GraphEditRequest,
    pending: &PendingLandings,
    cx: &mut AsyncApp,
) -> std::result::Result<Option<LandedEarlier>, String> {
    let list = |state: Option<ChangeState>| {
        let filter = ChangeFilter {
            run: Some(request.run_id.clone()),
            state,
            ..ChangeFilter::default()
        };
        repo.changes(&filter)
            .map_err(|error| format!("listing the run's changes: {error:#}"))
    };
    let of_step = |row: &ChangeRow| {
        row.author.step.as_deref() == Some(request.node.node.as_str())
            && !pending
                .borrow()
                .values()
                .any(|landing| landing.change_id == row.change_id)
    };

    // Landed before the try finished: only a change the record names as submitted since the key's
    // last finish, so a landing of a finished try (a retry of the step) is never taken again.
    for row in list(Some(ChangeState::Landed))? {
        if !of_step(&row) || !request.submitted_since_finish.contains(&row.change_id) {
            continue;
        }
        let Some(submitted) = submitted_row(run_repo, &row.change_id)? else {
            continue;
        };
        if submitted_as(&submitted, request) {
            return Ok(Some(LandedEarlier {
                commit: row.commit.clone().unwrap_or_default(),
                change_id: row.change_id,
                created: row_created(&submitted),
            }));
        }
    }

    let base = copy_base(&request.run_id, &copy_step(&request.node));
    let mut earlier = Vec::new();
    for row in list(None)? {
        if !of_step(&row) {
            continue;
        }
        let ours = match submitted_row(run_repo, &row.change_id)? {
            Some(submitted) => submitted_as(&submitted, request).then_some(submitted),
            // A crash between making the key's working copy and writing its row left it open.
            None if row.state == ChangeState::Open && named_after(&row.name, &base) => {
                Some(toml::Value::Table(toml::Table::new()))
            }
            None => None,
        };
        if let Some(submitted) = ours {
            earlier.push((row.change_id, submitted));
        }
    }
    for (id, submitted) in earlier {
        let mut events = repo.landing_events();
        loop {
            let task = cx.update(|cx| repo.abandon(&id, cx));
            match task.await {
                Ok(()) | Err(AbandonRefused::Unknown(_)) => break,
                // Its landing ended as landed while it was waited for: its edits are in master,
                // so that landing is the submission's.
                Err(AbandonRefused::Landed { commit }) => {
                    return Ok(Some(LandedEarlier {
                        change_id: id,
                        commit,
                        created: row_created(&submitted),
                    }));
                }
                // It holds the landing lock: its landing ends first, then it is let go of.
                Err(AbandonRefused::Landing) => {
                    next_end(&mut events, &id)
                        .await
                        .map_err(|error| format!("{error:#}"))?;
                }
                Err(AbandonRefused::Failed(error)) => {
                    return Err(format!("abandoning the earlier change {id}: {error}"));
                }
            }
        }
    }
    Ok(None)
}

/// An earlier change of the same submission that landed: its commit and the ids its creates got.
struct LandedEarlier {
    change_id: String,
    commit: String,
    created: BTreeMap<String, String>,
}

/// The repository of the run's project, else `fallback`.
pub(crate) fn run_repo(
    run_project: Option<&str>,
    projects: &[OpenProject],
    fallback: &ProjectRepo,
) -> ProjectRepo {
    run_project
        .and_then(|id| projects.iter().find(|project| project.id() == id))
        .map(|project| project.repo.clone())
        .unwrap_or_else(|| fallback.clone())
}

/// The refs the creates of `batch` name.
fn create_refs(batch: &GraphEditBatch) -> BTreeSet<String> {
    batch
        .ops
        .iter()
        .filter_map(|op| match op {
            GraphOp::Create { reference, .. } => reference.clone(),
            _ => None,
        })
        .collect()
}

/// A run that lands at its end: checks `batch` on master after the batches staged before it, in
/// the project they all edit, and stages it with the ids its creates got. Nothing is written.
async fn stage(
    request: &GraphEditRequest,
    batch: GraphEditBatch,
    target: &OpenProject,
    projects: &[OpenProject],
    cx: &mut AsyncApp,
) -> GraphEditReceipt {
    let run = RunFacts::of(request);
    let mut ops = Vec::new();
    // Where each earlier batch's ops end in `ops`, with its node.
    let mut ends: Vec<(usize, &str)> = Vec::new();
    for (position, earlier) in request.earlier.iter().enumerate() {
        let earlier: GraphEditBatch = match serde_json::from_value(earlier.clone()) {
            Ok(earlier) => earlier,
            Err(error) => return refused(format!("invalid earlier graph edits: {error}")),
        };
        match target_project(&run, &earlier, projects) {
            Ok(project) if project.id() == target.id() => ops.extend(earlier.ops),
            Ok(project) => return refused(one_project(&project, target)),
            Err(cause) => return refused(cause),
        }
        let node = request
            .earlier_nodes
            .get(position)
            .map_or("an earlier node", String::as_str);
        ends.push((ops.len(), node));
    }
    let names = create_refs(&batch);
    ops.extend(batch.ops);
    let combined = GraphEditBatch {
        project: Some(target.id().to_string()),
        ops,
    };
    let (tree, facts) = match master(target, cx).await {
        Ok(master) => master,
        Err(cause) => return refused(cause),
    };
    let new_task_id = || new_id();
    let ctx = ApplyCtx {
        project_id: target.id().to_string(),
        run_task: request.run_task.clone(),
        scope: request.scope(),
        live: &facts,
        new_id: &new_task_id,
        refs: &request.refs,
        edge_scope: crate::edge_scope::edge_scope(),
    };
    match apply(&tree, &combined, &ctx) {
        Ok(applied) => GraphEditReceipt::Staged {
            project: target.id().to_string(),
            created: applied
                .created
                .into_iter()
                .filter(|(name, _)| names.contains(name))
                .collect(),
        },
        Err(refusal) => {
            // An earlier node's batch that no longer applies on master is named: only
            // `workflow: restart` reruns it.
            let earlier = ends.iter().find_map(|(end, node)| {
                let prefix = GraphEditBatch {
                    project: combined.project.clone(),
                    ops: combined.ops[..*end].to_vec(),
                };
                apply(&tree, &prefix, &ctx)
                    .err()
                    .map(|error| (*node, error))
            });
            match earlier {
                Some((node, error)) => refused(no_longer_applies(node, &error)),
                None => refused(refusal.to_string()),
            }
        }
    }
}

/// The refusal of a run-end batch of `node`, staged earlier, that no longer applies on master.
fn no_longer_applies(node: &str, refusal: &EditRefusal) -> String {
    format!(
        "graph edits of node {node} no longer apply: {refusal}; workflow: restart re-runs every \
         node"
    )
}

fn one_project(a: &OpenProject, b: &OpenProject) -> String {
    format!(
        "the graph edits of a run that lands at its end edit one project, not {} and {}",
        a.title, b.title
    )
}

/// The open project holding the change `change_id`, with its row.
pub(crate) fn find_change(
    projects: &[OpenProject],
    change_id: &str,
) -> Option<(OpenProject, ChangeRow)> {
    projects.iter().find_map(|project| {
        project
            .repo
            .change(change_id)
            .ok()
            .flatten()
            .map(|row| (project.clone(), row))
    })
}

/// The step a run-end change is authored at: the run's last key, else `end`.
pub(crate) fn end_step(request: &RunEndRequest) -> String {
    request
        .last_key
        .as_ref()
        .map_or_else(|| "end".to_string(), |key| key.node.clone())
}

/// The key a run-end landing is shown under.
fn end_key(request: &RunEndRequest) -> NodeKey {
    request
        .last_key
        .clone()
        .unwrap_or_else(|| NodeKey::new("end", 1))
}

/// The staged batches of a run-end request, parsed, and the one project they edit; `None` with
/// no batch.
fn run_end_target(
    request: &RunEndRequest,
    projects: &[OpenProject],
) -> std::result::Result<Option<(OpenProject, Vec<(NodeKey, GraphEditBatch)>)>, String> {
    let run = RunFacts::of_end(request);
    let mut target: Option<OpenProject> = None;
    let mut batches = Vec::new();
    for staged in &request.batches {
        let node = &staged.key.node;
        let batch: GraphEditBatch = serde_json::from_value(staged.batch.clone())
            .map_err(|error| format!("graph edits of node {node} are invalid: {error}"))?;
        let project = target_project(&run, &batch, projects)
            .map_err(|cause| format!("graph edits of node {node}: {cause}"))?;
        match &target {
            Some(target) if target.id() != project.id() => {
                return Err(one_project(target, &project));
            }
            Some(_) => {}
            None => target = Some(project),
        }
        batches.push((staged.key.clone(), batch));
    }
    Ok(target.map(|target| (target, batches)))
}

/// The run-end landing of `before_end`, idempotent by run (see [`GraphEditSink::before_end`]).
/// Let `id` be the change of the last `Ending`: (a) a change an `Ending` of the attempt named
/// landed: `Ok`. (b) `id` is a change whose landing was asked for (`Requested`): it is landed
/// again, which joins a landing of it that runs, and awaited. (c) Otherwise `id`, if open, is
/// abandoned, and the change is built anew from the staged batches (each batch's recorded ids
/// given back), recorded with `Ending`, landed and awaited. A run that staged nothing gets `Ok`.
/// A refused, conflicting or failed landing is abandoned and gives `Err` with the cause.
async fn run_end(
    mut request: RunEndRequest,
    projects: &[OpenProject],
    pending: &PendingLandings,
    now: DateTime<Utc>,
    cx: &mut AsyncApp,
) -> std::result::Result<(), String> {
    // (a) Landed once: never made again. A batch that came after it (a retry of a node once the
    // change landed) cannot join it, which the run is told instead of losing it unsaid.
    let landed = request.earlier_changes.iter().find_map(|id| {
        find_change(projects, id).filter(|(_, row)| row.state == ChangeState::Landed)
    });
    if let Some((project, row)) = landed {
        return match unlanded_batches(&request, projects, &project, &row.change_id) {
            Some(cause) => Err(cause),
            None => Ok(()),
        };
    }
    let parsed = run_end_target(&request, projects)?;
    let step = end_step(&request);
    let author = workflow_author(&request.workflow, &request.run_id, &step);
    // The change of the last `Ending`; after a failed end (which clears the ending) the last
    // change made, so one whose landing is still asked for is never made twice.
    let id = request
        .change_id
        .clone()
        .or_else(|| request.earlier_changes.last().cloned());
    let found = id.as_deref().map(|id| (id, find_change(projects, id)));
    if let Some((id, None)) = &found {
        // Its project is not open (yet): building another change could land the edits twice.
        return Err(format!(
            "the change {id} of the run's graph edits is in a project that is not open"
        ));
    }
    // (b) Asked to land: await it again.
    if let Some((id, Some((project, row)))) = found {
        let id = id.to_string();
        match row.state {
            ChangeState::Requested => {
                let ops: Vec<GraphOp> = parsed
                    .iter()
                    .flat_map(|(_, batches)| {
                        batches.iter().flat_map(|(_, batch)| batch.ops.clone())
                    })
                    .collect();
                let combined = GraphEditBatch {
                    project: Some(project.id().to_string()),
                    ops,
                };
                let meta = ChangeMeta {
                    body: body(&combined),
                    ..ChangeMeta::new(
                        subject(&combined, combined.ops.len(), &request.workflow),
                        author,
                    )
                };
                return await_run_end(&request, &project, &id, meta, pending, cx).await;
            }
            // Made but never asked to land: built anew below.
            ChangeState::Open => abandon(&project.repo, &id, cx).await,
            ChangeState::Abandoned | ChangeState::Landed => {}
        }
    }
    // (c) Build the change anew from the staged batches.
    let Some((target, batches)) = parsed else {
        return Ok(());
    };
    let (tree, facts) = master(&target, cx).await?;
    let refs: BTreeMap<String, String> = request
        .batches
        .iter()
        .flat_map(|staged| staged.created.clone())
        .collect();
    let new_task_id = || new_id();
    let ctx = ApplyCtx {
        project_id: target.id().to_string(),
        run_task: request.run_task.clone(),
        scope: request.scope(),
        live: &facts,
        new_id: &new_task_id,
        refs: &refs,
        edge_scope: crate::edge_scope::edge_scope(),
    };
    let combined = |count: usize| GraphEditBatch {
        project: Some(target.id().to_string()),
        ops: batches
            .iter()
            .take(count)
            .flat_map(|(_, batch)| batch.ops.clone())
            .collect(),
    };
    let all = combined(batches.len());
    let applied = match apply(&tree, &all, &ctx) {
        Ok(applied) => applied,
        Err(refusal) => {
            // Name the first node whose batch no longer applies on top of the ones before it.
            let (node, refusal) = (1..=batches.len())
                .find_map(|count| {
                    apply(&tree, &combined(count), &ctx)
                        .err()
                        .map(|error| (batches[count - 1].0.node.clone(), error))
                })
                .unwrap_or_else(|| (step.clone(), refusal));
            return Err(no_longer_applies(&node, &refusal));
        }
    };
    let repo = target.repo.clone();
    // A change of the run made but never asked to land and never recorded (a quit, crash or
    // handover between making the working copy and recording `Ending`) is abandoned first, so
    // two working copies never exist.
    abandon_unrecorded(&repo, &request, pending, cx).await?;
    let copy = working_copy(&repo, &request.run_id, &step, &author, now)
        .await
        .map_err(|error| format!("making the working copy: {error:#}"))?;
    let run_repo = run_repo(request.run_project.as_deref(), projects, &repo);
    let row = SubmittedRow {
        run_id: &request.run_id,
        node: &step,
        decl: request.decl.as_ref(),
        definition_hash: &request.definition_hash,
        layer: &request.layer,
        submission: None,
    };
    let all_body = body(&all);
    let written = write_ops(&copy.path, &applied.ops)
        .and_then(|()| write_submitted_row(&run_repo, &copy.change_id, row, target.id()))
        .and_then(|()| write_run_end_body(&run_repo, &copy.change_id, &all_body))
        .map_err(|error| format!("{error:#}"));
    // Recorded before its landing is asked for, so a restart finds the change again; never for an
    // attempt that stopped while the change was built.
    let record = std::mem::replace(&mut request.record_change, Box::new(|_, _| Ok(())));
    let recorded = written.and_then(|()| {
        cx.update(|cx| {
            if (request.current)(cx) {
                record(&copy.change_id, cx)
            } else {
                Err(RUN_END_STOPPED.to_string())
            }
        })
    });
    if let Err(cause) = recorded {
        abandon(&repo, &copy.change_id, cx).await;
        return Err(cause);
    }
    let meta = ChangeMeta {
        body: all_body,
        ..ChangeMeta::new(
            subject(&all, applied.touched.len(), &request.workflow),
            author,
        )
    };
    await_run_end(&request, &target, &copy.change_id, meta, pending, cx).await
}

/// The key of the row holding the batches a run-end change was built from, as TOML.
fn run_end_body_key(change_id: &str) -> String {
    format!("run-end/{change_id}")
}

/// Writes `graph/run-end/<change id>`: the batches the run-end change was built from.
fn write_run_end_body(run_repo: &ProjectRepo, change_id: &str, text: &str) -> Result<()> {
    let writer = run_repo
        .state()
        .and_then(|state| state.writer())
        .context("the run's project is open in another bongos process")?;
    writer.transact(|tx| {
        tx.kv(GRAPH_NAMESPACE).put(
            &run_end_body_key(change_id),
            toml::Value::String(text.to_string()),
        )
    })
}

/// For a run whose run-end change `change_id` landed: the cause when its batches now are not
/// the ones that landed (a node ran again after the landing and its new edits cannot join it),
/// naming the node that finished last. `None` when they are the same, when nothing is staged,
/// or when the landed change has no record of its batches.
fn unlanded_batches(
    request: &RunEndRequest,
    projects: &[OpenProject],
    project: &OpenProject,
    change_id: &str,
) -> Option<String> {
    let (target, batches) = run_end_target(request, projects).ok().flatten()?;
    let run_repo = run_repo(request.run_project.as_deref(), projects, &project.repo);
    let landed = run_repo
        .state()?
        .read(|read| read.kv(GRAPH_NAMESPACE).get(&run_end_body_key(change_id)))
        .ok()
        .flatten()?;
    let now = body(&GraphEditBatch {
        project: Some(target.id().to_string()),
        ops: batches
            .iter()
            .flat_map(|(_, batch)| batch.ops.clone())
            .collect(),
    });
    if landed.as_str() == Some(now.as_str()) {
        return None;
    }
    let node = batches.last().map(|(key, _)| key.node.clone())?;
    Some(format!(
        "graph edits of node {node} came after the run's graph edits landed as change \
         {change_id} and did not land; workflow: restart re-runs every node"
    ))
}

/// Abandons each change of the request's run in `repo` that is open (made, never asked to land)
/// and is not landing in this process: what a quit, crash or handover left between making a
/// run-end working copy and recording or landing it. A failed listing or abandon gives the cause,
/// so a second working copy is never made beside one that could not be let go of.
async fn abandon_unrecorded(
    repo: &ProjectRepo,
    request: &RunEndRequest,
    pending: &PendingLandings,
    cx: &mut AsyncApp,
) -> std::result::Result<(), String> {
    let filter = ChangeFilter {
        run: Some(request.run_id.clone()),
        state: Some(ChangeState::Open),
        ..ChangeFilter::default()
    };
    let open = repo.changes(&filter).map_err(|error| {
        format!(
            "listing the open changes of run {}: {error:#}",
            request.run_id
        )
    })?;
    for row in open {
        let live = pending
            .borrow()
            .values()
            .any(|landing| landing.change_id == row.change_id);
        if !live {
            log::info!(
                "graph edits: abandoning change {} of run {}, made but never landed",
                row.change_id,
                request.run_id
            );
            let task = cx.update(|cx| repo.abandon(&row.change_id, cx));
            match task.await {
                Ok(()) | Err(AbandonRefused::Unknown(_)) => {}
                Err(error) => {
                    return Err(format!(
                        "abandoning the unrecorded change {} of the run: {error}",
                        row.change_id
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Lands the run-end change `change_id` and awaits it, shown under the run's last key while it
/// waits. A landing that did not land is abandoned (unless a person abandoned it) and gives the
/// cause.
pub(crate) async fn await_run_end(
    request: &RunEndRequest,
    project: &OpenProject,
    change_id: &str,
    meta: ChangeMeta,
    pending: &PendingLandings,
    cx: &mut AsyncApp,
) -> std::result::Result<(), String> {
    let key = (
        request.run_id.clone(),
        end_key(request),
        RUN_END_FIELD.to_string(),
    );
    // Shown (and so abandoned by `run_stopped`) from here on; an attempt that stopped while the
    // change was built or read is abandoned here instead, before its landing is asked for.
    if !cx.update(|cx| (request.current)(cx)) {
        abandon(&project.repo, change_id, cx).await;
        return Err(RUN_END_STOPPED.to_string());
    }
    let stopped = Rc::new(Cell::new(false));
    pending.borrow_mut().insert(
        key.clone(),
        PendingLanding {
            repo: project.repo.clone(),
            project_title: project.title.clone(),
            change_id: change_id.to_string(),
            task_id: request.run_task.clone(),
            run_end: true,
            stopped: stopped.clone(),
        },
    );
    cx.update(|cx| {
        bongos_work_engine::registry_engine::NeedsYouRegistry::changed(cx);
        bongos_workflow::NodeStatusSources::changed(cx);
    });
    let result = land_change(&project.repo, change_id, meta, cx).await;
    // Only this change's entry: a later attempt's may stand under the same key.
    let ours = pending
        .borrow()
        .get(&key)
        .is_some_and(|landing| landing.change_id == change_id);
    if ours {
        pending.borrow_mut().remove(&key);
    }
    match result {
        Ok(LandingResult::Landed { .. }) => Ok(()),
        // The run stopped (a cancel or a restart abandoned it).
        Ok(LandingResult::Abandoned) if stopped.get() => {
            Err(bongos_project_repo::LANDING_ABANDONED.to_string())
        }
        // Nothing of the run abandoned it: a person did (`project: abandon`).
        Ok(LandingResult::Abandoned) => Err(landing_abandoned_by(&person_name())),
        other => {
            let cause = landing_cause(&other);
            abandon(&project.repo, change_id, cx).await;
            Err(cause)
        }
    }
}

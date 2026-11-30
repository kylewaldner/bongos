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

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use anyhow::{Context as _, Result};
use bongos_graph_model::{ApplyCtx, EditRefusal, GraphEditBatch, GraphOp, apply};
use bongos_project_repo::{
    ChangeRow, ChangeState, LandMode, LandRequest, LandingEvent, LandingResult, ProjectRepo,
    TreeRef, WAITING_MASTER_SPLIT, WorkingCopy,
};
use bongos_project_repo_model::{ChangeMeta, DefinitionTree};
use bongos_work_model::{Author, new_id};
use bongos_workflow::graph_edits::{
    GraphEditReceipt, GraphEditRequest, GraphEditSink, RUN_END_STOPPED, RunEndRequest,
    SubmittedChange,
};
use bongos_workflow_model::NodeKey;
use bongos_workflow_model::definition::{GraphEditsDecl, LandAt, Scope};
use chrono::{DateTime, Utc};
use futures::FutureExt as _;
use futures::StreamExt as _;
use futures::future::Shared;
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
        bongos_work::OpenProjectRepos::listed(cx)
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
}

impl PendingLanding {
    /// The line the run view shows under the held key, from the landing's last event.
    pub fn status_line(&self) -> String {
        let project = &self.project_title;
        match self.repo.landing_status(&self.change_id) {
            Some(LandingEvent::Waiting { reason, .. }) if is_approval_wait(&reason) => {
                approval_wait_line(project)
            }
            Some(LandingEvent::Waiting { reason, .. }) if reason == WAITING_MASTER_SPLIT => {
                format!("landing: master is split in {project}")
            }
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
            Some(LandingEvent::Waiting { reason, .. }) if is_approval_wait(&reason)
        )
    }
}

fn is_approval_wait(reason: &str) -> bool {
    reason.starts_with("waiting for approval")
}

/// The status line and needs-you reason of a landing that waits for a person's approval.
pub fn approval_wait_line(project: &str) -> String {
    format!("landing: waits for approval in {project}")
}

/// The fields whose change is landing, by run and key.
pub type PendingLandings = Rc<RefCell<BTreeMap<(String, NodeKey), PendingLanding>>>;

/// The run-end landings in flight, by run and attempt: a second `before_end` of an attempt joins
/// the first, and one of a later attempt (after a restart) waits for the earlier attempt's to end
/// before it starts, so two attempts of one run never land at once.
type RunEnds = Rc<RefCell<BTreeMap<(String, u32), Shared<Task<std::result::Result<(), String>>>>>>;

/// The graph edit sink.
pub struct GraphEdits {
    projects: ProjectList,
    pending: PendingLandings,
    now: Rc<dyn Fn() -> DateTime<Utc>>,
    ending: RunEnds,
}

impl GraphEdits {
    pub fn new(projects: ProjectList) -> Self {
        Self {
            projects,
            pending: PendingLandings::default(),
            now: Rc::new(Utc::now),
            ending: RunEnds::default(),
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
            let key = (request.run_id.clone(), request.node.clone());
            let receipt = submit(request, &projects, &pending, now, cx).await;
            pending.borrow_mut().remove(&key);
            cx.update(|cx| {
                bongos_work::NeedsYouRegistry::changed(cx);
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
        let ended = key.clone();
        let landing = cx
            .spawn(async move |cx| {
                // An earlier attempt's landing ends first (`run_stopped` abandoned its change).
                for landing in earlier {
                    landing.await.ok();
                }
                let result = if request.verified.is_some() {
                    crate::rebalance_land::run(request, &projects, &pending, now, cx).await
                } else {
                    run_end(request, &projects, &pending, now, cx).await
                };
                ending.borrow_mut().remove(&ended);
                cx.update(|cx| {
                    bongos_work::NeedsYouRegistry::changed(cx);
                    bongos_workflow::NodeStatusSources::changed(cx);
                });
                result
            })
            .shared();
        self.ending.borrow_mut().insert(key, landing.clone());
        cx.spawn(async move |_| landing.await)
    }

    /// Abandons every change still landing for the run, per step or at its end: their waits end
    /// with the change abandoned. A change 46 no longer lets go (it holds the landing lock or
    /// landed) is left to its landing. A run-end landing still building its change finds the
    /// attempt no longer current (`RunEndRequest::current`) and abandons it before it lands.
    fn run_stopped(&self, run_id: &str, cx: &mut App) {
        let open: Vec<PendingLanding> = self
            .pending
            .borrow()
            .iter()
            .filter(|((run, _), _)| run == run_id)
            .map(|(_, landing)| landing.clone())
            .collect();
        for landing in open {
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

/// `run-<short id>-<step>`, made free with `-2`, `-3` and on when an earlier copy kept the name.
pub(crate) async fn working_copy(
    repo: &ProjectRepo,
    run_id: &str,
    step: &str,
    author: &Author,
    now: DateTime<Utc>,
) -> Result<WorkingCopy> {
    let short: String = run_id
        .chars()
        .rev()
        .filter(char::is_ascii_alphanumeric)
        .take(8)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let base = format!("run-{short}-{step}");
    let prefix = repo.land_options().branch_prefix;
    let mut last = None;
    for attempt in 1..=20 {
        let name = if attempt == 1 {
            base.clone()
        } else {
            format!("{base}-{attempt}")
        };
        match repo.create_working_copy(&name, &prefix, author, now).await {
            Ok(copy) => return Ok(copy),
            // An earlier copy of the same step kept the name: take the next one.
            Err(error) if error.to_string().contains("already a working copy") => {
                last = Some(error);
            }
            Err(error) => return Err(error),
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("no free working copy name for {base}")))
}

/// What `graph/submitted/<change id>` says of the change's run.
pub(crate) struct SubmittedRow<'a> {
    pub(crate) run_id: &'a str,
    pub(crate) node: &'a str,
    pub(crate) decl: Option<&'a GraphEditsDecl>,
    pub(crate) definition_hash: &'a str,
    pub(crate) layer: &'a str,
}

impl<'a> SubmittedRow<'a> {
    fn of(request: &'a GraphEditRequest) -> Self {
        Self {
            run_id: &request.run_id,
            node: &request.node.node,
            decl: request.decl.as_ref(),
            definition_hash: &request.definition_hash,
            layer: &request.layer,
        }
    }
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
    let row = json!({
        "run_id": request.run_id,
        "node": request.node,
        "target_project": target,
        "decl_digest": decl_digest,
        "definition_hash": request.definition_hash,
        "layer": request.layer,
    });
    let value: toml::Value =
        toml::Value::try_from(row).context("the submitted row is not a TOML value")?;
    writer.transact(|tx| tx.kv(GRAPH_NAMESPACE).put(&submitted_key(change_id), value))
}

/// The cause of a landing that did not land.
pub(crate) fn landing_cause(result: &Result<LandingResult>) -> String {
    match result {
        Ok(LandingResult::Refused { reasons }) => reasons.join("; "),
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
async fn next_end(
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
        LandingEvent::Refused { reasons } => Some(LandingResult::Refused { reasons }),
        LandingEvent::Conflict { files } => Some(LandingResult::Conflict { files }),
        LandingEvent::Ended { reason } if reason == bongos_project_repo::LANDING_ABANDONED => {
            Some(LandingResult::Abandoned)
        }
        LandingEvent::Ended { reason } => Some(LandingResult::NoVerdict { reason }),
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
async fn land_change(
    repo: &ProjectRepo,
    change_id: &str,
    meta: ChangeMeta,
    cx: &mut AsyncApp,
) -> Result<LandingResult> {
    let mut events = repo.landing_events();
    let watched = change_id.to_string();
    let watch = cx.spawn(async move |cx| {
        while let Some((change_id, _)) = events.next().await {
            if change_id == watched {
                cx.update(|cx| {
                    bongos_work::NeedsYouRegistry::changed(cx);
                    bongos_workflow::NodeStatusSources::changed(cx);
                });
            }
        }
    });
    let land = LandRequest {
        meta,
        mode: LandMode::Land,
    };
    // Taken before the landing starts, so no end of a later landing of the change is missed.
    let mut ends = repo.landing_events();
    let mut result = cx.update(|cx| repo.land(change_id, land, cx)).await;
    // No verdict (or another landing of it runs) is neither landed nor refused: the change stays
    // open and the wait goes on, until a later landing of it (by `c` or a stamp change) ends.
    while let Ok(LandingResult::NoVerdict { .. }) = &result {
        result = next_end(&mut ends, change_id).await;
    }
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
    };
    let applied = match apply(&tree, &batch, &ctx) {
        Ok(applied) => applied,
        Err(refusal) => return refused(refusal.to_string()),
    };
    let created: BTreeMap<String, String> = applied.created.iter().cloned().collect();

    let author = workflow_author(&request.workflow, &request.run_id, &request.node.node);
    let copy = match working_copy(&repo, &request.run_id, &request.node.node, &author, now).await {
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
    let run_repo = run_repo(request.run_project.as_deref(), projects, &repo);
    let staged = write_ops(&copy.path, &applied.ops).and_then(|()| {
        write_submitted_row(
            &run_repo,
            &copy.change_id,
            SubmittedRow::of(&request),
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
    };
    pending
        .borrow_mut()
        .insert((request.run_id.clone(), request.node.clone()), landing);
    request.tell_submitted(change.clone());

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
    for earlier in &request.earlier {
        let earlier: GraphEditBatch = match serde_json::from_value(earlier.clone()) {
            Ok(earlier) => earlier,
            Err(error) => return refused(format!("invalid earlier graph edits: {error}")),
        };
        match target_project(&run, &earlier, projects) {
            Ok(project) if project.id() == target.id() => ops.extend(earlier.ops),
            Ok(project) => return refused(one_project(&project, target)),
            Err(cause) => return refused(cause),
        }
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
        Err(refusal) => refused(refusal.to_string()),
    }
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
    // (a) Landed once: never made again.
    let landed = request.earlier_changes.iter().any(|id| {
        find_change(projects, id).is_some_and(|(_, row)| row.state == ChangeState::Landed)
    });
    if landed {
        return Ok(());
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
            let node = (1..=batches.len())
                .find(|count| apply(&tree, &combined(*count), &ctx).is_err())
                .map_or_else(|| step.clone(), |count| batches[count - 1].0.node.clone());
            return Err(format!(
                "graph edits of node {node} no longer apply: {refusal}; workflow: restart re-runs \
                 every node"
            ));
        }
    };
    let repo = target.repo.clone();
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
    };
    let written = write_ops(&copy.path, &applied.ops)
        .and_then(|()| write_submitted_row(&run_repo, &copy.change_id, row, target.id()))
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
        body: body(&all),
        ..ChangeMeta::new(
            subject(&all, applied.touched.len(), &request.workflow),
            author,
        )
    };
    await_run_end(&request, &target, &copy.change_id, meta, pending, cx).await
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
    let key = (request.run_id.clone(), end_key(request));
    // Shown (and so abandoned by `run_stopped`) from here on; an attempt that stopped while the
    // change was built or read is abandoned here instead, before its landing is asked for.
    if !cx.update(|cx| (request.current)(cx)) {
        abandon(&project.repo, change_id, cx).await;
        return Err(RUN_END_STOPPED.to_string());
    }
    pending.borrow_mut().insert(
        key.clone(),
        PendingLanding {
            repo: project.repo.clone(),
            project_title: project.title.clone(),
            change_id: change_id.to_string(),
            task_id: request.run_task.clone(),
            run_end: true,
        },
    );
    cx.update(|cx| {
        bongos_work::NeedsYouRegistry::changed(cx);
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
        Ok(LandingResult::Abandoned) => Err(bongos_project_repo::LANDING_ABANDONED.to_string()),
        other => {
            let cause = landing_cause(&other);
            abandon(&project.repo, change_id, cx).await;
            Err(cause)
        }
    }
}

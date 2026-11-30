//! [`GraphEdits`], the graph edit sink (D4, per-step path): one request is one `graph_edits` field
//! of a finished try. In order: resolve the target project; refuse "graph edits not declared" or
//! "outside the declared scope" with nothing written; read master's definitions; `apply` the
//! batch; make a working copy as the workflow, write the definition ops there and the row
//! `graph/submitted/<change id>` in the run's project state; then land it. The receipt says
//! `Landed` only once 46's landing reported it. A refused, conflicting or check-failed landing
//! is abandoned first, so no working copy remains, and the receipt carries the cause; the engine
//! never retries it. A landing with no verdict is neither: the change stays open and the key held
//! ("landing: no verdict: <reason>") until a later landing of it ends.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use anyhow::{Context as _, Result};
use bongos_graph_model::{ApplyCtx, EditRefusal, GraphEditBatch, GraphOp, apply};
use bongos_project_repo::{
    LandMode, LandRequest, LandingEvent, LandingResult, ProjectRepo, TreeRef, WAITING_MASTER_SPLIT,
    WorkingCopy,
};
use bongos_project_repo_model::ChangeMeta;
use bongos_work_model::{Author, new_id};
use bongos_workflow::graph_edits::{
    GraphEditReceipt, GraphEditRequest, GraphEditSink, SubmittedChange,
};
use bongos_workflow_model::NodeKey;
use bongos_workflow_model::definition::Scope;
use chrono::{DateTime, Utc};
use futures::StreamExt as _;
use gpui::{App, AsyncApp, Task};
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

/// The graph edit sink.
pub struct GraphEdits {
    projects: ProjectList,
    pending: PendingLandings,
    now: Rc<dyn Fn() -> DateTime<Utc>>,
}

impl GraphEdits {
    pub fn new(projects: ProjectList) -> Self {
        Self {
            projects,
            pending: PendingLandings::default(),
            now: Rc::new(Utc::now),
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
}

fn refused(cause: impl Into<String>) -> GraphEditReceipt {
    GraphEditReceipt::Refused {
        change: None,
        cause: cause.into(),
    }
}

/// Picks the project the batch edits, before anything is read: the batch's `project` (a title
/// or an id), else the run's. Under `projects` it must be one of the declared projects; under
/// `own-subtree` and `own-project` it must be the run's own.
fn target_project(
    request: &GraphEditRequest,
    batch: &GraphEditBatch,
    projects: &[OpenProject],
) -> std::result::Result<OpenProject, String> {
    let scope = request.scope();
    let run_project = request
        .run_project
        .as_deref()
        .and_then(|id| projects.iter().find(|project| project.id() == id));
    let outside = |name: &str| {
        EditRefusal::OutsideScope {
            task: format!("project {name}"),
            scope,
            run_task: request.run_task.clone(),
            project: request.run_project.clone().unwrap_or_default(),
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
            let declared = request.decl.as_ref().is_some_and(|decl| {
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
async fn working_copy(
    repo: &ProjectRepo,
    request: &GraphEditRequest,
    author: &Author,
    now: DateTime<Utc>,
) -> Result<WorkingCopy> {
    let short: String = request
        .run_id
        .chars()
        .rev()
        .filter(char::is_ascii_alphanumeric)
        .take(8)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let base = format!("run-{short}-{}", request.node.node);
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

/// Writes `graph/submitted/<change id>` in the run's project state.
fn write_submitted_row(
    run_repo: &ProjectRepo,
    change_id: &str,
    request: &GraphEditRequest,
    target: &str,
) -> Result<()> {
    let writer = run_repo
        .state()
        .and_then(|state| state.writer())
        .context("the run's project is open in another bongos process")?;
    let decl_digest = request
        .decl
        .as_ref()
        .map(|decl| decl.digest())
        .unwrap_or_default();
    let row = json!({
        "run_id": request.run_id,
        "node": request.node.node,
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
fn landing_cause(result: &Result<LandingResult>) -> String {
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
async fn abandon(repo: &ProjectRepo, change_id: &str, cx: &mut AsyncApp) {
    let task = cx.update(|cx| repo.abandon(change_id, cx));
    if let Err(error) = task.await {
        log::error!("graph edits: abandoning change {change_id}: {error}");
    }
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
    let target = match target_project(&request, &batch, projects) {
        Ok(target) => target,
        Err(cause) => return refused(cause),
    };
    let project_id = target.id().to_string();
    batch.project = Some(project_id.clone());
    let repo = target.repo.clone();

    let tree = async {
        let commit = repo.shown_commit().await?;
        cx.update(|cx| repo.definition_tree(TreeRef::Commit(commit), cx))
            .await
    }
    .await;
    let tree = match tree {
        Ok(tree) => tree,
        Err(error) => {
            return refused(format!(
                "reading the definitions of {}: {error:#}",
                target.title
            ));
        }
    };
    let ids: Vec<String> = tree
        .nodes()
        .iter()
        .map(|node| node.definition.id.clone())
        .collect();
    let live = match repo.live_facts_for(&ids) {
        Ok(live) => live,
        Err(error) => {
            return refused(format!(
                "reading the live facts of {}: {error:#}",
                target.title
            ));
        }
    };
    let facts = RepoFacts {
        live,
        files: repo.location().files.clone(),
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

    let mut author = Author::workflow(request.workflow.clone());
    author.run = Some(request.run_id.clone());
    author.step = Some(request.node.node.clone());
    let copy = match working_copy(&repo, &request, &author, now).await {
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
    let run_repo = request
        .run_project
        .as_deref()
        .and_then(|id| projects.iter().find(|project| project.id() == id))
        .map(|project| project.repo.clone())
        .unwrap_or_else(|| repo.clone());
    let staged = write_ops(&copy.path, &applied.ops)
        .and_then(|()| write_submitted_row(&run_repo, &copy.change_id, &request, &project_id));
    if let Err(error) = staged {
        abandon(&repo, &copy.change_id, cx).await;
        return refuse_change(format!("{error:#}"));
    }

    let landing = PendingLanding {
        repo: repo.clone(),
        project_title: target.title.clone(),
        change_id: copy.change_id.clone(),
        task_id: request.run_task.clone(),
    };
    pending
        .borrow_mut()
        .insert((request.run_id.clone(), request.node.clone()), landing);
    request.tell_submitted(change.clone());

    // While it lands, every landing event of the change is shown where the key is.
    let mut events = repo.landing_events();
    let watched = copy.change_id.clone();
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

    let meta = ChangeMeta {
        body: body(&batch),
        ..ChangeMeta::new(
            subject(&batch, applied.touched.len(), &request.workflow),
            author,
        )
    };
    let land = LandRequest {
        meta,
        mode: LandMode::Land,
    };
    // Taken before the landing starts, so no end of a later landing of the change is missed.
    let mut ends = repo.landing_events();
    let mut result = cx.update(|cx| repo.land(&copy.change_id, land, cx)).await;
    // No verdict (or another landing of it runs) is neither landed nor refused: the change stays
    // open and the key held, until a later landing of it (by `c` or a stamp change) ends.
    while let Ok(LandingResult::NoVerdict { .. }) = &result {
        result = next_end(&mut ends, &copy.change_id).await;
    }
    drop(watch);
    match result {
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

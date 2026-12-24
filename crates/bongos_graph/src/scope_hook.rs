//! The `graph-edits-scope` approval hook, the `declared-scope` rule of the graph edit engine's
//! changes. It only judges and writes nothing; it approves a workflow's change only when all of
//! these hold:
//!
//! - the author's run is live in this process's engine and has not ended (`Author.run` is only
//!   the key it is looked up by), else "unknown run"; a change that names no run is "unknown run"
//!   too, except one by a writer the hook was told to leave alone (the flaky test registry's),
//!   which is no graph edit and another hook of the rule judges (with none approving, it waits
//!   for a person);
//! - the run's project state holds `graph/submitted/<change id>` naming that run, the project the
//!   change lands in and the attempt's definition hash, else "change not submitted by the graph
//!   edit engine" (a run that declares no graph edits gets no opinion here);
//! - the declaration is read from where no run can change it: the definition as landed in the
//!   run's project at the attempt's definition commit, bongos's embedded copy of a shipped one with
//!   the attempt's hash, or the attempt's own copy of a profile one;
//! - the project is the run's own (or a declared one under `projects`), and an edit into another
//!   project, or any edit by a profile definition, has its `graph/confirmed/<definition hash>/
//!   <project id>` row, which only a person's Enter in a summary writes;
//! - every task the change adds, removes, redefines, retags, reparents or changes the todos of,
//!   and every endpoint of an edge it adds or removes, is in the declared scope in master and in
//!   the change, and every changed path is a task file of such a task, a file of such a task's
//!   folder that the change adds, removes or moves, or a path an amending check stamps.
//!
//! A document write (`documents.rs`) is judged first, whether graph edits are on or not: it is
//! approved when the author's run is live, the engine recorded a document write for the change
//! in the run's own project, the recorded folder is the run's task folder in master (or that
//! task's group folder), and every changed path is a document path in that folder's
//! `documents/`. Any other change, a document write that fails one of these included, is judged
//! as above.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use bongos_graph_model::scope::contains;
use bongos_graph_model::{ApplyCtx, StartedFacts};
use bongos_project_repo::{
    ApprovalHook, ApprovalInput, ApprovalOpinion, AutomaticRule, ProjectRepo,
};
use bongos_project_repo_model::documents::{DocumentFolder, DocumentPath, TaskFolder};
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, TASK_FILE, TASKS_DIR};
use bongos_project_repo_model::records::RECORD_DIR;
use bongos_project_repo_model::{AuthorKind, DefinitionNode, DefinitionTree, EdgeChange, EdgeKind};
use bongos_workflow::definitions::shipped_definition_text;
use bongos_workflow_model::definition::Scope;
use bongos_workflow_model::layers::{self, DEFINITION_FILE, Entry};
use bongos_workflow_model::{Definition, Layer, parse};

use crate::documents::writable_folder;
use crate::edits::{GRAPH_NAMESPACE, submitted_key};
use crate::records::RECORDS_WRITER;

/// Why the change of a run this process's engine does not hold (or that ended) waits.
pub const UNKNOWN_RUN: &str = "unknown run";
/// Why a change the graph edit engine did not submit for the run waits.
pub const NOT_SUBMITTED: &str = "change not submitted by the graph edit engine";

/// The key, in the `graph` namespace of the run's project state, of the row a person's Enter in
/// a summary writes: the graph edits of the definition hashed `definition_hash` may land in the
/// project `target` without a person approving each change.
pub fn confirmed_key(definition_hash: &str, target: &str) -> String {
    format!("confirmed/{definition_hash}/{target}")
}

/// A run as the hook reads it, from the engine's own state.
#[derive(Clone, Debug)]
pub struct GraphRun {
    pub workflow: String,
    /// `shipped`, `profile` or `project`.
    pub layer: String,
    /// The run's task; `None` for a run on a project.
    pub run_task: Option<String>,
    /// The current attempt's definition hash.
    pub definition_hash: String,
    /// The commit of the run's project the attempt's definition was read from.
    pub definition_commit: Option<String>,
    /// Whether the attempt ended (succeeded, failed or cancelled).
    pub ended: bool,
    /// The definition the attempt runs, its own copy.
    pub copy: Definition,
    /// The project repository the run runs in; `None` for an old-format project.
    pub project: Option<ProjectRepo>,
}

/// Where the hook finds runs. `run` runs on the landing engine's thread.
pub trait RunLookup: Send + Sync + 'static {
    /// The run `run` live in this process; `None` for one it does not hold.
    fn run(&self, run: &str) -> Option<GraphRun>;
}

/// The runs of this process's workflow engine.
pub struct EngineRuns;

impl RunLookup for EngineRuns {
    fn run(&self, run: &str) -> Option<GraphRun> {
        let index = bongos_workflow::live_run_index()?;
        let live = index.live_run(run)?;
        Some(GraphRun {
            workflow: live.record.workflow.clone(),
            layer: live.record.layer.clone(),
            run_task: live.record.subject.task_id().map(str::to_string),
            definition_hash: live.attempt.definition_hash.clone(),
            definition_commit: live.attempt.definition_commit.clone(),
            ended: live.state.ended.is_some() || live.state.cancelled,
            copy: live.definition,
            project: index.project_of(run),
        })
    }
}

/// The `declared-scope` hook of graph edits.
pub struct GraphEditsScope {
    runs: Arc<dyn RunLookup>,
    /// Whether graph edits are on; off, the hook has no opinion.
    on: fn() -> bool,
    /// The workflow writers whose changes name no run and are left to another hook.
    runless: Vec<String>,
}

impl GraphEditsScope {
    pub const NAME: &'static str = "graph-edits-scope";

    pub fn new(runs: Arc<dyn RunLookup>, on: fn() -> bool) -> Self {
        Self {
            runs,
            on,
            runless: Vec::new(),
        }
    }

    /// The same hook leaving the changes of the workflow writers `names` that name no run to
    /// another hook of the rule; every other change that names no run waits.
    pub fn leaving_runless(mut self, names: &[&str]) -> Self {
        self.runless = names.iter().map(|name| name.to_string()).collect();
        self
    }
}

fn needs(reason: impl Into<String>) -> ApprovalOpinion {
    ApprovalOpinion::NeedsPerson(reason.into())
}

/// Where the declaration a change is judged by came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// Landed in the run's project at this commit.
    Landed(String),
    Shipped,
    Profile,
}

impl Origin {
    fn words(&self) -> String {
        match self {
            Origin::Landed(commit) => {
                format!("landed definition {}", &commit[..commit.len().min(8)])
            }
            Origin::Shipped => "shipped definition".to_string(),
            Origin::Profile => "profile definition".to_string(),
        }
    }
}

/// The definition `run` is judged by, read where the run cannot change it.
pub fn declaration(run: &GraphRun) -> Result<(Definition, Origin), String> {
    let workflow = &run.workflow;
    match run.layer.as_str() {
        "project" => {
            let commit = run
                .definition_commit
                .clone()
                .ok_or_else(|| format!("the run of {workflow} recorded no definition commit"))?;
            let repo = run
                .project
                .as_ref()
                .ok_or_else(|| format!("the project of the run of {workflow} is not open"))?;
            let definition = landed_definition(repo, &commit, workflow)?;
            Ok((definition, Origin::Landed(commit)))
        }
        "shipped" => {
            let text = shipped_definition_text(workflow, &run.definition_hash)
                .ok_or_else(|| format!("no shipped definition of {workflow} has the run's hash"))?;
            let definition = parse(text).map_err(|error| error.to_string())?;
            Ok((definition, Origin::Shipped))
        }
        "profile" => Ok((run.copy.clone(), Origin::Profile)),
        other => Err(format!(
            "the run of {workflow} is of an unknown layer {other}"
        )),
    }
}

/// The definition named `name` in `definitions/workflows/` of `repo` at `commit`, resolved as
/// the project layer resolves it. Reads git on a thread of its own, so it may be called from
/// inside any executor.
fn landed_definition(repo: &ProjectRepo, commit: &str, name: &str) -> Result<Definition, String> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| futures::executor::block_on(read_landed(repo, commit, name)))
            .join()
            .unwrap_or_else(|_| Err("reading the landed definition failed".to_string()))
    })
}

async fn read_landed(repo: &ProjectRepo, commit: &str, name: &str) -> Result<Definition, String> {
    let repository = &repo.location().repository;
    let git = repo.git();
    let root = "definitions/workflows/";
    let failed = |error: bongos_project_repo::GitError| {
        format!("reading the workflows at {commit}: {error}")
    };
    let listing = git
        .run(
            repository,
            &["ls-tree", "-r", "--name-only", commit, "--", root],
        )
        .await
        .map_err(failed)?;
    let mut entries = Vec::new();
    let mut texts = BTreeMap::new();
    for path in listing.lines() {
        let Some(dir) = path
            .strip_prefix(root)
            .and_then(|rest| rest.strip_suffix(&format!("/{DEFINITION_FILE}")))
            .filter(|dir| !dir.is_empty() && !dir.contains('/'))
        else {
            continue;
        };
        let text = git
            .run(repository, &["show", &format!("{commit}:{path}")])
            .await
            .map_err(failed)?;
        let named = toml::from_str::<toml::Table>(&text).ok().and_then(|table| {
            table
                .get("name")
                .and_then(toml::Value::as_str)
                .map(str::to_string)
        });
        if let Some(named) = named {
            entries.push(Entry {
                layer: Layer::Project,
                dir: PathBuf::from(dir),
                name: named,
            });
            texts.insert(PathBuf::from(dir), text);
        }
    }
    let resolution = layers::resolve_entries(entries);
    let resolved = resolution
        .get(name)
        .ok_or_else(|| format!("{name} is not landed at {commit}"))?;
    let text = &texts[&resolved.dir];
    parse(text).map_err(|error| error.to_string())
}

/// No task has work: only [`contains`] is asked, which reads none.
struct NoFacts;

impl StartedFacts for NoFacts {
    fn started(&self, _task: &str) -> bool {
        false
    }

    fn held(&self, _task: &str) -> Option<String> {
        None
    }

    fn has_runs(&self, _task: &str) -> bool {
        false
    }
}

/// Whether the task `id` is in scope: it is in at least one of the trees, and in scope in each
/// tree that has it (a task moved into or out of the scope is not).
fn in_scope(input: &ApprovalInput, ctx: &ApplyCtx, id: &str) -> bool {
    let trees = [input.master, input.change];
    let mut found = false;
    for tree in trees {
        if tree.node(id).is_some() {
            found = true;
            if !contains(tree, ctx, id) {
                return false;
            }
        }
    }
    found
}

/// The id of the task `edge` names in `tree`: the sibling slug `target` of the task holding it,
/// or for a `depends_on` edge the task whose id is `target`.
fn edge_target(tree: &DefinitionTree, edge: &EdgeChange) -> Option<String> {
    if edge.kind == EdgeKind::DependsOn {
        // A cross-task edge names its target by id, anywhere in the tree.
        return tree
            .node(&edge.target)
            .map(|node| node.definition.id.clone());
    }
    let holder = tree.node(&edge.task)?;
    let (parent, _) = holder.folder.rsplit_once('/')?;
    let folder = format!("{parent}/{}", edge.target);
    tree.nodes()
        .into_iter()
        .find(|node| node.folder == folder)
        .map(|node| node.definition.id.clone())
}

/// The first task or edge endpoint the change touches that is outside the scope.
fn task_outside(input: &ApprovalInput, ctx: &ApplyCtx) -> Option<String> {
    let summary = input.summary;
    let touched = summary
        .tasks_added
        .iter()
        .chain(&summary.tasks_removed)
        .chain(&summary.tasks_redefined)
        .chain(&summary.retagged)
        .chain(&summary.reparented)
        .chain(&summary.todos_changed);
    for id in touched {
        if !in_scope(input, ctx, id) {
            return Some(format!("task {id}"));
        }
    }
    let edges = summary
        .edges_added
        .iter()
        .map(|edge| (edge, [input.change, input.master]))
        .chain(
            summary
                .edges_removed
                .iter()
                .map(|edge| (edge, [input.master, input.change])),
        );
    for (edge, trees) in edges {
        if !in_scope(input, ctx, &edge.task) {
            return Some(format!("task {}", edge.task));
        }
        let target = trees.iter().find_map(|tree| edge_target(tree, edge));
        match target {
            Some(target) if in_scope(input, ctx, &target) => {}
            _ => return Some(format!("task {} (an edge of {})", edge.target, edge.task)),
        }
    }
    None
}

/// The non-top task folders of both trees, with their task ids.
fn task_nodes<'a>(input: &'a ApprovalInput) -> Vec<&'a DefinitionNode> {
    [input.master, input.change]
        .into_iter()
        .flat_map(|tree| tree.nodes())
        .filter(|node| node.folder.starts_with(&format!("{TASKS_DIR}/")))
        .collect()
}

/// Whether the task `id` is added, removed or has another folder in the change.
fn moved_or_new(input: &ApprovalInput, id: &str) -> bool {
    match (input.master.node(id), input.change.node(id)) {
        (Some(before), Some(after)) => before.folder != after.folder,
        _ => true,
    }
}

/// Whether the changed `path` (relative to `definitions/`) may be written by graph edits.
fn path_allowed(
    input: &ApprovalInput,
    ctx: &ApplyCtx,
    nodes: &[&DefinitionNode],
    path: &str,
) -> bool {
    if input.stamp_paths.iter().any(|stamp| stamp.as_str() == path) {
        return true;
    }
    if path
        .split('/')
        .any(|part| part == ".." || part == "." || part.is_empty())
    {
        return false;
    }
    nodes.iter().any(|node| {
        let id = node.definition.id.as_str();
        let own_file = path == format!("{}/{TASK_FILE}", node.folder);
        let in_folder = path.starts_with(&format!("{}/", node.folder)) && moved_or_new(input, id);
        (own_file || in_folder) && in_scope(input, ctx, id)
    })
}

/// The title of the project the change lands in, from master's `project.toml`.
fn project_title(input: &ApprovalInput) -> String {
    input
        .master
        .project
        .as_ref()
        .map(|project| project.title.clone())
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| input.project_id.to_string())
}

fn read_row(repo: &ProjectRepo, key: &str) -> Option<toml::Value> {
    repo.state()?
        .read(|read| read.kv(GRAPH_NAMESPACE).get(key))
        .ok()
        .flatten()
}

/// Whether `row` (a `graph/submitted` row) names run `run`, the project `project` and the
/// definition hash `hash`.
fn submitted_matches(row: &toml::Value, run: &str, project: &str, hash: &str) -> bool {
    let field = |name: &str| row.get(name).and_then(toml::Value::as_str);
    field("run_id") == Some(run)
        && field("target_project") == Some(project)
        && field("definition_hash") == Some(hash)
}

impl GraphEditsScope {
    /// The approval of a document write (`documents.rs`), when the change is one: the engine
    /// recorded a document write for it in the project of its author's live run, the recorded
    /// folder is that run's task folder in master or the task's group folder, and every changed
    /// path is a document path inside that folder's `documents/`. `None` for any other change,
    /// which is judged as a graph edit.
    fn document_write(&self, input: &ApprovalInput) -> Option<ApprovalOpinion> {
        let run_id = input.meta.author.run.as_deref()?;
        let run = self.runs.run(run_id).filter(|run| !run.ended)?;
        let run_repo = run.project.as_ref()?;
        if run_repo.location().id != input.project_id {
            return None;
        }
        let write = run_repo.document_write(input.change_id).ok().flatten()?;
        let task = input.master.node(run.run_task.as_deref()?)?;
        let task_folder = TaskFolder::new(&task.folder)?;
        let below = format!("{task_folder}/{TASKS_DIR}/");
        let has_children = input
            .master
            .nodes()
            .iter()
            .any(|node| node.folder.starts_with(&below));
        let allowed = [DocumentFolder::Task, DocumentFolder::Group]
            .into_iter()
            .filter_map(|folder| writable_folder(&task_folder, folder, has_children))
            .any(|folder| folder == write.folder);
        let summary = input.summary;
        let no_task = summary.touches_no_task()
            && summary.edges_added.is_empty()
            && summary.edges_removed.is_empty()
            && summary.retagged.is_empty()
            && summary.reparented.is_empty()
            && summary.todos_changed.is_empty();
        let prefix = write.documents_prefix();
        let inside = |path: &str| {
            format!("{DEFINITIONS_DIR}/{path}")
                .strip_prefix(&prefix)
                .is_some_and(|rel| DocumentPath::parse(&write.folder, rel).is_ok())
        };
        let confined =
            !summary.files.is_empty() && summary.files.iter().all(|(path, _)| inside(path));
        (allowed && no_task && confined).then(|| {
            ApprovalOpinion::Approve(format!(
                "document write of {} inside {prefix}",
                run.workflow
            ))
        })
    }
}

/// The approval of a record append (`records.rs`), when the change is one: authored by
/// [`RECORDS_WRITER`] with no run, touching no task, and changing only files under
/// `definitions/records/`. The landing checks then hold it to what the engine recorded: an
/// unrecorded change there is refused by `records-by-append`, a recorded one is confined to one
/// line of its log by `record-confined` and to the log it read by `record-unchanged`. `None` for
/// any other change.
fn record_append(input: &ApprovalInput) -> Option<ApprovalOpinion> {
    let author = &input.meta.author;
    if author.name != RECORDS_WRITER || author.run.is_some() {
        return None;
    }
    let summary = input.summary;
    let no_task = summary.touches_no_task()
        && summary.edges_added.is_empty()
        && summary.edges_removed.is_empty()
        && summary.retagged.is_empty()
        && summary.reparented.is_empty()
        && summary.todos_changed.is_empty();
    let records = RECORD_DIR
        .strip_prefix(&format!("{DEFINITIONS_DIR}/"))
        .map(|dir| format!("{dir}/"))?;
    let confined = !summary.files.is_empty()
        && summary
            .files
            .iter()
            .all(|(path, _)| path.starts_with(&records));
    (no_task && confined)
        .then(|| ApprovalOpinion::Approve(format!("record append inside {RECORD_DIR}/")))
}

impl ApprovalHook for GraphEditsScope {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn rule(&self) -> Option<AutomaticRule> {
        Some(AutomaticRule::DeclaredScope)
    }

    fn judge(&self, input: &ApprovalInput) -> ApprovalOpinion {
        let author = &input.meta.author;
        if author.kind() != AuthorKind::Workflow {
            return ApprovalOpinion::NoOpinion;
        }
        // A document write is no graph edit: it is judged whether graph edits are on or not.
        if let Some(approved) = self.document_write(input) {
            return approved;
        }
        if let Some(approved) = record_append(input) {
            return approved;
        }
        if !(self.on)() {
            return ApprovalOpinion::NoOpinion;
        }
        // A change no run made by a writer named to the hook is not a graph edit: another hook
        // judges it. Any other change that names no run waits.
        let Some(run_id) = author.run.as_deref() else {
            if self.runless.contains(&author.name) {
                return ApprovalOpinion::NoOpinion;
            }
            return needs(UNKNOWN_RUN);
        };
        let Some(run) = self.runs.run(run_id).filter(|run| !run.ended) else {
            return needs(UNKNOWN_RUN);
        };
        let Some(run_repo) = run.project.clone() else {
            return needs(UNKNOWN_RUN);
        };
        let workflow = run.workflow.clone();
        let submitted = read_row(&run_repo, &submitted_key(input.change_id));
        match submitted {
            Some(row)
                if submitted_matches(&row, run_id, input.project_id, &run.definition_hash) => {}
            // A run that declares no graph edits made a change of its own: another rule judges.
            None if run.copy.graph_edits.is_none() => return ApprovalOpinion::NoOpinion,
            _ => return needs(NOT_SUBMITTED),
        }
        let (definition, origin) = match declaration(&run) {
            Ok(declared) => declared,
            Err(reason) => return needs(reason),
        };
        let Some(decl) = definition.graph_edits.as_ref() else {
            return needs(format!("{workflow} declares no graph edits"));
        };
        let scope = decl.scope.value;
        let title = project_title(input);
        let outside = |what: &str| {
            needs(format!(
                "{what} is outside the graph edits scope of {workflow}"
            ))
        };
        let own = run_repo.location().id == input.project_id;
        let allowed_project = match scope {
            Scope::None => false,
            Scope::OwnSubtree | Scope::OwnProject => own,
            Scope::Projects => decl
                .projects
                .iter()
                .any(|name| name.value == input.project_id || name.value == title),
        };
        if !allowed_project {
            return outside(&format!("project {title}"));
        }
        if !own || origin == Origin::Profile {
            let key = confirmed_key(&run.definition_hash, input.project_id);
            if read_row(&run_repo, &key).is_none() {
                return needs(format!(
                    "no person confirmed the graph edits of {workflow} in {title} (Enter on the \
                     summary of workflow: run or lanes: start)"
                ));
            }
        }
        let no_refs = BTreeMap::new();
        let no_id = String::new;
        let ctx = ApplyCtx {
            project_id: input.project_id.to_string(),
            run_task: run.run_task.unwrap_or_default(),
            scope,
            live: &NoFacts,
            new_id: &no_id,
            refs: &no_refs,
            edge_scope: crate::edge_scope::edge_scope(),
        };
        if let Some(task) = task_outside(input, &ctx) {
            return outside(&task);
        }
        let nodes = task_nodes(input);
        if let Some((path, _)) = input
            .summary
            .files
            .iter()
            .find(|(path, _)| !path_allowed(input, &ctx, &nodes, path))
        {
            return outside(path);
        }
        ApprovalOpinion::Approve(format!(
            "graph edits of {workflow} inside {}, {}",
            scope.as_str(),
            origin.words()
        ))
    }
}

//! The read tools about tasks: `get_context` and `list_tasks`.

use std::path::Path;

use bongos_mcp_model::{
    GetContextInput, ListTasksInput, ScopeTarget, SessionIdentity, SessionKind, Stage, parse_input,
};
use bongos_work_model::derive::{self, State};
use bongos_work_model::graph::state_label;
use bongos_work_model::layout::NOTES_DIR;
use bongos_work_model::notes::note_title;
use bongos_work_model::store::{Project, Task, WorkTree};
use serde_json::{Value, json};

use super::ToolContext;

/// One task of the tree with what the scope check and the output need.
pub(super) struct Entry<'a> {
    pub(super) task: &'a Task,
    pub(super) id: &'a str,
    pub(super) project: Option<&'a Project>,
    /// The task's own id first, then the ids of its ancestors up to the root.
    chain: Vec<String>,
    pub(super) parent: Option<&'a Task>,
    /// A project's top group, which stands for the project and is not listed as a task.
    top: bool,
}

pub(super) fn collect<'a>(tree: &'a WorkTree) -> Vec<Entry<'a>> {
    fn visit<'a>(
        task: &'a Task,
        project: Option<&'a Project>,
        parent: Option<&'a Task>,
        ancestors: &[String],
        top: bool,
        out: &mut Vec<Entry<'a>>,
    ) {
        let Some(id) = task.id() else {
            return;
        };
        let mut chain = vec![id.to_string()];
        chain.extend(ancestors.iter().cloned());
        for child in &task.children {
            visit(child, project, Some(task), &chain, false, out);
        }
        out.push(Entry {
            task,
            id,
            project,
            chain,
            parent,
            top,
        });
    }
    let mut out = Vec::new();
    for project in &tree.projects {
        visit(&project.task, Some(project), None, &[], true, &mut out);
    }
    for activity in &tree.activities {
        for oneoff in &activity.oneoffs {
            visit(oneoff, None, None, &[], false, &mut out);
        }
    }
    out
}

pub(super) fn project_id(project: &Project) -> String {
    project
        .file
        .as_ref()
        .and_then(|file| file.id.clone())
        .unwrap_or_else(|| project.slug.clone())
}

pub(super) fn project_matches(project: &Project, wanted: &str) -> bool {
    project.slug == wanted
        || project
            .file
            .as_ref()
            .and_then(|file| file.id.as_deref())
            .is_some_and(|id| id == wanted)
}

fn project_name(project: &Project) -> String {
    project
        .file
        .as_ref()
        .map(|file| file.title.clone())
        .unwrap_or_else(|| project.slug.clone())
}

/// The scope target of an entry, built from the work store. The project is named as the
/// session names it when it is the session's own.
pub(super) fn target_of(context: &ToolContext, entry: &Entry) -> ScopeTarget {
    let project = entry
        .project
        .map(|project| match &context.identity.project {
            Some(own) if project_matches(project, own) => own.clone(),
            _ => project_id(project),
        });
    ScopeTarget {
        project,
        task: Some(entry.id.to_string()),
        task_ancestors: entry.chain.clone(),
    }
}

pub(super) fn unknown_task(id: &str) -> String {
    format!("unknown task `{id}`; call list_tasks to see valid ids")
}

fn stage_of(task: &Task, tree: &WorkTree) -> (State, String) {
    let state = derive::state(task, tree);
    let label = state_label(state);
    let stage = match derive::current_todo(task) {
        Some(todo) => format!("{label}: {}", todo.name),
        None => label.to_string(),
    };
    (state, stage)
}

fn stage_matches(wanted: Stage, state: State) -> bool {
    match wanted {
        Stage::Plan => matches!(state, State::Ready | State::Blocked),
        Stage::Implement => state == State::InProgress,
        Stage::Review => matches!(state, State::Review | State::Implemented),
        Stage::Done => matches!(state, State::Done | State::Merged),
    }
}

fn dependencies(entry: &Entry) -> Vec<String> {
    let Some(file) = &entry.task.file else {
        return Vec::new();
    };
    let mut ids: Vec<String> = file.depends_on_ids();
    for edge in &file.after {
        let sibling = entry
            .parent
            .and_then(|parent| parent.children.iter().find(|child| child.slug == edge.task))
            .and_then(|sibling| sibling.id());
        ids.push(sibling.unwrap_or(&edge.task).to_string());
    }
    ids
}

fn pull_requests(task: &Task) -> Vec<String> {
    let mut urls: Vec<String> = Vec::new();
    if let Some(result) = task.file.as_ref().and_then(|file| file.result.as_ref()) {
        for url in result.url.iter().chain(&result.urls) {
            if !urls.contains(url) {
                urls.push(url.clone());
            }
        }
    }
    urls
}

/// The notes under `<dir>/notes/`: the path relative to it as the id, and the title.
fn notes_of(dir: &Path) -> Vec<Value> {
    fn scan(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
        let Ok(read) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in read.flatten() {
            let path = entry.path();
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            if path.is_dir() {
                scan(root, &path, out);
            } else if path.extension().is_some_and(|extension| extension == "md") {
                let Ok(relative) = path.strip_prefix(root) else {
                    continue;
                };
                let id = relative.to_string_lossy().replace('\\', "/");
                let title = std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|text| note_title(&text))
                    .unwrap_or_else(|| {
                        path.file_stem()
                            .map(|stem| stem.to_string_lossy().into_owned())
                            .unwrap_or_default()
                    });
                out.push((id, title));
            }
        }
    }
    let root = dir.join(NOTES_DIR);
    let mut found = Vec::new();
    scan(&root, &root, &mut found);
    found.sort();
    found
        .into_iter()
        .map(|(id, title)| json!({ "id": id, "title": title }))
        .collect()
}

pub(super) fn task_fields(context: &ToolContext, entry: &Entry) -> (State, Value) {
    let (state, stage) = stage_of(entry.task, context.tree);
    let file = entry.task.file.as_ref();
    let value = json!({
        "id": entry.id,
        "title": entry.task.goal(),
        "stage": stage,
        "dependencies": dependencies(entry),
        "branch": file.and_then(|file| file.branch.clone()),
        "worktree": file.and_then(|file| file.worktree.clone()),
    });
    (state, value)
}

fn session_type(context: &ToolContext) -> &'static str {
    session_kind(context.identity)
}

/// The kind of a session as outputs and the call log name it.
pub(super) fn session_kind(identity: &SessionIdentity) -> &'static str {
    match identity.kind {
        SessionKind::Chat { .. } => "chat",
        SessionKind::Step { .. } => "step",
        SessionKind::Manual => "manual",
    }
}

/// `get_context`: the project, task, notes and pull requests of the calling session. The task is
/// the one in the session's identity, never the task focused in the IDE.
pub fn get_context(context: &ToolContext, input: &Value) -> Result<Value, String> {
    parse_input::<GetContextInput>(input.clone())?;
    let entries = collect(context.tree);
    let identity = context.identity;
    let session_type = session_type(context);

    let Some(task_id) = &identity.task else {
        let target = ScopeTarget {
            project: identity.project.clone(),
            task: None,
            task_ancestors: Vec::new(),
        };
        context.check(&target)?;
        let project = identity.project.as_deref().and_then(|wanted| {
            context
                .tree
                .projects
                .iter()
                .find(|project| project_matches(project, wanted))
        });
        return Ok(json!({
            "project": identity.project.as_ref().map(|id| json!({
                "id": id,
                "name": project.map(project_name).unwrap_or_else(|| id.clone()),
            })),
            "task": null,
            "notes": project.map(|project| notes_of(&project.task.dir)).unwrap_or_default(),
            "pull_requests": Vec::<String>::new(),
            "session_type": session_type,
        }));
    };

    let entry = entries
        .iter()
        .find(|entry| entry.id == task_id)
        .ok_or_else(|| unknown_task(task_id))?;
    context.check(&target_of(context, entry))?;
    let (_, task) = task_fields(context, entry);
    Ok(json!({
        "project": entry.project.map(|project| json!({
            "id": identity.project.clone().unwrap_or_else(|| project_id(project)),
            "name": project_name(project),
        })),
        "task": task,
        "notes": notes_of(&entry.task.dir),
        "pull_requests": pull_requests(entry.task),
        "session_type": session_type,
    }))
}

/// `list_tasks`: the tasks the session may see, filtered by project, stage and blocked state.
/// Archived tasks (of an archived project, or cancelled) are left out unless asked for.
pub fn list_tasks(context: &ToolContext, input: &Value) -> Result<Value, String> {
    let input: ListTasksInput = parse_input(input.clone())?;
    let include_archived = input.include_archived.unwrap_or(false);
    let mut tasks = Vec::new();
    for entry in collect(context.tree) {
        if entry.top {
            continue;
        }
        if let Some(wanted) = &input.project
            && !entry
                .project
                .is_some_and(|project| project_matches(project, wanted))
        {
            continue;
        }
        if context.check(&target_of(context, &entry)).is_err() {
            continue;
        }
        let (state, mut value) = task_fields(context, &entry);
        let archived = state == State::Cancelled
            || entry
                .project
                .and_then(|project| project.file.as_ref())
                .is_some_and(|file| file.archived);
        if archived && !include_archived {
            continue;
        }
        if input
            .stage
            .is_some_and(|stage| !stage_matches(stage, state))
        {
            continue;
        }
        let blocked = derive::blocked(entry.task, context.tree);
        if input.blocked.is_some_and(|wanted| wanted != blocked) {
            continue;
        }
        value["project"] = json!(entry.project.map(project_id));
        value["blocked"] = json!(blocked);
        value["archived"] = json!(archived);
        value["pull_requests"] = json!(pull_requests(entry.task));
        value["notes"] = json!(notes_of(&entry.task.dir));
        tasks.push(value);
    }
    Ok(json!({ "tasks": tasks }))
}

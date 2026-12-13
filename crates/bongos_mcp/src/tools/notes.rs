//! The note tools: `list_notes` reads the notes of a task or project, `add_note` writes one.
//!
//! A note's id is its path relative to the scope's `notes/` folder, as `get_context` names it.
//! `add_note` creates the note with the Notes views' own `create_note`, then writes the body, as
//! one operation on the store's serial writer, so the Notes views and the Work tree see it
//! exactly as they see a note made in the IDE.

use std::path::{Component, Path, PathBuf};

use bongos_mcp_model::{AddNoteInput, ListNotesInput, ScopeTarget, SessionIdentity, parse_input};
use bongos_notes_model::{ops, scan};
use bongos_work::WriteError;
use bongos_work_model::files::write_atomic;
use bongos_work_model::layout::NOTES_DIR;
use bongos_work_model::notes::note_title;
use gpui::{AsyncApp, WeakEntity};
use serde_json::{Value, json};

use super::tasks_read::{collect, project_id, project_matches, target_of, unknown_task};
use super::{CallOutcome, ToolContext, ToolHost, WriteCall};

/// Where a note or chat tool acts: a task, or a whole project.
pub(super) struct ScopeDir {
    /// The task or project directory; `notes/` and `chats/` sit in it.
    pub(super) dir: PathBuf,
    /// What the scope check is asked about.
    pub(super) target: ScopeTarget,
    /// The id of the task, or of the project's top group for a project scope: the task the
    /// writer guards a write to this scope with.
    pub(super) guard_task: String,
    pub(super) task: Option<String>,
    pub(super) project: Option<String>,
}

/// The scope of a call: the named task, else the named project, else the session's task, else the
/// session's project.
pub(super) fn resolve_scope(
    context: &ToolContext,
    task: Option<&str>,
    project: Option<&str>,
) -> Result<ScopeDir, String> {
    let identity: &SessionIdentity = context.identity;
    let (task, project) = match (task, project) {
        (Some(task), _) => (Some(task.to_string()), None),
        (None, Some(project)) => (None, Some(project.to_string())),
        (None, None) => (identity.task.clone(), identity.project.clone()),
    };
    if let Some(task) = task {
        let entries = collect(context.tree);
        let entry = entries
            .iter()
            .find(|entry| entry.id == task)
            .ok_or_else(|| unknown_task(&task))?;
        return Ok(ScopeDir {
            dir: entry.task.dir.clone(),
            target: target_of(context, entry),
            guard_task: task.clone(),
            task: Some(task),
            project: entry.project.map(project_id),
        });
    }
    let wanted = project.ok_or_else(|| {
        "this session has no task or project; pass `task` or `project`".to_string()
    })?;
    let found = context
        .tree
        .projects
        .iter()
        .find(|project| project_matches(project, &wanted))
        .ok_or_else(|| format!("unknown project `{wanted}`; call list_tasks to see projects"))?;
    let top = found
        .task
        .id()
        .ok_or_else(|| format!("project `{wanted}` has no task.toml"))?;
    let named = match &identity.project {
        Some(own) if project_matches(found, own) => own.clone(),
        _ => project_id(found),
    };
    Ok(ScopeDir {
        dir: found.task.dir.clone(),
        target: ScopeTarget {
            project: Some(named.clone()),
            task: None,
            task_ancestors: Vec::new(),
        },
        guard_task: top.to_string(),
        task: None,
        project: Some(named),
    })
}

/// The id of a scanned note: its path relative to `notes/`.
fn note_id(path: &str) -> &str {
    path.strip_prefix("notes/").unwrap_or(path)
}

/// The file of note `id` under `<dir>/notes/`; refuses ids that leave the folder or name hidden
/// files.
fn note_file(dir: &Path, id: &str) -> Result<PathBuf, String> {
    let relative = Path::new(id);
    let plain = relative.components().all(|part| match part {
        Component::Normal(name) => !name.to_string_lossy().starts_with('.'),
        _ => false,
    });
    if !plain {
        return Err(format!(
            "unknown note `{id}`; call list_notes to see note ids"
        ));
    }
    Ok(dir.join(NOTES_DIR).join(relative))
}

/// `list_notes`: the ids and titles of the scope's notes; with `note`, also that note's file
/// exactly as it is on disk, as `text`.
pub fn list_notes(context: &ToolContext, input: &Value) -> Result<Value, String> {
    let input: ListNotesInput = parse_input(input.clone())?;
    let scope = resolve_scope(context, input.task.as_deref(), input.project.as_deref())?;
    context.check(&scope.target)?;
    let notes: Vec<Value> = scan(&scope.dir)
        .entries
        .iter()
        .map(|entry| json!({ "id": note_id(&entry.path), "title": entry.title }))
        .collect();
    let mut output = json!({ "notes": notes });
    if let Some(id) = &input.note {
        let path = note_file(&scope.dir, id)?;
        let bytes = std::fs::read(&path)
            .map_err(|_| format!("unknown note `{id}`; call list_notes to see note ids"))?;
        let text = String::from_utf8(bytes)
            .map_err(|_| format!("note `{id}` is not text, so it cannot be read"))?;
        output["text"] = json!(text);
    }
    Ok(output)
}

/// `add_note`: a new note in the session's task (or the named task, or the project with
/// `project`), titled and with its body, written on the store's writer.
pub fn add_note(
    host: &mut ToolHost,
    call: WriteCall,
    cx: &mut gpui::Context<ToolHost>,
) -> gpui::Task<CallOutcome> {
    let prepared = (|| -> Result<_, String> {
        let input: AddNoteInput = parse_input(call.input.clone())?;
        let tree = host.snapshot(cx)?;
        let context = ToolContext {
            tree: &tree,
            identity: &call.identity,
        };
        let project_scope = input.project.unwrap_or(false);
        let scope = if project_scope {
            let own = call.identity.project.as_deref().ok_or_else(|| {
                "this session has no project; add the note to a task instead".to_string()
            })?;
            resolve_scope(&context, None, Some(own))?
        } else {
            resolve_scope(&context, input.task.as_deref(), None)?
        };
        context.check(&scope.target)?;
        let ctx = host.write_context(&call.identity);
        Ok((input, scope, ctx, project_scope))
    })();
    let (input, scope, ctx, project_scope) = match prepared {
        Ok(prepared) => prepared,
        Err(message) => return gpui::Task::ready(CallOutcome::plain(Err(message))),
    };
    let ScopeDir {
        dir,
        guard_task,
        task,
        project,
        ..
    } = scope;
    let title = input.title.clone();
    let body = input.body.clone();
    let write = host.store().update(cx, |store, cx| {
        let dir = dir.clone();
        store.write_files(
            ctx,
            &guard_task,
            move || -> Result<PathBuf, WriteError> {
                let failed = |error: std::io::Error| WriteError::Failed(error.to_string());
                let path = ops::create_note(&dir, &title, &[], project_scope).map_err(failed)?;
                let mut text = std::fs::read_to_string(&path).map_err(failed)?;
                text.push_str(&body);
                if !text.ends_with('\n') {
                    text.push('\n');
                }
                write_atomic(&path, text.as_bytes()).map_err(failed)?;
                Ok(path)
            },
            cx,
        )
    });
    cx.spawn(async move |_: WeakEntity<ToolHost>, _: &mut AsyncApp| {
        let result = write.await.map_err(|error| error.to_string()).map(|path| {
            let id = path
                .strip_prefix(dir.join(NOTES_DIR))
                .map(|relative| relative.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            let title = std::fs::read_to_string(&path)
                .ok()
                .and_then(|text| note_title(&text))
                .unwrap_or(input.title);
            json!({ "note": {
                "id": id,
                "title": title,
                "body": input.body,
                "task": task,
                "project": project.unwrap_or_default(),
            } })
        });
        CallOutcome::plain(result)
    })
}

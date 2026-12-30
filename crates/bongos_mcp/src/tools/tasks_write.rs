//! The write tools about tasks: `create_task` and `update_task_stage`.
//!
//! Both run the same commands the Work panel runs, as one change on the store's serial writer. The
//! command is checked once against the snapshot, so a refusal comes back before anything is
//! queued, and again on the writer, which runs it against the tree it is about to write (and runs
//! it again when the files changed under it).

use std::sync::Arc;

use bongos_mcp_model::{
    CreateTaskInput, ScopeTarget, SessionKind, Stage, UpdateTaskStageInput, parse_input,
};
use bongos_work::{LandingVerdict, WriteError, WriteOutcome};
use bongos_work_model::commands::{self, Change, Context, NewTask, Outcome, Write};
use bongos_work_model::derive::{self, Shape, State};
use bongos_work_model::graph::state_label;
use bongos_work_model::slug::slugify;
use bongos_work_model::store::{Task, WorkTree};
use bongos_work_model::{Edge, Extra, HistoryEntry, TaskFile, TodoRole, TodoState, UnblockPoint};
use gpui::{AsyncApp, WeakEntity};
use serde_json::{Value, json};

use super::tasks_read::{
    Entry, collect, project_id, project_matches, target_of, task_fields, unknown_task,
};
use super::{CallOutcome, ToolContext, ToolHost, WriteCall};

/// A hook the `update_task_stage` batch calls before each todo completion, with its index in the
/// batch. An error ends the batch, which then writes nothing.
pub type BatchHook = Arc<dyn Fn(usize) -> Result<(), String> + Send + Sync>;

/// The activity of the one-offs `create_task` makes outside any task.
pub const ONEOFF_ACTIVITY: &str = "mcp";

/// The `extra` key of a task file that holds `create_task`'s `plan_ref`.
pub const PLAN_REF_KEY: &str = "plan_ref";

/// The `extra` key of a task file that holds `create_task`'s `body`.
pub const BODY_KEY: &str = "body";

fn find<'a>(entries: &'a [Entry<'a>], id: &str) -> Result<&'a Entry<'a>, String> {
    entries
        .iter()
        .find(|entry| entry.id == id)
        .ok_or_else(|| unknown_task(id))
}

/// The full record of the task `id` in `tree`, as every write returns it.
fn record(context: &ToolContext, id: &str) -> Result<Value, String> {
    let entries = collect(context.tree);
    let entry = find(&entries, id)?;
    let (_, mut value) = task_fields(context, entry);
    value["project"] = json!(entry.project.map(project_id));
    value["parent"] = json!(entry.parent.and_then(Task::id));
    Ok(value)
}

fn refusal(error: WriteError) -> String {
    error.to_string()
}

// ---------------------------------------------------------------------------------------------
// create_task

/// Where `create_task` puts the new task.
#[derive(Clone, Debug, PartialEq)]
enum Where {
    /// Under the task with this id.
    Under(String),
    /// A one-off of [`ONEOFF_ACTIVITY`] in the project whose top group has this id.
    OneOffInProject(String),
    /// A one-off of [`ONEOFF_ACTIVITY`] outside any project.
    OneOff,
    /// A one-off of [`ONEOFF_ACTIVITY`] in the one-offs project with this title (project
    /// repositories on), looked up when the write runs.
    OneOffsProject(String),
}

/// The top group of the one-offs project titled `title`, or why there is none.
fn oneoffs_top<'a>(tree: &'a WorkTree, title: &str) -> Result<&'a str, String> {
    bongos_work::oneoffs_project_top(tree, title)
        .ok_or_else(|| format!("the project {title} for one-offs is not loaded; try again"))
}

/// The placement and the scope target it is checked against.
fn placement(
    context: &ToolContext,
    input: &CreateTaskInput,
) -> Result<(Where, ScopeTarget), String> {
    let entries = collect(context.tree);
    let identity = context.identity;
    let under = |id: &str| -> Result<(Where, ScopeTarget), String> {
        let entry = find(&entries, id)?;
        Ok((Where::Under(id.to_string()), target_of(context, entry)))
    };
    if let Some(parent) = &input.parent {
        return under(parent);
    }
    if input.project.is_none()
        && let Some(own) = &identity.task
    {
        let entry = find(&entries, own)?;
        if derive::shape(entry.task, context.tree) == Shape::Group {
            return under(own);
        }
        if let Some(parent) = entry.parent.and_then(Task::id) {
            return under(parent);
        }
    }
    let Some(wanted) = input.project.as_ref().or(identity.project.as_ref()) else {
        return Ok((
            Where::OneOff,
            ScopeTarget {
                project: None,
                task: None,
                task_ancestors: Vec::new(),
            },
        ));
    };
    let project = context
        .tree
        .projects
        .iter()
        .find(|project| project_matches(project, wanted))
        .ok_or_else(|| format!("unknown project `{wanted}`; call list_tasks to see projects"))?;
    let top = project
        .task
        .id()
        .ok_or_else(|| format!("project `{wanted}` has no task.toml"))?;
    let (_, target) = under(top)?;
    Ok((Where::OneOffInProject(top.to_string()), target))
}

/// The tasks the new task will sit beside.
fn siblings<'a>(tree: &'a WorkTree, place: &Where) -> Vec<&'a Task> {
    let activity = slugify(ONEOFF_ACTIVITY);
    let project_top = match place {
        Where::OneOffInProject(top) => Some(top.as_str()),
        Where::OneOffsProject(title) => bongos_work::oneoffs_project_top(tree, title),
        Where::Under(_) | Where::OneOff => None,
    };
    match place {
        Where::Under(parent) => tree
            .task_by_id(parent)
            .map(|parent| parent.children.iter().collect())
            .unwrap_or_default(),
        Where::OneOffInProject(_) | Where::OneOffsProject(_) => project_top
            .and_then(|top| tree.task_by_id(top))
            .into_iter()
            .flat_map(|top| &top.children)
            .filter(|group| {
                group
                    .file
                    .as_ref()
                    .and_then(|file| file.activity.as_deref())
                    .is_some_and(|known| slugify(known) == activity)
            })
            .flat_map(|group| &group.children)
            .collect(),
        Where::OneOff => tree
            .activities
            .iter()
            .filter(|known| known.slug == activity)
            .flat_map(|known| &known.oneoffs)
            .collect(),
    }
}

/// The `after` edges for `depends_on`, each naming a sibling by slug. A dependency that is not a
/// sibling of the new task refuses the whole call.
fn edges(tree: &WorkTree, place: &Where, depends_on: &[String]) -> Result<Vec<Edge>, String> {
    let siblings = siblings(tree, place);
    depends_on
        .iter()
        .map(|id| {
            let sibling = siblings
                .iter()
                .find(|task| task.id() == Some(id.as_str()))
                .ok_or_else(|| {
                    format!(
                        "`{id}` is not a sibling of the new task; depends_on names tasks under \
                         the same parent, so nothing was created"
                    )
                })?;
            Ok(Edge {
                task: sibling.slug.clone(),
                unblock: UnblockPoint::Merged,
                extra: Extra::new(),
            })
        })
        .collect()
}

/// The `create_task` command: the new task with its edges and plan reference.
fn create_command(
    tree: &WorkTree,
    ctx: &Context,
    place: &Where,
    new: &NewTask,
    depends_on: &[String],
    extra: &Extra,
) -> Outcome {
    let after = edges(tree, place, depends_on)?;
    let mut change = match place {
        Where::Under(parent) => commands::new_child(tree, ctx, parent, new.clone()),
        Where::OneOffInProject(top) => {
            commands::new_oneoff_in_project(tree, ctx, top, ONEOFF_ACTIVITY, new.clone())
        }
        Where::OneOff => commands::new_oneoff(tree, ctx, ONEOFF_ACTIVITY, new.clone()),
        Where::OneOffsProject(title) => {
            let top = oneoffs_top(tree, title)?;
            commands::new_oneoff_in_project(tree, ctx, top, ONEOFF_ACTIVITY, new.clone())
        }
    }?;
    let dir = change.dir.clone();
    let file = task_file_mut(&mut change, &dir)?;
    file.after.extend(after);
    file.extra.extend(extra.clone());
    Ok(change)
}

fn task_file_mut<'a>(
    change: &'a mut Change,
    dir: &std::path::Path,
) -> Result<&'a mut TaskFile, String> {
    change
        .writes
        .iter_mut()
        .find_map(|write| match write {
            Write::Task { dir: written, file } if written == dir => Some(file),
            _ => None,
        })
        .ok_or_else(|| "the change writes no task file".to_string())
}

/// `create_task`: a new task under the session's task when it is a group, else beside it, else
/// a one-off in the session's project (or outside any project: in the one-offs project while
/// project repositories are on, made first when it does not exist yet). With `start`, its worktree
/// is made with the window-free start.
pub fn create_task(
    host: &mut ToolHost,
    call: WriteCall,
    cx: &mut gpui::Context<ToolHost>,
) -> gpui::Task<CallOutcome> {
    let resolved = (|| -> Result<_, String> {
        let input: CreateTaskInput = parse_input(call.input.clone())?;
        let tree = host.snapshot(cx)?;
        let context = ToolContext {
            tree: &tree,
            identity: &call.identity,
        };
        let (place, target) = placement(&context, &input)?;
        context.check(&target)?;
        Ok((input, tree, place))
    })();
    let (input, tree, place) = match resolved {
        Ok(resolved) => resolved,
        Err(message) => return gpui::Task::ready(CallOutcome::plain(Err(message))),
    };
    if place != Where::OneOff {
        return create_at(host, call, input, place, cx);
    }
    let ensuring = bongos_work::ensure_oneoffs_project_headless(&tree, cx);
    cx.spawn(async move |this: WeakEntity<ToolHost>, cx: &mut AsyncApp| {
        let place = match ensuring.await {
            Ok(None) => Where::OneOff,
            Ok(Some(title)) => Where::OneOffsProject(title),
            Err(error) => return CallOutcome::plain(Err(format!("{error:#}"))),
        };
        match this.update(cx, |host, cx| create_at(host, call, input, place, cx)) {
            Ok(created) => created.await,
            Err(_) => CallOutcome::plain(Err("the MCP server stopped".to_string())),
        }
    })
}

/// Files the new task at `place`, checked against the store's current tree first.
fn create_at(
    host: &mut ToolHost,
    call: WriteCall,
    input: CreateTaskInput,
    place: Where,
    cx: &mut gpui::Context<ToolHost>,
) -> gpui::Task<CallOutcome> {
    let prepared = (|| -> Result<_, String> {
        let tree = host.snapshot(cx)?;
        let depends_on = input.depends_on.clone().unwrap_or_default();
        let mut extra = Extra::new();
        if let Some(plan_ref) = &input.plan_ref {
            extra.insert(
                PLAN_REF_KEY.to_string(),
                toml::Value::String(plan_ref.clone()),
            );
        }
        if let Some(body) = input.body.as_ref().filter(|body| !body.trim().is_empty()) {
            extra.insert(BODY_KEY.to_string(), toml::Value::String(body.clone()));
        }
        let new = NewTask {
            goal: input.title.clone(),
            ..NewTask::default()
        };
        let ctx = host.write_context(&call.identity);
        // Checked here first, so a refusal (a non-sibling dependency) queues nothing. A one-offs
        // project made just now may not be in the snapshot yet; the writer's tree has it.
        let fresh_oneoffs = match &place {
            Where::OneOffsProject(title) => {
                bongos_work::oneoffs_project_top(&tree, title).is_none()
            }
            _ => false,
        };
        if !fresh_oneoffs {
            create_command(&tree, &ctx, &place, &new, &depends_on, &extra)?;
        }
        Ok((
            place,
            new,
            depends_on,
            extra,
            ctx,
            input.start.unwrap_or(false),
        ))
    })();
    let (place, new, depends_on, extra, ctx, start) = match prepared {
        Ok(prepared) => prepared,
        Err(message) => return gpui::Task::ready(CallOutcome::plain(Err(message))),
    };
    let start_ctx = ctx.clone();
    // Watched before the write: a task made in a project repository exists once its change lands.
    let landings = bongos_work::watch_landings(cx);
    let write = host.store().update(cx, |store, cx| {
        store.write_outcome(
            ctx,
            move |tree, ctx| create_command(tree, ctx, &place, &new, &depends_on, &extra),
            cx,
        )
    });
    let identity = call.identity;
    cx.spawn(async move |this: WeakEntity<ToolHost>, cx: &mut AsyncApp| {
        let result = async {
            let outcome = write.await.map_err(refusal)?;
            let id = outcome
                .change()
                .file()
                .map(|file| file.id.clone())
                .ok_or_else(|| "the new task has no file".to_string())?;
            if let WriteOutcome::Landing { change_id, .. } = &outcome {
                match landings.verdict(change_id).await {
                    LandingVerdict::Landed => {}
                    LandingVerdict::Held(reason) | LandingVerdict::Ended(reason) => {
                        return Err(format!(
                            "`{id}` is proposed but not created yet: its change {change_id} \
                             did not land ({reason}); it shows in list_tasks once it lands, so \
                             do not create it again"
                        ));
                    }
                }
            }
            let mut started = None;
            if start {
                let starting = this
                    .update(cx, |_, cx| {
                        bongos_work::start_task_headless(&id, None, start_ctx, cx)
                    })
                    .map_err(|_| "the MCP server stopped".to_string())?;
                started = Some(starting.await.map_err(|message| {
                    format!("`{id}` was created, but its worktree was not: {message}")
                })?);
            }
            let tree = this
                .update(cx, |host, cx| host.snapshot(cx))
                .map_err(|_| "the MCP server stopped".to_string())??;
            let context = ToolContext {
                tree: &tree,
                identity: &identity,
            };
            let mut output = json!({ "task": record(&context, &id)? });
            if let Some(started) = started {
                output["after_start"] = json!(started.after_start);
                output["skipped"] = json!(started.skipped);
            }
            Ok(output)
        }
        .await;
        CallOutcome::plain(result)
    })
}

// ---------------------------------------------------------------------------------------------
// update_task_stage

/// The message for a dependency that is not at its unblock point.
fn waiting_message(id: &str, target: &Task, tree: &WorkTree) -> String {
    let state = derive::state(target, tree);
    let phrase = match state {
        State::Review => "in review".to_string(),
        State::InProgress => "in progress".to_string(),
        other => state_label(other).to_lowercase(),
    };
    format!(
        "`{id}` waits on `{}`, which is {phrase}; finish it or, from a chat, pass \
         override_dependencies",
        target.id().unwrap_or(&target.slug)
    )
}

fn stage_name(stage: Stage) -> &'static str {
    match stage {
        Stage::Plan => "plan",
        Stage::Implement => "implement",
        Stage::Review => "review",
        Stage::Done => "done",
    }
}

/// How many todo completions take the task `id` to `stage`, after every check that comes before
/// a write.
fn completions(tree: &WorkTree, id: &str, stage: Stage, override_: bool) -> Result<usize, String> {
    let task = tree.task_by_id(id).ok_or_else(|| unknown_task(id))?;
    if derive::shape(task, tree) == Shape::Group {
        return Err(format!(
            "`{id}` is a group, which has no stages of its own; move its tasks instead"
        ));
    }
    let file = task
        .file
        .as_ref()
        .ok_or_else(|| format!("`{id}` has no task.toml"))?;
    let todos = &file.todos;
    let open_before = |end: usize| {
        todos[..end]
            .iter()
            .filter(|todo| todo.state == TodoState::Open)
            .count()
    };
    let implement = todos
        .iter()
        .position(|todo| todo.role == Some(TodoRole::ProducesBranch));
    let lacks = || {
        let names: Vec<&str> = todos.iter().map(|todo| todo.name.as_str()).collect();
        format!(
            "`{id}` has no {} stage: none of its todos has the implement role; its todos are: {}",
            stage_name(stage),
            if names.is_empty() {
                "none".to_string()
            } else {
                names.join(", ")
            }
        )
    };
    let count = match stage {
        Stage::Plan => {
            if todos.iter().any(|todo| todo.state == TodoState::Done) {
                return Err("moving a task back is a Work panel action".to_string());
            }
            0
        }
        Stage::Implement => open_before(implement.ok_or_else(lacks)?),
        Stage::Review => open_before(implement.ok_or_else(lacks)? + 1),
        Stage::Done => open_before(todos.len()),
    };
    if count > 0 && !override_ {
        if let Some(target) = derive::blocking_targets(task, tree).first() {
            return Err(waiting_message(id, target, tree));
        }
    }
    Ok(count)
}

fn set_file(tree: &mut WorkTree, id: &str, file: &TaskFile) {
    let mut visit = |task: &mut Task| {
        if task.id() == Some(id) {
            task.file = Some(file.clone());
        }
    };
    for project in &mut tree.projects {
        project.task.walk_mut(&mut visit);
    }
    for activity in &mut tree.activities {
        for oneoff in &mut activity.oneoffs {
            oneoff.walk_mut(&mut visit);
        }
    }
}

/// The `update_task_stage` command: one `advance` per todo, chained on a copy of the tree so the
/// whole batch is one change. Any refusal on the way refuses the batch. Also answers whether a
/// dependency was in the way (so the batch went through only by the override).
fn stage_command(
    tree: &WorkTree,
    ctx: &Context,
    id: &str,
    stage: Stage,
    overridden_by: Option<&str>,
    hook: Option<&BatchHook>,
) -> Result<(Option<Change>, bool), String> {
    let count = completions(tree, id, stage, overridden_by.is_some())?;
    // The override is only worth a history line when a dependency was in the way.
    let blocked = count > 0
        && tree
            .task_by_id(id)
            .is_some_and(|task| !derive::blocking_targets(task, tree).is_empty());
    let mut working = tree.clone();
    let mut last: Option<Change> = None;
    for step in 0..count {
        if let Some(hook) = hook {
            hook(step)?;
        }
        let change = commands::advance(&working, ctx, id, overridden_by.is_some())?;
        let file = change
            .file()
            .ok_or_else(|| format!("advancing `{id}` wrote no task file"))?
            .clone();
        set_file(&mut working, id, &file);
        last = Some(change);
    }
    let Some(mut change) = last else {
        return Ok((None, blocked));
    };
    if let Some(name) = overridden_by
        && blocked
    {
        let dir = change.dir.clone();
        task_file_mut(&mut change, &dir)?
            .history
            .push(HistoryEntry {
                at: ctx.at,
                by: ctx.by.clone(),
                event: format!("dependencies overridden by chat {name}"),
                detail: None,
                extra: Extra::new(),
            });
    }
    Ok((Some(change), blocked))
}

/// `update_task_stage` (D15): completes the todos that take the task to the stage, all in one
/// change. A task blocked by a dependency is refused unless a chat passes
/// `override_dependencies`.
pub fn update_task_stage(
    host: &mut ToolHost,
    call: WriteCall,
    cx: &mut gpui::Context<ToolHost>,
) -> gpui::Task<CallOutcome> {
    let prepared = (|| -> Result<_, String> {
        let input: UpdateTaskStageInput = parse_input(call.input.clone())?;
        let override_ = input.override_dependencies.unwrap_or(false);
        let overridden_by = match (&call.identity.kind, override_) {
            (_, false) => None,
            (SessionKind::Chat { .. }, true) => Some(call.identity.label.clone()),
            (_, true) => return Err("override is only for chats".to_string()),
        };
        let id = input
            .task
            .clone()
            .or_else(|| call.identity.task.clone())
            .ok_or_else(|| {
                "this session has no task; pass `task`, an id from list_tasks".to_string()
            })?;
        let tree = host.snapshot(cx)?;
        let context = ToolContext {
            tree: &tree,
            identity: &call.identity,
        };
        let entries = collect(&tree);
        context.check(&target_of(&context, find(&entries, &id)?))?;
        let ctx = host.write_context(&call.identity);
        let (change, blocked) = stage_command(
            &tree,
            &ctx,
            &id,
            input.stage,
            overridden_by.as_deref(),
            None,
        )?;
        Ok((
            id,
            input.stage,
            overridden_by,
            ctx,
            change.is_some(),
            blocked,
            tree,
        ))
    })();
    let (id, stage, overridden_by, ctx, writes, blocked, tree) = match prepared {
        Ok(prepared) => prepared,
        Err(message) => return gpui::Task::ready(CallOutcome::plain(Err(message))),
    };
    let identity = call.identity;
    if !writes {
        let context = ToolContext {
            tree: &tree,
            identity: &identity,
        };
        let result = record(&context, &id).map(|task| json!({ "task": task }));
        // Nothing is written, so nothing was overridden.
        return gpui::Task::ready(CallOutcome {
            result,
            override_: false,
        });
    }
    let hook = host.batch_hook();
    let write = host.store().update(cx, |store, cx| {
        let id = id.clone();
        store.write_outcome(
            ctx,
            move |tree, ctx| match stage_command(
                tree,
                ctx,
                &id,
                stage,
                overridden_by.as_deref(),
                hook.as_ref(),
            )?
            .0
            {
                Some(change) => Ok(change),
                None => Err(format!("`{id}` is already at that stage")),
            },
            cx,
        )
    });
    cx.spawn(async move |this: WeakEntity<ToolHost>, cx: &mut AsyncApp| {
        let result = async {
            write.await.map_err(refusal)?;
            let tree = this
                .update(cx, |host, cx| host.snapshot(cx))
                .map_err(|_| "the MCP server stopped".to_string())??;
            let context = ToolContext {
                tree: &tree,
                identity: &identity,
            };
            Ok(json!({ "task": record(&context, &id)? }))
        }
        .await;
        // The log marks an override only when a dependency was in the way and the write went
        // through.
        let override_ = blocked && result.is_ok();
        CallOutcome { result, override_ }
    })
}

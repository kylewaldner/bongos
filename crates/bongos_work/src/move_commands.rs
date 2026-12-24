//! `task: move to project` and `task: make one off` for a task of a project repository: the
//! task and everything under it move to another project (the one-offs project for `make one
//! off`) through a [`MoveCoordinator`]. The plan is shown in a read-only buffer first (the
//! subtree, the target folder, the edges dropped, the repositories the target lacks, a renamed
//! slug, or why it cannot move), and nothing moves until the person confirms it. The move then
//! runs on the background executor; a move a restart interrupted is resumed when its project
//! opens again.
//!
//! This module holds the commands, which need a window; the plan's text, the confirmed move and
//! the resume are in `move_commands_engine` and re-exported here.

use bongos_project_repo::{MoveCoordinator, MoveRequest, ProjectRepo};
use chrono::Utc;
use gpui::{AppContext as _, Context, Window};
use util::ResultExt as _;
use workspace::Workspace;

use crate::backup_commands::open_read_only;
use crate::commands::{keyboard_context, ready, show_toast};
use crate::modals;
// Every path into the engine items (`crate::move_commands::resume_moves`, ...) keeps working.
pub(crate) use crate::move_commands_engine::*;
use crate::project_repos::open_repos;

/// Where the subtree goes.
pub(crate) enum Destination {
    /// A project the person picks.
    Pick,
    /// The one-offs project, by id: the subtree goes at its top level or under an activity.
    OneOffs(String),
}

/// Moves the task `task_id` of the project repository `source_id` to `destination`: picks the
/// project and the task to go under, then previews and asks.
pub(crate) fn start_move(
    task_id: String,
    source_id: String,
    destination: Destination,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(tree) = ready(workspace, cx) else {
        return;
    };
    match destination {
        Destination::OneOffs(target_id) => {
            choose_parent(task_id, source_id, target_id, true, workspace, window, cx)
        }
        Destination::Pick => {
            let (ids, labels): (Vec<String>, Vec<String>) = tree
                .projects
                .iter()
                .filter_map(|project| {
                    let id = repository_id(project)?;
                    let archived = project.file.as_ref().is_some_and(|file| file.archived);
                    (id != source_id && !archived).then(|| {
                        (
                            id.to_string(),
                            format!("{} ({})", title(project), project.slug),
                        )
                    })
                })
                .unzip();
            if ids.is_empty() {
                show_toast(
                    workspace,
                    "There is no other project repository to move it to".to_string(),
                    cx,
                );
                return;
            }
            modals::pick(
                workspace,
                "Move it to which project?",
                labels,
                0,
                Box::new(move |index, workspace, window, cx| {
                    if let Some(target_id) = ids.get(index).cloned() {
                        choose_parent(task_id, source_id, target_id, false, workspace, window, cx);
                    }
                }),
                window,
                cx,
            );
        }
    }
}

fn choose_parent(
    task_id: String,
    source_id: String,
    target_id: String,
    top_level_only: bool,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(tree) = ready(workspace, cx) else {
        return;
    };
    let Some(target) = project_by_id(&tree, &target_id) else {
        show_toast(
            workspace,
            format!("The project {target_id} is not open"),
            cx,
        );
        return;
    };
    let choices = parent_choices(target, top_level_only);
    let request = move |parent_id: String| MoveRequest {
        task_id: task_id.clone(),
        parent_id,
    };
    if choices.len() == 1 {
        let parent = choices[0].0.clone();
        preview_and_ask(request(parent), source_id, target_id, workspace, window, cx);
        return;
    }
    let (ids, labels): (Vec<String>, Vec<String>) = choices.into_iter().unzip();
    modals::pick(
        workspace,
        format!("Move it under which task of {}?", title(target)),
        labels,
        0,
        Box::new(move |index, workspace, window, cx| {
            if let Some(parent) = ids.get(index).cloned() {
                preview_and_ask(request(parent), source_id, target_id, workspace, window, cx);
            }
        }),
        window,
        cx,
    );
}

fn open_repo(id: &str, cx: &gpui::App) -> Option<ProjectRepo> {
    open_repos(cx)
        .into_iter()
        .map(|loaded| loaded.repo().clone())
        .find(|repo| repo.location().id == id)
}

/// Shows the plan of `request` in a read-only buffer, then asks before moving.
fn preview_and_ask(
    request: MoveRequest,
    source_id: String,
    target_id: String,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let (Some(source), Some(target)) = (open_repo(&source_id, cx), open_repo(&target_id, cx))
    else {
        show_toast(
            workspace,
            "Move: both projects must be open in this window's bongos".to_string(),
            cx,
        );
        return;
    };
    let previewing = {
        let (source, target, request) = (source.clone(), target.clone(), request.clone());
        cx.background_spawn(
            async move { MoveCoordinator::preview(&source, &target, &request).await },
        )
    };
    cx.spawn_in(window, async move |workspace, cx| {
        let preview = match previewing.await {
            Ok(preview) => preview,
            Err(error) => {
                workspace
                    .update(cx, |workspace, cx| {
                        show_toast(workspace, format!("Move: {error:#}"), cx)
                    })
                    .log_err();
                return;
            }
        };
        workspace
            .update_in(cx, |workspace, window, cx| {
                open_read_only(workspace, "Move", render_preview(&preview), window, cx);
                let plan = match preview {
                    Ok(plan) => plan,
                    Err(refusal) => {
                        show_toast(workspace, format!("Not moved: {refusal}"), cx);
                        return;
                    }
                };
                modals::pick(
                    workspace,
                    format!(
                        "Move {} to {} as the preview shows?",
                        plan.slug, plan.target.title
                    ),
                    vec!["Move".to_string(), "Cancel".to_string()],
                    1,
                    Box::new(move |choice, _, window, cx| {
                        if choice != 0 {
                            return;
                        }
                        let ctx = keyboard_context(window, cx);
                        let moving = on_own_thread(move || {
                            futures::executor::block_on(confirm_and_run(
                                &source,
                                &target,
                                &request,
                                &plan,
                                ctx,
                                Utc::now(),
                            ))
                        });
                        cx.spawn(async move |workspace, cx| {
                            let message = match moving.await.and_then(|result| result) {
                                Ok(message) => message,
                                Err(error) => format!("Move: {error:#}"),
                            };
                            workspace
                                .update(cx, |workspace, cx| show_toast(workspace, message, cx))
                                .log_err();
                        })
                        .detach();
                    }),
                    window,
                    cx,
                );
            })
            .log_err();
    })
    .detach();
}

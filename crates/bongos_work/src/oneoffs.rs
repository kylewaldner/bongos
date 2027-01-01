//! `task: new one-off` while project repositories are on: one-offs go in the project named by
//! `project_repository.oneoffs_project`, each activity a top-level group of it and each one-off a
//! child of its activity's group. The first one-off makes the project, through the same create
//! path as `project: new`; later ones, and one-offs asked for at the same time, use that project.
//!
//! This module holds the command, which needs a window; finding, making and opening the one-offs
//! project, and opening the known projects at startup, are in `oneoffs_engine` and re-exported
//! here.

use bongos_project_repo::{Git, ProjectRepositorySettings, RepositoryLocations};
use bongos_work_model::commands::{self as model, NewTask};
use gpui::{AppContext as _, Context, Window};
use settings::Settings as _;
use util::ResultExt as _;
use workspace::Workspace;

use crate::commands::{ready, show_toast, submit};
// Every path into the engine items (`crate::oneoffs::open_location`, ...) keeps working.
pub use crate::oneoffs_engine::*;
use crate::opening::{ProjectOpenCheck, ProjectOpening};
use crate::project_repos::open_repos;
use crate::projects_engine::{create_request, locations_path};

/// Files a new one-off with `goal` under `activity` in the one-offs project, making and opening
/// the project first when it is not in the tree yet.
pub(crate) fn new_oneoff(
    activity: String,
    new: NewTask,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(tree) = ready(workspace, cx) else {
        return;
    };
    let locations = RepositoryLocations::load(locations_path(cx)).log_err();
    if let Some(block) = old_oneoffs_block(&tree, locations.as_ref()) {
        show_toast(workspace, format!("New one-off: {block}"), cx);
        return;
    }
    let settings = ProjectRepositorySettings::get_global(cx).clone();
    let title = settings.oneoffs_project.clone();
    if oneoffs_project(&tree, &title).is_some() {
        submit_oneoff(title, activity, new, workspace, window, cx);
        return;
    }
    let request = create_request(&settings, &title, Vec::new());
    let locations_path = locations_path(cx);
    let ensured = cx.background_spawn(async move {
        ensure_oneoffs_project(request, &locations_path, Git::locate).await
    });
    cx.spawn_in(window, async move |workspace, cx| {
        let (location, created) = match ensured.await {
            Ok(ensured) => ensured,
            Err(error) => {
                workspace
                    .update(cx, |workspace, cx| {
                        show_toast(workspace, format!("New one-off: {error:#}"), cx)
                    })
                    .log_err();
                return;
            }
        };
        let open = workspace
            .update(cx, |_, cx| {
                open_repos(cx)
                    .iter()
                    .any(|loaded| loaded.repo().location().id == location.id)
            })
            .unwrap_or(true);
        if !open {
            let backup = settings.backup_options();
            let opener = workspace
                .update(cx, |_, cx| ProjectOpening::opener(cx))
                .ok()
                .flatten();
            let check = workspace
                .update(cx, |_, cx| ProjectOpenCheck::get(cx))
                .ok()
                .flatten();
            let hooks = workspace
                .update(cx, |_, cx| bongos_project_repo::project_hooks(cx))
                .ok()
                .flatten()
                .unwrap_or_default();
            let loaded = cx
                .background_spawn(async move {
                    load_location(location, backup, opener, check, hooks).await
                })
                .await;
            let loaded = match loaded {
                Ok(loaded) => loaded,
                Err(error) => {
                    workspace
                        .update(cx, |workspace, cx| {
                            show_toast(
                                workspace,
                                format!("New one-off: opening the project {title}: {error:#}"),
                                cx,
                            )
                        })
                        .log_err();
                    return;
                }
            };
            workspace.update(cx, |_, cx| serve(loaded, cx)).log_err();
        }
        workspace
            .update_in(cx, |workspace, window, cx| {
                if created {
                    show_toast(
                        workspace,
                        format!("Made the project {title} for one-offs"),
                        cx,
                    );
                }
                submit_oneoff(title, activity, new, workspace, window, cx);
            })
            .log_err();
    })
    .detach();
}

/// Queues the new one-off on the store's writer, against the one-offs project as the tree has it
/// when the write runs.
fn submit_oneoff(
    title: String,
    activity: String,
    new: NewTask,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    submit(workspace, window, cx, move |tree, ctx| {
        let top = oneoffs_project(tree, &title)
            .and_then(|project| project.task.id())
            .ok_or_else(|| format!("the project {title} for one-offs is not loaded; try again"))?;
        model::new_oneoff_in_project(tree, ctx, top, &activity, new.clone())
    });
}

//! `task: start`: the branch and git worktree a leaf task's work happens in.
//!
//! The worktree goes where the repository's `worktree_root` template says, else
//! `work.default_worktree_root`, else the central directory `<data dir>/worktrees/{repo}/{slug}`
//! (see [`bongos_work_model::worktree_path`]). When the chosen parent is not writable, the
//! worktree is made in the central directory instead, once, and the toast and the task's history
//! say so.
//!
//! Older versions put worktrees under `<repository>/.bongos-worktrees/`. Those stay where they
//! are: a task that records a worktree is never given another one, and nothing here moves,
//! renames or deletes a worktree, a branch or a `.git` file. The `/.bongos-worktrees/` line is
//! still added to the common git dir's `info/exclude` of every repository a task starts in; a
//! template that puts worktrees inside the checkout adds a line for its own top directory.
//!
//! Nothing existing is ever overwritten: a path or branch that is already taken refuses with a
//! toast, and a task gets at most one worktree.
//!
//! This module holds the command and what needs a window (the PR pick, the toasts, the setup
//! command's terminal); the planning, the git work and [`start_task_headless`] are in
//! `worktrees_engine` and re-exported here.

use std::path::Path;

use bongos_project_repo::ProjectRepo;
use gpui::{AsyncWindowContext, Context, WeakEntity, Window};
use settings::Settings as _;
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

use crate::actions::task;
use crate::commands::{is_open_leaf, ready, show_toast, with_task};
use crate::{RepositorySource, WorkSettings, WorktreeRootResolvers, modals};
// Every path into the engine items (`crate::worktrees::expand_home`, ...) keeps working.
pub use crate::worktrees_engine::*;

/// The id of the toast that reports a worktree made, apart from refusals.
pub struct StartedToast;

pub fn register(workspace: &mut Workspace) {
    workspace.register_action(|w, _: &task::Start, window, cx| start(w, window, cx));
}

fn start(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    with_task(
        workspace,
        window,
        cx,
        "Start which task?",
        "There is no open pr-ship, pr-merge, spike, babysit or review leaf to start",
        |task, tree| {
            is_open_leaf(task, tree) && task.file.as_ref().is_some_and(|f| gets_worktree(f.kind))
        },
        Box::new(|id, workspace, window, cx| start_task(&id, workspace, window, cx)),
    );
}

/// Starts the task `id` without asking which task: the worktree and the branch of `task: start`.
pub fn start_task(
    id: &str,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(tree) = ready(workspace, cx) else {
        return;
    };
    let Some(central) = crate::central_worktrees_dir(cx) else {
        return;
    };
    let settings = WorkSettings::get_global(cx);
    let repositories = RepositorySource::all(cx);
    let layout = Layout {
        default_root: settings.default_worktree_root.clone(),
        home: util::paths::home_dir().clone(),
        central,
    };
    let planned = {
        let app: &gpui::App = cx;
        plan_with(&tree, id, &repositories, &layout, &|project, repo| {
            WorktreeRootResolvers::root(project, repo, app)
        })
    };
    let project = project_of(&tree, id, cx);
    match planned {
        Err(message) => show_toast(workspace, message, cx),
        Ok(Plan::Ready(request)) => create(request, project, workspace, window, cx),
        Ok(Plan::ChoosePullRequest { request, urls }) => modals::pick(
            workspace,
            "Check out which PR?",
            urls.clone(),
            0,
            Box::new(move |choice, workspace, window, cx| {
                let Some(url) = urls.get(choice) else {
                    return;
                };
                let Some((github, number)) = pull_request(url) else {
                    show_toast(
                        workspace,
                        format!("{url} is not a GitHub pull request URL"),
                        cx,
                    );
                    return;
                };
                let request = request.on_branch(Branch::PullRequest {
                    name: format!("pr-{number}"),
                    github,
                    number,
                });
                create(request, project.clone(), workspace, window, cx);
            }),
            window,
            cx,
        ),
    }
}

/// Makes the worktree for `request`, records it, runs the start hooks, then the repository's setup
/// command in a terminal tab.
fn create(
    request: Request,
    project: Option<ProjectRepo>,
    _workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let ctx = crate::commands::keyboard_context(window, cx);
    let started = start_planned(request, project, ctx, cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let Recorded { record, hooks } = match started.await {
            Ok(recorded) => recorded,
            Err(refused) => return toast(&workspace, refused.message, cx),
        };
        let message = started_message(&record.started);
        workspace
            .update(cx, |workspace, cx| {
                workspace.show_toast(
                    Toast::new(NotificationId::unique::<StartedToast>(), message),
                    cx,
                )
            })
            .ok();
        if let Some(message) = hooks.await {
            toast(&workspace, message, cx);
        }
        if let Some(command) = record.setup_command {
            run_setup(&workspace, command, Path::new(&record.started.worktree), cx).await;
        }
    })
    .detach();
}

fn toast(workspace: &WeakEntity<Workspace>, message: String, cx: &mut AsyncWindowContext) {
    workspace
        .update(cx, |workspace, cx| show_toast(workspace, message, cx))
        .ok();
}

/// Runs `command` in a terminal tab with `worktree` as its directory. A failure stays visible
/// in the terminal and gets a toast; the worktree stays either way.
async fn run_setup(
    workspace: &WeakEntity<Workspace>,
    command: String,
    worktree: &Path,
    cx: &mut AsyncWindowContext,
) {
    let label = format!("setup {}", worktree.display());
    let spawn = ::task::SpawnInTerminal {
        id: ::task::TaskId(label.clone()),
        full_label: label.clone(),
        label,
        command: Some(command.clone()),
        command_label: command.clone(),
        cwd: Some(worktree.to_path_buf()),
        use_new_terminal: true,
        allow_concurrent_runs: true,
        show_summary: true,
        show_command: true,
        ..Default::default()
    };
    let Ok(exit) = workspace.update_in(cx, |workspace, window, cx| {
        workspace.spawn_in_terminal(spawn, window, cx)
    }) else {
        return;
    };
    let failure = match exit.await {
        None => Some("no terminal is available".to_string()),
        Some(Err(error)) => Some(format!("{error:#}")),
        Some(Ok(status)) if !status.success() => Some(status.to_string()),
        Some(Ok(_)) => None,
    };
    if let Some(failure) = failure {
        toast(
            workspace,
            format!(
                "The setup command `{command}` failed in {} ({failure}); the worktree stays",
                worktree.display()
            ),
            cx,
        );
    }
}

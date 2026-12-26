//! `project: code`: opens a repository of a project in an editor workspace of its own, the way
//! focusing a task opens its worktree. The workspace left behind stays alive in the window with
//! its unsaved buffers, and opening the same repository again reactivates the same workspace.
//!
//! Each workspace opened this way remembers the project it was opened from, which names its title
//! and its status item and tells `project: view` and `project: code` which project they act on.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;

use anyhow::Result;
use bongos_project_view_model::{
    CheckoutKind, CheckoutLabel, RepoRef, RepositoryRow, RowKind, checkout_label, declared_of,
    project_name, repository_rows,
};
use bongos_work::{Focus, WorkStore, pick, project, task_at_point};
use bongos_work_model::rules::Place;
use bongos_work_model::store::WorkTree;
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, EntityId, Global, IntoElement,
    ParentElement as _, Render, Subscription, WeakEntity, Window, WindowHandle, div,
};
use ui::{Clickable as _, Icon, IconName, IconSize, Tooltip, h_flex, prelude::*};
use workspace::{
    ItemHandle, MultiWorkspace, StatusItemView, StatusText, StatusTone, Workspace, status_button,
};

use crate::view::{ProjectView, expand_home, open_project_view, problem_text};

/// The project each editor workspace was opened from, by the workspace's entity id. An entry goes
/// when its workspace is released.
#[derive(Default)]
pub struct ProjectWorkspaces(HashMap<EntityId, String>);

impl Global for ProjectWorkspaces {}

impl ProjectWorkspaces {
    /// The slug of the project `workspace` was opened from.
    pub fn slug_of(workspace: EntityId, cx: &App) -> Option<String> {
        cx.try_global::<Self>()?.0.get(&workspace).cloned()
    }

    /// How many workspaces are recorded.
    pub fn count(cx: &App) -> usize {
        cx.try_global::<Self>().map_or(0, |this| this.0.len())
    }

    /// Records that `workspace` was opened from the project `slug`, until it is released.
    pub fn record(workspace: &Entity<Workspace>, slug: &str, cx: &mut App) {
        let id = workspace.entity_id();
        let known = cx
            .default_global::<Self>()
            .0
            .insert(id, slug.to_string())
            .is_some();
        if !known {
            cx.observe_release(workspace, move |_, cx| {
                if cx.has_global::<Self>() {
                    cx.global_mut::<Self>().0.remove(&id);
                }
            })
            .detach();
        }
    }
}

/// The text `project: code` and `project: view` echo.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct LastEcho(pub(crate) Option<String>);

#[cfg(test)]
impl Global for LastEcho {}

/// Shows `text` in the echo area.
pub(crate) fn echo(text: String, window: &mut Window, cx: &mut App) {
    #[cfg(test)]
    cx.set_global(LastEcho(Some(text.clone())));
    log::debug!("project: {text}");
    bongos_minibuffer::message(window, cx, text);
}

type Opening = Pin<Box<dyn Future<Output = Result<Entity<Workspace>>>>>;

/// How a path becomes the window's active workspace; tests replace it.
pub(crate) type Opener = Rc<dyn Fn(WindowHandle<MultiWorkspace>, PathBuf, AsyncApp) -> Opening>;

pub(crate) struct WorkspaceOpener(pub(crate) Opener);

impl Global for WorkspaceOpener {}

fn opener(cx: &App) -> Opener {
    match cx.try_global::<WorkspaceOpener>() {
        Some(opener) => opener.0.clone(),
        None => Rc::new(|handle, path, mut cx| {
            Box::pin(async move { bongos_work::activate_paths(handle, vec![path], &mut cx).await })
        }),
    }
}

/// The repositories with a path on this machine.
pub(crate) fn known_repositories(cx: &App) -> Vec<RepoRef> {
    bongos_work::RepositorySource::all(cx)
        .iter()
        .filter(|repository| repository.has_path())
        .map(|repository| RepoRef {
            name: repository.name.clone(),
            path: expand_home(&repository.path),
        })
        .collect()
}

/// The one root folder of `workspace`.
fn root_of(workspace: &Workspace, cx: &App) -> Option<PathBuf> {
    match workspace.root_paths(cx).as_slice() {
        [root] => Some(root.to_path_buf()),
        _ => None,
    }
}

/// The label of `workspace`'s root folder, named by the project it was opened from when it was.
pub fn checkout_label_of(workspace: &Workspace, cx: &App) -> Option<CheckoutLabel> {
    let root = root_of(workspace, cx)?;
    let tree = WorkStore::global(cx)?.read(cx).snapshot()?;
    let slug = ProjectWorkspaces::slug_of(workspace.weak_handle().entity_id(), cx);
    checkout_label(&root, slug.as_deref(), &tree, &known_repositories(cx))
}

/// The project whose repository checkout or task worktree holds `root`.
fn project_holding(root: &Path, tree: &WorkTree, repos: &[RepoRef]) -> Option<String> {
    tree.projects
        .iter()
        .find(|project| {
            let listed = project
                .file
                .as_ref()
                .map(|file| file.repositories.as_slice())
                .unwrap_or_default();
            let in_repository = repos
                .iter()
                .filter(|repo| listed.contains(&repo.name))
                .any(|repo| root.starts_with(&repo.path));
            in_repository
                || project.task.walk().iter().any(|task| {
                    task.file
                        .as_ref()
                        .and_then(|file| file.worktree.as_deref())
                        .is_some_and(|worktree| {
                            root.starts_with(task.dir.join(expand_home(worktree)))
                        })
                })
        })
        .map(|project| project.slug.clone())
}

/// The project of the task `id`.
fn project_of_task(tree: &WorkTree, id: &str) -> Option<String> {
    Place::locate(tree, id)
        .ok()?
        .project
        .map(|project| project.slug.clone())
}

/// The project `project: view` and `project: code` act on: the active project view's, else the one
/// the workspace was opened from, else the one whose repository or task worktree holds the
/// workspace's root, else the task at point's, else the focused task's. `None` asks.
pub(crate) fn resolve_project(workspace: &Workspace, window: &Window, cx: &App) -> Option<String> {
    if let Some(view) = workspace.active_item_as::<ProjectView>(cx) {
        return Some(view.read(cx).model().read(cx).slug().to_string());
    }
    if let Some(slug) = ProjectWorkspaces::slug_of(workspace.weak_handle().entity_id(), cx) {
        return Some(slug);
    }
    let tree = WorkStore::global(cx)?.read(cx).snapshot()?;
    if let Some(slug) = root_of(workspace, cx)
        .and_then(|root| project_holding(&root, &tree, &known_repositories(cx)))
    {
        return Some(slug);
    }
    if let Some(slug) =
        task_at_point(workspace, window, cx).and_then(|id| project_of_task(&tree, &id))
    {
        return Some(slug);
    }
    let focused = Focus::global(cx)?.read(cx).task_id()?.to_string();
    project_of_task(&tree, &focused)
}

/// Shows the view of `slug`: in the window's workspace that already shows it, reactivating that
/// workspace, else in `workspace`.
pub(crate) fn show_project_view(
    slug: &str,
    workspace: &Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let shows = |candidate: &Entity<Workspace>, cx: &App| {
        candidate
            .read(cx)
            .items_of_type::<ProjectView>(cx)
            .any(|view| view.read(cx).model().read(cx).slug() == slug)
    };
    let multi = window.root::<MultiWorkspace>().flatten();
    let showing = multi
        .as_ref()
        .filter(|_| !shows(workspace, cx))
        .and_then(|multi| {
            multi
                .read(cx)
                .workspaces()
                .find(|candidate| shows(candidate, cx))
                .cloned()
        });
    let target = match (multi, showing) {
        (Some(multi), Some(showing)) if showing != *workspace => {
            multi.update(cx, |multi, cx| {
                multi.retain_active_workspace(cx);
                multi.activate(showing.clone(), None, window, cx);
            });
            showing
        }
        _ => workspace.clone(),
    };
    open_project_view(slug, &target, window, cx);
}

/// `project: code`.
fn code(
    action: &project::Code,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let prefix = bongos_emacs::prefix_arg::take(window, cx).is_some();
    if action.worktree || prefix {
        focus_task_worktree(workspace, window, cx);
        return;
    }
    match resolve_project(workspace, window, cx) {
        Some(slug) => code_project(slug, window, cx),
        None => crate::list::open_picker_then(
            "Code of project: ",
            Rc::new(|slug, workspace, window, cx| {
                workspace.update(cx, |_, cx| code_project(slug.to_string(), window, cx))
            }),
            workspace,
            window,
            cx,
        ),
    }
}

/// Focuses the worktree of the task at point (the selected row of the project's view), else the
/// focused task, when it belongs to the project the command acts on.
fn focus_task_worktree(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let tree = WorkStore::global(cx).and_then(|store| store.read(cx).snapshot());
    let project = resolve_project(workspace, window, cx);
    let belongs = |id: &String| match (&project, &tree) {
        (Some(slug), Some(tree)) => project_of_task(tree, id).as_deref() == Some(slug.as_str()),
        _ => true,
    };
    let task = task_at_point(workspace, window, cx)
        .filter(belongs)
        .or_else(|| {
            Focus::global(cx)
                .and_then(|focus| focus.read(cx).task_id().map(str::to_string))
                .filter(belongs)
        });
    match task {
        Some(id) => bongos_work::focus_task(&id, workspace, window, cx),
        None => echo("No task is focused".to_string(), window, cx),
    }
}

/// Opens a repository of the project `slug`, asking which when it has several.
pub fn code_project(slug: String, window: &mut Window, cx: &mut Context<Workspace>) {
    let tree = WorkStore::global(cx).and_then(|store| store.read(cx).snapshot());
    let project = tree
        .as_ref()
        .and_then(|tree| tree.projects.iter().find(|project| project.slug == slug))
        .cloned();
    let (Some(tree), Some(project)) = (tree, project) else {
        echo(format!("There is no project {slug}"), window, cx);
        return;
    };
    let name = project_name(&project).to_string();
    let known = known_repositories(cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let rows = cx
            .background_spawn(async move {
                let declared = declared_of(&project);
                repository_rows(&project, &tree, &declared, &|name| {
                    known
                        .iter()
                        .find(|repo| repo.name == name)
                        .map(|repo| repo.path.clone())
                })
            })
            .await;
        workspace
            .update_in(cx, |workspace, window, cx| {
                choose_repository(slug, name, rows, workspace, window, cx)
            })
            .ok();
    })
    .detach();
}

fn choose_repository(
    slug: String,
    name: String,
    mut rows: Vec<RepositoryRow>,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    rows.retain(|row| row.kind == RowKind::Repository);
    match rows.len() {
        0 => echo(format!("{name} has no repository"), window, cx),
        1 => open_row(slug, &rows[0], window, cx),
        _ => {
            let choices = rows
                .iter()
                .map(|row| row.name.clone().unwrap_or_default())
                .collect();
            pick(
                workspace,
                format!("Code of which repository of {name}?"),
                choices,
                0,
                Box::new(move |index, _, window, cx| open_row(slug, &rows[index], window, cx)),
                window,
                cx,
            );
        }
    }
}

/// Opens the repository of `row` as the window's active workspace, or says why it cannot.
pub(crate) fn open_row(
    slug: String,
    row: &RepositoryRow,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let repo = row.name.as_deref().unwrap_or_default();
    if let Some(problem) = problem_text(repo, row.path.as_deref(), row.problem) {
        echo(problem, window, cx);
        return;
    }
    let Some(path) = row.path.clone() else {
        return;
    };
    let Some(handle) = window.window_handle().downcast::<MultiWorkspace>() else {
        echo(
            "This window cannot switch workspaces".to_string(),
            window,
            cx,
        );
        return;
    };
    let open = opener(cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let app = cx.update(|_, cx| cx.to_async());
        let result = match app {
            Ok(app) => open(handle, path.clone(), app).await,
            Err(error) => Err(error),
        };
        match result {
            Ok(opened) => {
                cx.update(|_, cx| ProjectWorkspaces::record(&opened, &slug, cx))
                    .ok();
                opened
                    .update_in(cx, |opened, window, cx| {
                        opened.refresh_window_state(window, cx)
                    })
                    .ok();
            }
            Err(error) => {
                workspace
                    .update_in(cx, |_, window, cx| {
                        echo(
                            format!("Could not open {}: {error}", path.display()),
                            window,
                            cx,
                        )
                    })
                    .ok();
            }
        }
    })
    .detach();
}

/// Names a workspace opened on a repository checkout or a task worktree in the title.
pub(crate) fn install_title_hook(cx: &mut App) {
    workspace::set_title_label_hook(
        |workspace, cx| checkout_label_of(workspace, cx).map(|label| label.text),
        cx,
    );
}

pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, action: &project::Code, window, cx| {
        code(action, workspace, window, cx)
    });
}

/// The status bar item that names the checkout the workspace shows: a repository's main checkout
/// or a task's worktree, each with its own icon. It shows nothing for any other folder.
pub struct CheckoutStatus {
    workspace: WeakEntity<Workspace>,
    _subscriptions: Vec<Subscription>,
}

impl CheckoutStatus {
    pub fn new(workspace: WeakEntity<Workspace>, cx: &mut Context<Self>) -> Self {
        let mut subscriptions = vec![cx.observe_global::<ProjectWorkspaces>(|_, cx| cx.notify())];
        if let Some(store) = WorkStore::global(cx) {
            subscriptions.push(cx.subscribe(&store, |_, _, _, cx| cx.notify()));
        }
        Self {
            workspace,
            _subscriptions: subscriptions,
        }
    }

    /// What the item shows, or `None` when it shows nothing.
    pub fn label(&self, cx: &App) -> Option<CheckoutLabel> {
        let workspace = self.workspace.upgrade()?;
        checkout_label_of(workspace.read(cx), cx)
    }
}

fn icon_of(kind: CheckoutKind) -> IconName {
    match kind {
        CheckoutKind::MainCheckout => IconName::GitBranch,
        CheckoutKind::Worktree => IconName::GitWorktree,
    }
}

impl Render for CheckoutStatus {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(label) = self.label(cx) else {
            return div().hidden().into_any_element();
        };
        h_flex()
            .gap_1()
            .child(
                Icon::new(icon_of(label.kind))
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .child(
                status_button(
                    "project-checkout-status",
                    StatusText::new(label.text, StatusTone::Text),
                )
                .tooltip(Tooltip::for_action_title(
                    "Show the project",
                    &project::View,
                ))
                .on_click(|_, window, cx| window.dispatch_action(Box::new(project::View), cx)),
            )
            .into_any_element()
    }
}

impl StatusItemView for CheckoutStatus {
    fn set_active_pane_item(
        &mut self,
        _: Option<&dyn ItemHandle>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.notify();
    }

    fn is_shown(&self, cx: &App) -> bool {
        self.label(cx).is_some()
    }

    fn hide_setting(&self, _: &App) -> Option<workspace::HideStatusItem> {
        // The item appears only in a workspace on a repository checkout or a task worktree.
        None
    }
}

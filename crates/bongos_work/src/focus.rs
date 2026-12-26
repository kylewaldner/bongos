//! `task: focus` and `task: unfocus` (D21): the window switches to the focused task's worktree, or
//! to its directory for a group or a leaf with no worktree, without saving or closing anything. A
//! project's top task lands on the project's view instead, through the [`ProjectLandingHook`]. The workspace left behind stays alive in the same window (a `MultiWorkspace`)
//! with its unsaved buffers, and focusing back reactivates it.
//!
//! The window's project is never replaced: that path runs `Workspace::prepare_to_close`, which
//! prompts to save dirty buffers. The focused task id is kept in the key value store under
//! `bongos_work` / `focus` (D20) and restored at startup; an id that no longer names a task is
//! dropped silently.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::Result;
use bongos_work_model::derive::{self, Shape};
use bongos_work_model::rules::Place;
use bongos_work_model::store::WorkTree;
use db::kvp::KeyValueStore;
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, Global, SharedString, Subscription,
    WeakEntity, Window, WindowHandle,
};
use util::ResultExt as _;
use workspace::{MultiWorkspace, OpenMode, PathList, SessionProjects, Workspace};

use crate::actions::task;
use crate::commands::{ready, show_toast, task_choices};
use crate::worktrees::expand_home;
use crate::{WorkStore, WorkStoreEvent, modals};

pub use crate::engine::KVP_NAMESPACE;
/// The key of the focused task id, a JSON string.
pub const FOCUS_KEY: &str = "focus";

pub fn register(workspace: &mut Workspace) {
    workspace
        .register_action(|w, _: &task::Focus, window, cx| focus(w, window, cx))
        .register_action(|w, _: &task::Unfocus, window, cx| unfocus(w, window, cx));
}

/// What focusing a project's top task shows instead of switching the window to its directory:
/// called with the project's slug and the workspace focus ran in. While one is installed,
/// [`focus_task_then`] records the focus and calls it, and opens no workspace.
pub type ProjectLandingHook = Rc<dyn Fn(&str, &Entity<Workspace>, &mut Window, &mut App)>;

struct GlobalProjectLanding(ProjectLandingHook);

impl Global for GlobalProjectLanding {}

/// Installs the hook for the landing of a project focus, replacing any earlier one.
pub fn set_project_landing(cx: &mut App, hook: ProjectLandingHook) {
    cx.set_global(GlobalProjectLanding(hook));
}

/// The installed landing hook, if any.
pub fn project_landing(cx: &App) -> Option<ProjectLandingHook> {
    cx.try_global::<GlobalProjectLanding>()
        .map(|global| global.0.clone())
}

/// The focused task, shared by every window.
pub struct Focus {
    task: Option<String>,
    /// The workspace that was active when focus first left a workspace it did not open;
    /// `task: unfocus` goes back to it.
    home: Option<WeakEntity<Workspace>>,
    /// The workspaces focus opened or switched to.
    opened: Vec<WeakEntity<Workspace>>,
    /// With the session on, the windows focus switched and the workspace each had active before;
    /// `task: unfocus` returns them there.
    switched: Vec<(WindowHandle<MultiWorkspace>, WeakEntity<Workspace>)>,
    _store: Option<Subscription>,
}

type Switched = Vec<(WindowHandle<MultiWorkspace>, WeakEntity<Workspace>)>;

struct GlobalFocus(Entity<Focus>);

impl Global for GlobalFocus {}

/// Creates the global [`Focus`] with the task id read from the key value store. Call after the
/// global [`WorkStore`] exists, so an id that no longer names a task is dropped when it loads.
pub fn init(cx: &mut App) {
    let task = read_persisted(cx);
    let store = WorkStore::global(cx);
    let tree = store.as_ref().and_then(|store| store.read(cx).snapshot());
    let focus = cx.new(|cx| {
        let mut focus = Focus {
            task,
            home: None,
            opened: Vec::new(),
            switched: Vec::new(),
            _store: store.map(|store| cx.subscribe(&store, Focus::store_changed)),
        };
        if let Some(tree) = tree {
            focus.drop_unknown(&tree, cx);
        }
        focus
    });
    cx.set_global(GlobalFocus(focus));
    workspace::set_root_label_hook(cx, |path, cx| root_label(path, cx));
}

/// What the window calls the folder `path`, when it is a task's directory named by the task's id:
/// the project's title for a project's top task, the goal (else the slug) for any other task. `None`
/// for any other folder, which keeps its folder name.
fn root_label(path: &Path, cx: &App) -> Option<SharedString> {
    let id = path.file_name()?.to_str()?;
    let store = WorkStore::global(cx)?;
    let tree = store.read(cx).snapshot()?;
    let project_title = tree
        .projects
        .iter()
        .find(|project| project.task.dir == path && project.task.id() == Some(id))
        .and_then(|project| project.file.as_ref())
        .map(|file| file.title.as_str())
        .filter(|title| !title.is_empty());
    if let Some(title) = project_title {
        return Some(SharedString::from(title.to_string()));
    }
    let task = tree
        .tasks()
        .into_iter()
        .find(|task| task.dir == path && task.id() == Some(id))?;
    let goal = task.named_goal();
    Some(SharedString::from(if goal.is_empty() {
        task.slug.clone()
    } else {
        goal
    }))
}

impl Focus {
    /// The global focus, once [`init`] has run.
    pub fn global(cx: &App) -> Option<Entity<Focus>> {
        cx.try_global::<GlobalFocus>()
            .map(|global| global.0.clone())
    }

    /// The id of the focused task.
    pub fn task_id(&self) -> Option<&str> {
        self.task.as_deref()
    }

    /// Focuses the task `task` (or none) without opening anything.
    pub fn set(&mut self, task: Option<String>, cx: &mut Context<Self>) {
        if self.task == task {
            return;
        }
        self.task = task.clone();
        persist(task, cx);
        cx.notify();
    }

    fn store_changed(
        &mut self,
        store: Entity<WorkStore>,
        event: &WorkStoreEvent,
        cx: &mut Context<Self>,
    ) {
        if !matches!(event, WorkStoreEvent::Changed) {
            return;
        }
        if let Some(tree) = store.read(cx).snapshot() {
            self.drop_unknown(&tree, cx);
        }
    }

    /// Clears the focus when its id names no task in `tree`.
    fn drop_unknown(&mut self, tree: &WorkTree, cx: &mut Context<Self>) {
        if let Some(id) = &self.task
            && tree.task_by_id(id).is_none()
        {
            self.set(None, cx);
        }
    }

    /// Focuses the task `id`, leaving the workspace `leaving`.
    fn focus(&mut self, id: String, leaving: WeakEntity<Workspace>, cx: &mut Context<Self>) {
        self.opened
            .retain(|workspace| workspace.upgrade().is_some());
        if !self.opened.contains(&leaving) {
            self.home = Some(leaving);
        }
        self.set(Some(id), cx);
    }

    /// How many windows focus switched, for tests.
    #[cfg(test)]
    pub(crate) fn switched_windows(&self) -> usize {
        self.switched.len()
    }

    /// Remembers `prior` as what `window` showed before focus switched it, unless it is known.
    fn switched(&mut self, window: WindowHandle<MultiWorkspace>, prior: WeakEntity<Workspace>) {
        if !self.switched.iter().any(|(known, _)| *known == window) {
            self.switched.push((window, prior));
        }
    }

    fn opened(&mut self, workspace: &Entity<Workspace>) {
        let workspace = workspace.downgrade();
        if self.home.as_ref() != Some(&workspace) && !self.opened.contains(&workspace) {
            self.opened.push(workspace);
        }
    }

    /// Clears the focus. Returns the workspace to go back to, when `current` is one focus opened
    /// and the workspace focus left is still alive.
    fn unfocus(
        &mut self,
        current: &WeakEntity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Result<(Option<Entity<Workspace>>, Switched), String> {
        if self.task.is_none() {
            return Err("No task is focused".to_string());
        }
        self.set(None, cx);
        let home = self.home.take().and_then(|home| home.upgrade());
        let home =
            home.filter(|home| self.opened.contains(current) && home.downgrade() != *current);
        Ok((home, std::mem::take(&mut self.switched)))
    }
}

fn read_persisted(cx: &App) -> Option<String> {
    let value = KeyValueStore::global(cx)
        .scoped(KVP_NAMESPACE)
        .read(FOCUS_KEY)
        .log_err()
        .flatten()?;
    serde_json::from_str(&value).log_err()
}

fn persist(task: Option<String>, cx: &App) {
    let db = KeyValueStore::global(cx);
    db::write_and_log(cx, move || async move {
        let store = db.scoped(KVP_NAMESPACE);
        match task {
            Some(id) => {
                store
                    .write(FOCUS_KEY.to_string(), serde_json::to_string(&id)?)
                    .await
            }
            None => store.delete(FOCUS_KEY.to_string()).await,
        }
    });
}

/// Where focusing a task takes the window.
#[derive(Debug, PartialEq)]
pub struct Target {
    pub path: PathBuf,
    /// Why the window goes somewhere other than the task asks for.
    pub note: Option<String>,
}

/// The directory focusing the task `id` opens: a leaf's worktree, else the task directory.
pub fn target(tree: &WorkTree, id: &str) -> Result<Target, String> {
    let place = Place::locate(tree, id)?;
    let task = place.task;
    let at_dir = |note| Target {
        path: task.dir.clone(),
        note,
    };
    if derive::shape(task, tree) == Shape::Group {
        return Ok(at_dir(None));
    }
    let Some(worktree) = task.file.as_ref().and_then(|file| file.worktree.as_deref()) else {
        return Ok(at_dir(None));
    };
    let path = expand_home(worktree);
    if path.is_dir() {
        Ok(Target { path, note: None })
    } else {
        Ok(at_dir(Some(format!(
            "The worktree of {} is gone ({worktree}); focused its directory instead",
            place.slug()
        ))))
    }
}

/// Whether `id` is a project's top task: focusing a project focuses this task, and a chat on it is
/// a project chat.
pub fn is_project_top(tree: &WorkTree, id: &str) -> bool {
    project_top_slug(tree, id).is_some()
}

/// The slug of the project whose top task is `id`.
fn project_top_slug<'a>(tree: &'a WorkTree, id: &str) -> Option<&'a str> {
    tree.projects
        .iter()
        .find(|project| project.task.id() == Some(id))
        .map(|project| project.slug.as_str())
}

/// Focuses the project top `id` in place: records the focus, shows what `land` shows for `slug`
/// in this window, then runs `after` here. No workspace opens and no other window follows; what
/// `task: unfocus` returns to is left as it was.
fn land_on_project(
    id: &str,
    slug: String,
    land: ProjectLandingHook,
    after: Option<AfterFocus>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(focus) = Focus::global(cx) {
        focus.update(cx, |focus, cx| focus.set(Some(id.to_string()), cx));
    }
    if let Some(store) = WorkStore::global(cx) {
        store.update(cx, |store, cx| store.refresh_rebase(cx));
    }
    let workspace = cx.entity();
    window.defer(cx, move |window, cx| {
        land(&slug, &workspace, window, cx);
        if let Some(after) = after {
            workspace.update(cx, |workspace, cx| after(workspace, window, cx));
        }
    });
}

fn focus(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    cx.defer(crate::registry::view_opened);
    let Some(tree) = ready(workspace, cx) else {
        return;
    };
    let (ids, labels): (Vec<String>, Vec<String>) =
        task_choices(&tree, |_, _| true).into_iter().unzip();
    if ids.is_empty() {
        show_toast(workspace, "There is no task to focus".to_string(), cx);
        return;
    }
    let focused = Focus::global(cx).and_then(|focus| focus.read(cx).task.clone());
    let selected = focused
        .and_then(|focused| ids.iter().position(|id| *id == focused))
        .unwrap_or(0);
    modals::pick(
        workspace,
        "Focus which task?",
        labels,
        selected,
        Box::new(move |index, workspace, window, cx| {
            focus_task(&ids[index], workspace, window, cx)
        }),
        window,
        cx,
    );
}

/// What runs in the workspace focus switched to, once it is active.
pub(crate) type AfterFocus =
    Box<dyn FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static>;

/// Focuses the task `id`: switches the window to its [`target`], and records the focus once that
/// has worked (a failed open leaves the focus as it was). A project's top task, while a
/// [`ProjectLandingHook`] is installed, lands on what the hook shows instead and opens nothing.
pub fn focus_task(
    id: &str,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    focus_task_then(id, None, workspace, window, cx)
}

/// [`focus_task`], then `after` in the workspace the window switched to.
pub(crate) fn focus_task_then(
    id: &str,
    after: Option<AfterFocus>,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(tree) = ready(workspace, cx) else {
        return;
    };
    if let Some(slug) = project_top_slug(&tree, id)
        && let Some(land) = project_landing(cx)
    {
        land_on_project(id, slug.to_string(), land, after, window, cx);
        return;
    }
    let Target { path, note } = match target(&tree, id) {
        Ok(target) => target,
        Err(message) => {
            show_toast(workspace, message, cx);
            return;
        }
    };
    let (Some(focus), Some(handle)) = (
        Focus::global(cx),
        window.window_handle().downcast::<MultiWorkspace>(),
    ) else {
        show_toast(
            workspace,
            "This window cannot switch workspaces".to_string(),
            cx,
        );
        return;
    };
    let leaving = cx.entity().downgrade();
    let id = id.to_string();
    cx.spawn_in(window, async move |workspace, cx| {
        let mut app = cx.update(|_, cx| cx.to_async()).log_err();
        let result = match app.as_mut() {
            Some(app) => activate_paths(handle, vec![path.clone()], app).await,
            None => Err(anyhow::anyhow!("the window is gone")),
        };
        match result {
            Ok(opened) => {
                // With the session on, every other window follows to the same paths, which share
                // one project.
                if let Some(app) = app.as_mut() {
                    follow_in_other_windows(handle, leaving.clone(), &path, &focus, app).await;
                }
                cx.update(|_, cx| {
                    focus.update(cx, |focus, cx| {
                        focus.focus(id, leaving, cx);
                        focus.opened(&opened);
                    });
                    if let Some(store) = WorkStore::global(cx) {
                        store.update(cx, |store, cx| store.refresh_rebase(cx));
                    }
                })
                .log_err();
                if let Some(note) = note {
                    opened.update(cx, |opened, cx| show_toast(opened, note, cx));
                }
                if let Some(after) = after {
                    opened
                        .update_in(cx, |opened, window, cx| after(opened, window, cx))
                        .log_err();
                }
            }
            Err(error) => {
                workspace
                    .update(cx, |workspace, cx| {
                        show_toast(workspace, format!("Could not focus the task: {error}"), cx)
                    })
                    .ok();
            }
        }
    })
    .detach();
}

/// With the session on, switches every window but `current` to `path`, and remembers what each
/// showed so unfocus can return it.
async fn follow_in_other_windows(
    current: WindowHandle<MultiWorkspace>,
    leaving: WeakEntity<Workspace>,
    path: &std::path::Path,
    focus: &Entity<Focus>,
    cx: &mut AsyncApp,
) {
    let others: Vec<WindowHandle<MultiWorkspace>> = cx.update(|cx| {
        if !SessionProjects::enabled(cx) {
            return Vec::new();
        }
        cx.windows()
            .into_iter()
            .filter_map(|window| window.downcast::<MultiWorkspace>())
            .filter(|window| *window != current)
            .collect()
    });
    if !others.is_empty() {
        focus.update(cx, |focus, _| focus.switched(current, leaving));
    }
    for window in others {
        let Some(prior) = window
            .update(cx, |multi, _, _| multi.workspace().downgrade())
            .log_err()
        else {
            continue;
        };
        if activate_paths(window, vec![path.to_path_buf()], cx)
            .await
            .log_err()
            .is_some()
        {
            focus.update(cx, |focus, _| focus.switched(window, prior));
        }
    }
}

/// Activates the workspace of `paths` in the window, creating it when the window has none.
///
/// The active workspace is retained first, so it stays alive when it is left even while the
/// window's multi-workspace sidebar is off (`activate` drops an unretained workspace then).
/// `open_project` is used when it cannot close anything: it closes an active workspace with no
/// folders (after a save prompt for its dirty untitled buffers), and without the sidebar it
/// replaces the project; in both cases the workspace is opened beside the active one instead.
pub async fn activate_paths(
    handle: WindowHandle<MultiWorkspace>,
    paths: Vec<PathBuf>,
    cx: &mut AsyncApp,
) -> Result<Entity<Workspace>> {
    let opening = handle.update(cx, |multi, window, cx| {
        multi.retain_active_workspace(cx);
        let has_folders = multi
            .workspace()
            .read(cx)
            .project()
            .read(cx)
            .visible_worktrees(cx)
            .next()
            .is_some();
        if multi.multi_workspace_enabled(cx) && has_folders {
            multi.open_project(paths, OpenMode::Activate, window, cx)
        } else {
            multi.find_or_create_local_workspace(
                PathList::new(&paths),
                None,
                &[],
                None,
                OpenMode::Activate,
                window,
                cx,
            )
        }
    })?;
    opening.await
}

fn unfocus(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if ready(workspace, cx).is_none() {
        return;
    }
    let Some(focus) = Focus::global(cx) else {
        return;
    };
    let current = cx.entity().downgrade();
    let (home, switched) = match focus.update(cx, |focus, cx| focus.unfocus(&current, cx)) {
        Ok(result) => result,
        Err(message) => {
            show_toast(workspace, message, cx);
            return;
        }
    };
    let Some(handle) = window.window_handle().downcast::<MultiWorkspace>() else {
        return;
    };
    let mut back: Vec<_> = switched
        .into_iter()
        .filter_map(|(window, prior)| Some((window, prior.upgrade()?)))
        .collect();
    if let Some(home) = home
        && !back.iter().any(|(window, _)| *window == handle)
    {
        back.push((handle, home));
    }
    if back.is_empty() {
        return;
    }
    cx.spawn_in(window, async move |_, cx| {
        for (window, home) in back {
            window
                .update(cx, |multi, window, cx| {
                    if multi.workspaces().any(|workspace| *workspace == home) {
                        multi.retain_active_workspace(cx);
                        multi.activate(home, None, window, cx);
                    }
                })
                .log_err();
        }
    })
    .detach();
}

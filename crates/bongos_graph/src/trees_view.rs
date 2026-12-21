//! `repository: show trees` (D14): a read-only buffer for the focused task listing, per repository
//! the task has: the primary checkout, the task branch and worktree with the count of changed
//! files and how far it is ahead of or behind its base, the lane tree holding the task, the active
//! run's tree and the last merge state. The model is built by plain functions over [`TreeFacts`]
//! ([`lines_of`]); [`TreesView`] gathers the facts and shows the lines.
//!
//! Keys in the buffer: `enter` opens the path on the selected line in a new window, `g` refreshes.

use std::path::{Path, PathBuf};

use bongos_checks::TaskTreesRegistry;
use bongos_graph_model::repos::{REPOS_NAMESPACE, RepoWork, repo_key, task_repositories};
use bongos_work::{WorkSettings, WorkStore, expand_home};
use bongos_workflow::WorkflowEngine;
use bongos_workflow::merge_repos::partly_landed;
use bongos_workflow::worktrees::Git;
use gpui::{
    AnyElement, App, AppContext as _, AsyncApp, Context, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, Task, UniformListScrollHandle, Window, div, uniform_list,
};
use settings::Settings as _;
use ui::{Color, Icon, IconName, Label, LabelCommon as _, LabelSize};
use util::ResultExt as _;
use workspace::item::{Item, ItemEvent};
use workspace::{MultiWorkspace, OpenMode, Workspace};

use crate::edits::app_projects;
use crate::repository::{RefreshTrees, ShowTrees};

/// What `repository: show trees` says while `graph_edits.enabled` is false.
pub const OFF_MESSAGE: &str = "Graph edits are off (graph_edits.enabled)";

/// What it says with no task to show.
pub const NO_TASK_MESSAGE: &str = "No task to show trees of";

/// The state of a tree in git: changed files and the distance from the base.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitState {
    pub changed: usize,
    pub ahead: usize,
    pub behind: usize,
}

impl GitState {
    fn text(&self) -> String {
        format!(
            "{} changed, ahead {}, behind {}",
            self.changed, self.ahead, self.behind
        )
    }
}

/// What the task has in one repository.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TreeFacts {
    pub repo: String,
    /// The primary checkout, `work.repositories[].path`.
    pub checkout: Option<PathBuf>,
    pub branch: Option<String>,
    pub base: Option<String>,
    pub worktree: Option<PathBuf>,
    pub worktree_state: Option<GitState>,
    /// The tree a lane holds the task in.
    pub lane_tree: Option<PathBuf>,
    /// The active run's tree and its branch.
    pub run_tree: Option<(PathBuf, String)>,
    /// The last merge: "merged", "failed", "pending" or "not merged".
    pub merge: String,
}

/// One line of the buffer, with the path it opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeLine {
    pub text: String,
    pub path: Option<PathBuf>,
}

fn line(text: impl Into<String>, path: Option<&Path>) -> TreeLine {
    TreeLine {
        text: text.into(),
        path: path.map(Path::to_path_buf),
    }
}

/// The lines of the buffer for `task`.
pub fn lines_of(task: &str, facts: &[TreeFacts]) -> Vec<TreeLine> {
    let mut lines = vec![line(format!("Trees of {task}"), None)];
    for fact in facts {
        lines.push(line("", None));
        lines.push(line(fact.repo.clone(), None));
        let none = "-".to_string();
        lines.push(line(
            format!(
                "  checkout: {}",
                fact.checkout
                    .as_deref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| none.clone())
            ),
            fact.checkout.as_deref(),
        ));
        lines.push(line(
            format!(
                "  branch: {}  base: {}",
                fact.branch.as_deref().unwrap_or("-"),
                fact.base.as_deref().unwrap_or("-")
            ),
            None,
        ));
        let state = fact
            .worktree_state
            .as_ref()
            .map(|state| format!("  {}", state.text()))
            .unwrap_or_default();
        lines.push(line(
            format!(
                "  worktree: {}{state}",
                fact.worktree
                    .as_deref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "none (branch only)".to_string())
            ),
            fact.worktree.as_deref(),
        ));
        lines.push(line(
            format!(
                "  lane tree: {}",
                fact.lane_tree
                    .as_deref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| none.clone())
            ),
            fact.lane_tree.as_deref(),
        ));
        match &fact.run_tree {
            Some((path, branch)) => lines.push(line(
                format!("  run tree: {} ({branch})", path.display()),
                Some(path),
            )),
            None => lines.push(line("  run tree: -", None)),
        }
        lines.push(line(format!("  merge: {}", fact.merge), None));
    }
    lines
}

/// The merge state of `repo` from the active run's last merge key.
pub(crate) fn merge_state(
    repo: &str,
    merged: &[String],
    landed: Option<&bongos_workflow::merge_repos::PartlyLanded>,
) -> String {
    if merged.iter().any(|name| name == repo) {
        return "merged".to_string();
    }
    let Some(landed) = landed else {
        return "not merged".to_string();
    };
    if landed.rest.first().is_some_and(|name| name == repo) {
        if landed.failed { "failed" } else { "pending" }.to_string()
    } else {
        "not merged".to_string()
    }
}

/// The facts that need the app, read at once: everything but the git state of the worktrees.
fn gather(task_id: &str, cx: &App) -> Vec<TreeFacts> {
    let Some(tree) = WorkStore::global(cx).and_then(|store| store.read(cx).snapshot()) else {
        return Vec::new();
    };
    let Some(file) = tree.task_by_id(task_id).and_then(|task| task.file.clone()) else {
        return Vec::new();
    };
    let names = task_repositories(&file);
    let machine = WorkSettings::get_global(cx).repositories.clone();
    let trees = TaskTreesRegistry::get(cx);
    let live = cx.try_global::<WorkflowEngine>().and_then(|engine| {
        engine
            .active_run_id(task_id)
            .and_then(|run| engine.live_run(&run))
    });
    let landed = live
        .as_ref()
        .and_then(|live| partly_landed(&live.state, &live.definition, &names));
    let merged: Vec<String> = live
        .as_ref()
        .and_then(|live| live.state.repos_merged.values().last())
        .map(|done| done.iter().map(|merge| merge.repo.clone()).collect())
        .unwrap_or_default();
    let rows = app_projects()(cx).into_iter().next().and_then(|project| {
        project
            .repo
            .state()
            .and_then(|state| state.writer().cloned())
    });
    names
        .iter()
        .enumerate()
        .map(|(index, name)| {
            let mut facts = TreeFacts {
                repo: name.clone(),
                checkout: machine
                    .iter()
                    .find(|repository| &repository.name == name)
                    .map(|repository| expand_home(&repository.path)),
                merge: merge_state(name, &merged, landed.as_ref()),
                ..TreeFacts::default()
            };
            if index == 0 {
                facts.branch = file.branch.clone();
                facts.base = file.base.clone();
                facts.worktree = file.worktree.as_deref().map(PathBuf::from);
            } else if let Some(row) = rows.as_ref().and_then(|writer| {
                writer
                    .read(|read| read.kv(REPOS_NAMESPACE).get(&repo_key(task_id, name)))
                    .ok()
                    .flatten()
                    .and_then(|value| value.try_into::<RepoWork>().ok())
            }) {
                facts.branch = Some(row.branch);
                facts.base = Some(row.base);
                facts.worktree = row.worktree;
            } else {
                facts.branch = file.branch.clone();
            }
            facts.lane_tree = trees.as_ref().and_then(|trees| trees.tip(task_id, name));
            facts.run_tree = live.as_ref().and_then(|live| {
                live.attempt
                    .trees
                    .iter()
                    .find(|tree| &tree.repo == name)
                    .map(|tree| (tree.path.clone(), tree.branch.clone()))
            });
            facts
        })
        .collect()
}

/// The changed-file count and the distance from `base` of the tree at `path`.
pub async fn git_state(git: &Git, path: &Path, base: Option<&str>) -> Option<GitState> {
    let status = git.run(path, &["status", "--porcelain"]).await.ok()?;
    let changed = status
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count();
    let (mut ahead, mut behind) = (0, 0);
    if let Some(base) = base {
        let range = format!("{base}...HEAD");
        if let Ok(counts) = git
            .run(path, &["rev-list", "--left-right", "--count", &range])
            .await
        {
            let mut parts = counts.split_whitespace();
            behind = parts.next().and_then(|n| n.parse().ok()).unwrap_or(0);
            ahead = parts.next().and_then(|n| n.parse().ok()).unwrap_or(0);
        }
    }
    Some(GitState {
        changed,
        ahead,
        behind,
    })
}

/// Fills in the git state of every worktree in `facts`.
pub async fn with_git_state(git: &Git, mut facts: Vec<TreeFacts>) -> Vec<TreeFacts> {
    for fact in &mut facts {
        if let Some(path) = fact.worktree.clone() {
            fact.worktree_state = git_state(git, &path, fact.base.as_deref()).await;
        }
    }
    facts
}

/// The trees of a task as a workspace item.
pub struct TreesView {
    task_id: String,
    lines: Vec<TreeLine>,
    selected: usize,
    focus_handle: FocusHandle,
    scroll_handle: UniformListScrollHandle,
    loading: Option<Task<()>>,
}

impl EventEmitter<()> for TreesView {}

impl TreesView {
    fn new(task_id: String, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            task_id,
            lines: Vec::new(),
            selected: 0,
            focus_handle: cx.focus_handle(),
            scroll_handle: UniformListScrollHandle::new(),
            loading: None,
        };
        this.refresh(cx);
        this
    }

    /// A view showing the lines of `facts`, without reading anything.
    pub fn with_facts(task_id: &str, facts: &[TreeFacts], cx: &mut Context<Self>) -> Self {
        Self {
            task_id: task_id.to_string(),
            lines: lines_of(task_id, facts),
            selected: 0,
            focus_handle: cx.focus_handle(),
            scroll_handle: UniformListScrollHandle::new(),
            loading: None,
        }
    }

    /// Reads the trees again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let task = self.task_id.clone();
        let facts = gather(&task, cx);
        self.loading = Some(cx.spawn(async move |this, cx: &mut AsyncApp| {
            let facts = with_git_state(&Git::new("git"), facts).await;
            this.update(cx, |this, cx| {
                this.lines = lines_of(&task, &facts);
                this.selected = this.selected.min(this.lines.len().saturating_sub(1));
                cx.notify();
            })
            .ok();
        }));
    }

    /// The lines now shown.
    pub fn lines(&self) -> &[TreeLine] {
        &self.lines
    }

    fn select_offset(&mut self, offset: isize, cx: &mut Context<Self>) {
        if self.lines.is_empty() {
            return;
        }
        let last = self.lines.len() as isize - 1;
        self.selected = (self.selected as isize + offset).clamp(0, last) as usize;
        self.scroll_handle
            .scroll_to_item(self.selected, gpui::ScrollStrategy::Center);
        cx.notify();
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.lines.get(self.selected).and_then(|l| l.path.clone()) else {
            return;
        };
        let Some(handle) = window.window_handle().downcast::<MultiWorkspace>() else {
            return;
        };
        cx.spawn_in(window, async move |_, cx| {
            let opening = handle.update(cx, |multi, window, cx| {
                multi.open_project(vec![path], OpenMode::Activate, window, cx)
            });
            if let Ok(opening) = opening {
                opening.await.log_err();
            }
        })
        .detach();
    }

    fn render_row(&self, index: usize) -> Option<AnyElement> {
        let row = self.lines.get(index)?;
        let color = if index == self.selected {
            Color::Accent
        } else if row.path.is_some() {
            Color::Default
        } else {
            Color::Muted
        };
        Some(
            div()
                .id(("repository-tree-row", index))
                .w_full()
                .px_2()
                .child(
                    Label::new(row.text.clone())
                        .size(LabelSize::Small)
                        .color(color),
                )
                .into_any_element(),
        )
    }
}

impl Render for TreesView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("repository-trees-view")
            .key_context("RepositoryTreesView")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| this.select_offset(1, cx)))
            .on_action(
                cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.select_offset(-1, cx)),
            )
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| this.confirm(window, cx)))
            .on_action(cx.listener(|this, _: &RefreshTrees, _, cx| this.refresh(cx)))
            .size_full()
            .child(
                uniform_list(
                    "repository-tree-rows",
                    self.lines.len(),
                    cx.processor(|this, range: std::ops::Range<usize>, _window, _cx| {
                        range
                            .filter_map(|index| this.render_row(index))
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.scroll_handle)
                .size_full(),
            )
    }
}

impl Focusable for TreesView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for TreesView {
    type Event = ();

    fn major_mode(&self, _: &gpui::App) -> Option<bongos_buffers_model::ModeName> {
        Some(bongos_buffers_model::ModeName::new("graph-mode"))
    }

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        format!("Trees of {}", self.task_id).into()
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::ListTree))
    }

    fn to_item_events(_event: &(), _f: &mut dyn FnMut(ItemEvent)) {}
}

/// Opens the view of `task_id` in the active pane, or refreshes and shows the open one.
pub fn show(
    task_id: String,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let existing: Option<Entity<TreesView>> = workspace
        .items_of_type::<TreesView>(cx)
        .find(|view| view.read(cx).task_id == task_id);
    if let Some(view) = existing {
        view.update(cx, |view, cx| view.refresh(cx));
        workspace.activate_item(&view, true, true, window, cx);
        return;
    }
    let view = cx.new(|cx| TreesView::new(task_id, cx));
    workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
}

/// The actions of the view, for hiding them from the command palette.
pub fn action_types() -> Vec<std::any::TypeId> {
    vec![std::any::TypeId::of::<ShowTrees>()]
}

/// Registers `repository: show trees` on a workspace.
pub fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &ShowTrees, window, cx| {
        if !crate::is_on() {
            crate::rebalance_action::show_toast(workspace, OFF_MESSAGE, cx);
            return;
        }
        match bongos_work::task_at_point(workspace, window, cx) {
            Some(task) => show(task, workspace, window, cx),
            None => crate::rebalance_action::show_toast(workspace, NO_TASK_MESSAGE, cx),
        }
    });
}

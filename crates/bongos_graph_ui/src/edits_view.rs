//! `graph: show edits` (D6): a read-only buffer listing the graph edits workflows made to the
//! focused project, newest first. The pending workflow changes come first, then the landed ones up
//! to `graph_edits.show_limit`. A row says when, which project, which workflow, run and step, the
//! state, and the task ids the change created and changed (from the summary of the change, computed
//! once per commit and cached). A landing the rebalancer amended adds the line of its report row.
//! A prefix argument lists every open project. The row model is built by plain functions over the
//! repository data ([`order_rows`], [`EditRow::line`]); [`EditsView`] only shows it.
//!
//! Keys in the buffer: `enter` opens the run of the row, `g` refreshes, `l` opens the landing view.

use std::any::TypeId;
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use bongos_lanes_model::StampFile;
use bongos_project_repo::{
    AuthorFilter, ChangeFilter, ChangeRow, CommitId, EndedState, HistoryEntry, HistoryFilter,
    ProjectRepo, TreeRef,
};
use bongos_project_repo_model::AuthorKind;
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_project_repo_model::summarize;
use bongos_workflow::WorkflowEngine;
use bongos_workflow::worktrees::short_id;
use chrono::{DateTime, Utc};
use gpui::{
    AnyElement, App, AppContext as _, AsyncApp, Context, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, Task, UniformListScrollHandle, WeakEntity, Window, actions, div, uniform_list,
};
use settings::Settings as _;
use ui::{Color, Icon, IconName, Label, LabelCommon as _, LabelSize};
use workspace::Workspace;
use workspace::item::{Item, ItemEvent};

use bongos_graph::GraphEditsSettings;
use bongos_graph::edits::{GRAPH_NAMESPACE, OpenProject, app_projects};
use bongos_graph::rebalance_check::{REBALANCE_CHECK, rebalance_key, stamp_path};

actions!(
    graph,
    [
        /// Lists the graph edits workflows made, newest first; with a prefix argument, of every
        /// project.
        ShowEdits,
        /// Reads the list of graph edits again.
        RefreshEdits,
        /// Opens the landing view of the project.
        ShowEditLanding,
    ]
);

/// What `graph: show edits` says while `graph_edits.enabled` is false.
pub const OFF_MESSAGE: &str = "Graph edits are off (graph_edits.enabled)";

/// The actions of the view, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    vec![TypeId::of::<ShowEdits>()]
}

/// Whether a change is still pending or landed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowState {
    Pending,
    Landed,
}

/// One row of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditRow {
    pub change_id: String,
    /// The commit in master, once landed.
    pub commit: Option<String>,
    /// When the change landed; when it was made, while pending.
    pub time: DateTime<Utc>,
    pub project_id: String,
    pub project: String,
    pub workflow: String,
    pub run: Option<String>,
    pub step: Option<String>,
    pub state: RowState,
    /// The ids of the tasks the change created.
    pub created: Vec<String>,
    /// The ids of the tasks the change changed.
    pub changed: Vec<String>,
    /// The line of the rebalancer's report, for a landing it amended.
    pub follow_up: Option<String>,
}

impl EditRow {
    /// The row as one line of the buffer.
    pub fn line(&self) -> String {
        let state = match self.state {
            RowState::Pending => "pending",
            RowState::Landed => "landed",
        };
        let run = self
            .run
            .as_deref()
            .map(short_id)
            .unwrap_or_else(|| "-".to_string());
        let ids = |ids: &[String]| {
            if ids.is_empty() {
                "-".to_string()
            } else {
                ids.join(", ")
            }
        };
        let mut line = format!(
            "{}  {}  {}  run {}  step {}  {}  created: {}  changed: {}",
            self.time.format("%Y-%m-%d %H:%M"),
            self.project,
            self.workflow,
            run,
            self.step.as_deref().unwrap_or("-"),
            state,
            ids(&self.created),
            ids(&self.changed),
        );
        if let Some(follow_up) = &self.follow_up {
            line.push_str("  ");
            line.push_str(follow_up);
        }
        line
    }
}

/// The rows of `pending` and `landed` changes of `project`, before any summary is known.
pub fn project_rows(
    project: &OpenProject,
    pending: Vec<ChangeRow>,
    landed: Vec<HistoryEntry>,
) -> Vec<EditRow> {
    let pending = pending.into_iter().map(|row| EditRow {
        change_id: row.change_id,
        commit: None,
        time: row.updated,
        project_id: project.id().to_string(),
        project: project.title.clone(),
        workflow: row.author.name,
        run: row.author.run,
        step: row.author.step,
        state: RowState::Pending,
        created: Vec::new(),
        changed: Vec::new(),
        follow_up: None,
    });
    let landed = landed.into_iter().map(|entry| EditRow {
        change_id: entry.change_id,
        commit: entry.commit,
        time: entry.ended,
        project_id: project.id().to_string(),
        project: project.title.clone(),
        workflow: entry.author.name,
        run: entry.author.run,
        step: entry.author.step,
        state: RowState::Landed,
        created: Vec::new(),
        changed: Vec::new(),
        follow_up: None,
    });
    pending.chain(landed).collect()
}

/// The order of the list: every pending row first, newest first, then the landed ones, newest
/// first, at most `limit` of them.
pub fn order_rows(mut rows: Vec<EditRow>, limit: usize) -> Vec<EditRow> {
    rows.sort_by(|a, b| {
        let rank = |row: &EditRow| row.state == RowState::Landed;
        rank(a)
            .cmp(&rank(b))
            .then_with(|| b.time.cmp(&a.time))
            .then_with(|| a.change_id.cmp(&b.change_id))
    });
    let mut landed = 0;
    rows.retain(|row| {
        if row.state == RowState::Pending {
            return true;
        }
        landed += 1;
        landed <= limit
    });
    rows
}

/// The task ids a change created and changed, from its summary.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskIds {
    pub created: Vec<String>,
    pub changed: Vec<String>,
}

/// The task ids of `summary`: the tasks added, and the tasks redefined, retagged, reparented or
/// with changed todos.
pub fn task_ids(summary: &bongos_project_repo_model::ChangeSummary) -> TaskIds {
    let created: BTreeSet<&String> = summary.tasks_added.iter().collect();
    let changed: BTreeSet<&String> = summary
        .tasks_redefined
        .iter()
        .chain(&summary.retagged)
        .chain(&summary.reparented)
        .chain(&summary.todos_changed)
        .filter(|id| !created.contains(id))
        .collect();
    TaskIds {
        created: created.into_iter().cloned().collect(),
        changed: changed.into_iter().cloned().collect(),
    }
}

/// What was worked out per commit, shared by the refreshes of a view.
#[derive(Clone, Default)]
pub struct SummaryCache(Arc<Mutex<HashMap<(String, String), (TaskIds, Option<String>)>>>);

impl SummaryCache {
    fn get(&self, key: &(String, String)) -> Option<(TaskIds, Option<String>)> {
        self.0.lock().ok()?.get(key).cloned()
    }

    fn put(&self, key: (String, String), value: (TaskIds, Option<String>)) {
        if let Ok(mut map) = self.0.lock() {
            map.insert(key, value);
        }
    }

    /// How many commits are cached.
    pub fn len(&self) -> usize {
        self.0.lock().map(|map| map.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// The task ids of the change that landed as `commit`: the summary from its parent's definitions
/// to its own.
async fn ids_of_commit(repo: &ProjectRepo, commit: &str, cx: &mut AsyncApp) -> Result<TaskIds> {
    let parent =
        cx.update(|cx| repo.definition_tree(TreeRef::Commit(CommitId(format!("{commit}^"))), cx));
    let new =
        cx.update(|cx| repo.definition_tree(TreeRef::Commit(CommitId(commit.to_string())), cx));
    let (parent, new) = (parent.await?, new.await?);
    Ok(task_ids(&summarize(&parent, &new)))
}

/// The follow-up line of the landing `commit` when the rebalancer amended the change: the first
/// line of its report row, under the stamp digest the landed tree records.
pub(crate) async fn follow_up_of(
    repo: &ProjectRepo,
    change: &ChangeRow,
    commit: &str,
) -> Option<String> {
    if !change
        .amend_commits
        .iter()
        .any(|amend| amend.check == REBALANCE_CHECK)
    {
        return None;
    }
    let object = format!("{commit}:{DEFINITIONS_DIR}/{}", stamp_path());
    let blobs = repo
        .git()
        .cat_file_batch(&repo.location().repository, &[object])
        .await
        .ok()?;
    let text = String::from_utf8(blobs.into_iter().next()??).ok()?;
    let digest = StampFile::parse(&text).ok()?.digest;
    let writer = repo.state()?.writer()?;
    let row = writer
        .read(|read| read.kv(GRAPH_NAMESPACE).get(&rebalance_key(&digest)))
        .ok()??;
    let report = row.get("report")?.as_str()?;
    let first = report.lines().find(|line| !line.trim().is_empty())?;
    Some(format!("rebalanced: {}", first.trim()))
}

/// The rows of `projects`, ordered, with the task ids and follow-up lines of the landed ones
/// filled in from `cache` or worked out and cached.
pub async fn load_rows(
    projects: Vec<OpenProject>,
    limit: usize,
    now: DateTime<Utc>,
    cache: SummaryCache,
    cx: &mut AsyncApp,
) -> Result<Vec<EditRow>> {
    let mut rows = Vec::new();
    for project in &projects {
        let repo = &project.repo;
        let pending: Vec<ChangeRow> = repo.changes(&ChangeFilter {
            author_kind: Some(AuthorKind::Workflow),
            ..ChangeFilter::default()
        })?;
        let landed = repo
            .change_history(
                &HistoryFilter {
                    author: Some(AuthorFilter::Workflow),
                    state: EndedState::Landed,
                    ..HistoryFilter::default()
                },
                now,
            )
            .await?;
        let mut project_rows = order_rows(project_rows(project, pending, landed), limit);
        for row in &mut project_rows {
            let Some(commit) = row.commit.clone() else {
                continue;
            };
            let key = (project.id().to_string(), commit.clone());
            let (ids, follow_up) = match cache.get(&key) {
                Some(cached) => cached,
                None => {
                    let ids = ids_of_commit(repo, &commit, cx).await.unwrap_or_default();
                    let follow_up = match repo.change(&row.change_id)? {
                        Some(change) => follow_up_of(repo, &change, &commit).await,
                        None => None,
                    };
                    cache.put(key, (ids.clone(), follow_up.clone()));
                    (ids, follow_up)
                }
            };
            row.created = ids.created;
            row.changed = ids.changed;
            row.follow_up = follow_up;
        }
        rows.extend(project_rows);
    }
    Ok(order_rows(rows, limit))
}

/// The projects the list reads: the focused one (the only open one, else the first), or with a
/// prefix argument every open project.
pub fn projects_shown(all_projects: bool, mut open: Vec<OpenProject>) -> Vec<OpenProject> {
    if !all_projects {
        open.truncate(1);
    }
    open
}

/// Opens a run in the workspace of the window; the view's `enter`.
type OpenRun = Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// The list as a workspace item.
pub struct EditsView {
    rows: Vec<EditRow>,
    selected: usize,
    all_projects: bool,
    error: Option<String>,
    workspace: WeakEntity<Workspace>,
    /// What `enter` does with the run of the selected row; the run view when unset.
    open_run: Option<OpenRun>,
    cache: SummaryCache,
    focus_handle: FocusHandle,
    scroll_handle: UniformListScrollHandle,
    loading: Option<Task<()>>,
}

impl EventEmitter<()> for EditsView {}

impl EditsView {
    fn new(all_projects: bool, workspace: WeakEntity<Workspace>, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            rows: Vec::new(),
            selected: 0,
            all_projects,
            error: None,
            workspace,
            open_run: None,
            cache: SummaryCache::default(),
            focus_handle: cx.focus_handle(),
            scroll_handle: UniformListScrollHandle::new(),
            loading: None,
        };
        this.refresh(cx);
        this
    }

    /// A view showing `rows`, without reading the repository.
    #[cfg(test)]
    pub(crate) fn with_rows(rows: Vec<EditRow>, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            rows,
            selected: 0,
            all_projects: false,
            error: None,
            workspace: WeakEntity::new_invalid(),
            open_run: None,
            cache: SummaryCache::default(),
            focus_handle: cx.focus_handle(),
            scroll_handle: UniformListScrollHandle::new(),
            loading: None,
        };
        this.loading = None;
        this
    }

    /// Reads the rows again, for the focused project (the only open one, else the first), or for
    /// every open project.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let projects = projects_shown(self.all_projects, app_projects()(cx));
        let limit = GraphEditsSettings::get_global(cx).show_limit as usize;
        let cache = self.cache.clone();
        self.loading = Some(cx.spawn(async move |this, cx| {
            let loaded = load_rows(projects, limit, Utc::now(), cache, &mut cx.clone()).await;
            this.update(cx, |this, cx| {
                match loaded {
                    Ok(rows) => {
                        this.rows = rows;
                        this.error = None;
                    }
                    Err(error) => this.error = Some(format!("{error:#}")),
                }
                this.selected = this.selected.min(this.rows.len().saturating_sub(1));
                cx.notify();
            })
            .ok();
        }));
    }

    /// A view whose `enter` calls `open` with the run of the selected row.
    #[cfg(test)]
    pub(crate) fn opening_runs_with(mut self, open: OpenRun) -> Self {
        self.open_run = Some(open);
        self
    }

    /// The rows now shown.
    pub fn rows(&self) -> &[EditRow] {
        &self.rows
    }

    /// The lines of the buffer.
    pub fn lines(&self) -> Vec<String> {
        self.rows.iter().map(EditRow::line).collect()
    }

    /// Moves the selection by `offset` rows.
    pub fn select_offset(&mut self, offset: isize, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        let last = self.rows.len() as isize - 1;
        self.selected = (self.selected as isize + offset).clamp(0, last) as usize;
        self.scroll_handle
            .scroll_to_item(self.selected, gpui::ScrollStrategy::Center);
        cx.notify();
    }

    /// The run of the selected row, when it has one.
    pub fn selected_run(&self) -> Option<String> {
        self.rows.get(self.selected)?.run.clone()
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(run) = self.selected_run() else {
            return;
        };
        if let Some(open) = self.open_run.clone() {
            window.defer(cx, move |window, cx| open(&run, window, cx));
            return;
        }
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            let Some(engine) = WorkflowEngine::ensure(cx) else {
                return;
            };
            workspace
                .update(cx, |workspace, cx| {
                    bongos_workflow_ui::run_view::show(engine, run, workspace, window, cx)
                })
                .ok();
        });
    }

    fn show_landing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.dispatch_action(Box::new(bongos_work::project::ShowChanges), cx);
    }

    fn render_row(&self, index: usize) -> Option<AnyElement> {
        let row = self.rows.get(index)?;
        let color = if index == self.selected {
            Color::Accent
        } else if row.state == RowState::Pending {
            Color::Warning
        } else {
            Color::Default
        };
        Some(
            div()
                .id(("graph-edit-row", index))
                .w_full()
                .px_2()
                .child(Label::new(row.line()).size(LabelSize::Small).color(color))
                .into_any_element(),
        )
    }
}

impl Render for EditsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let message = self.error.clone().or_else(|| {
            self.rows
                .is_empty()
                .then(|| "No graph edits by workflows yet".to_string())
        });
        div()
            .id("graph-edits-view")
            .key_context("GraphEditsView")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| this.select_offset(1, cx)))
            .on_action(
                cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.select_offset(-1, cx)),
            )
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| this.confirm(window, cx)))
            .on_action(cx.listener(|this, _: &RefreshEdits, _, cx| this.refresh(cx)))
            .on_action(
                cx.listener(|this, _: &ShowEditLanding, window, cx| this.show_landing(window, cx)),
            )
            .size_full()
            .children(message.map(|message| {
                div().px_2().child(
                    Label::new(message)
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
            }))
            .child(
                uniform_list(
                    "graph-edit-rows",
                    self.rows.len(),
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

impl Focusable for EditsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for EditsView {
    type Event = ();

    fn major_mode(&self, _: &gpui::App) -> Option<bongos_buffers_model::ModeName> {
        Some(bongos_buffers_model::ModeName::new("graph-edits-mode"))
    }

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        "Graph edits".into()
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::ListTree))
    }

    fn to_item_events(_event: &(), _f: &mut dyn FnMut(ItemEvent)) {}
}

/// Opens the list in the active pane, or refreshes and shows the open one.
pub fn show(
    all_projects: bool,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let existing: Option<Entity<EditsView>> = workspace
        .items_of_type::<EditsView>(cx)
        .find(|view| view.read(cx).all_projects == all_projects);
    if let Some(view) = existing {
        view.update(cx, |view, cx| view.refresh(cx));
        workspace.activate_item(&view, true, true, window, cx);
        return;
    }
    let weak = cx.entity().downgrade();
    let view = cx.new(|cx| EditsView::new(all_projects, weak, cx));
    workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
}

/// Registers `graph: show edits` on a workspace.
pub fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &ShowEdits, window, cx| {
        if !bongos_graph::is_on() {
            crate::rebalance_action::show_toast(workspace, OFF_MESSAGE, cx);
            return;
        }
        let all = bongos_emacs::prefix_arg::take(window, cx).is_some();
        show(all, workspace, window, cx);
    });
}

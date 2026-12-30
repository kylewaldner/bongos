//! The project view buffer: kind, singleton per project, the item and its commands.

use std::cell::Cell;
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::SystemTime;

use anyhow::Result;
use bongos_buffers_core::live::{self, BufferKind, LiveBuffers};
use bongos_buffers_model::{BufferId, KillCheck, ModeName, RestoreRecord, ShowRule};
use bongos_project_view_model::{
    Head, NoteGroup, Problem, RepositoryRow, RowKind, ViewKind, declared_of, no_tasks_lines,
    repository_rows,
};
use bongos_work::graph::{Key, activate_task, render_line};
use bongos_work::{
    RepositorySource, WorkStore, add_repository_then, attach_repository, detach_repository, pick,
    project, set_task_at_point_provider,
};
use gpui::{
    App, AppContext as _, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable,
    Global, InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollStrategy,
    SharedString, Styled as _, Task, UniformListScrollHandle, WeakEntity, Window, uniform_list,
};
use ui::{
    Button, ButtonCommon as _, ButtonStyle, Clickable as _, Label, LabelCommon as _, LabelSize,
    StatusRow,
};
use ui::{h_flex, prelude::*, v_flex};
use workspace::Workspace;
use workspace::item::{Item, ItemBufferKind, ItemHandle};

#[cfg(debug_assertions)]
use crate::Dump;
use crate::model::ProjectViewModel;
use crate::{
    Activate, AddRepository, NewNote, Next, NextView, Previous, PreviousView, RemoveProject,
    RemoveRepository, ShowGraph, ShowNotes, ShowRepositories,
};

/// The major mode of a project view buffer.
pub const PROJECT_VIEW_MODE: &str = "project-view-mode";

/// The one buffer of each project, by slug.
#[derive(Default)]
struct ProjectViews(HashMap<String, (BufferId, Entity<ProjectViewModel>)>);

impl Global for ProjectViews {}

struct ProjectViewKind {
    slug: String,
    model: Entity<ProjectViewModel>,
}

impl BufferKind for ProjectViewKind {
    fn kind_name(&self) -> &'static str {
        "project-view"
    }

    fn name(&self, cx: &App) -> SharedString {
        buffer_name(self.model.read(cx).name())
    }

    fn major_mode(&self, _: &App) -> ModeName {
        ModeName::new(PROJECT_VIEW_MODE)
    }

    fn show_rule(&self) -> ShowRule {
        ShowRule::Twice
    }

    fn new_view(
        &self,
        workspace: &Entity<Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Box<dyn ItemHandle>> {
        let model = self.model.clone();
        let workspace = workspace.downgrade();
        let view = cx.new(|cx| ProjectView::new(model, workspace, window, cx));
        Some(Box::new(view))
    }

    fn kill_check(&self, _: &App) -> KillCheck {
        KillCheck::Clean
    }

    fn kill(&self, _: &mut Window, cx: &mut App) -> Task<Result<()>> {
        // Drop the slug's entry, and with it the model, so a killed buffer stops rebuilding.
        let views = cx.default_global::<ProjectViews>();
        if views
            .0
            .get(&self.slug)
            .is_some_and(|(_, model)| *model == self.model)
        {
            views.0.remove(&self.slug);
        }
        Task::ready(Ok(()))
    }

    fn has_live_process(&self, _: &App) -> bool {
        false
    }

    fn restore_record(&self, _: &App) -> Option<RestoreRecord> {
        None
    }
}

/// The buffer name of a project: always suffixed, the heading shows the bare name.
fn buffer_name(name: &str) -> SharedString {
    SharedString::from(format!("{name} (project)"))
}

/// The id and model of the buffer of `slug`, registered on first use or after a kill.
fn project_buffer(slug: &str, cx: &mut App) -> Option<(BufferId, Entity<ProjectViewModel>)> {
    let registry = LiveBuffers::global(cx)?;
    if let Some((id, model)) = cx.default_global::<ProjectViews>().0.get(slug).cloned() {
        if registry.read(cx).kind(id).is_some() {
            return Some((id, model));
        }
        // The buffer went without a kill: drop the stale entry.
        cx.global_mut::<ProjectViews>().0.remove(slug);
    }
    let model = cx.new(|cx| ProjectViewModel::new(slug, cx));
    let kind: Rc<dyn BufferKind> = Rc::new(ProjectViewKind {
        slug: slug.to_string(),
        model: model.clone(),
    });
    let id = live::register(kind, None, cx)?;
    cx.global_mut::<ProjectViews>()
        .0
        .insert(slug.to_string(), (id, model.clone()));
    Some((id, model))
}

/// Drops the buffer of the project `slug`, when it has one, and closes every view of it panes
/// show: the project left this process.
pub fn close_project_view(slug: &str, cx: &mut App) {
    let Some((id, _)) = cx
        .try_global::<ProjectViews>()
        .and_then(|views| views.0.get(slug).cloned())
    else {
        return;
    };
    cx.global_mut::<ProjectViews>().0.remove(slug);
    for (window, workspace, item) in live::views_of(id, cx) {
        let Some(workspace) = workspace.upgrade() else {
            continue;
        };
        window
            .update(cx, |_, window, cx| {
                let panes = workspace.read(cx).panes().to_vec();
                for pane in panes {
                    if pane.read(cx).index_for_item(item.as_ref()).is_some() {
                        pane.update(cx, |pane, cx| {
                            pane.close_item_by_id(
                                item.item_id(),
                                workspace::SaveIntent::Skip,
                                window,
                                cx,
                            )
                        })
                        .detach_and_log_err(cx);
                    }
                }
            })
            .ok();
    }
    live::remove(id, cx);
}

/// Shows the view of the project `slug` in the active pane of `workspace`, making its buffer on
/// first use.
pub fn open_project_view(
    slug: &str,
    workspace: &Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some((id, _)) = project_buffer(slug, cx) else {
        return;
    };
    let pane = workspace.read(cx).active_pane().clone();
    live::show(id, workspace, &pane, window, cx);
}

/// One window's view of a project. The active view kind is the model's; the selection is the
/// view's own.
pub struct ProjectView {
    model: Entity<ProjectViewModel>,
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    scroll: UniformListScrollHandle,
    selected: Option<String>,
    /// How many rows the last draw laid out.
    rendered_rows: Rc<Cell<usize>>,
    /// The rows of the last completed probe of the repositories; `None` before the first.
    repo_rows: Option<Vec<RepositoryRow>>,
    repo_selected: usize,
    /// The probe in flight; replacing it drops a stale one.
    repo_probe: Task<()>,
    /// The model's rebuild count when the last probe started.
    probed: Option<usize>,
    /// Whether the repositories view was the active one when the model last changed.
    was_repositories: bool,
    /// The selected line of the notes view, counted over its selectable lines.
    note_selected: usize,
}

impl ProjectView {
    fn new(
        model: Entity<ProjectViewModel>,
        workspace: WeakEntity<Workspace>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&model, |this, _, cx| {
            this.model_changed(cx);
            cx.notify();
        })
        .detach();
        let mut this = Self {
            model,
            workspace,
            focus_handle: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            selected: None,
            rendered_rows: Rc::new(Cell::new(0)),
            repo_rows: None,
            repo_selected: 0,
            repo_probe: Task::ready(()),
            probed: None,
            was_repositories: false,
            note_selected: 0,
        };
        this.model_changed(cx);
        this
    }

    /// Probes the repositories once per snapshot change of the project and when the view is
    /// shown.
    fn model_changed(&mut self, cx: &mut Context<Self>) {
        let (active, rebuilds) = {
            let model = self.model.read(cx);
            (
                model.active() == ViewKind::Repositories,
                model.rebuild_count(),
            )
        };
        if active && (!self.was_repositories || self.probed != Some(rebuilds)) {
            self.probe(rebuilds, cx);
        }
        self.was_repositories = active;
    }

    /// Reads the paths and heads of the project's repositories on the background executor.
    fn probe(&mut self, rebuilds: usize, cx: &mut Context<Self>) {
        self.probed = Some(rebuilds);
        let slug = self.model.read(cx).slug().to_string();
        let tree = WorkStore::global(cx).and_then(|store| store.read(cx).snapshot());
        let project = tree
            .as_ref()
            .and_then(|tree| tree.projects.iter().find(|project| project.slug == slug))
            .cloned();
        let (Some(tree), Some(project)) = (tree, project) else {
            self.repo_rows = Some(Vec::new());
            self.repo_probe = Task::ready(());
            return;
        };
        let known = crate::code::known_repositories(cx);
        self.repo_probe = cx.spawn(async move |this, cx| {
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
            this.update(cx, |this, cx| {
                this.repo_rows = Some(rows);
                cx.notify();
            })
            .ok();
        });
    }

    /// The name of the repository row at point.
    fn selected_repository(&self) -> Option<String> {
        let rows = self.repo_rows.as_ref()?;
        let row = rows.get(self.repo_selected.min(rows.len().saturating_sub(1)))?;
        row.name.clone()
    }

    pub(crate) fn add_repository(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.read(cx).active() != ViewKind::Repositories {
            return;
        }
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let slug = self.model.read(cx).slug().to_string();
        let attached = self.model.read(cx).repositories().to_vec();
        let mut names: Vec<String> = RepositorySource::all(cx)
            .iter()
            .map(|repository| repository.name.clone())
            .filter(|name| !attached.contains(name))
            .collect();
        let count = names.len();
        names.push(ADD_NEW.to_string());
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |workspace, cx| {
                let choices = names.clone();
                pick(
                    workspace,
                    "Add which repository?",
                    choices,
                    0,
                    Box::new(move |index, workspace, window, cx| {
                        if index < count {
                            attach_repository(workspace, slug, names[index].clone(), window, cx);
                        } else {
                            add_repository_then(
                                workspace,
                                Some(Box::new(move |name, workspace, window, cx| {
                                    attach_repository(workspace, slug, name, window, cx)
                                })),
                                window,
                                cx,
                            );
                        }
                    }),
                    window,
                    cx,
                )
            });
        });
    }

    pub(crate) fn remove_repository(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.read(cx).active() != ViewKind::Repositories {
            return;
        }
        let (Some(name), Some(workspace)) = (self.selected_repository(), self.workspace.upgrade())
        else {
            return;
        };
        let slug = self.model.read(cx).slug().to_string();
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |workspace, cx| {
                detach_repository(workspace, slug, name, window, cx)
            });
        });
    }

    /// Starts the removal of the project shown, as `project: remove` does for it.
    pub(crate) fn remove_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let slug = self.model.read(cx).slug().to_string();
        let id = WorkStore::global(cx)
            .and_then(|store| store.read(cx).snapshot())
            .and_then(|tree| {
                tree.projects
                    .iter()
                    .find(|project| project.slug == slug)
                    .and_then(|project| project.file.as_ref()?.id.clone())
            });
        let Some(id) = id else {
            return;
        };
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |workspace, cx| {
                bongos_work::remove_project(id, workspace, window, cx)
            });
        });
    }

    /// The model every view of this project shares.
    pub fn model(&self) -> &Entity<ProjectViewModel> {
        &self.model
    }

    /// How many rows the last draw laid out.
    pub fn rendered_rows(&self) -> usize {
        self.rendered_rows.get()
    }

    /// The selected task: the one chosen while it is still listed, else the first.
    pub fn selected_task(&self, cx: &App) -> Option<String> {
        let model = self.model.read(cx);
        self.selected
            .clone()
            .filter(|id| model.tasks().contains(id))
            .or_else(|| model.tasks().first().cloned())
    }

    /// What the view shows as text: the name, the three view names and the active view's rows.
    pub fn visible_text(&self, cx: &App) -> String {
        let model = self.model.read(cx);
        let mut lines = vec![model.name().to_string()];
        lines.push(
            ViewKind::ALL
                .iter()
                .map(|kind| {
                    if *kind == model.active() {
                        format!("[{}]", kind.label())
                    } else {
                        kind.label().to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join(" "),
        );
        lines.extend(content_text(model, self.repo_rows.as_deref()));
        lines.join("\n")
    }

    pub(crate) fn show(&mut self, kind: ViewKind, cx: &mut Context<Self>) {
        self.model
            .update(cx, |model, cx| model.set_active(kind, cx));
    }

    fn step_view(&mut self, forward: bool, cx: &mut Context<Self>) {
        let active = self.model.read(cx).active();
        self.show(
            if forward {
                active.next()
            } else {
                active.previous()
            },
            cx,
        );
    }

    pub(crate) fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.model.read(cx).active() == ViewKind::Repositories {
            let last = self
                .repo_rows
                .as_ref()
                .map_or(0, |rows| rows.len().saturating_sub(1));
            self.repo_selected = if forward {
                (self.repo_selected + 1).min(last)
            } else {
                self.repo_selected.saturating_sub(1)
            };
            cx.notify();
            return;
        }
        if self.model.read(cx).active() == ViewKind::Notes {
            let last = self.note_targets(cx).len().saturating_sub(1);
            let current = self.note_selected.min(last);
            self.note_selected = if forward {
                (current + 1).min(last)
            } else {
                current.saturating_sub(1)
            };
            cx.notify();
            return;
        }
        let Some(current) = self.selected_task(cx) else {
            return;
        };
        let model = self.model.read(cx);
        let tasks = model.tasks();
        let Some(index) = tasks.iter().position(|id| *id == current) else {
            return;
        };
        let next = if forward {
            (index + 1).min(tasks.len() - 1)
        } else {
            index.saturating_sub(1)
        };
        let target = tasks[next].clone();
        let line = model
            .level()
            .lines
            .iter()
            .position(|line| line.key == Some(Key::Task(target.clone())));
        bongos_work_model::SelectedTask::set(Some(target.clone()), cx);
        self.selected = Some(target);
        if let Some(line) = line {
            self.scroll.scroll_to_item(line, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn activate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.read(cx).active() == ViewKind::Repositories {
            self.open_selected_repository(window, cx);
            return;
        }
        if self.model.read(cx).active() == ViewKind::Notes {
            self.open_selected_note(window, cx);
            return;
        }
        let Some(id) = self.selected_task(cx) else {
            return;
        };
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        window.defer(cx, move |window, cx| {
            activate_task(&id, &workspace, window, cx)
        });
    }

    /// Opens the repository at point in an editor workspace, or says why it cannot.
    fn open_selected_repository(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let Some(rows) = self.repo_rows.as_ref() else {
            return;
        };
        let Some(row) = rows
            .get(self.repo_selected.min(rows.len().saturating_sub(1)))
            .cloned()
        else {
            return;
        };
        let (slug, name) = {
            let model = self.model.read(cx);
            (model.slug().to_string(), model.name().to_string())
        };
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |_, cx| {
                if row.kind == RowKind::NoRepository {
                    crate::code::echo(format!("{name} has no repository"), window, cx);
                } else {
                    crate::code::open_row(slug, &row, window, cx);
                }
            })
        });
    }

    /// The selectable lines of the notes view, in order.
    fn note_targets(&self, cx: &App) -> Vec<Target> {
        let model = self.model.read(cx);
        notes_lines(model.note_groups(), model.now())
            .into_iter()
            .filter_map(|line| line.target)
            .collect()
    }

    fn selected_note(&self, cx: &App) -> Option<Target> {
        let targets = self.note_targets(cx);
        let last = targets.len().checked_sub(1)?;
        targets.get(self.note_selected.min(last)).copied()
    }

    /// Opens the note at point.
    fn open_selected_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let path = self.selected_note(cx).and_then(|target| {
            let group = self.model.read(cx).note_groups()?.get(target.group)?;
            let row = group.rows.get(target.row?)?;
            Some(group.dir.join(&row.path))
        });
        let Some(path) = path else {
            return;
        };
        window.defer(cx, move |window, cx| {
            bongos_notes::open::open_note(path, &workspace, window, cx)
        });
    }

    /// Starts a new note in the scope of the line at point.
    fn new_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.read(cx).active() != ViewKind::Notes {
            return;
        }
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let owner = self.selected_note(cx).and_then(|target| {
            let model = self.model.read(cx);
            let group = model.note_groups()?.get(target.group)?;
            group
                .task_id
                .clone()
                .or_else(|| model.top_task().map(str::to_string))
        });
        let Some(owner) = owner else {
            return;
        };
        window.defer(cx, move |window, cx| {
            bongos_notes::commands::new_note_for(&owner, &workspace, window, cx)
        });
    }

    #[cfg(debug_assertions)]
    fn dump(&mut self, cx: &mut Context<Self>) {
        let text = self.visible_text(cx);
        let path = paths::logs_dir().join("project-view.txt");
        if let Err(error) = std::fs::write(&path, text) {
            log::error!("could not write {}: {error}", path.display());
        }
    }

    fn heading(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let model = self.model.read(cx);
        let active = model.active();
        let buttons = ViewKind::ALL.iter().enumerate().map(|(index, kind)| {
            let kind = *kind;
            Button::new(("project-view-heading", index), kind.label())
                .style(ButtonStyle::Subtle)
                .toggle_state(kind == active)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.show(kind, cx)))
        });
        h_flex()
            .w_full()
            .px_2()
            .py_1()
            .gap_3()
            .child(Label::new(model.name().clone()).size(LabelSize::Large))
            .children(buttons)
    }

    fn graph(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let model = self.model.read(cx);
        if model.is_empty() {
            return empty_lines(model.name());
        }
        let count = model.level().lines.len();
        uniform_list(
            "project-graph",
            count,
            cx.processor(move |this: &mut Self, range: Range<usize>, _, cx| {
                this.rendered_rows.set(range.len());
                let selected = this.selected_task(cx);
                let model = this.model.clone();
                let view = cx.entity().downgrade();
                let mut rows = Vec::new();
                for index in range {
                    let Some(line) = model.read(cx).level().lines.get(index).cloned() else {
                        continue;
                    };
                    let key = match &line.key {
                        Some(Key::Task(id)) => Some(id.clone()),
                        _ => None,
                    };
                    let is_selected = key.is_some() && key == selected;
                    let on_click = key.map(|id| {
                        let view = view.clone();
                        Box::new(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                            view.update(cx, |this, cx| {
                                bongos_work_model::SelectedTask::set(Some(id.clone()), cx);
                                this.selected = Some(id.clone());
                                cx.notify();
                            })
                            .ok();
                        })
                            as Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>
                    });
                    rows.push(render_line(index, &line, is_selected, true, on_click, cx));
                }
                rows
            }),
        )
        .track_scroll(&self.scroll)
        .size_full()
        .into_any_element()
    }
}

fn empty_lines(name: &str) -> gpui::AnyElement {
    let [first, second] = no_tasks_lines(name, bongos_project_view_model::DEFAULT_ADD_TASK_KEY);
    v_flex()
        .px_2()
        .child(Label::new(first))
        .child(Label::new(second).color(Color::Muted))
        .into_any_element()
}

fn content_text(model: &ProjectViewModel, repo_rows: Option<&[RepositoryRow]>) -> Vec<String> {
    if !model.exists() {
        return vec![NO_PROJECT.to_string()];
    }
    match model.active() {
        ViewKind::Graph if model.is_empty() => no_tasks_lines(
            model.name(),
            bongos_project_view_model::DEFAULT_ADD_TASK_KEY,
        )
        .map(|line| line.to_string())
        .to_vec(),
        ViewKind::Graph => model
            .level()
            .lines
            .iter()
            .map(|line| line.text.clone())
            .collect(),
        ViewKind::Notes => notes_lines(model.note_groups(), model.now())
            .iter()
            .map(NoteLine::text)
            .collect(),
        ViewKind::Repositories => match repo_rows {
            None => vec![CHECKING.to_string()],
            Some(rows) => rows.iter().map(row_text).collect(),
        },
    }
}

const CHECKING: &str = "checking...";
const ADD_NEW: &str = "Add a new repository...";
const FIX_IN_SETTINGS: &str = "fix it in Settings > Work > Repositories";

/// `path` with a leading `~` taken as the home directory.
pub(crate) fn expand_home(path: &str) -> PathBuf {
    expand_home_in(path, util::paths::home_dir())
}

/// [`expand_home`] under `home`: the text is trimmed and the slashes after `~` are collapsed,
/// then `bongos_core::paths::expand_home` does the rest.
pub(crate) fn expand_home_in(path: &str, home: &Path) -> PathBuf {
    let path = path.trim();
    let collapsed = match path.strip_prefix("~/") {
        Some(rest) => format!("~/{}", rest.trim_start_matches('/')),
        None => path.to_string(),
    };
    bongos_core::paths::expand_home(&collapsed, home)
}

/// The text of a problem row, `None` for a good one.
pub(crate) fn problem_text(name: &str, path: Option<&Path>, problem: Problem) -> Option<String> {
    let shown = path
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    match problem {
        Problem::Ok => None,
        Problem::NoPath => Some(format!("no path is known for {name}; {FIX_IN_SETTINGS}")),
        Problem::Missing => Some(format!("path {shown} is missing; {FIX_IN_SETTINGS}")),
        Problem::NotGit => Some(format!("{shown} is not a git repository")),
    }
}

/// The columns of a row: name, path, branch, worktree count, then the problem when there is one.
fn row_columns(row: &RepositoryRow) -> Vec<String> {
    if let Some(text) = row.no_repository_text() {
        return vec![text.to_string()];
    }
    let name = row.name.clone().unwrap_or_default();
    let mut columns = vec![name.clone()];
    if let Some(path) = &row.path {
        columns.push(path.display().to_string());
    }
    match &row.head {
        Head::Branch(branch) => columns.push(branch.clone()),
        Head::Detached(sha) => columns.push(format!("detached {sha}")),
        Head::Unknown => {}
    }
    columns.push(match row.worktrees {
        1 => "1 worktree".to_string(),
        count => format!("{count} worktrees"),
    });
    columns.extend(problem_text(&name, row.path.as_deref(), row.problem));
    columns
}

fn row_text(row: &RepositoryRow) -> String {
    row_columns(row).join("  ")
}

/// The repositories view: one row each, the one at point highlighted.
fn repositories_content(
    rows: Option<&[RepositoryRow]>,
    selected: usize,
    cx: &App,
) -> gpui::AnyElement {
    let Some(rows) = rows else {
        return Label::new(CHECKING).color(Color::Muted).into_any_element();
    };
    let selected = selected.min(rows.len().saturating_sub(1));
    v_flex()
        .children(rows.iter().enumerate().map(|(index, row)| {
            if row.kind == RowKind::NoRepository {
                return h_flex()
                    .px_2()
                    .child(Label::new(row_text(row)).color(Color::Muted))
                    .into_any_element();
            }
            let columns = row_columns(row);
            let problem = problem_text(
                row.name.as_deref().unwrap_or_default(),
                row.path.as_deref(),
                row.problem,
            );
            let (shown, problem) = match problem {
                Some(_) => (&columns[..columns.len() - 1], columns.last()),
                None => (&columns[..], None),
            };
            h_flex()
                .px_2()
                .gap_3()
                .when(index == selected, |this| {
                    this.bg(cx.theme().colors().element_selected)
                })
                .children(shown.iter().enumerate().map(|(column, text)| {
                    let label = Label::new(text.clone());
                    if column == 0 {
                        label
                    } else {
                        label.color(Color::Muted)
                    }
                }))
                .children(problem.map(|text| Label::new(text.clone()).color(Color::Warning)))
                .into_any_element()
        }))
        .into_any_element()
}

const NO_PROJECT: &str = "This project no longer exists";
const NO_NOTES: &str = "no notes yet";
const NOTES_OFF: &str = "notes are off";
const REFUSED: &str = "new notes wait until this task's changes land";

/// A selectable line of the notes view: a group header (`row` is `None`) or one of its notes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Target {
    group: usize,
    row: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LineStyle {
    Header,
    Row,
    Muted,
}

struct NoteLine {
    style: LineStyle,
    title: String,
    end: String,
    target: Option<Target>,
}

impl NoteLine {
    fn new(style: LineStyle, title: String, end: String, target: Option<Target>) -> Self {
        Self {
            style,
            title,
            end,
            target,
        }
    }

    fn muted(text: &str) -> Self {
        Self::new(LineStyle::Muted, text.to_string(), String::new(), None)
    }

    fn text(&self) -> String {
        if self.end.is_empty() {
            self.title.clone()
        } else {
            format!("{}  {}", self.title, self.end)
        }
    }
}

/// How long ago `then` was as of `now`: `now`, `3m`, `2h` or `4d`.
fn age_text(now: Option<SystemTime>, then: SystemTime) -> String {
    let seconds = now
        .and_then(|now| now.duration_since(then).ok())
        .map_or(0, |age| age.as_secs());
    if seconds < 60 {
        "now".to_string()
    } else if seconds < 3600 {
        format!("{}m", seconds / 60)
    } else if seconds < 86_400 {
        format!("{}h", seconds / 3600)
    } else {
        format!("{}d", seconds / 86_400)
    }
}

/// The lines of the notes view: a header per group (the project's always, a task's when it has
/// notes or refuses new ones), its notes, and a refusal row where one applies.
fn notes_lines(groups: Option<&[NoteGroup]>, now: Option<SystemTime>) -> Vec<NoteLine> {
    let Some(groups) = groups else {
        return vec![NoteLine::muted(NOTES_OFF)];
    };
    let mut lines = Vec::new();
    for (index, group) in groups.iter().enumerate() {
        if index > 0 && group.rows.is_empty() && !group.refused {
            continue;
        }
        lines.push(NoteLine::new(
            LineStyle::Header,
            group.title.to_string(),
            format!("({})", group.rows.len()),
            Some(Target {
                group: index,
                row: None,
            }),
        ));
        for (row_index, row) in group.rows.iter().enumerate() {
            lines.push(NoteLine::new(
                LineStyle::Row,
                row.title.clone(),
                format!("{}  {}", row.kind.word(), age_text(now, row.modified)),
                Some(Target {
                    group: index,
                    row: Some(row_index),
                }),
            ));
        }
        if group.refused {
            lines.push(NoteLine::muted(REFUSED));
        }
    }
    if groups.iter().all(|group| group.rows.is_empty()) {
        lines.push(NoteLine::muted(NO_NOTES));
    }
    lines
}

/// The notes view: one header per group over its notes, the line at point highlighted.
fn notes_content(
    groups: Option<&[NoteGroup]>,
    now: Option<SystemTime>,
    selected: usize,
    cx: &App,
) -> gpui::AnyElement {
    let lines = notes_lines(groups, now);
    let count = lines.iter().filter(|line| line.target.is_some()).count();
    let selected = selected.min(count.saturating_sub(1));
    let mut seen = 0;
    v_flex()
        .children(lines.into_iter().map(|line| {
            let is_selected = line.target.is_some() && {
                seen += 1;
                seen - 1 == selected
            };
            let row = h_flex().px_2().w_full().when(is_selected, |this| {
                this.bg(cx.theme().colors().element_selected)
            });
            match line.style {
                LineStyle::Muted => row
                    .child(Label::new(line.title).color(Color::Muted))
                    .into_any_element(),
                LineStyle::Header => row
                    .gap_3()
                    .child(Label::new(line.title))
                    .child(Label::new(line.end).color(Color::Muted))
                    .into_any_element(),
                LineStyle::Row => row
                    .pl_4()
                    .child(
                        StatusRow::new(line.title)
                            .selected(is_selected)
                            .end(Label::new(line.end).color(Color::Muted)),
                    )
                    .into_any_element(),
            }
        }))
        .into_any_element()
}

impl EventEmitter<()> for ProjectView {}

impl Focusable for ProjectView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ProjectView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (exists, active) = {
            let model = self.model.read(cx);
            (model.exists(), model.active())
        };
        let content: gpui::AnyElement = if !exists {
            Label::new(NO_PROJECT).into_any_element()
        } else {
            match active {
                ViewKind::Graph => self.graph(cx),
                ViewKind::Notes => {
                    let model = self.model.read(cx);
                    notes_content(model.note_groups(), model.now(), self.note_selected, cx)
                }
                ViewKind::Repositories => {
                    repositories_content(self.repo_rows.as_deref(), self.repo_selected, cx)
                }
            }
        };
        let root = v_flex()
            .key_context({
                let mut context = gpui::KeyContext::new_with_defaults();
                context.add("ProjectView");
                bongos_buffers_core::modes::apply(
                    &mut context,
                    &ModeName::new(PROJECT_VIEW_MODE),
                    &[],
                );
                context
            })
            .track_focus(&self.focus_handle)
            .size_full()
            .on_action(cx.listener(|this, _: &ShowGraph, _, cx| this.show(ViewKind::Graph, cx)))
            .on_action(cx.listener(|this, _: &ShowNotes, _, cx| this.show(ViewKind::Notes, cx)))
            .on_action(cx.listener(|this, _: &ShowRepositories, _, cx| {
                this.show(ViewKind::Repositories, cx)
            }))
            .on_action(cx.listener(|this, _: &NextView, _, cx| this.step_view(true, cx)))
            .on_action(cx.listener(|this, _: &PreviousView, _, cx| this.step_view(false, cx)))
            .on_action(cx.listener(|this, _: &Activate, window, cx| this.activate(window, cx)))
            .on_action(cx.listener(|this, _: &Next, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &Previous, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|this, _: &NewNote, window, cx| this.new_note(window, cx)))
            .on_action(
                cx.listener(|this, _: &AddRepository, window, cx| this.add_repository(window, cx)),
            )
            .on_action(cx.listener(|this, _: &RemoveRepository, window, cx| {
                this.remove_repository(window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &RemoveProject, window, cx| this.remove_project(window, cx)),
            )
            .child(self.heading(cx))
            .child(gpui::div().flex_1().min_h_0().child(content));
        #[cfg(debug_assertions)]
        let root = root.on_action(cx.listener(|this, _: &Dump, _, cx| this.dump(cx)));
        root
    }
}

impl Item for ProjectView {
    type Event = ();

    fn tab_content_text(&self, _: usize, cx: &App) -> SharedString {
        buffer_name(self.model.read(cx).name())
    }

    fn buffer_kind(&self, _: &App) -> ItemBufferKind {
        ItemBufferKind::None
    }

    fn major_mode(&self, _: &App) -> Option<ModeName> {
        Some(ModeName::new(PROJECT_VIEW_MODE))
    }

    fn is_dirty(&self, _: &App) -> bool {
        false
    }
}

/// The project view `item` is, if it is one.
pub fn project_view_of(item: &dyn ItemHandle, cx: &App) -> Option<Entity<ProjectView>> {
    item.act_as::<ProjectView>(cx)
}

pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &project::View, window, cx| {
        let Some(slug) = crate::code::current_project(workspace, window, cx) else {
            crate::list::open_picker(workspace, window, cx);
            return;
        };
        let workspace = cx.entity();
        window.defer(cx, move |window, cx| {
            crate::code::show_project_view(&slug, &workspace, window, cx)
        });
    });
}

/// Makes the selected task of the focused project view the task at point.
pub(crate) fn register_task_at_point(cx: &mut App) {
    set_task_at_point_provider(
        cx,
        Rc::new(|workspace, window, cx| {
            let view = workspace.active_item_as::<ProjectView>(cx)?;
            let view = view.read(cx);
            view.focus_handle
                .contains_focused(window, cx)
                .then(|| view.selected_task(cx))
                .flatten()
        }),
    );
}

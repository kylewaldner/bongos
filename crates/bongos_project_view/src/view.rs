//! The project view buffer: kind, singleton per project, the item and its commands.

use std::cell::Cell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use anyhow::Result;
use bongos_buffers_core::live::{self, BufferKind, LiveBuffers};
use bongos_buffers_model::{BufferId, KillCheck, ModeName, RestoreRecord, ShowRule};
use bongos_project_view_model::{ViewKind, no_repositories_text, no_tasks_lines};
use bongos_work::graph::{Key, activate_task, render_line};
use bongos_work::{project, set_task_at_point_provider, task_at_point};
use gpui::{
    App, AppContext as _, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable,
    Global, InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollStrategy,
    SharedString, Styled as _, Task, UniformListScrollHandle, WeakEntity, Window, uniform_list,
};
use ui::{
    Button, ButtonCommon as _, ButtonStyle, Clickable as _, Label, LabelCommon as _, LabelSize,
};
use ui::{h_flex, prelude::*, v_flex};
use workspace::Workspace;
use workspace::item::{Item, ItemBufferKind, ItemHandle};

#[cfg(debug_assertions)]
use crate::Dump;
use crate::model::ProjectViewModel;
use crate::{
    Activate, AddRepository, NewNote, Next, NextView, Previous, PreviousView, RemoveRepository,
    ShowGraph, ShowNotes, ShowRepositories,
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
}

impl ProjectView {
    fn new(
        model: Entity<ProjectViewModel>,
        workspace: WeakEntity<Workspace>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&model, |_, _, cx| cx.notify()).detach();
        Self {
            model,
            workspace,
            focus_handle: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            selected: None,
            rendered_rows: Rc::new(Cell::new(0)),
        }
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
        lines.extend(content_text(model));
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

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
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
        self.selected = Some(target);
        if let Some(line) = line {
            self.scroll.scroll_to_item(line, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn activate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

fn content_text(model: &ProjectViewModel) -> Vec<String> {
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
        ViewKind::Notes => vec![NO_NOTES.to_string()],
        ViewKind::Repositories if model.repositories().is_empty() => {
            vec![no_repositories_text().to_string()]
        }
        ViewKind::Repositories => model.repositories().to_vec(),
    }
}

const NO_PROJECT: &str = "This project no longer exists";
const NO_NOTES: &str = "no notes yet";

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
                ViewKind::Notes => Label::new(NO_NOTES).color(Color::Muted).into_any_element(),
                ViewKind::Repositories => {
                    let model = self.model.read(cx);
                    if model.repositories().is_empty() {
                        Label::new(no_repositories_text())
                            .color(Color::Muted)
                            .into_any_element()
                    } else {
                        v_flex()
                            .children(
                                model
                                    .repositories()
                                    .iter()
                                    .map(|name| Label::new(name.clone())),
                            )
                            .into_any_element()
                    }
                }
            }
        };
        let root = v_flex()
            .key_context("ProjectView")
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
            // These do nothing yet: handlers arrive with the notes and repositories views.
            .on_action(cx.listener(|_, _: &NewNote, _, _| {}))
            .on_action(cx.listener(|_, _: &AddRepository, _, _| {}))
            .on_action(cx.listener(|_, _: &RemoveRepository, _, _| {}))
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

/// The slug of the project `project::View` acts on: the project of the active project view, else
/// the project that holds the task at point.
fn project_at_point(workspace: &Workspace, window: &Window, cx: &App) -> Option<String> {
    if let Some(view) = workspace.active_item_as::<ProjectView>(cx) {
        return Some(view.read(cx).model.read(cx).slug().to_string());
    }
    let id = task_at_point(workspace, window, cx)?;
    let tree = bongos_work::WorkStore::global(cx)?.read(cx).snapshot()?;
    tree.projects
        .iter()
        .find(|project| {
            project
                .task
                .walk()
                .iter()
                .any(|task| task.id() == Some(id.as_str()))
        })
        .map(|project| project.slug.clone())
}

pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &project::View, window, cx| {
        let Some(slug) = project_at_point(workspace, window, cx) else {
            return;
        };
        let workspace = cx.entity();
        window.defer(cx, move |window, cx| {
            open_project_view(&slug, &workspace, window, cx)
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

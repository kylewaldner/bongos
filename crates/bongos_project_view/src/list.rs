//! The Projects list: the process singleton buffer `*Projects*`, one row per project, and the
//! commands that show it and open a project from a picker.

use std::collections::HashSet;
use std::rc::Rc;

use anyhow::Result;
use bongos_buffers_core::live::{self, BufferKind, LiveBuffers};
use bongos_buffers_model::{BufferId, KillCheck, ModeName, RestoreRecord, ShowRule};
use bongos_minibuffer::{Candidate, Outcome, Session, SessionHandle, Source};
use bongos_project_view_model::{ProjectRow, SystemClock, project_rows};
use bongos_work::{ProjectRef, WorkStore, new_project_then, project, ready, show_toast};
use bongos_work_model::commands::{
    self as work_commands, Context as WorkContext, Outcome as Command,
};
use bongos_work_model::store::WorkTree;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, Global,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Task, WeakEntity, Window,
};
use ui::{Badge, BadgeKind, Label, StatusRow};
use ui::{h_flex, prelude::*, v_flex};
use workspace::Workspace;
use workspace::item::{Item, ItemBufferKind, ItemHandle};

#[cfg(debug_assertions)]
use crate::Dump;
use crate::open_project_view;
use crate::projects_list::{
    Activate, Archive, Filter, New, Next, OpenFromPicker, Previous, ToggleArchived, Unarchive,
};

/// The major mode of the Projects list.
pub const PROJECTS_LIST_MODE: &str = "projects-list-mode";
/// The name of the Projects list buffer.
pub const PROJECTS_LIST_NAME: &str = "*Projects*";
/// The host of the picker that asks for the name filter.
const FILTER_HOST: &str = "projects_list_filter";
/// The host of the `project: open` picker.
const OPEN_HOST: &str = "project_open";

const NO_PROJECTS: &str = "no projects";
/// What `project: open` says when there is no project to pick.
pub(crate) const NO_OPEN_PROJECTS: &str = "No projects";

/// What every view of the list shares: whether archived projects show, and the name filter.
#[derive(Default)]
pub struct ProjectsListModel {
    show_archived: bool,
    filter: String,
}

impl ProjectsListModel {
    pub fn show_archived(&self) -> bool {
        self.show_archived
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    fn set_filter(&mut self, filter: String, cx: &mut Context<Self>) {
        self.filter = filter;
        cx.notify();
    }

    fn toggle_archived(&mut self, cx: &mut Context<Self>) {
        self.show_archived = !self.show_archived;
        cx.notify();
    }
}

/// The one list buffer of the process.
#[derive(Default)]
struct ProjectsListBuffer(Option<(BufferId, Entity<ProjectsListModel>)>);

impl Global for ProjectsListBuffer {}

/// The `project: open` picker that is open, for `projects_list::OpenFromPicker`.
#[derive(Default)]
struct OpenPicker(Option<SessionHandle>);

impl Global for OpenPicker {}

struct ProjectsListKind {
    model: Entity<ProjectsListModel>,
}

impl BufferKind for ProjectsListKind {
    fn kind_name(&self) -> &'static str {
        "projects-list"
    }

    fn name(&self, _: &App) -> SharedString {
        SharedString::new_static(PROJECTS_LIST_NAME)
    }

    fn major_mode(&self, _: &App) -> ModeName {
        ModeName::new(PROJECTS_LIST_MODE)
    }

    fn show_rule(&self) -> ShowRule {
        ShowRule::Twice
    }

    fn new_view(
        &self,
        workspace: &Entity<Workspace>,
        _: &mut Window,
        cx: &mut App,
    ) -> Option<Box<dyn ItemHandle>> {
        let model = self.model.clone();
        let workspace = workspace.downgrade();
        let view = cx.new(|cx| ProjectsList::new(model, workspace, cx));
        Some(Box::new(view))
    }

    fn kill_check(&self, _: &App) -> KillCheck {
        KillCheck::Clean
    }

    fn kill(&self, _: &mut Window, cx: &mut App) -> Task<Result<()>> {
        cx.default_global::<ProjectsListBuffer>().0 = None;
        Task::ready(Ok(()))
    }

    fn has_live_process(&self, _: &App) -> bool {
        false
    }

    fn restore_record(&self, _: &App) -> Option<RestoreRecord> {
        None
    }
}

/// The id and model of the list buffer, registered on first use or after a kill.
fn list_buffer(cx: &mut App) -> Option<(BufferId, Entity<ProjectsListModel>)> {
    let registry = LiveBuffers::global(cx)?;
    if let Some((id, model)) = cx.default_global::<ProjectsListBuffer>().0.clone() {
        if registry.read(cx).kind(id).is_some() {
            return Some((id, model));
        }
    }
    let model = cx.new(|_| ProjectsListModel::default());
    let kind: Rc<dyn BufferKind> = Rc::new(ProjectsListKind {
        model: model.clone(),
    });
    let id = live::register(kind, None, cx)?;
    cx.global_mut::<ProjectsListBuffer>().0 = Some((id, model.clone()));
    Some((id, model))
}

/// Shows `*Projects*` in the active pane of `workspace`, with `filter` as its name filter when
/// given.
pub fn open_projects_list(
    filter: Option<String>,
    workspace: &Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some((id, model)) = list_buffer(cx) else {
        return;
    };
    if let Some(filter) = filter {
        model.update(cx, |model, cx| model.set_filter(filter, cx));
    }
    let pane = workspace.read(cx).active_pane().clone();
    live::show(id, workspace, &pane, window, cx);
}

/// The rows the list shows now.
fn current_rows(model: &ProjectsListModel, cx: &App) -> Vec<ProjectRow> {
    let Some(store) = WorkStore::global(cx) else {
        return Vec::new();
    };
    let store = store.read(cx);
    let Some(tree) = store.snapshot() else {
        return Vec::new();
    };
    let needs_you: HashSet<_> = store.needs_you().keys().cloned().collect();
    project_rows(
        &tree,
        &needs_you,
        &SystemClock,
        model.show_archived,
        &model.filter,
    )
}

/// The text of a row: name, badge, repositories, `done/total` and freshness.
fn row_text(row: &ProjectRow) -> String {
    let mut parts = vec![row.name.to_string()];
    if let Some(badge) = badge_of(row) {
        parts.push(format!(
            "[{}]",
            if badge == BadgeKind::NeedsYou {
                "needs you"
            } else {
                "blocked"
            }
        ));
    }
    if row.archived {
        parts.push("archived".to_string());
    }
    if !row.repositories.is_empty() {
        parts.push(row.repositories.join(", "));
    }
    parts.push(format!("{}/{}", row.rollup.done, row.rollup.total));
    if !row.freshness.is_empty() {
        parts.push(row.freshness.clone());
    }
    parts.join("  ")
}

fn badge_of(row: &ProjectRow) -> Option<BadgeKind> {
    if row.rollup.needs_you > 0 {
        Some(BadgeKind::NeedsYou)
    } else if row.rollup.blocked > 0 {
        Some(BadgeKind::Blocked)
    } else {
        None
    }
}

/// The command that archives (or unarchives) the project `slug`.
pub(crate) fn archive_command(
    slug: String,
    archive: bool,
) -> impl Fn(&WorkTree, &WorkContext) -> Command + Send + 'static {
    move |tree, ctx| {
        if archive {
            work_commands::project_archive(tree, ctx, &slug)
        } else {
            work_commands::project_unarchive(tree, ctx, &slug)
        }
    }
}

/// One window's view of the list. The selection is the view's own.
pub struct ProjectsList {
    model: Entity<ProjectsListModel>,
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    selected: usize,
}

impl ProjectsList {
    fn new(
        model: Entity<ProjectsListModel>,
        workspace: WeakEntity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&model, |_, _, cx| cx.notify()).detach();
        if let Some(store) = WorkStore::global(cx) {
            cx.observe(&store, |_, _, cx| cx.notify()).detach();
        }
        Self {
            model,
            workspace,
            focus_handle: cx.focus_handle(),
            selected: 0,
        }
    }

    /// The model every view of the list shares.
    pub fn model(&self) -> &Entity<ProjectsListModel> {
        &self.model
    }

    /// The rows now shown.
    pub fn rows(&self, cx: &App) -> Vec<ProjectRow> {
        current_rows(self.model.read(cx), cx)
    }

    /// The slug of the row at point.
    pub fn selected_slug(&self, cx: &App) -> Option<String> {
        let rows = self.rows(cx);
        rows.get(self.selected.min(rows.len().saturating_sub(1)))
            .map(|row| row.slug.clone())
    }

    /// What the view shows as text, one line per row.
    pub fn visible_text(&self, cx: &App) -> String {
        let rows = self.rows(cx);
        if rows.is_empty() {
            return NO_PROJECTS.to_string();
        }
        rows.iter().map(row_text).collect::<Vec<_>>().join("\n")
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let last = self.rows(cx).len().saturating_sub(1);
        let current = self.selected.min(last);
        self.selected = if forward {
            (current + 1).min(last)
        } else {
            current.saturating_sub(1)
        };
        cx.notify();
    }

    fn activate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(slug), Some(workspace)) = (self.selected_slug(cx), self.workspace.upgrade())
        else {
            return;
        };
        window.defer(cx, move |window, cx| {
            open_project_view(&slug, &workspace, window, cx)
        });
    }

    fn new_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |workspace, cx| {
                new_project_then(Box::new(open_created), workspace, window, cx)
            });
        });
    }

    fn archive(&mut self, archive: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(slug), Some(workspace)) = (self.selected_slug(cx), self.workspace.upgrade())
        else {
            return;
        };
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |_, cx| {
                let Some(store) = WorkStore::global(cx) else {
                    return;
                };
                let ctx = WorkContext::at_keyboard(
                    bongos_work_model::PersonAtKeyboard::from_action(window, cx),
                );
                let write = store.update(cx, |store, cx| {
                    store.write(ctx, archive_command(slug, archive), cx)
                });
                cx.spawn(async move |workspace, cx| {
                    if let Err(error) = write.await {
                        workspace
                            .update(cx, |workspace, cx| {
                                show_toast(workspace, error.to_string(), cx)
                            })
                            .ok();
                    }
                })
                .detach();
            });
        });
    }

    fn ask_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let model = self.model.clone();
        let initial = model.read(cx).filter.clone();
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |workspace, cx| {
                let session = Session::string(FILTER_HOST, "Filter projects: ")
                    .initial_input(initial)
                    .on_confirm(move |outcome, _, cx| {
                        if let Outcome::Input(text) = outcome {
                            model.update(cx, |model, cx| model.set_filter(text, cx));
                        }
                    });
                bongos_minibuffer::open(workspace, session, window, cx);
            });
        });
    }

    #[cfg(debug_assertions)]
    fn dump(&mut self, cx: &mut Context<Self>) {
        let text = self.visible_text(cx);
        let path = paths::logs_dir().join("projects-list.txt");
        if let Err(error) = std::fs::write(&path, text) {
            log::error!("could not write {}: {error}", path.display());
        }
    }
}

/// Shows the project that `project: new` made, once the tree has it.
pub(crate) fn open_created(
    project: ProjectRef,
    _: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let workspace = cx.entity();
    window.defer(cx, move |window, cx| {
        open_project_view(&project.slug, &workspace, window, cx)
    });
}

impl EventEmitter<()> for ProjectsList {}

impl Focusable for ProjectsList {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ProjectsList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rows(cx);
        let selected = self.selected.min(rows.len().saturating_sub(1));
        let body = if rows.is_empty() {
            Label::new(NO_PROJECTS)
                .color(Color::Muted)
                .into_any_element()
        } else {
            v_flex()
                .children(rows.iter().enumerate().map(|(index, row)| {
                    let end = format!(
                        "{}{}  {}/{}  {}",
                        if row.archived { "archived  " } else { "" },
                        row.repositories.join(", "),
                        row.rollup.done,
                        row.rollup.total,
                        row.freshness
                    );
                    h_flex()
                        .px_2()
                        .when(index == selected, |this| {
                            this.bg(cx.theme().colors().element_selected)
                        })
                        .child(
                            StatusRow::new(row.name.clone())
                                .badges(badge_of(row).map(Badge::new))
                                .selected(index == selected)
                                .faded(row.archived)
                                .end(Label::new(end).color(Color::Muted)),
                        )
                }))
                .into_any_element()
        };
        let root = v_flex()
            .key_context({
                let mut context = gpui::KeyContext::new_with_defaults();
                context.add("ProjectsList");
                bongos_buffers_core::modes::apply(
                    &mut context,
                    &bongos_buffers_model::ModeName::new(PROJECTS_LIST_MODE),
                    &[],
                );
                context
            })
            .track_focus(&self.focus_handle)
            .size_full()
            .on_action(cx.listener(|this, _: &Activate, window, cx| this.activate(window, cx)))
            .on_action(cx.listener(|this, _: &Next, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &Previous, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|this, _: &New, window, cx| this.new_project(window, cx)))
            .on_action(cx.listener(|this, _: &Archive, window, cx| this.archive(true, window, cx)))
            .on_action(
                cx.listener(|this, _: &Unarchive, window, cx| this.archive(false, window, cx)),
            )
            .on_action(cx.listener(|this, _: &ToggleArchived, _, cx| {
                this.model.update(cx, |model, cx| model.toggle_archived(cx))
            }))
            .on_action(cx.listener(|this, _: &Filter, window, cx| this.ask_filter(window, cx)))
            .child(body);
        #[cfg(debug_assertions)]
        let root = root.on_action(cx.listener(|this, _: &Dump, _, cx| this.dump(cx)));
        root
    }
}

impl Item for ProjectsList {
    type Event = ();

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        SharedString::new_static(PROJECTS_LIST_NAME)
    }

    fn buffer_kind(&self, _: &App) -> ItemBufferKind {
        ItemBufferKind::None
    }

    fn major_mode(&self, _: &App) -> Option<ModeName> {
        Some(ModeName::new(PROJECTS_LIST_MODE))
    }

    fn is_dirty(&self, _: &App) -> bool {
        false
    }
}

/// The projects list `item` is, if it is one.
pub fn projects_list_of(item: &dyn ItemHandle, cx: &App) -> Option<Entity<ProjectsList>> {
    item.act_as::<ProjectsList>(cx)
}

/// What a pick in the `project: open` picker does with the slug picked, in the workspace that
/// opened the picker.
pub(crate) type OnPick = Rc<dyn Fn(&str, &Entity<Workspace>, &mut Window, &mut App)>;

/// `project: open` and `project: focus`: a picker over the open projects by name.
pub(crate) fn open_picker(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    open_picker_then(
        "Open project: ",
        Rc::new(|slug, target, window, cx| open_project_view(slug, target, window, cx)),
        workspace,
        window,
        cx,
    )
}

/// The `project: open` picker with `prompt`, running `on_pick` on the project picked.
pub(crate) fn open_picker_then(
    prompt: &'static str,
    on_pick: OnPick,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let loaded = WorkStore::global(cx).is_some_and(|store| store.read(cx).snapshot().is_some());
    if !loaded {
        ready(workspace, cx);
        return;
    }
    let candidates: Vec<Candidate> = {
        let model = ProjectsListModel::default();
        current_rows(&model, cx)
            .into_iter()
            .map(|row| Candidate::new(row.name, row.slug))
            .collect()
    };
    if candidates.is_empty() {
        window.defer(cx, |window, cx| {
            bongos_minibuffer::message(window, cx, NO_OPEN_PROJECTS)
        });
        return;
    }
    let target = cx.entity();
    let session = Session::completing_read(OPEN_HOST, prompt)
        .source(Source::Fixed(candidates))
        .key_context("ProjectOpen")
        .on_confirm(move |outcome, window, cx| {
            if let Outcome::Candidate(value) = outcome {
                if let Some(slug) = value.downcast_ref::<String>() {
                    on_pick(slug, &target, window, cx);
                }
            }
        });
    let handle = bongos_minibuffer::open(workspace, session, window, cx);
    cx.set_global(OpenPicker(Some(handle)));
}

/// The `project: open` picker that is open, if any.
#[cfg(test)]
pub(crate) fn open_picker_handle(cx: &App) -> Option<SessionHandle> {
    cx.try_global::<OpenPicker>()
        .and_then(|picker| picker.0.clone())
}

/// `projects_list: open from picker`: closes the `project: open` picker and shows the list with
/// the picker's text as its filter.
fn open_from_picker(window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(handle) = cx.default_global::<OpenPicker>().0.take() else {
        return;
    };
    let Some(text) = handle.input(cx) else {
        return;
    };
    handle.close(window, cx);
    let workspace = cx.entity();
    window.defer(cx, move |window, cx| {
        open_projects_list(Some(text), &workspace, window, cx)
    });
}

pub(crate) fn register(workspace: &mut Workspace) {
    workspace
        .register_action(|_, _: &project::List, window, cx| {
            let target = cx.entity();
            window.defer(cx, move |window, cx| {
                open_projects_list(None, &target, window, cx)
            });
        })
        .register_action(|workspace, _: &project::Open, window, cx| {
            open_picker(workspace, window, cx)
        })
        .register_action(|workspace, _: &project::Focus, window, cx| {
            open_picker(workspace, window, cx)
        })
        .register_action(|_, _: &OpenFromPicker, window, cx| open_from_picker(window, cx));
}

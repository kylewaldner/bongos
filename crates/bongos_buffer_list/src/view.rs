//! A view of the buffer list: a header line and a `uniform_list` of group and buffer lines.

use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use bongos_buffer_list_model::{
    GroupKey, Line, ListState, Listing, Mark, RowInput, TaskWorktree, Windows, build, columns,
    row_path, task_for,
};
use bongos_buffers_core::{
    activity,
    live::{self, BufferRow},
    modes::{self, Mode, ModeKind, ModeRegistry},
};
use bongos_buffers_model::{BufferId, ModeName};
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, KeyContext, ParentElement as _, Render, SharedString,
    Styled as _, Subscription, Task, UniformListScrollHandle, WeakEntity, Window, WindowId, div,
    px, relative, uniform_list,
};
use ui::{
    Badge, BadgeKind, Color, Disclosure, Label, LabelCommon as _, ListItem, StatusDot, StatusRow,
    Toggleable as _, h_flex, v_flex,
};
use util::ResultExt as _;
use workspace::{
    MultiWorkspace, Workspace,
    item::{Item, ItemHandle},
};

use crate::kind::{BUFFER_LIST_NAME, BufferListModel};
use crate::tasks::task_worktrees;

/// The major mode of the buffer list.
pub const BUFFER_LIST_MODE: &str = "buffer-list-mode";

const BUFFER_LIST_CONTEXT: &str = "BufferList";

/// How often the last-visited texts refresh while the view is shown.
const VISITED_REFRESH: Duration = Duration::from_secs(30);

/// Registers `buffer-list-mode`, once.
pub(crate) fn register_mode(cx: &mut App) {
    let registry = cx.default_global::<ModeRegistry>();
    let name = ModeName::new(BUFFER_LIST_MODE);
    if !registry.contains(&name) {
        registry
            .register(Mode::new(name, ModeKind::Major, "The list of every buffer"))
            .log_err();
    }
}

/// A view of the buffer list. It keeps the buffer the pane showed before it, for `bury`.
pub struct BufferListView {
    model: Entity<BufferListModel>,
    focus_handle: FocusHandle,
    listing: Listing,
    /// The open windows that hold a `MultiWorkspace`, ascending; a window's number is its index
    /// plus one.
    window_ids: Vec<WindowId>,
    /// The number of the window this view was last drawn in.
    here: Option<u32>,
    /// The root of the current project: the first visible worktree of the project of the
    /// workspace this view was made for. It reads the project, never the workspace, so it works
    /// inside a workspace update (the list's actions run in one).
    current_project: Rc<dyn Fn(&App) -> Option<PathBuf>>,
    stale: bool,
    previous: Option<BufferId>,
    scroll: UniformListScrollHandle,
    rebuilds: usize,
    rendered_lines: usize,
    last_range: Range<usize>,
    /// Set by every draw, cleared by the refresh timer: a view nobody draws is not refreshed.
    drawn: bool,
    _refresh: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl BufferListView {
    pub(crate) fn new(
        model: Entity<BufferListModel>,
        workspace: Option<WeakEntity<Workspace>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let weak = cx.weak_entity();
        let mut subscriptions = vec![cx.observe(&model, |this, _, cx| this.mark_stale(cx))];
        if let Some(subscription) = live::subscribe(cx, move |_, cx| {
            weak.update(cx, |this, cx| this.mark_stale(cx)).ok();
        }) {
            subscriptions.push(subscription);
        }
        let current_project = project_root_of(workspace.as_ref(), cx);
        let (listing, window_ids) = build_listing(model.read(cx).state(), current_project(cx), cx);
        let refresh = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(VISITED_REFRESH).await;
                let alive = this.update(cx, |this, cx| {
                    if std::mem::take(&mut this.drawn) {
                        this.mark_stale(cx);
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        Self {
            model,
            focus_handle: cx.focus_handle(),
            listing,
            window_ids,
            here: None,
            current_project,
            stale: false,
            previous: None,
            scroll: UniformListScrollHandle::new(),
            rebuilds: 0,
            rendered_lines: 0,
            last_range: 0..0,
            drawn: false,
            _refresh: refresh,
            _subscriptions: subscriptions,
        }
    }

    /// The listing as of the last rebuild.
    pub fn listing(&self) -> &Listing {
        &self.listing
    }

    /// How many times the listing was rebuilt after the view was made.
    #[cfg(test)]
    pub fn rebuild_count(&self) -> usize {
        self.rebuilds
    }

    /// How many lines the list has laid out in total, and the range of the last layout.
    #[cfg(test)]
    pub fn layout_stats(&self) -> (usize, Range<usize>) {
        (self.rendered_lines, self.last_range.clone())
    }

    /// The dot the row of buffer `id` draws, if the listing has the row.
    #[cfg(test)]
    pub fn dot_of(&self, id: BufferId) -> Option<ui::DotState> {
        self.listing.lines.iter().find_map(|line| match line {
            Line::Row { row, .. } if row.id == id => activity::dot(row.activity),
            _ => None,
        })
    }

    fn windows(&self) -> Windows {
        Windows {
            count: self.window_ids.len() as u32,
            here: self.here,
        }
    }

    /// The text the view shows: the header, then one line per group and row.
    pub fn text(&self, _: &App) -> String {
        let windows = self.windows();
        let mut text = self.listing.header.clone();
        for line in &self.listing.lines {
            text.push('\n');
            match line {
                Line::Group {
                    title,
                    count,
                    folded,
                    depth,
                    ..
                } => {
                    let marker = if *folded { "+" } else { "-" };
                    text.push_str(&format!(
                        "{}{marker} {title} ({count})",
                        "  ".repeat(*depth)
                    ));
                }
                Line::Row { row, depth } => {
                    let c = columns(row, &windows);
                    text.push_str(&format!(
                        "{}{}{} {}  {}  {}  {}  {}  {}  {}",
                        "  ".repeat(*depth),
                        c.mark,
                        c.modified,
                        c.name,
                        c.mode,
                        c.project,
                        c.task,
                        c.file,
                        c.state,
                        c.last_visited
                    ));
                }
            }
        }
        text
    }

    /// Writes [`Self::text`] to `logs/buffer-list.txt`.
    #[cfg(debug_assertions)]
    pub(crate) fn dump(&self, cx: &App) -> std::io::Result<std::path::PathBuf> {
        let path = paths::logs_dir().join("buffer-list.txt");
        std::fs::create_dir_all(paths::logs_dir())?;
        std::fs::write(&path, self.text(cx))?;
        Ok(path)
    }

    /// The buffer the pane showed before this view.
    pub fn previous(&self) -> Option<BufferId> {
        self.previous
    }

    pub(crate) fn set_previous(&mut self, previous: BufferId) {
        self.previous = Some(previous);
    }

    /// Rebuilds the listing once, at the end of the turn, however many changes came in.
    fn mark_stale(&mut self, cx: &mut Context<Self>) {
        if self.stale {
            return;
        }
        self.stale = true;
        cx.spawn(async move |this, cx| {
            this.update(cx, |this, cx| this.rebuild(cx)).ok();
        })
        .detach();
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        self.stale = false;
        self.rebuilds += 1;
        (self.listing, self.window_ids) =
            build_listing(self.model.read(cx).state(), self.current_project(cx), cx);
        cx.notify();
    }

    /// The root of the current project, whose group the list shows first.
    pub(crate) fn current_project(&self, cx: &App) -> Option<PathBuf> {
        (self.current_project)(cx)
    }

    /// The buffer on the cursor's line, `None` on a group line.
    pub fn cursor_row(&self) -> Option<BufferId> {
        match self.listing.lines.get(self.listing.cursor)? {
            Line::Row { row, .. } => Some(row.id),
            Line::Group { .. } => None,
        }
    }

    /// Moves the cursor `delta` lines, over group lines too, stopping at the first and last.
    pub(crate) fn move_by(&mut self, delta: isize, cx: &mut Context<Self>) {
        let last = self.listing.lines.len().saturating_sub(1);
        let line = self.listing.cursor.saturating_add_signed(delta).min(last);
        self.move_to(line, cx);
    }

    fn move_to(&mut self, line: usize, cx: &mut Context<Self>) {
        let listing = self.listing.clone();
        self.model
            .update(cx, |model, cx| model.move_cursor(&listing, line, cx));
        self.scroll
            .scroll_to_item(line, gpui::ScrollStrategy::Nearest);
        self.rebuild(cx);
    }

    /// The group the cursor is on, or the group of the row it is on, with its line.
    fn cursor_group(&self) -> Option<(usize, GroupKey)> {
        let cursor = self.listing.cursor;
        (0..=cursor.min(self.listing.lines.len().checked_sub(1)?))
            .rev()
            .find_map(|ix| match &self.listing.lines[ix] {
                Line::Group { key, .. } => Some((ix, key.clone())),
                Line::Row { .. } => None,
            })
    }

    /// Folds or unfolds the group of the cursor's line and puts the cursor on its line.
    pub(crate) fn toggle_fold(&mut self, cx: &mut Context<Self>) {
        if let Some((line, key)) = self.cursor_group() {
            self.toggle_fold_of(line, key, cx);
        }
    }

    fn toggle_fold_of(&mut self, line: usize, key: GroupKey, cx: &mut Context<Self>) {
        let listing = self.listing.clone();
        self.model.update(cx, |model, cx| {
            model.move_cursor(&listing, line, cx);
            model.toggle_fold(key, cx);
        });
        self.rebuild(cx);
    }

    /// The buffers the cursor's line stands for: its buffer, or on a group line every buffer of
    /// the group, folded rows too.
    pub(crate) fn cursor_buffers(&self, cx: &App) -> Vec<BufferId> {
        match self.listing.lines.get(self.listing.cursor) {
            Some(Line::Row { row, .. }) => vec![row.id],
            Some(Line::Group { key, .. }) => {
                let mut state = self.model.read(cx).state().clone();
                state.folds.clear();
                let (unfolded, _) = build_listing(&state, self.current_project(cx), cx);
                group_rows(&unfolded, key)
            }
            None => Vec::new(),
        }
    }

    /// Sets (or with `None` clears) the mark of the cursor's line, every row of it on a group
    /// line, then moves the cursor to the next line.
    pub(crate) fn mark_cursor(&mut self, mark: Option<Mark>, cx: &mut Context<Self>) {
        let ids = self.cursor_buffers(cx);
        if !ids.is_empty() {
            self.model
                .update(cx, |model, cx| model.set_marks(&ids, mark, cx));
        }
        self.move_by(1, cx);
    }

    /// The model of the list this view shows.
    pub(crate) fn model(&self) -> &Entity<BufferListModel> {
        &self.model
    }

    /// Rebuilds the lines from the registry.
    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.rebuild(cx);
    }

    /// Changes what the user controls about the list, then rebuilds the lines.
    pub(crate) fn update_model(
        &mut self,
        update: impl FnOnce(&mut BufferListModel, &mut Context<BufferListModel>),
        cx: &mut Context<Self>,
    ) {
        self.model.update(cx, update);
        self.rebuild(cx);
    }

    fn render_line(
        &self,
        ix: usize,
        windows: &Windows,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let line = self.listing.lines.get(ix)?;
        let selected = ix == self.listing.cursor;
        let element = match line {
            Line::Group {
                title,
                count,
                folded,
                depth,
                key,
                ..
            } => {
                let weak = cx.weak_entity();
                let key = key.clone();
                let toggle: Arc<dyn Fn(&ClickEvent, &mut Window, &mut App)> =
                    Arc::new(move |_, _, cx| {
                        let key = key.clone();
                        weak.update(cx, |this, cx| this.toggle_fold_of(ix, key, cx))
                            .ok();
                    });
                ListItem::new(ix)
                    .toggle_state(selected)
                    .start_slot(
                        Disclosure::new(("group", ix), !*folded).on_toggle_expanded(Some(toggle)),
                    )
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .pl(px(16. * *depth as f32))
                            .child(Label::new(title.clone()))
                            .child(Label::new(format!("({count})")).color(Color::Muted)),
                    )
                    .into_any_element()
            }
            Line::Row { row, depth } => {
                let c = columns(row, windows);
                let leading = h_flex()
                    .gap(px(4.))
                    .pl(px(16. * *depth as f32))
                    .child(Label::new(c.mark).color(Color::Warning))
                    .child(Label::new(c.modified).color(Color::Modified))
                    .children(activity::dot(row.activity).map(StatusDot::new));
                let column = |width: f32, text: String| {
                    div()
                        .w(px(width))
                        .flex_shrink(1.)
                        .min_w_0()
                        .child(Label::new(text).color(Color::Muted).truncate())
                };
                let project_task = if c.task == "-" {
                    c.project
                } else {
                    format!("{} {}", c.project, c.task)
                };
                // The columns give way before the name does: in a half-width pane they take at
                // most 65% of the row, and the name keeps the rest.
                let end = h_flex()
                    .gap(px(12.))
                    .min_w_0()
                    .max_w(relative(0.65))
                    .child(column(120., c.mode))
                    .child(column(200., project_task))
                    .child(column(240., c.file))
                    .child(column(160., c.state))
                    .child(column(40., c.last_visited));
                let mut status = StatusRow::new(c.name)
                    .leading(leading)
                    .selected(selected)
                    .end(end);
                if row.activity == bongos_buffers_model::Activity::Waiting {
                    status = status.badge(Badge::new(BadgeKind::NeedsYou));
                }
                ListItem::new(ix)
                    .toggle_state(selected)
                    .child(status)
                    .into_any_element()
            }
        };
        Some(element)
    }

    fn dispatch_context() -> KeyContext {
        let mut context = KeyContext::new_with_defaults();
        context.add(BUFFER_LIST_CONTEXT);
        modes::apply(&mut context, &ModeName::new(BUFFER_LIST_MODE), &[]);
        context
    }
}

/// The ids of the open windows that hold a `MultiWorkspace`, in ascending order.
fn numbered_windows(cx: &App) -> Vec<WindowId> {
    let mut ids: Vec<WindowId> = cx
        .windows()
        .into_iter()
        .filter(|window| window.downcast::<MultiWorkspace>().is_some())
        .map(|window| window.window_id())
        .collect();
    ids.sort_by_key(WindowId::as_u64);
    ids
}

fn row_input(row: &BufferRow, windows: &[WindowId], worktrees: &[TaskWorktree]) -> RowInput {
    let mut shown_in: Vec<u32> = windows
        .iter()
        .enumerate()
        .filter(|(_, id)| row.shown_in.iter().any(|window| window.window_id() == **id))
        .map(|(index, _)| index as u32 + 1)
        .collect();
    shown_in.sort_unstable();
    let mut input = RowInput {
        id: row.id,
        name: row.name.as_ref().into(),
        mode: row.mode.clone(),
        kind: row.kind,
        dirty: row.dirty,
        mark: None,
        shown_in,
        location: row.location.clone(),
        activity: row.activity,
        project: row
            .project
            .as_ref()
            .map(|project| bongos_buffer_list_model::ProjectInput {
                name: project.name.to_string(),
                root: project.root.to_path_buf(),
            }),
        visited_ago: row.visited.elapsed(),
        task: None,
    };
    input.task = row_path(&input)
        .and_then(|path| task_for(path, worktrees))
        .cloned();
    input
}

/// Reads the root of the first visible worktree of the project of `workspace`. The workspace is
/// read once, here; the returned function reads only the project.
fn project_root_of(
    workspace: Option<&WeakEntity<Workspace>>,
    cx: &App,
) -> Rc<dyn Fn(&App) -> Option<PathBuf>> {
    let Some(workspace) = workspace.and_then(|workspace| workspace.upgrade()) else {
        return Rc::new(|_: &App| None);
    };
    let project = workspace.read(cx).project().downgrade();
    Rc::new(move |cx: &App| {
        let project = project.upgrade()?;
        let worktree = project.read(cx).visible_worktrees(cx).next()?;
        Some(worktree.read(cx).abs_path().to_path_buf())
    })
}

fn build_listing(
    state: &ListState,
    current: Option<PathBuf>,
    cx: &App,
) -> (Listing, Vec<WindowId>) {
    let windows = numbered_windows(cx);
    let worktrees = task_worktrees(cx);
    let rows: Vec<RowInput> = live::list(cx)
        .iter()
        .map(|row| row_input(row, &windows, &worktrees))
        .collect();
    (build(&rows, state, current.as_deref()), windows)
}

/// The buffers of the group `key` in `listing`, in list order: the rows after its line, up to the
/// next group line of the same or a lower depth.
fn group_rows(listing: &Listing, key: &GroupKey) -> Vec<BufferId> {
    let Some((start, depth)) = listing
        .lines
        .iter()
        .enumerate()
        .find_map(|(ix, line)| match line {
            Line::Group { key: k, depth, .. } if k == key => Some((ix, *depth)),
            _ => None,
        })
    else {
        return Vec::new();
    };
    listing.lines[start + 1..]
        .iter()
        .take_while(|line| !matches!(line, Line::Group { depth: d, .. } if *d <= depth))
        .filter_map(|line| match line {
            Line::Row { row, .. } => Some(row.id),
            Line::Group { .. } => None,
        })
        .collect()
}

/// Every live buffer in the order the list shows them with no folds and no filters, the group
/// of the project at `current` first.
pub(crate) fn rows_in_list_order(
    state: &ListState,
    current: Option<PathBuf>,
    cx: &App,
) -> Vec<BufferId> {
    let state = ListState {
        sort: state.sort,
        ..ListState::default()
    };
    build_listing(&state, current, cx)
        .0
        .lines
        .iter()
        .filter_map(|line| match line {
            Line::Row { row, .. } => Some(row.id),
            Line::Group { .. } => None,
        })
        .collect()
}

/// The buffer list view `item` is, if it is one.
pub fn buffer_list_view_of(item: &dyn ItemHandle, cx: &App) -> Option<Entity<BufferListView>> {
    item.act_as::<BufferListView>(cx)
}

impl EventEmitter<()> for BufferListView {}

impl Focusable for BufferListView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for BufferListView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.drawn = true;
        let id = window.window_handle().window_id();
        self.here = self
            .window_ids
            .iter()
            .position(|window_id| *window_id == id)
            .map(|index| index as u32 + 1);
        v_flex()
            .id("buffer-list")
            .key_context(Self::dispatch_context())
            .track_focus(&self.focus_handle)
            .size_full()
            .child(
                div()
                    .px(px(8.))
                    .child(Label::new(self.listing.header.clone()).color(Color::Muted)),
            )
            .child(
                uniform_list(
                    "buffer-list-lines",
                    self.listing.lines.len(),
                    cx.processor(|this, range: Range<usize>, _, cx| {
                        this.rendered_lines += range.len();
                        this.last_range = range.clone();
                        let windows = this.windows();
                        range
                            .filter_map(|ix| this.render_line(ix, &windows, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.scroll)
                .flex_1(),
            )
    }
}

impl Item for BufferListView {
    type Event = ();

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        BUFFER_LIST_NAME.into()
    }

    fn major_mode(&self, _: &App) -> Option<ModeName> {
        Some(ModeName::new(BUFFER_LIST_MODE))
    }
}

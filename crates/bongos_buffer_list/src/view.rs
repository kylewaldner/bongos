//! A view of the buffer list: a plain text rendering of its listing.

use bongos_buffer_list_model::{Line, ListState, Listing, RowInput, Windows, build, columns};
use bongos_buffers_core::{
    live::{self, BufferRow},
    modes::{self, Mode, ModeKind, ModeRegistry},
};
use bongos_buffers_model::{BufferId, ModeName};
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, KeyContext, ParentElement as _, Render, SharedString,
    Styled as _, Subscription, Window, div,
};
use util::ResultExt as _;
use workspace::item::{Item, ItemHandle};

use crate::kind::{BUFFER_LIST_NAME, BufferListModel};

/// The major mode of the buffer list.
pub const BUFFER_LIST_MODE: &str = "buffer-list-mode";

const BUFFER_LIST_CONTEXT: &str = "BufferList";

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
    stale: bool,
    previous: Option<BufferId>,
    _subscriptions: Vec<Subscription>,
}

impl BufferListView {
    pub(crate) fn new(model: Entity<BufferListModel>, cx: &mut Context<Self>) -> Self {
        let weak = cx.weak_entity();
        let mut subscriptions = vec![cx.observe(&model, |this, _, cx| this.mark_stale(cx))];
        if let Some(subscription) = live::subscribe(cx, move |_, cx| {
            weak.update(cx, |this, cx| this.mark_stale(cx)).ok();
        }) {
            subscriptions.push(subscription);
        }
        let listing = build_listing(model.read(cx).state(), cx);
        Self {
            model,
            focus_handle: cx.focus_handle(),
            listing,
            stale: false,
            previous: None,
            _subscriptions: subscriptions,
        }
    }

    /// The listing as of the last rebuild.
    pub fn listing(&self) -> &Listing {
        &self.listing
    }

    /// The text the view shows: the header, then one line per group and row.
    pub fn text(&self, cx: &App) -> String {
        let windows = windows(cx);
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
                        "{}{}{} {}  {}  {}  {}  {}",
                        "  ".repeat(*depth),
                        c.mark,
                        c.modified,
                        c.name,
                        c.mode,
                        c.project,
                        c.file,
                        c.state
                    ));
                }
            }
        }
        text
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
        self.listing = build_listing(self.model.read(cx).state(), cx);
        cx.notify();
    }

    fn dispatch_context() -> KeyContext {
        let mut context = KeyContext::new_with_defaults();
        context.add(BUFFER_LIST_CONTEXT);
        modes::apply(&mut context, &ModeName::new(BUFFER_LIST_MODE), &[]);
        context
    }
}

/// The 1-based numbers of the open windows, in the order the app lists them.
fn windows(cx: &App) -> Windows {
    Windows {
        count: cx.windows().len() as u32,
        here: None,
    }
}

fn row_input(row: &BufferRow, windows: &[gpui::AnyWindowHandle]) -> RowInput {
    let shown_in = windows
        .iter()
        .enumerate()
        .filter(|(_, window)| row.shown_in.contains(window))
        .map(|(index, _)| index as u32 + 1)
        .collect();
    RowInput {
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
    }
}

fn build_listing(state: &ListState, cx: &App) -> Listing {
    let open = cx.windows();
    let rows: Vec<RowInput> = live::list(cx)
        .iter()
        .map(|row| row_input(row, &open))
        .collect();
    build(&rows, state, None)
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let text = self.text(cx);
        div()
            .id("buffer-list")
            .key_context(Self::dispatch_context())
            .track_focus(&self.focus_handle)
            .size_full()
            .children(text.lines().map(|line| div().child(line.to_string())))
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

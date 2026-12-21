//! The list of scratch notes, a tab of its own, and the sort commands.
//!
//! A [`ScratchListView`] draws the [`ListModel`] of the notes the [`ScratchNotes`] registry reads
//! from its store: a header row and one row per note. It redraws on the registry's
//! `NotesChanged`. The `scratch_list` actions are registered on the view only.

use anyhow::Result;
use bongos_emacs::prefix_arg;
use bongos_minibuffer::{Candidate, Outcome, Session, SessionHandle, Source};
use bongos_scratch_model::{ColumnKey, ListModel, NoteId, SortChoice, SortKey, rows};
use chrono::{FixedOffset, Local, Offset as _};
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled as _, Subscription, Task, WeakEntity, Window, div, px,
};
use ui::{Color, Label, LabelCommon as _, LabelSize, Tooltip, prelude::*};
use workspace::item::{Item, ItemEvent};
use workspace::{Pane, Workspace};

use crate::notes::NoteList;
use crate::{ScratchNotes, ScratchNotesEvent, open_note, scratch_list};

/// What the list says while the store loads.
pub const LOADING_TEXT: &str = "Loading scratch notes…";

/// The host name of the sort prompt, listed in `minibuffer.enabled_for`.
pub const SORT_HOST: &str = "scratch_sort";

/// What the sort prompt offers, in order.
pub const SORT_CHOICES: [&str; 3] = ["created", "modified", "last opened"];

/// The key a sort choice stands for.
fn sort_key(label: &str) -> Option<SortKey> {
    match label {
        "created" => Some(SortKey::Created),
        "modified" => Some(SortKey::Modified),
        "last opened" => Some(SortKey::Opened),
        _ => None,
    }
}

fn sort_label(key: SortKey) -> &'static str {
    match key {
        SortKey::Created => SORT_CHOICES[0],
        SortKey::Modified => SORT_CHOICES[1],
        SortKey::Opened => SORT_CHOICES[2],
    }
}

fn local_offset() -> FixedOffset {
    Local::now().offset().fix()
}

/// Events of the list view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScratchListEvent {
    Close,
}

/// The tab that lists the scratch notes.
pub struct ScratchListView {
    notes: Entity<ScratchNotes>,
    workspace: Option<WeakEntity<Workspace>>,
    /// `None` while the store loads.
    model: Option<ListModel>,
    sort: Option<SortChoice>,
    cursor: usize,
    focus_handle: FocusHandle,
    scroll: ScrollHandle,
    load: Option<Task<()>>,
    _subscription: Subscription,
}

impl EventEmitter<ScratchListEvent> for ScratchListView {}

impl ScratchListView {
    pub fn new(notes: Entity<ScratchNotes>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe(&notes, |this, _, event: &ScratchNotesEvent, cx| {
            if matches!(event, ScratchNotesEvent::NotesChanged) {
                this.reload(cx);
            }
        });
        let mut this = Self {
            notes,
            workspace: None,
            model: None,
            sort: None,
            cursor: 0,
            focus_handle: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            load: None,
            _subscription: subscription,
        };
        this.reload(cx);
        this
    }

    /// What the list shows now, `None` while the store loads.
    pub fn model(&self) -> Option<&ListModel> {
        self.model.as_ref()
    }

    /// The row the cursor is on.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// The id of the note on the cursor's row.
    pub fn current_id(&self) -> Option<NoteId> {
        self.model
            .as_ref()?
            .rows
            .get(self.cursor)
            .map(|row| row.id.clone())
    }

    /// Reads the notes again in the background; the latest read wins.
    fn reload(&mut self, cx: &mut Context<Self>) {
        let read = self.notes.update(cx, |notes, cx| notes.notes(cx));
        self.load = Some(cx.spawn(async move |this, cx| {
            let list = read.await;
            this.update(cx, |this, cx| this.set_list(list, cx)).ok();
        }));
    }

    fn set_list(&mut self, list: Option<NoteList>, cx: &mut Context<Self>) {
        let Some(list) = list else {
            return;
        };
        let kept = self.current_id();
        let model = rows(&list.notes, list.sort, list.now, local_offset());
        // The cursor stays on its note when it is still listed.
        self.cursor = kept
            .and_then(|id| model.rows.iter().position(|row| row.id == id))
            .unwrap_or(self.cursor)
            .min(model.rows.len().saturating_sub(1));
        self.sort = Some(list.sort);
        self.model = Some(model);
        cx.notify();
    }

    fn move_cursor(&mut self, to: usize, cx: &mut Context<Self>) {
        let len = self.model.as_ref().map_or(0, |model| model.rows.len());
        if len == 0 {
            return;
        }
        self.cursor = to.min(len - 1);
        // Child 0 of the rows is the first row.
        self.scroll.scroll_to_item(self.cursor);
        cx.notify();
    }

    fn select_next(&mut self, _: &menu::SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(self.cursor + 1, cx);
    }

    fn select_previous(
        &mut self,
        _: &menu::SelectPrevious,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.move_cursor(self.cursor.saturating_sub(1), cx);
    }

    fn select_first(&mut self, _: &menu::SelectFirst, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(0, cx);
    }

    fn select_last(&mut self, _: &menu::SelectLast, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(usize::MAX, cx);
    }

    /// `scratch_list::Open`: opens the note on the cursor's row in this list's pane.
    fn open(&mut self, _: &scratch_list::Open, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.current_id() else {
            return;
        };
        let Some(workspace) = self.workspace.as_ref().and_then(WeakEntity::upgrade) else {
            return;
        };
        let me = cx.entity();
        let opened = workspace.update(cx, |workspace, cx| {
            let pane = workspace.pane_for(&me)?;
            Some(open_note(workspace, pane, id, window, cx))
        });
        if let Some(opened) = opened {
            report(opened, window, cx);
        }
    }

    /// `scratch_list::Refresh`: reads the notes folder again, in the background.
    fn refresh(&mut self, _: &scratch_list::Refresh, _: &mut Window, cx: &mut Context<Self>) {
        let refreshed = self.notes.update(cx, |notes, cx| notes.refresh(cx));
        cx.spawn(async move |_, _| {
            if let Err(error) = refreshed.await {
                log::error!("scratch notes: reading the folder again failed: {error:#}");
            }
        })
        .detach();
    }

    fn close(&mut self, _: &scratch_list::Close, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(ScratchListEvent::Close);
    }

    fn render_row(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let model = self.model.as_ref()?;
        let row = model.rows.get(index)?;
        let colors = cx.theme().colors();
        let selected = index == self.cursor;
        let date = |id: (&'static str, usize), cell: &bongos_scratch_model::DateCell| {
            let tooltip = cell.tooltip.clone();
            let element = div()
                .id(id)
                .w(px(140.))
                .flex_none()
                .child(Label::new(cell.text.clone()).color(Color::Muted));
            if tooltip.is_empty() {
                element.into_any_element()
            } else {
                element.tooltip(Tooltip::text(tooltip)).into_any_element()
            }
        };
        let mut line = h_flex()
            .id(("scratch-row", index))
            .w_full()
            .px_2()
            .py_0p5()
            .gap_2()
            .when(selected, |line| line.bg(colors.element_selected))
            .hover(|line| line.bg(colors.element_hover))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.cursor = index;
                this.open(&scratch_list::Open, window, cx);
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(Label::new(row.preview.clone()).single_line()),
            )
            .child(date(("scratch-created", index), &row.created))
            .child(date(("scratch-modified", index), &row.modified));
        if let Some(opened) = &row.opened {
            line = line.child(date(("scratch-opened", index), opened));
        }
        Some(line.into_any_element())
    }

    fn render_header(&self, model: &ListModel, cx: &App) -> AnyElement {
        let colors = cx.theme().colors();
        let mut header = h_flex()
            .w_full()
            .px_2()
            .py_1()
            .gap_2()
            .border_b_1()
            .border_color(colors.border);
        for column in &model.header {
            let label = Label::new(column.label.clone())
                .size(LabelSize::Small)
                .color(Color::Muted);
            header = match column.key {
                ColumnKey::Preview => header.child(div().flex_1().child(label)),
                _ => header.child(div().w(px(140.)).flex_none().child(label)),
            };
        }
        header.into_any_element()
    }
}

/// Echoes a failed open of a note.
fn report(opened: Task<Result<Entity<crate::NoteView>>>, window: &mut Window, cx: &mut App) {
    window
        .spawn(cx, async move |cx| {
            if let Err(error) = opened.await {
                log::error!("scratch notes: opening a note failed: {error:#}");
                cx.update(|window, cx| bongos_minibuffer::message(window, cx, error.to_string()))
                    .ok();
            }
        })
        .detach();
}

impl Focusable for ScratchListView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ScratchListView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let root = v_flex()
            .id("scratch-list")
            .key_context("ScratchList")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::open))
            .on_action(cx.listener(Self::refresh))
            .on_action(cx.listener(Self::close))
            .size_full()
            .bg(colors.editor_background)
            .text_color(colors.text);
        let Some(model) = self.model.as_ref() else {
            return root
                .p_2()
                .child(Label::new(LOADING_TEXT).color(Color::Muted));
        };
        if let Some(empty) = &model.empty {
            return root
                .p_2()
                .child(Label::new(SharedString::from(empty.clone())).color(Color::Muted));
        }
        let header = self.render_header(model, cx);
        let count = model.rows.len();
        let rows: Vec<AnyElement> = (0..count)
            .filter_map(|index| self.render_row(index, cx))
            .collect();
        root.child(header).child(
            v_flex()
                .id("scratch-list-rows")
                .flex_1()
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .children(rows),
        )
    }
}

impl Item for ScratchListView {
    type Event = ScratchListEvent;

    fn major_mode(&self, _: &gpui::App) -> Option<bongos_buffers_model::ModeName> {
        Some(bongos_buffers_model::ModeName::new("scratch-list-mode"))
    }

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        "Scratch notes".into()
    }

    fn to_item_events(event: &ScratchListEvent, f: &mut dyn FnMut(ItemEvent)) {
        match event {
            ScratchListEvent::Close => f(ItemEvent::CloseItem),
        }
    }

    fn added_to_workspace(
        &mut self,
        workspace: &mut Workspace,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        self.workspace = Some(workspace.weak_handle());
    }
}

/// The list in `pane`, if it has one.
pub fn list_tab(pane: &Entity<Pane>, cx: &App) -> Option<Entity<ScratchListView>> {
    pane.read(cx).items_of_type::<ScratchListView>().next()
}

/// `scratch::List`: activates the list in the active pane, or adds one there.
pub(crate) fn show_list(
    workspace: &mut Workspace,
    notes: Entity<ScratchNotes>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let pane = workspace.active_pane().clone();
    if let Some(view) = list_tab(&pane, cx) {
        pane.update(cx, |pane, cx| {
            if let Some(index) = pane.index_for_item(&view) {
                pane.activate_item(index, true, true, window, cx);
            }
        });
        return;
    }
    let view = cx.new(|cx| ScratchListView::new(notes, cx));
    workspace.add_item(pane, Box::new(view), None, true, true, window, cx);
}

/// Opens the sort prompt over `SORT_CHOICES` with `current` as the default. Choosing one sets the
/// sort, reversed when `reversed`.
pub(crate) fn ask_sort(
    workspace: &mut Workspace,
    notes: Entity<ScratchNotes>,
    current: SortKey,
    reversed: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> SessionHandle {
    let candidates: Vec<Candidate> = SORT_CHOICES
        .iter()
        .map(|label| Candidate::new(*label, sort_key(label).unwrap_or_default()))
        .collect();
    let session = Session::completing_read(SORT_HOST, "Sort scratch notes by: ")
        .source(Source::Fixed(candidates))
        .default(sort_label(current))
        .on_confirm(move |outcome, _, cx| {
            let Outcome::Candidate(value) = outcome else {
                return;
            };
            if let Some(by) = value.downcast_ref::<SortKey>().copied() {
                set_sort(&notes, SortChoice { by, reversed }, cx);
            }
        });
    bongos_minibuffer::open(workspace, session, window, cx)
}

/// Saves the sort in the index; every open list re-sorts when the registry says the notes changed.
fn set_sort(notes: &Entity<ScratchNotes>, sort: SortChoice, cx: &mut App) {
    let saved = notes.update(cx, |notes, cx| notes.set_sort(sort, cx));
    cx.spawn(async move |_| {
        if let Err(error) = saved.await {
            log::error!("scratch notes: saving the sort failed: {error:#}");
        }
    })
    .detach();
}

/// Sorts by `by` at once, from any command: a prefix argument reverses, none does not.
pub(crate) fn sort_by(by: SortKey, window: &mut Window, cx: &mut App) {
    let reversed = prefix_arg::take(window, cx).is_some();
    let Some(notes) = ScratchNotes::global(cx) else {
        return;
    };
    set_sort(&notes, SortChoice { by, reversed }, cx);
}

/// `scratch::Sort`: asks by which field. The prefix argument is read now, before the prompt.
pub(crate) fn sort(
    _: &mut Workspace,
    notes: Entity<ScratchNotes>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let reversed = prefix_arg::take(window, cx).is_some();
    let read = notes.update(cx, |notes, cx| notes.notes(cx));
    cx.spawn_in(window, async move |workspace, cx| {
        let current = read.await.map(|list| list.sort.by).unwrap_or_default();
        workspace
            .update_in(cx, |workspace, window, cx| {
                ask_sort(workspace, notes, current, reversed, window, cx);
            })
            .ok();
    })
    .detach();
}

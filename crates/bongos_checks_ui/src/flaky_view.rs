//! The flaky tests list buffer (`checks: flaky tests`): the tests of the flaky registry as a
//! workspace item (key context `FlakyTestsView`). One row per test: its key (and group), its
//! check, when it was first seen, how often it flaked lately ("4 of 20") and its item with the
//! item's state. The rows are those of [`bongos_checks_model::flaky::rows`], the one source the
//! command line shares. `n` and `p` move the point, `g` reads the registry again, `enter` opens
//! the item in the queue view and `e` opens the evidence of the latest sighting.
//!
//! The view reads through a [`FlakySource`]: in the app [`HostFlakySource`], which lists the
//! registry as `checks flaky` does.

use std::rc::Rc;

use anyhow::Result;
use bongos_checks::engine::ChecksEngine;
use bongos_checks::host::{FlakyListing, flaky_listing};
use bongos_checks_model::flaky::FlakyRow;
use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Task, WeakEntity, Window, div,
};
use ui::{Color, Icon, IconName, Label, LabelCommon as _, LabelSize, prelude::*, v_flex};
use workspace::Workspace;
use workspace::item::{Item as WorkspaceItem, ItemEvent};

use crate::actions::checks;

/// The key context of the view.
pub const FLAKY_VIEW_CONTEXT: &str = "FlakyTestsView";

/// What `e` says when the record of the latest sighting is not in this engine's state.
pub const NO_EVIDENCE_MESSAGE: &str = "no evidence on this machine";

/// Where the view reads the registry from.
pub trait FlakySource {
    fn load(&self, cx: &mut App) -> Task<Result<FlakyListing>>;

    /// The task and the check of the record `record_id`, when this engine's state has it.
    fn locate(&self, record_id: &str, cx: &App) -> Option<(String, String)>;

    /// Opens the item `seq` of `queue` in the queue view.
    fn open_queue_item(
        &self,
        queue: &str,
        seq: u64,
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    );
}

/// The registry listed through the checks engine of this process.
pub struct HostFlakySource;

impl FlakySource for HostFlakySource {
    fn load(&self, cx: &mut App) -> Task<Result<FlakyListing>> {
        flaky_listing(None, cx)
    }

    fn locate(&self, record_id: &str, cx: &App) -> Option<(String, String)> {
        let engine = ChecksEngine::global(cx)?;
        let tree = bongos_work::WorkStore::global(cx)?.read(cx).snapshot()?;
        let engine = engine.read(cx);
        tree.tasks()
            .into_iter()
            .filter_map(|task| task.id())
            .find_map(|id| {
                engine
                    .records(id, cx)
                    .into_iter()
                    .find(|record| record.id == record_id)
                    .map(|record| (id.to_string(), record.check))
            })
    }

    fn open_queue_item(
        &self,
        queue: &str,
        seq: u64,
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        bongos_pools_ui::show_queue_item(queue, seq, workspace, window, cx)
    }
}

/// The text of a row's line.
pub fn row_text(row: &FlakyRow) -> String {
    let mut text = row.key.clone();
    if let Some(group) = &row.group {
        text.push_str(&format!(" ({group})"));
    }
    text.push_str(&format!("  {}", row.check));
    if let Some(first_seen) = &row.first_seen {
        text.push_str(&format!("  first seen {first_seen}"));
    }
    text.push_str(&format!("  flaked {}", row.recent()));
    if let Some(item) = &row.item {
        text.push_str(&format!("  {item}"));
        if let Some(state) = row.state {
            text.push_str(&format!(" {}", state.label()));
        }
    }
    text
}

/// The queue and the sequence number of an item id (`fixes#12`).
pub fn parse_item(item: &str) -> Option<(&str, u64)> {
    let (queue, seq) = item.rsplit_once('#')?;
    Some((queue, seq.parse().ok()?))
}

/// What a key of the view asks for; the workspace carries it out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlakyViewEvent {
    /// Opens the item `seq` of `queue` in the queue view.
    OpenItem { queue: String, seq: u64 },
    /// Opens the output of the check `check` of the task `task_id`.
    OpenEvidence { task_id: String, check: String },
}

/// The flaky tests list buffer.
pub struct FlakyTestsView {
    source: Rc<dyn FlakySource>,
    listing: Option<FlakyListing>,
    error: Option<String>,
    notice: Option<String>,
    point: usize,
    focus_handle: FocusHandle,
    _loading: Option<Task<()>>,
}

impl FlakyTestsView {
    pub fn new(source: Rc<dyn FlakySource>, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            source,
            listing: None,
            error: None,
            notice: None,
            point: 0,
            focus_handle: cx.focus_handle(),
            _loading: None,
        };
        view.refresh(cx);
        view
    }

    /// The rows the view shows now.
    pub fn rows(&self) -> &[FlakyRow] {
        self.listing
            .as_ref()
            .map_or(&[][..], |listing| listing.rows.as_slice())
    }

    /// The row the point is on.
    pub fn row_at_point(&self) -> Option<&FlakyRow> {
        self.rows().get(self.point)
    }

    /// The index of the row the point is on.
    pub fn point(&self) -> usize {
        self.point
    }

    /// What the view says besides its rows, e.g. that there is no evidence.
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// The error that kept the registry from being read, if any.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// `g`: reads the registry again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let loading = self.source.load(cx);
        self._loading = Some(cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let listing = loading.await;
            this.update(cx, |this, cx| {
                match listing {
                    Ok(listing) => {
                        this.listing = Some(listing);
                        this.error = None;
                    }
                    Err(error) => this.error = Some(format!("{error:#}")),
                }
                this.point = this.point.min(this.rows().len().saturating_sub(1));
                cx.notify();
            })
            .ok();
        }));
    }

    /// `n` and `p`: moves the point by `offset` rows.
    pub fn move_point(&mut self, offset: isize, cx: &mut Context<Self>) {
        let last = self.rows().len().saturating_sub(1);
        self.point = (self.point as isize + offset).clamp(0, last as isize) as usize;
        self.notice = None;
        cx.notify();
    }

    /// `enter`: asks to open the item of the row at point in the queue view.
    pub fn open_item(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.row_at_point() else {
            return;
        };
        let target = row
            .item
            .as_deref()
            .and_then(parse_item)
            .map(|(queue, seq)| (queue.to_string(), seq));
        match target {
            Some((queue, seq)) => {
                self.notice = None;
                cx.emit(FlakyViewEvent::OpenItem { queue, seq });
            }
            None => self.notice = Some("this test has no item".to_string()),
        }
        cx.notify();
    }

    /// `e`: asks to open the evidence of the latest sighting of the row at point, or says that it
    /// is not on this machine.
    pub fn show_evidence(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.row_at_point() else {
            return;
        };
        let record = self
            .listing
            .as_ref()
            .and_then(|listing| listing.evidence.get(&row.signature));
        let found = record.and_then(|record| self.source.locate(record, cx));
        match found {
            Some((task_id, check)) => {
                self.notice = None;
                cx.emit(FlakyViewEvent::OpenEvidence { task_id, check });
            }
            None => self.notice = Some(NO_EVIDENCE_MESSAGE.to_string()),
        }
        cx.notify();
    }
}

impl EventEmitter<()> for FlakyTestsView {}
impl EventEmitter<FlakyViewEvent> for FlakyTestsView {}

impl Focusable for FlakyTestsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for FlakyTestsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let mut lines: Vec<gpui::AnyElement> = vec![
            v_flex()
                .p_2()
                .border_b_1()
                .border_color(colors.border)
                .child(Label::new("Flaky tests").size(LabelSize::Large))
                .into_any_element(),
        ];
        for (index, row) in self.rows().iter().enumerate() {
            lines.push(
                div()
                    .id(("flaky-view-row", index))
                    .px_2()
                    .when(self.point == index, |element| {
                        element.bg(colors.element_selected)
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.point = index;
                        cx.notify();
                    }))
                    .child(Label::new(row_text(row)))
                    .into_any_element(),
            );
        }
        if let Some(notice) = &self.notice {
            lines.push(
                div()
                    .p_2()
                    .child(Label::new(notice.clone()).color(Color::Warning))
                    .into_any_element(),
            );
        }
        if let Some(error) = &self.error {
            lines.push(
                div()
                    .p_2()
                    .child(Label::new(error.clone()).color(Color::Error))
                    .into_any_element(),
            );
        }
        v_flex()
            .id("flaky-view")
            .key_context(FLAKY_VIEW_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| this.move_point(1, cx)))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.move_point(-1, cx)))
            .on_action(cx.listener(|this, _: &checks::FlakyOpenItem, _, cx| this.open_item(cx)))
            .on_action(cx.listener(|this, _: &checks::FlakyEvidence, _, cx| this.show_evidence(cx)))
            .on_action(cx.listener(|this, _: &checks::FlakyRefresh, _, cx| this.refresh(cx)))
            .size_full()
            .overflow_y_scroll()
            .children(lines)
    }
}

impl WorkspaceItem for FlakyTestsView {
    type Event = ();

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        "Flaky tests".into()
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::ListTree))
    }

    fn to_item_events(_event: &(), _f: &mut dyn FnMut(ItemEvent)) {}
}

/// The open flaky view of the workspace, if any.
pub fn open_view(workspace: &Workspace, cx: &App) -> Option<Entity<FlakyTestsView>> {
    workspace.items_of_type::<FlakyTestsView>(cx).next()
}

/// Shows the flaky tests view: the open one, read again, or a new item in the active pane.
/// `carry_out` handles what the view's keys ask for.
pub fn show_flaky_view(
    source: Rc<dyn FlakySource>,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(view) = open_view(workspace, cx) {
        view.update(cx, |view, cx| view.refresh(cx));
        workspace.activate_item(&view, true, true, window, cx);
        return;
    }
    let view = cx.new(|cx| FlakyTestsView::new(source, cx));
    cx.subscribe_in(&view, window, carry_out).detach();
    workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
}

fn carry_out(
    workspace: &mut Workspace,
    view: &Entity<FlakyTestsView>,
    event: &FlakyViewEvent,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    match event {
        FlakyViewEvent::OpenItem { queue, seq } => {
            let source = view.read(cx).source.clone();
            source.open_queue_item(queue, *seq, workspace, window, cx)
        }
        FlakyViewEvent::OpenEvidence { task_id, check } => {
            crate::actions::open_output_of(task_id, check, workspace, window, cx)
        }
    }
}

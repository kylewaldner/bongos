//! The queue view (`queue: show`): the items of one queue as a workspace item (key context
//! `QueueView`), grouped by state. Each item shows its attempts of the most allowed, its age, its
//! claim (the lane or trigger, the run and since when) and its last failure; `enter` on an item
//! expands every attempt's failure. `a` pushes, `Q` requeues and `k` closes the item at point,
//! `o` opens the run of its claim and `g` reads the queue again.
//!
//! The view reads through a [`QueueSource`]: in the app the `queue` host command `list`, so a
//! window that is a client of an engine host shows the same items the writer has. The lines are
//! made by [`queue_lines`], a plain function of the data and the time they are measured to.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use bongos_engine_host::EngineAccess;
use bongos_lanes_model::short_run;
use bongos_pools_model::{ClaimBy, Item, ItemState};
use chrono::{DateTime, Utc};
use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Task,
    WeakEntity, Window, div,
};
use serde_json::json;
use settings::Settings as _;
use ui::{Color, Icon, IconName, Label, LabelCommon as _, LabelSize, prelude::*, v_flex};
use workspace::Workspace;
use workspace::item::{Item as WorkspaceItem, ItemEvent};

use crate::queue;
use bongos_pools::QueuesSettings;
use bongos_pools::host_commands::ItemReasons;
use bongos_pools::lanes_sections::{PoolsViewSource, duration_text};
use bongos_pools::queues::state_name;
use bongos_pools::triggers::parse_stamp;

/// The key context of the view.
pub const QUEUE_VIEW_CONTEXT: &str = "QueueView";

/// The states in the order the view lists them.
pub const GROUPS: [ItemState; 5] = [
    ItemState::Open,
    ItemState::Claimed,
    ItemState::Exhausted,
    ItemState::Done,
    ItemState::Closed,
];

/// The longest text of an item's fields on its line.
const FIELDS_WIDTH: usize = 60;

/// What the view shows of one queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueData {
    pub queue: String,
    pub items: Vec<Item>,
    /// The attempts at an item: the queue's `max_attempts`, else the setting.
    pub max_attempts: u32,
    /// What each item (by seq) waits on and holds back; empty while `queues.links` is off.
    pub reasons: BTreeMap<u64, ItemReasons>,
    /// The scheduled retry rounds the settings allow, while retries are on; `None` shows no retry
    /// text.
    pub retry_rounds: Option<u32>,
}

/// Where the view reads its queue from.
pub trait QueueSource {
    fn load(&self, queue: &str, cx: &mut App) -> Task<Result<QueueData>>;
}

/// The items of a queue through the writer's `queue list` command, and the attempts allowed from
/// the declarations of the verified commit.
pub struct HostQueueSource {
    pub access: EngineAccess,
    pub facts: Arc<dyn PoolsViewSource>,
}

impl QueueSource for HostQueueSource {
    fn load(&self, queue: &str, cx: &mut App) -> Task<Result<QueueData>> {
        let listing = self.access.extension(
            bongos_pools::host_commands::QUEUE_NAMESPACE,
            json!({ "verb": "list", "queue": queue }),
            cx,
        );
        let facts = self.facts.load(cx);
        let default_max = QueuesSettings::get_global(cx).max_attempts;
        let queue = queue.to_string();
        cx.spawn(async move |_| {
            let answer = listing.await?;
            let items: Vec<Item> = serde_json::from_value(answer["items"]["items"].clone())
                .context("reading the items of the queue")?;
            // The writer adds the reasons only while `queues.links` is on.
            let reasons: BTreeMap<u64, ItemReasons> = answer["items"]["items"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|item| Some((item["seq"].as_u64()?, ItemReasons::from_json(item))))
                .collect();
            let retry_rounds = answer["retry_rounds"]
                .as_u64()
                .and_then(|rounds| u32::try_from(rounds).ok());
            let max_attempts = facts
                .await
                .ok()
                .and_then(|facts| {
                    facts
                        .queue_decls()
                        .into_iter()
                        .find(|decl| decl.name == queue)
                        .and_then(|decl| decl.max_attempts)
                })
                .unwrap_or(default_max);
            Ok(QueueData {
                queue,
                items,
                max_attempts,
                reasons,
                retry_rounds,
            })
        })
    }
}

/// The items in the order the view lists them: by state group, then in push order.
pub fn ordered_items(data: &QueueData) -> Vec<&Item> {
    GROUPS
        .iter()
        .flat_map(|group| data.items.iter().filter(move |item| item.state == *group))
        .collect()
}

/// One line of the view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueLine {
    /// A state group: `open (2)`.
    Header(String),
    Item {
        seq: u64,
        text: String,
        /// The run of the item's claim, which `o` opens.
        run: Option<String>,
    },
    /// An attempt's failure, under an expanded item.
    Detail(String),
}

fn age_of(stamp: &str, now: DateTime<Utc>) -> Option<String> {
    let at = parse_stamp(stamp)?;
    Some(duration_text((now - at).to_std().unwrap_or(Duration::ZERO)))
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

fn fields_text(item: &Item) -> String {
    let joined = item
        .fields
        .values()
        .map(|value| first_line(value))
        .collect::<Vec<_>>()
        .join(", ");
    if joined.chars().count() > FIELDS_WIDTH {
        let cut: String = joined.chars().take(FIELDS_WIDTH).collect();
        format!("{cut}...")
    } else {
        joined
    }
}

/// The text of an item's line.
///
/// With `retry_rounds` the item's retry text ([`Item::retry_text`], times in `zone`) follows its
/// healing text.
pub fn item_text<Tz: chrono::TimeZone>(
    item: &Item,
    max_attempts: u32,
    reasons: Option<&ItemReasons>,
    now: DateTime<Utc>,
    zone: &Tz,
    retry_rounds: Option<u32>,
) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let mut text = format!("#{}  {}", item.seq, fields_text(item));
    text.push_str(&format!("  attempts {} of {max_attempts}", item.attempts));
    if let Some(age) = age_of(&item.pushed.at, now) {
        text.push_str(&format!("  age {age}"));
    }
    if let Some(claim) = &item.claim {
        let by = match &claim.by {
            ClaimBy::Lane(lane) => format!("lane {lane}"),
            ClaimBy::Trigger(trigger) => format!("trigger {trigger}"),
            ClaimBy::Heal(engine) => format!("heal on {engine}"),
        };
        text.push_str(&format!("  claim {by}, run {}", short_run(&claim.run)));
        if let Some(since) = age_of(&claim.since, now) {
            text.push_str(&format!(", since {since}"));
        }
    }
    if let Some(failure) = item.failures.last() {
        text.push_str(&format!("  last failure: {}", first_line(&failure.reason)));
    }
    if let Some(ended) = &item.ended {
        text.push_str(&format!(
            "  {} by {}: {}",
            state_name(item.state),
            ended.by,
            ended.why
        ));
    }
    if let Some(reasons) = reasons.and_then(ItemReasons::text) {
        text.push_str(&format!("  {reasons}"));
    }
    if let Some(healing) = item.healing_text() {
        text.push_str(&format!("  {healing}"));
    }
    if let Some(retry) = retry_rounds.and_then(|rounds| item.retry_text(zone, rounds)) {
        text.push_str(&format!("  {retry}"));
    }
    if let Some(source) = item.scope.as_ref() {
        text.push_str(&format!("  scope: {source}"));
    }
    text
}

/// The lines of the view: each non-empty group with its items; an item in `expanded` is followed
/// by every attempt's failure.
pub fn queue_lines(
    data: &QueueData,
    now: DateTime<Utc>,
    expanded: &BTreeSet<u64>,
) -> Vec<QueueLine> {
    queue_lines_in(data, now, expanded, &chrono::Local)
}

/// [`queue_lines`] with the times of the retry text in `zone`.
pub fn queue_lines_in<Tz: chrono::TimeZone>(
    data: &QueueData,
    now: DateTime<Utc>,
    expanded: &BTreeSet<u64>,
    zone: &Tz,
) -> Vec<QueueLine>
where
    Tz::Offset: std::fmt::Display,
{
    let mut lines = Vec::new();
    for group in GROUPS {
        let items: Vec<&Item> = data
            .items
            .iter()
            .filter(|item| item.state == group)
            .collect();
        if items.is_empty() {
            continue;
        }
        lines.push(QueueLine::Header(format!(
            "{} ({})",
            state_name(group),
            items.len()
        )));
        for item in items {
            lines.push(QueueLine::Item {
                seq: item.seq,
                text: item_text(
                    item,
                    data.max_attempts,
                    data.reasons.get(&item.seq),
                    now,
                    zone,
                    data.retry_rounds,
                ),
                run: item.claim.as_ref().map(|claim| claim.run.clone()),
            });
            if expanded.contains(&item.seq) {
                if item.failures.is_empty() {
                    lines.push(QueueLine::Detail("    no failures".to_string()));
                }
                for failure in &item.failures {
                    lines.push(QueueLine::Detail(format!(
                        "    attempt {}, run {}, {}: {}",
                        failure.attempt,
                        short_run(&failure.run),
                        failure.at,
                        failure.reason.trim_end()
                    )));
                }
            }
        }
    }
    lines
}

/// What a key of the view asks for; the workspace carries it out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueViewEvent {
    OpenRun(String),
    /// Pushes onto the queue `.0`.
    Push(String),
    /// Requeues the item `.0` (`<queue>#<seq>`).
    Requeue(String),
    /// Closes the item `.0`.
    Close(String),
}

/// The queue view.
pub struct QueueView {
    source: Rc<dyn QueueSource>,
    queue: String,
    data: Option<QueueData>,
    error: Option<String>,
    expanded: BTreeSet<u64>,
    point: usize,
    /// The item to put point on once the queue has loaded, and the notice that it is not there.
    pending: Option<u64>,
    notice: Option<String>,
    focus_handle: FocusHandle,
    /// The time ages are measured to.
    clock: Rc<dyn Fn() -> DateTime<Utc>>,
    _loading: Option<Task<()>>,
}

impl QueueView {
    pub fn new(
        queue: String,
        source: Rc<dyn QueueSource>,
        clock: Rc<dyn Fn() -> DateTime<Utc>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self {
            source,
            queue,
            data: None,
            error: None,
            expanded: BTreeSet::new(),
            point: 0,
            pending: None,
            notice: None,
            focus_handle: cx.focus_handle(),
            clock,
            _loading: None,
        };
        view.refresh(cx);
        view
    }

    /// The queue the view shows.
    pub fn queue(&self) -> &str {
        &self.queue
    }

    /// The error that kept the queue from being read, if any.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// The lines the view shows now.
    pub fn lines(&self) -> Vec<QueueLine> {
        match &self.data {
            Some(data) => queue_lines(data, (self.clock)(), &self.expanded),
            None => Vec::new(),
        }
    }

    /// `g`: reads the queue again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let loading = self.source.load(&self.queue, cx);
        self._loading = Some(cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let data = loading.await;
            this.update(cx, |this, cx| {
                match data {
                    Ok(data) => {
                        this.data = Some(data);
                        this.error = None;
                    }
                    Err(error) => this.error = Some(format!("{error:#}")),
                }
                let len = this.items().len();
                this.point = this.point.min(len.saturating_sub(1));
                if let Some(seq) = this.pending.take() {
                    this.apply_target(seq);
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Puts the point on the item `seq`. While the queue has not loaded the target waits for the
    /// load; an item the loaded list does not have leaves the point at the top and sets the
    /// notice `<queue>#<seq> is not in the queue`.
    pub fn point_at_item(&mut self, seq: u64, cx: &mut Context<Self>) {
        if self.data.is_some() {
            self.apply_target(seq);
        }
        // The load under way may still change the list, so it applies the target again.
        self.pending = Some(seq);
        cx.notify();
    }

    fn apply_target(&mut self, seq: u64) {
        match self.items().iter().position(|item| item.seq == seq) {
            Some(index) => {
                self.point = index;
                self.notice = None;
            }
            None => {
                self.point = 0;
                self.notice = Some(format!("{}#{seq} is not in the queue", self.queue));
            }
        }
    }

    /// What the view says besides its lines, e.g. that a target item is not in the queue.
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// The index of the item at point among the listed items.
    pub fn point(&self) -> usize {
        self.point
    }

    fn items(&self) -> Vec<&Item> {
        self.data.as_ref().map(ordered_items).unwrap_or_default()
    }

    /// The item the point is on.
    pub fn item_at_point(&self) -> Option<&Item> {
        self.items().get(self.point).copied()
    }

    /// `enter`: shows or hides every attempt's failure of the item at point.
    pub fn toggle_item(&mut self, cx: &mut Context<Self>) {
        let Some(seq) = self.item_at_point().map(|item| item.seq) else {
            return;
        };
        if !self.expanded.remove(&seq) {
            self.expanded.insert(seq);
        }
        cx.notify();
    }

    /// `n` and `p`: moves the point by `offset` items.
    pub fn move_point(&mut self, offset: isize, cx: &mut Context<Self>) {
        let last = self.items().len().saturating_sub(1);
        self.point = (self.point as isize + offset).clamp(0, last as isize) as usize;
        cx.notify();
    }

    fn item_ref(&self) -> Option<String> {
        self.item_at_point()
            .map(|item| format!("{}#{}", item.queue, item.seq))
    }

    /// `o`: asks to open the run of the claim of the item at point.
    pub fn open_run(&mut self, cx: &mut Context<Self>) {
        let run = self
            .item_at_point()
            .and_then(|item| item.claim.as_ref())
            .map(|claim| claim.run.clone());
        if let Some(run) = run {
            cx.emit(QueueViewEvent::OpenRun(run));
        }
    }
}

impl EventEmitter<()> for QueueView {}
impl EventEmitter<QueueViewEvent> for QueueView {}

impl Focusable for QueueView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for QueueView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let at_point = self.item_at_point().map(|item| item.seq);
        let mut lines: Vec<gpui::AnyElement> = vec![
            v_flex()
                .p_2()
                .border_b_1()
                .border_color(colors.border)
                .child(Label::new(format!("Queue {}", self.queue)).size(LabelSize::Large))
                .into_any_element(),
        ];
        let mut item_index = 0usize;
        for (index, line) in self.lines().into_iter().enumerate() {
            let element = match line {
                QueueLine::Header(text) => div()
                    .px_2()
                    .pt_2()
                    .child(Label::new(text).color(Color::Muted))
                    .into_any_element(),
                QueueLine::Item { seq, text, .. } => {
                    let at = item_index;
                    item_index += 1;
                    div()
                        .id(("queue-view-item", index))
                        .px_2()
                        .when(at_point == Some(seq), |element| {
                            element.bg(colors.element_selected)
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.point = at;
                            cx.notify();
                        }))
                        .child(Label::new(text))
                        .into_any_element()
                }
                QueueLine::Detail(text) => div()
                    .px_2()
                    .child(Label::new(text).color(Color::Error))
                    .into_any_element(),
            };
            lines.push(element);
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
            .id("queue-view")
            .key_context(QUEUE_VIEW_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| this.move_point(1, cx)))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.move_point(-1, cx)))
            .on_action(cx.listener(|this, _: &queue::ToggleItem, _, cx| this.toggle_item(cx)))
            .on_action(cx.listener(|this, _: &queue::OpenRun, _, cx| this.open_run(cx)))
            .on_action(cx.listener(|this, _: &queue::Refresh, _, cx| this.refresh(cx)))
            .on_action(cx.listener(|this, _: &queue::Push, _, cx| {
                cx.emit(QueueViewEvent::Push(this.queue.clone()));
            }))
            .on_action(cx.listener(|this, _: &queue::Requeue, _, cx| {
                if let Some(item) = this.item_ref() {
                    cx.emit(QueueViewEvent::Requeue(item));
                }
            }))
            .on_action(cx.listener(|this, _: &queue::Close, _, cx| {
                if let Some(item) = this.item_ref() {
                    cx.emit(QueueViewEvent::Close(item));
                }
            }))
            .size_full()
            .overflow_y_scroll()
            .children(lines)
    }
}

impl WorkspaceItem for QueueView {
    type Event = ();

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        format!("Queue {}", self.queue).into()
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::ListTree))
    }

    fn to_item_events(_event: &(), _f: &mut dyn FnMut(ItemEvent)) {}
}

/// Shows the view of `queue` in the workspace: its open view, read again, or a new item in the
/// active pane. `carry_out` handles what the view's keys ask for.
pub fn show_queue_view(
    queue: &str,
    source: Rc<dyn QueueSource>,
    clock: Rc<dyn Fn() -> DateTime<Utc>>,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let existing = workspace
        .items_of_type::<QueueView>(cx)
        .find(|view| view.read(cx).queue == queue);
    if let Some(view) = existing {
        view.update(cx, |view, cx| view.refresh(cx));
        workspace.activate_item(&view, true, true, window, cx);
        return;
    }
    let name = queue.to_string();
    let view = cx.new(|cx| QueueView::new(name, source, clock, cx));
    cx.subscribe_in(&view, window, crate::actions::carry_out_queue_event)
        .detach();
    workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
}

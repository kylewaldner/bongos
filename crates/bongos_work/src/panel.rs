//! The Work view (D23): one level of the task tree in a surface buffer on the left, with a
//! breadcrumb above it.
//! RET on a group drills in, RET on a leaf focuses it (like `task: focus`), `work: up` goes back,
//! and `work: toggle row` (`tab`) expands a row inline. The view is made only while `work.enabled`
//! is true (D18): [`init_surface`] makes it as the setting changes.
//!
//! The list is rebuilt from the snapshot whenever the store reports a change, so it shows what a
//! `Changed`, `NeedsYouChanged`, `LiveModesChanged` or `ChangedFilesChanged` event announced. What
//! each row says is decided in [`crate::view`].

use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;

use bongos_project_repo::RepositoryLocations;
use chrono::TimeDelta;
use gpui::{
    AnyElement, App, ClickEvent, Context, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, ScrollStrategy, Styled as _, Subscription, Task,
    UniformListScrollHandle, WeakEntity, Window, div, uniform_list,
};
use settings::{Settings as _, SettingsStore};
use ui::{
    Button, Clickable as _, Color, DotState, IconName, Label, LabelCommon as _, LabelSize,
    ProgressBar, StatusDot, StatusRow, h_flex, prelude::*, v_flex,
};
use workspace::Workspace;

use crate::actions::work;
use crate::commands::{ready, show_toast};
use crate::detail::TaskSectionsRegistry;
use crate::filters::{Filters, Saved, ViewMode};
use crate::registry::{GroupRecordCache, LiveModesRegistry, RowChipsRegistry};
use crate::view::{self, Inputs, Key, Level, Line, LineKind, RollupMarks};
use crate::{WorkSettings, WorkStore, WriteError};
use bongos_setup_model::RepositoryHealth;
use bongos_work_engine::group_settings::TaskGroupsSettings;
use bongos_work_model::Kind;

/// A number of days as a duration.
fn days(days: f64) -> TimeDelta {
    TimeDelta::try_milliseconds((days * 86_400_000.0) as i64).unwrap_or(TimeDelta::MAX)
}

/// The panel. One per workspace; every one shows the same global store.
pub struct WorkPanel {
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    scroll_handle: UniformListScrollHandle,
    /// The groups drilled into, from the top level down.
    path: Vec<Key>,
    expanded: HashSet<Key>,
    selected: Option<Key>,
    filters: Filters,
    view: ViewMode,
    /// What was last written to the key value store (D20).
    saved: Saved,
    /// Added to the clock, so a test can let days pass.
    clock_skew: TimeDelta,
    level: Level,
    /// Whether the store has a snapshot to show.
    loaded: bool,
    /// The projects of the record that are not open, as of the last read of the record.
    not_opened: Vec<view::NotOpened>,
    /// The read of the record in flight; replacing it drops a stale one.
    not_opened_read: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl WorkPanel {
    /// The id of the selected row when it is a task.
    pub(crate) fn task_at_selection(&self) -> Option<&str> {
        match &self.selected {
            Some(Key::Task(id)) => Some(id),
            _ => None,
        }
    }

    pub fn new(workspace: WeakEntity<Workspace>, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut subscriptions = Vec::new();
        let focus_handle = cx.focus_handle();
        if let Some(store) = WorkStore::global(cx) {
            subscriptions.push(cx.subscribe(&store, |this, _, _, cx| {
                this.rebuild(cx);
                this.read_not_opened(cx);
            }));
        }
        // Read once; the path and the expanded rows are checked against the tree when it loads.
        let saved = Saved::read(cx);
        let mut this = Self {
            workspace,
            focus_handle,
            scroll_handle: UniformListScrollHandle::new(),
            path: saved.path.clone(),
            expanded: saved.expanded.iter().cloned().collect(),
            selected: None,
            filters: saved.filters.clone(),
            view: saved.view,
            saved,
            clock_skew: TimeDelta::zero(),
            level: Level::default(),
            loaded: false,
            not_opened: Vec::new(),
            not_opened_read: Task::ready(()),
            _subscriptions: subscriptions,
        };
        this.rebuild(cx);
        this.read_not_opened(cx);
        this
    }

    /// Reads the record of projects on the background executor and shows the ones that are not
    /// open here in the Not opened group.
    fn read_not_opened(&mut self, cx: &mut Context<Self>) {
        let Some(store) = WorkStore::global(cx) else {
            return;
        };
        let (tree, enabled) = {
            let store = store.read(cx);
            (store.snapshot(), store.is_enabled())
        };
        let path = crate::projects_engine::locations_path(cx);
        let open_ids = crate::remove_commands::open_ids_of(tree.as_deref().filter(|_| enabled));
        let removing = crate::remove_commands::being_removed(cx);
        let have_tree = tree.is_some() && enabled;
        self.not_opened_read = cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    if !have_tree {
                        return Vec::new();
                    }
                    RepositoryLocations::load(path)
                        .map(|locations| {
                            crate::remove_commands::not_opened_of(&locations, &open_ids, &removing)
                        })
                        .unwrap_or_default()
                })
                .await;
            this.update(cx, |this, cx| {
                if this.not_opened != found {
                    this.not_opened = found;
                    this.rebuild(cx);
                }
            })
            .ok();
        });
    }

    /// What the view does when it is shown.
    pub(crate) fn shown(&mut self, cx: &mut Context<Self>) {
        self.rebuild(cx);
        self.read_not_opened(cx);
        self.refresh_changes(cx);
        cx.defer(crate::registry::view_opened);
    }

    /// Reads the store and builds the level again, keeping the selection when its row is still
    /// there.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let Some(store) = WorkStore::global(cx) else {
            self.loaded = false;
            self.level = Level::default();
            cx.notify();
            return;
        };
        let app: &App = cx;
        let settings = WorkSettings::get_global(app);
        let (fade, stale) = (
            days(settings.fade_after_days),
            days(settings.stale_after_days),
        );
        let now = chrono::Utc::now() + self.clock_skew;
        let level = {
            let store = store.read(app);
            match store.snapshot().filter(|_| store.is_enabled()) {
                Some(tree) => {
                    let live = |id: &str| LiveModesRegistry::live_modes(id, app);
                    let changed = |id: &str| store.changed_files(id);
                    let chips = |id: &str| RowChipsRegistry::chips(id, app);
                    let branches_on = TaskGroupsSettings::get_global(app).branches;
                    let group_records =
                        |id: &str| branches_on.then(|| GroupRecordCache::get(id, app));
                    let badges = |id: &str| RowChipsRegistry::badges(id, app);
                    let summaries = |id: &str| TaskSectionsRegistry::summaries(id, app);
                    let repositories: BTreeMap<String, RepositoryHealth> = store
                        .repository_overview()
                        .iter()
                        .map(|row| (row.name.clone(), row.checkout.clone()))
                        .collect();
                    Some(view::build(
                        &self.path,
                        &Inputs {
                            tree: &tree,
                            needs_you: store.needs_you(),
                            rebase: store.rebase_states(),
                            live_modes: &live,
                            row_chips: &chips,
                            group_records: &group_records,
                            row_badges: &badges,
                            task_summaries: &summaries,
                            changed_files: &changed,
                            now,
                            expanded: &self.expanded,
                            filters: &self.filters,
                            fade,
                            stale,
                            graph: self.view == ViewMode::Graph,
                            repositories: &repositories,
                        },
                    ))
                }
                None => None,
            }
        };
        self.loaded = level.is_some();
        self.level = level.unwrap_or_default();
        if self.loaded && self.level.path.is_empty() {
            view::add_not_opened(&mut self.level, &self.not_opened);
        }
        if self.loaded {
            // What no longer exists is dropped without a word.
            self.path = self.level.path.clone();
            if let Some(tree) = store.read(app).snapshot() {
                self.expanded.retain(|key| match key {
                    Key::Task(id) => tree.task_by_id(id).is_some(),
                    _ => false,
                });
            }
            self.persist(cx);
        }
        let rows = self.level.rows();
        if !self.selected.as_ref().is_some_and(|key| rows.contains(key)) {
            self.set_selected(rows.first().cloned(), cx);
        }
        self.scroll_to_selected();
        cx.notify();
    }

    /// Writes what changed since the last write (D20).
    fn persist(&mut self, cx: &App) {
        let now = Saved::new(&self.path, &self.expanded, &self.filters, self.view);
        if now != self.saved {
            now.write_changes(&self.saved, cx);
            self.saved = now;
        }
    }

    pub(crate) fn filters(&self) -> &Filters {
        &self.filters
    }

    pub(crate) fn set_todo_filter(&mut self, todo: Option<String>, cx: &mut Context<Self>) {
        self.filters.todo = todo;
        self.rebuild(cx);
    }

    pub(crate) fn set_kind_filter(&mut self, kind: Option<Kind>, cx: &mut Context<Self>) {
        self.filters.kind = kind;
        self.rebuild(cx);
    }

    /// `work: show stale`: opens or folds the Stale section of the top level.
    pub(crate) fn toggle_stale(&mut self, cx: &mut Context<Self>) {
        self.filters.show_stale = !self.filters.show_stale;
        self.rebuild(cx);
    }

    /// `work: show closed`: opens or folds the Closed section of the top level.
    pub(crate) fn toggle_closed(&mut self, cx: &mut Context<Self>) {
        self.filters.show_closed = !self.filters.show_closed;
        self.rebuild(cx);
    }

    /// `work: graph`: draws the group the panel is in as a graph, or lists it again. The reason
    /// it cannot, when it cannot.
    pub(crate) fn toggle_graph(&mut self, cx: &mut Context<Self>) -> Option<&'static str> {
        if self.view == ViewMode::Graph {
            self.view = ViewMode::List;
        } else if matches!(self.path.last(), Some(Key::Task(_))) {
            self.view = ViewMode::Graph;
        } else {
            return Some("The graph shows the tasks of one group; open a group first");
        }
        self.rebuild(cx);
        None
    }

    /// Lets time pass for the freshness of the rows.
    #[cfg(test)]
    pub(crate) fn skew_clock(&mut self, by: TimeDelta, cx: &mut Context<Self>) {
        self.clock_skew = by;
        self.rebuild(cx);
    }

    /// The titles of the dimmed rows.
    #[cfg(test)]
    pub(crate) fn faded_titles(&self) -> Vec<String> {
        self.level
            .lines
            .iter()
            .filter(|line| line.kind == LineKind::Title && line.faded)
            .map(|line| line.text.clone())
            .collect()
    }

    /// What the panel keeps between runs, as it stands now.
    #[cfg(test)]
    pub(crate) fn state(&self) -> Saved {
        Saved::new(&self.path, &self.expanded, &self.filters, self.view)
    }

    /// Whether the level is drawn as a graph.
    #[cfg(test)]
    pub(crate) fn shows_graph(&self) -> bool {
        self.level.graph
    }

    fn scroll_to_selected(&self) {
        let Some(selected) = &self.selected else {
            return;
        };
        if let Some(index) =
            self.level.lines.iter().position(|line| {
                line.kind == LineKind::Title && line.key.as_ref() == Some(selected)
            })
        {
            self.scroll_handle
                .scroll_to_item(index, ScrollStrategy::Center);
        }
    }

    /// Asks the store for fresh changed-file counts of the leaves shown.
    fn refresh_changes(&self, cx: &mut Context<Self>) {
        let Some(store) = WorkStore::global(cx) else {
            return;
        };
        let ids: Vec<String> = self
            .level
            .groups
            .iter()
            .filter_map(|(key, group)| match key {
                Key::Task(id) if !group => Some(id.clone()),
                _ => None,
            })
            .collect();
        store.update(cx, |store, cx| {
            for id in &ids {
                store.refresh_changed_files(id, cx);
            }
        });
    }

    /// The breadcrumb and every line of the level, one per line of text; the selected row is
    /// marked with `>`.
    pub fn view_text(&self) -> String {
        let mut text = self.level.breadcrumb();
        for line in &self.level.lines {
            let selected = line.kind == LineKind::Title && line.key == self.selected;
            text.push('\n');
            text.push_str(match (selected, line.faded) {
                (true, _) => ">",
                (false, true) => "~",
                (false, false) => " ",
            });
            text.push_str(&line.plain());
        }
        text.push('\n');
        text
    }

    /// The marks of the title lines of the level, one line of text per title that has a dot,
    /// a badge or a progress bar (none at all in a graph):
    ///
    /// `<title> | dot <state> | <badge labels, comma separated> | progress <done>/<total>`
    ///
    /// The state is `in-progress`, `needs-you`, `done` or `ring`, and each part that is absent
    /// reads `-` (`dot -`, `-`, `progress -`). Every line ends with a newline.
    pub fn marks_text(&self) -> String {
        let mut text = String::new();
        if self.level.graph {
            return text;
        }
        for line in &self.level.lines {
            let marked = line.dot.is_some() || !line.badges.is_empty() || line.progress.is_some();
            if line.kind != LineKind::Title || !marked {
                continue;
            }
            let dot = match line.dot {
                Some(DotState::InProgress) => "in-progress",
                Some(DotState::NeedsYou) => "needs-you",
                Some(DotState::Done) => "done",
                Some(DotState::Ring) => "ring",
                None => "-",
            };
            let badges = if line.badges.is_empty() {
                "-".to_string()
            } else {
                line.badges
                    .iter()
                    .map(|badge| badge.label().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let progress = match line.progress {
                Some((done, total)) => format!("{done}/{total}"),
                None => "-".to_string(),
            };
            text.push_str(&format!(
                "{} | dot {dot} | {badges} | progress {progress}\n",
                line.text
            ));
        }
        text
    }

    /// The text of every line of the level, without the breadcrumb.
    pub fn lines(&self) -> Vec<String> {
        self.level.lines.iter().map(Line::plain).collect()
    }

    /// The breadcrumb, such as `Work > Invoicing > Phase`.
    pub fn breadcrumb(&self) -> String {
        self.level.breadcrumb()
    }

    /// Goes into the group `key`.
    fn drill(&mut self, key: Key, cx: &mut Context<Self>) {
        self.path.push(key);
        self.set_selected(None, cx);
        self.rebuild(cx);
        self.refresh_changes(cx);
    }

    /// Shows the level `depth` keys down the path (0 is the top level).
    fn show_depth(&mut self, depth: usize, cx: &mut Context<Self>) {
        if depth >= self.path.len() {
            return;
        }
        let left = self.path[depth].clone();
        self.path.truncate(depth);
        self.set_selected(Some(left), cx);
        self.rebuild(cx);
        self.refresh_changes(cx);
    }

    /// `work: up`: the group the level is in becomes the level, with the group selected.
    pub fn up(&mut self, cx: &mut Context<Self>) {
        let depth = self.path.len();
        if depth > 0 {
            self.show_depth(depth - 1, cx);
        }
    }

    /// `work: toggle row`: expands the selected row, or folds it.
    pub fn toggle_row(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.selected.clone() else {
            return;
        };
        if matches!(key, Key::Section(_)) {
            self.activate_section(&key, cx);
            return;
        }
        if !self.expanded.remove(&key) {
            self.expanded.insert(key);
        }
        self.rebuild(cx);
    }

    /// Sets the selection and publishes its task, or `None` when it is not a task.
    fn set_selected(&mut self, key: Option<Key>, cx: &mut Context<Self>) {
        let task = match &key {
            Some(Key::Task(id)) => Some(id.clone()),
            _ => None,
        };
        self.selected = key;
        bongos_work_model::SelectedTask::set(task, cx);
    }

    fn select(&mut self, key: Key, cx: &mut Context<Self>) {
        self.set_selected(Some(key), cx);
        self.scroll_to_selected();
        cx.notify();
    }

    fn select_offset(&mut self, offset: isize, cx: &mut Context<Self>) {
        let rows = self.level.rows();
        if rows.is_empty() {
            return;
        }
        let current = self
            .selected
            .as_ref()
            .and_then(|key| rows.iter().position(|row| row == key));
        let next = match current {
            Some(index) => index.saturating_add_signed(offset).min(rows.len() - 1),
            None => 0,
        };
        self.select(rows[next].clone(), cx);
    }

    fn select_next(&mut self, _: &menu::SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.select_offset(1, cx);
    }

    fn select_previous(
        &mut self,
        _: &menu::SelectPrevious,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_offset(-1, cx);
    }

    fn select_first(&mut self, _: &menu::SelectFirst, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = self.level.rows().first() {
            self.select(key.clone(), cx);
        }
    }

    fn select_last(&mut self, _: &menu::SelectLast, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = self.level.rows().last() {
            self.select(key.clone(), cx);
        }
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = self.selected.clone() {
            self.activate(key, window, cx);
        }
    }

    /// RET on the heading of a section folds or opens it.
    fn activate_section(&mut self, key: &Key, cx: &mut Context<Self>) {
        match key {
            Key::Section(view::Section::Stale) => self.toggle_stale(cx),
            Key::Section(view::Section::Closed) => self.toggle_closed(cx),
            _ => {}
        }
    }

    /// RET on a row: a group is drilled into, a leaf is focused, a section is folded or opened.
    fn activate(&mut self, key: Key, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(key, Key::Section(_)) {
            self.activate_section(&key, cx);
            return;
        }
        if self.level.is_group(&key) {
            self.drill(key, cx);
            return;
        }
        if let Key::NotOpened(id) = key {
            let Some(workspace) = self.workspace.upgrade() else {
                return;
            };
            cx.defer_in(window, move |_, window, cx| {
                workspace.update(cx, |workspace, cx| {
                    crate::remove_commands::start(id, workspace, window, cx)
                });
            });
            return;
        }
        let Key::Task(id) = key else {
            return;
        };
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        // Deferred, so the workspace is free to be updated whatever called this.
        cx.defer_in(window, move |_, window, cx| {
            crate::graph::activate_task(&id, &workspace, window, cx);
        });
    }

    fn render_line(&self, index: usize, line: &Line, cx: &mut Context<Self>) -> AnyElement {
        let selected = line.key.is_some() && line.key == self.selected;
        let on_click = line.key.clone().map(|key| {
            let on_click: Box<dyn Fn(&ClickEvent, &mut Window, &mut App)> =
                Box::new(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    this.select(key.clone(), cx);
                    if event.click_count() >= 2 {
                        this.activate(key.clone(), window, cx);
                    }
                }));
            on_click
        });
        crate::graph::render_line(index, line, selected, self.level.graph, on_click, cx)
    }

    fn render_breadcrumb(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let last = self.level.crumbs.len().saturating_sub(1);
        let mut bar = h_flex().w_full().flex_wrap().gap_1().px_2().py_1();
        for (depth, crumb) in self.level.crumbs.iter().enumerate() {
            if depth > 0 {
                bar = bar.child(Label::new(">").size(LabelSize::Small).color(Color::Muted));
            }
            let mut button = Button::new(("work-crumb", depth), crumb.clone())
                .label_size(LabelSize::Small)
                .disabled(depth == last);
            if depth < last {
                // The crumb at `depth` is the level with `depth` keys of the path.
                button =
                    button.on_click(cx.listener(move |this, _, _, cx| this.show_depth(depth, cx)));
            }
            bar = bar.child(button);
        }
        bar
    }

    /// What the store says about old-format projects, above the list, with a button that hides
    /// the explanation.
    fn render_conversion_notice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let notice = WorkStore::global(cx)?.read(cx).conversion_notice()?;
        let mut column = v_flex().w_full().gap_1().px_2().py_1();
        for line in notice.lines() {
            column = column.child(
                Label::new(line)
                    .size(LabelSize::Small)
                    .color(Color::Warning),
            );
        }
        if notice.explanation.is_some() {
            column = column.child(
                Button::new("work-conversion-notice-dismiss", "Dismiss")
                    .label_size(LabelSize::Small)
                    .on_click(cx.listener(|_, _, _, cx| {
                        if let Some(store) = WorkStore::global(cx) {
                            store.update(cx, |store, cx| store.dismiss_conversion_notice(cx));
                        }
                        cx.notify();
                    })),
            );
        }
        Some(column.into_any_element())
    }

    fn message(&self, text: &'static str) -> AnyElement {
        div()
            .p_3()
            .child(Label::new(text).color(Color::Muted))
            .into_any_element()
    }
}

/// Width of the progress bar of a group row.
const PROGRESS_WIDTH: f32 = 48.;

/// The dot, or the disclosure triangle of a group, before a title.
fn leading_mark(line: &Line) -> Option<AnyElement> {
    if let Some(state) = line.dot {
        return Some(StatusDot::new(state).into_any_element());
    }
    line.disclosure.map(|open| {
        let icon = if open {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        };
        Icon::new(icon)
            .size(IconSize::XSmall)
            .color(Color::Muted)
            .into_any_element()
    })
}

/// What a title row shows at its end: the progress bar of a group, then the trailing text.
fn title_end(index: usize, line: &Line, quiet_color: Color, cx: &App) -> Option<AnyElement> {
    let show_text = !line.hide_trailing && !line.trailing.is_empty();
    if line.progress.is_none() && !show_text {
        return None;
    }
    let colors = cx.theme().colors();
    Some(
        h_flex()
            .flex_none()
            .gap_2()
            .when_some(line.progress, |this, (done, total)| {
                // The bar never draws less than a sliver, so an empty bar takes the track's color.
                let fill = if done == 0 {
                    colors.element_background
                } else {
                    cx.theme().status().success
                };
                this.child(
                    div().w(px(PROGRESS_WIDTH)).flex_none().child(
                        ProgressBar::new(
                            ("work-progress", index),
                            done as f32,
                            total.max(1) as f32,
                            cx,
                        )
                        .fg_color(fill)
                        .bg_color(colors.element_background),
                    ),
                )
            })
            .when(show_text, |this| {
                this.child(
                    Label::new(line.trailing.clone())
                        .size(LabelSize::Small)
                        .color(quiet_color),
                )
            })
            .into_any_element(),
    )
}

/// A title row of a list: dot or disclosure, goal, badges, progress and trailing text.
pub(crate) fn title_row(
    index: usize,
    line: &Line,
    selected: bool,
    quiet_color: Color,
    cx: &App,
) -> AnyElement {
    let mut row = StatusRow::new(line.text.clone())
        .badges(line.badges.clone())
        .selected(selected)
        .faded(line.faded);
    if let Some(leading) = leading_mark(line) {
        row = row.leading(leading);
    }
    if let Some(end) = title_end(index, line, quiet_color, cx) {
        row = row.end(end);
    }
    row.into_any_element()
}

/// The text of a detail line. A roll-up line is drawn in segments: the counts muted, `N blocked`
/// in the error color and `N needs you` in the warning color, then the rest. The segments always
/// add up to the text of the line.
pub(crate) fn detail_text(line: &Line, quiet_color: Color) -> AnyElement {
    let label = |text: String, color: Color| Label::new(text).size(LabelSize::Small).color(color);
    let plain = || {
        div()
            .min_w_0()
            .overflow_hidden()
            .child(label(line.text.clone(), quiet_color).truncate())
            .into_any_element()
    };
    let Some(marks) = &line.rollup else {
        return plain();
    };
    let Some(segments) = rollup_segments(&line.text, marks, quiet_color) else {
        return plain();
    };
    let last = segments.len() - 1;
    h_flex()
        .min_w_0()
        .overflow_hidden()
        .children(
            segments
                .into_iter()
                .enumerate()
                .map(|(index, (text, color))| {
                    let label = label(text, if line.faded { Color::Disabled } else { color });
                    if index == last {
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .child(label.truncate())
                            .into_any_element()
                    } else {
                        label.into_any_element()
                    }
                }),
        )
        .into_any_element()
}

/// The text an activity's detail line starts with, before its roll-up.
const ONEOFFS_PREFIX: &str = "one-offs, ";

/// Splits `text`, which starts with the roll-up `done/total`, its `, N blocked` and its
/// `, N needs you`, into colored pieces. `None` when the text does not have that shape.
fn rollup_segments(
    text: &str,
    marks: &RollupMarks,
    quiet_color: Color,
) -> Option<Vec<(String, Color)>> {
    let mut rest = text;
    let mut segments = Vec::new();
    if let Some(after) = rest.strip_prefix(ONEOFFS_PREFIX) {
        segments.push((ONEOFFS_PREFIX.to_string(), quiet_color));
        rest = after;
    }
    let progress = format!("{}/{}", marks.done, marks.total);
    let mut pieces = vec![(progress, quiet_color)];
    if marks.blocked > 0 {
        pieces.push((format!(", {} blocked", marks.blocked), Color::Error));
    }
    if marks.needs_you > 0 {
        pieces.push((format!(", {} needs you", marks.needs_you), Color::Warning));
    }
    for (piece, color) in pieces {
        rest = rest.strip_prefix(piece.as_str())?;
        segments.push((piece, color));
    }
    if !rest.is_empty() {
        segments.push((rest.to_string(), quiet_color));
    }
    Some(segments)
}

impl Render for WorkPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = if !self.loaded {
            self.message("The Work tree is not loaded")
        } else if self.level.lines.is_empty() {
            self.message("Nothing here yet")
        } else {
            uniform_list(
                "work-lines",
                self.level.lines.len(),
                cx.processor(|this, range: std::ops::Range<usize>, _window, cx| {
                    let lines: Vec<(usize, Line)> = range
                        .filter_map(|index| Some((index, this.level.lines.get(index)?.clone())))
                        .collect();
                    lines
                        .into_iter()
                        .map(|(index, line)| this.render_line(index, &line, cx))
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(&self.scroll_handle)
            .flex_1()
            .into_any_element()
        };
        v_flex()
            .id("work-panel")
            .key_context({
                let mut context = gpui::KeyContext::new_with_defaults();
                bongos_buffers_core::modes::apply(
                    &mut context,
                    &bongos_buffers_model::ModeName::new(crate::surface::WORK_MODE),
                    &[],
                );
                context
            })
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::confirm))
            .size_full()
            .child(self.render_breadcrumb(cx))
            .children(self.render_conversion_notice(cx))
            .child(body)
    }
}

impl Focusable for WorkPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// A view's answer to "which task is at point": the task id, if the view has focus and a task
/// selected.
pub type TaskAtPointProvider = Rc<dyn Fn(&Workspace, &Window, &App) -> Option<String>>;

#[derive(Default)]
struct TaskAtPointProviders(Vec<TaskAtPointProvider>);

impl gpui::Global for TaskAtPointProviders {}

/// Registers `provider`, asked by [`task_at_point`] after the Work panel and before the focused
/// task, in the order registered.
pub fn set_task_at_point_provider(cx: &mut App, provider: TaskAtPointProvider) {
    cx.default_global::<TaskAtPointProviders>().0.push(provider);
}

/// The task id a command acts on without asking: the task of the details tab while it has
/// focus, else the selected row of the Work panel while the panel has focus and the row is a
/// task, else the focused task when it names a task in the tree.
pub fn task_at_point(workspace: &Workspace, window: &Window, cx: &App) -> Option<String> {
    let tree = WorkStore::global(cx)?.read(cx).snapshot()?;
    let in_details = workspace
        .active_item_as::<crate::TaskDetailView>(cx)
        .filter(|view| view.focus_handle(cx).contains_focused(window, cx))
        .map(|view| view.read(cx).task_id().to_string())
        .filter(|id| tree.task_by_id(id).is_some());
    if in_details.is_some() {
        return in_details;
    }
    let selected = work_view(workspace, cx)
        .filter(|panel| panel.focus_handle(cx).contains_focused(window, cx))
        .and_then(|panel| panel.read(cx).task_at_selection().map(str::to_string));
    selected
        .or_else(|| {
            let providers = cx.try_global::<TaskAtPointProviders>()?;
            providers
                .0
                .iter()
                .find_map(|provider| provider(workspace, window, cx))
        })
        .filter(|id| tree.task_by_id(id).is_some())
        .or_else(|| crate::focused(&tree, cx))
        .filter(|id| tree.task_by_id(id).is_some())
}

/// Makes the Work view a surface buffer (hidden) in `workspace` while `work.enabled` is true,
/// now and whenever the settings change (D18).
pub fn init_surface(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    sync_surface(workspace, window, cx);
    cx.observe_global_in::<SettingsStore>(window, |workspace, window, cx| {
        sync_surface(workspace, window, cx)
    })
    .detach();
}

fn sync_surface(_: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    // Registered again when the width setting changed.
    crate::surface::register_work_surface(cx);
    if WorkSettings::get_global(cx).enabled {
        let this = cx.entity();
        window.defer(cx, move |window, cx| {
            bongos_buffers_core::surface::create_hidden(&this, window, cx)
        });
    }
}

pub fn register(workspace: &mut Workspace) {
    workspace
        .register_action(|w, _: &work::Show, window, cx| show_work(w, window, cx))
        .register_action(|w, _: &work::Up, _, cx| with_panel(w, cx, |panel, cx| panel.up(cx)))
        .register_action(|w, _: &work::ToggleRow, _, cx| {
            with_panel(w, cx, |panel, cx| panel.toggle_row(cx))
        });
    #[cfg(debug_assertions)]
    workspace.register_action(|w, _: &work::DumpView, _, cx| dump_view(w, cx));
}

/// The Work view of `workspace`: its surface, shown or hidden.
pub(crate) fn work_view(workspace: &Workspace, cx: &App) -> Option<gpui::Entity<WorkPanel>> {
    workspace::buffers::surface::<WorkPanel>(workspace, cx)
}

/// `work: show`: shows the Work view in a window on the left.
fn show_work(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let enabled = WorkStore::global(cx).is_some_and(|store| store.read(cx).is_enabled());
    if !enabled {
        show_toast(workspace, WriteError::Off.to_string(), cx);
        return;
    }
    workspace::buffers::show_surface::<WorkPanel>(workspace, true, window, cx);
}

/// Runs `then` on the panel once the store is on and loaded; otherwise a toast says why.
pub(crate) fn with_panel(
    workspace: &mut Workspace,
    cx: &mut Context<Workspace>,
    then: impl FnOnce(&mut WorkPanel, &mut Context<WorkPanel>),
) {
    if ready(workspace, cx).is_none() {
        return;
    }
    match work_view(workspace, cx) {
        Some(panel) => panel.update(cx, then),
        None => show_toast(workspace, "The Work view is not open".to_string(), cx),
    }
}

/// The file `work: dump view` writes in the logs directory.
#[cfg(debug_assertions)]
pub(crate) const DUMP_FILE: &str = "work-view.txt";

/// The file beside [`DUMP_FILE`] with the marks of the rows.
#[cfg(debug_assertions)]
pub(crate) const MARKS_FILE: &str = "work-marks.txt";

/// Writes `text` to [`DUMP_FILE`] in `logs_dir` and returns the path.
#[cfg(debug_assertions)]
pub(crate) fn write_view(
    text: &str,
    logs_dir: &std::path::Path,
) -> anyhow::Result<std::path::PathBuf> {
    std::fs::create_dir_all(logs_dir)?;
    let path = logs_dir.join(DUMP_FILE);
    std::fs::write(&path, text)?;
    Ok(path)
}

/// Writes `text` to [`MARKS_FILE`] in `logs_dir` and returns the path.
#[cfg(debug_assertions)]
pub(crate) fn write_marks(
    text: &str,
    logs_dir: &std::path::Path,
) -> anyhow::Result<std::path::PathBuf> {
    std::fs::create_dir_all(logs_dir)?;
    let path = logs_dir.join(MARKS_FILE);
    std::fs::write(&path, text)?;
    Ok(path)
}

#[cfg(debug_assertions)]
fn dump_view(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    if ready(workspace, cx).is_none() {
        return;
    }
    let Some(panel) = work_view(workspace, cx) else {
        show_toast(workspace, "The Work view is not open".to_string(), cx);
        return;
    };
    let (text, marks) = {
        let panel = panel.read(cx);
        (panel.view_text(), panel.marks_text())
    };
    let written = write_view(&text, paths::logs_dir())
        .and_then(|path| write_marks(&marks, paths::logs_dir()).map(|_| path));
    let message = match written {
        Ok(path) => format!("Wrote {}", path.display()),
        Err(error) => format!("Could not write the Work view: {error}"),
    };
    show_toast(workspace, message, cx);
}

#[cfg(test)]
mod rollup_segment_tests {
    use super::*;

    fn marks(done: usize, total: usize, blocked: usize, needs_you: usize) -> RollupMarks {
        RollupMarks {
            done,
            total,
            blocked,
            needs_you,
        }
    }

    #[test]
    fn colors_blocked_and_needs_you_and_keeps_the_text() {
        let text = "2/5, 1 blocked, 3 needs you · LIN-1";
        let segments = rollup_segments(text, &marks(2, 5, 1, 3), Color::Muted).unwrap();
        assert_eq!(
            segments,
            vec![
                ("2/5".to_string(), Color::Muted),
                (", 1 blocked".to_string(), Color::Error),
                (", 3 needs you".to_string(), Color::Warning),
                (" · LIN-1".to_string(), Color::Muted),
            ]
        );
        let joined: String = segments.into_iter().map(|(text, _)| text).collect();
        assert_eq!(joined, text);
    }

    #[test]
    fn handles_the_one_offs_prefix() {
        let text = "one-offs, 0/2, 2 blocked";
        let segments = rollup_segments(text, &marks(0, 2, 2, 0), Color::Muted).unwrap();
        assert_eq!(segments[0], ("one-offs, ".to_string(), Color::Muted));
        assert_eq!(segments[2], (", 2 blocked".to_string(), Color::Error));
        let joined: String = segments.into_iter().map(|(text, _)| text).collect();
        assert_eq!(joined, text);
    }

    #[test]
    fn falls_back_when_the_text_does_not_match() {
        assert!(rollup_segments("other", &marks(1, 2, 0, 0), Color::Muted).is_none());
    }
}

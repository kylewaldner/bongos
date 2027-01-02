//! The model of one project's runners buffer: it reads the project's records, keeps the view
//! settings, the fold set, the window offset and the last page, and writes the page into the
//! buffer every view of the project shows.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use bongos_runners_model::{
    ChartRun, ChartSettings, Header, NO_TASK_GROUP, Page, RowKey, ViewState, collect_with, page,
};
use bongos_unattended_model::ledger::JobRow;
use futures::StreamExt as _;
use gpui::{App, AppContext as _, Context, Entity, Task, WeakEntity};
use language::Buffer;
use settings::{Settings as _, SettingsStore};

use crate::clock::Clock;
use crate::runners_settings::RunnersSettings;
use crate::source::{self, LastGood, RunnersSource};
use crate::view::RunnersView;

#[path = "remote.rs"]
mod remote;
#[path = "stale.rs"]
mod stale;
#[path = "tick.rs"]
mod tick;

pub use remote::RemoteFacts;
#[cfg(test)]
pub(crate) use remote::refreshed;
pub(crate) use remote::{init as init_remote, read_ledgers_of, remote_facts_of};
pub use tick::TICK;

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
/// The width the page is laid out at before a view has measured its own.
pub const DEFAULT_WIDTH: usize = 100;

/// One project's chart: its records, its settings in force and its text.
pub struct RunnersModel {
    slug: String,
    source: Rc<dyn RunnersSource>,
    clock: Clock,
    buffer: Entity<Buffer>,
    settings: ChartSettings,
    /// The keys of the project's `[runners]` table whose values were refused.
    problems: Vec<String>,
    folded: HashSet<String>,
    /// How far the window ends before now, in minutes; 0 follows now.
    offset_minutes: u32,
    /// The span the user zoomed to; `None` shows the span of the settings.
    span_minutes: Option<u32>,
    width: usize,
    last: LastGood,
    header: Header,
    page: Page,
    /// The runs the last page was laid out from.
    runs: Vec<ChartRun>,
    redraws: usize,
    redraw_pending: bool,
    /// The views of the buffer, told the old page before its text is replaced.
    views: Vec<WeakEntity<RunnersView>>,
    _redraw: Task<()>,
    ticker: tick::Ticker,
    remote: remote::RemoteReads,
    _changes: Option<Task<()>>,
    _dry: Option<Task<()>>,
    _subscriptions: Vec<gpui::Subscription>,
}

impl RunnersModel {
    /// The model of project `slug`, reading `source` on `clock`; it draws its first page at once.
    pub fn new(
        slug: &str,
        source: Rc<dyn RunnersSource>,
        clock: Clock,
        cx: &mut Context<Self>,
    ) -> Self {
        let buffer = cx.new(|cx| Buffer::local("", cx));
        let subscriptions = vec![
            cx.observe_global::<bongos_workflow::present::status_item::Revision>(|this, cx| {
                this.request_redraw(cx)
            }),
            cx.observe_global::<bongos_lanes::github_host::HostedViews>(|this, cx| {
                this.request_redraw(cx)
            }),
            cx.observe_global::<SettingsStore>(|this, cx| {
                if this.resolve_settings(cx) {
                    this.request_redraw(cx)
                }
            }),
        ];
        let changes = source.lanes().changes().map(|mut changes| {
            cx.spawn(async move |this: WeakEntity<Self>, cx| {
                while changes.next().await.is_some() {
                    // Changes that came meanwhile are read by the same redraw.
                    while changes.try_recv().is_ok() {}
                    let alive = this
                        .update(cx, |this, cx| {
                            this.start_dry_run(cx);
                            this.request_redraw(cx);
                        })
                        .is_ok();
                    if !alive {
                        break;
                    }
                }
            })
        });
        let mut this = Self {
            slug: slug.to_string(),
            source,
            clock,
            buffer,
            settings: ChartSettings::DEFAULT,
            problems: Vec::new(),
            folded: HashSet::new(),
            offset_minutes: 0,
            span_minutes: None,
            width: DEFAULT_WIDTH,
            last: LastGood::default(),
            header: Header::default(),
            page: Page::default(),
            runs: Vec::new(),
            redraws: 0,
            redraw_pending: false,
            views: Vec::new(),
            _redraw: Task::ready(()),
            ticker: tick::Ticker::default(),
            remote: remote::RemoteReads::default(),
            _changes: changes,
            _dry: None,
            _subscriptions: subscriptions,
        };
        this.resolve_settings(cx);
        this.redraw(cx);
        this.start_dry_run(cx);
        this.read_remote(cx);
        this
    }

    /// The project's slug.
    pub fn slug(&self) -> &str {
        &self.slug
    }

    /// The buffer the page is written into.
    pub fn buffer(&self) -> &Entity<Buffer> {
        &self.buffer
    }

    /// The page drawn last.
    pub fn page(&self) -> &Page {
        &self.page
    }

    /// The header figures of the page drawn last.
    pub fn header(&self) -> &Header {
        &self.header
    }

    /// The run drawn on the row `key`, `None` for a heading or a run no longer drawn.
    pub fn run_of(&self, key: &RowKey) -> Option<&ChartRun> {
        let run = key.run.as_ref()?;
        self.runs.iter().find(|other| {
            other.key == *run && other.task.as_deref().unwrap_or(NO_TASK_GROUP) == key.task
        })
    }

    /// The records the project's chart is read from.
    pub(crate) fn source(&self) -> &Rc<dyn RunnersSource> {
        &self.source
    }

    /// The ledger rows of the last good read.
    pub(crate) fn ledger_rows(&self) -> &[JobRow] {
        &self.last.jobs
    }

    /// The settings in force.
    pub fn settings(&self) -> ChartSettings {
        self.settings
    }

    /// How many times the page was drawn.
    pub fn redraws(&self) -> usize {
        self.redraws
    }

    /// The text of the page drawn last.
    pub fn text(&self) -> String {
        self.page.lines.join("\n")
    }

    /// Tells `view` the old page before each replace of the text, so it keeps its places.
    pub(crate) fn add_view(&mut self, view: WeakEntity<RunnersView>) {
        self.views.push(view);
    }

    /// How many minutes the window spans.
    pub fn span_minutes(&self) -> u32 {
        self.window().span_minutes
    }

    /// How far the window ends before now, in minutes; 0 follows now.
    pub fn offset_minutes(&self) -> u32 {
        self.offset_minutes
    }

    /// Whether the window follows now.
    pub fn following(&self) -> bool {
        self.offset_minutes == 0
    }

    /// The task ids of the folded groups.
    pub fn folded(&self) -> &HashSet<String> {
        &self.folded
    }

    /// The window as a view state with no folds.
    fn window(&self) -> ViewState {
        ViewState {
            offset_minutes: self.offset_minutes,
            ..ViewState::new(self.span_minutes.unwrap_or(self.settings.window_minutes))
        }
    }

    fn set_window(&mut self, window: ViewState, cx: &mut Context<Self>) {
        self.span_minutes = Some(window.span_minutes);
        self.offset_minutes = window.offset_minutes;
        self.redraw(cx);
    }

    /// Halves the span, down to 5 minutes.
    pub fn zoom_in(&mut self, cx: &mut Context<Self>) {
        self.set_window(self.window().zoom_in(), cx);
    }

    /// Doubles the span, up to 7 days.
    pub fn zoom_out(&mut self, cx: &mut Context<Self>) {
        self.set_window(self.window().zoom_out(), cx);
    }

    /// Moves the window back in time by half a span.
    pub fn scroll_back(&mut self, cx: &mut Context<Self>) {
        self.set_window(self.window().scroll_back(), cx);
    }

    /// Moves the window forward by half a span; it stops at following now.
    pub fn scroll_forward(&mut self, cx: &mut Context<Self>) {
        self.set_window(self.window().scroll_forward(), cx);
    }

    /// Returns the window to now and follows it.
    pub fn follow_now(&mut self, cx: &mut Context<Self>) {
        self.set_window(self.window().follow(), cx);
    }

    /// Folds the group of `task` when open, opens it when folded.
    pub fn toggle_fold(&mut self, task: &str, cx: &mut Context<Self>) {
        if !self.folded.remove(task) {
            self.folded.insert(task.to_string());
        }
        self.redraw(cx);
    }

    /// Folds every group, or opens every group when all are folded.
    pub fn cycle_groups(&mut self, cx: &mut Context<Self>) {
        let tasks: HashSet<String> = self
            .page
            .keys
            .iter()
            .flatten()
            .map(|key| key.task.clone())
            .collect();
        if tasks.iter().all(|task| self.folded.contains(task)) {
            self.folded.clear();
        } else {
            self.folded.extend(tasks);
        }
        self.redraw(cx);
    }

    /// The width the page is laid out at, in columns.
    pub fn width(&self) -> usize {
        self.width
    }

    /// Lays the page out at `width` columns from now on.
    pub fn set_width(&mut self, width: usize, cx: &mut Context<Self>) {
        let width = width.max(1);
        if width != self.width {
            self.width = width;
            self.request_redraw(cx);
        }
    }

    /// Resolves the user's settings and the project's table; true when what is in force changed.
    fn resolve_settings(&mut self, cx: &App) -> bool {
        let user = RunnersSettings::try_get(cx)
            .map(|settings| settings.user)
            .unwrap_or_default();
        let table = source::project_table(&self.slug, cx);
        let resolved = ChartSettings::resolve(&user, table.as_ref());
        let changed = resolved.settings != self.settings || resolved.problems != self.problems;
        self.settings = resolved.settings;
        self.problems = resolved.problems;
        changed
    }

    /// Asks for a redraw; every request made before it runs is served by one redraw.
    pub fn request_redraw(&mut self, cx: &mut Context<Self>) {
        if self.redraw_pending {
            return;
        }
        self.redraw_pending = true;
        self._redraw = cx.spawn(async move |this, cx| {
            this.update(cx, |this, cx| this.redraw(cx)).ok();
        });
    }

    fn start_dry_run(&mut self, cx: &mut Context<Self>) {
        let Some(task) = self.source.lanes().dry_run(cx) else {
            return;
        };
        self._dry = Some(cx.spawn(async move |this, cx| {
            let dry = task.await;
            this.update(cx, |this, cx| {
                match dry {
                    Ok(dry) => this.last.dry = Some(dry),
                    Err(error) => log::warn!("runners: the dry run failed: {error:#}"),
                }
                this.request_redraw(cx);
            })
            .ok();
        }));
    }

    /// The oldest start a read keeps: the window, the keep time and an hour more, before now.
    fn since_ms(&self) -> i64 {
        self.clock.now_ms()
            - (i64::from(self.span_minutes()) + i64::from(self.offset_minutes)) * MINUTE_MS
            - i64::from(self.settings.keep_finished_minutes) * MINUTE_MS
            - HOUR_MS
    }

    /// Reads the records again and lays the page out; the buffer's text is replaced only when the
    /// page changed.
    pub fn redraw(&mut self, cx: &mut Context<Self>) {
        self.redraw_pending = false;
        self._redraw = Task::ready(());
        let now = self.clock.now_ms();
        let settings = self.settings;
        let since = self.since_ms();
        let mut read = source::read(&self.slug, &*self.source, &mut self.last, since, now, cx);
        let facts = self.source.remote_facts();
        let stale_after_seconds = stale::apply(
            &self.remote,
            facts,
            stale::refresh_interval_seconds(cx),
            stale::refresh_note(facts, &*self.source, now, cx),
            now,
            &mut read.inputs,
            &mut read.header,
        );
        let mut header = read.header;
        if !self.problems.is_empty() {
            let refused = format!(
                "project.toml [runners]: bad {}; using the user setting",
                self.problems.join(", ")
            );
            header.error = Some(match header.error.take() {
                Some(error) => format!("{error}; {refused}"),
                None => refused,
            });
        }
        header.not_following_until = (self.offset_minutes > 0).then(|| {
            let end = now - i64::from(self.offset_minutes) * MINUTE_MS;
            clock_time(end, self.clock.utc_offset_minutes(end))
        });
        let runs = collect_with(&read.inputs, &settings, now, stale_after_seconds);
        header.skew_seconds = bongos_runners_model::skew_seconds(&read.inputs)
            .filter(|seconds| *seconds > i64::from(settings.skew_tolerance_seconds));
        if settings.fold_finished_groups {
            // Groups whose runs all ended start folded, once.
            for run in &runs {
                let task = run
                    .task
                    .clone()
                    .unwrap_or_else(|| bongos_runners_model::NO_TASK_GROUP.to_string());
                let live = runs
                    .iter()
                    .any(|other| other.task == run.task && other.state.is_live());
                if !live && !self.page.keys.iter().flatten().any(|key| key.task == task) {
                    self.folded.insert(task);
                }
            }
        }
        let view = ViewState {
            folded: self.folded.clone(),
            titles: read
                .inputs
                .goals
                .iter()
                .map(|(task, title)| (task.clone(), title.clone()))
                .collect::<HashMap<_, _>>(),
            utc_offset_minutes: self.clock.utc_offset_minutes(now),
            ..self.window()
        };
        let page = page(&runs, &header, &view, self.width, now);
        self.header = header;
        self.runs = runs;
        self.redraws += 1;
        if page != self.page {
            let text = page.lines.join("\n");
            let old = std::mem::replace(&mut self.page, page);
            self.views.retain(|view| view.upgrade().is_some());
            for view in self.views.clone() {
                view.update(cx, |view, cx| view.remember(&old, cx)).ok();
            }
            self.buffer
                .update(cx, |buffer, cx| buffer.set_text(text, cx));
            cx.notify();
        }
    }
}

/// `HH:MM` of the Unix milliseconds `at_ms` in a time zone `utc_offset_minutes` from UTC.
fn clock_time(at_ms: i64, utc_offset_minutes: i32) -> String {
    let minutes = (at_ms.div_euclid(MINUTE_MS) + i64::from(utc_offset_minutes)).rem_euclid(1440);
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

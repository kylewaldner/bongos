//! The search engine of quick project search, also behind find in files.
//!
//! [`search`] turns an [`EngineRequest`] into a project search and streams its matches as rows,
//! one batch per file, while the search runs. Next to the rows it returns a [`Collector`] that
//! records every match as it arrives, so that the whole search (what was found so far and the
//! part still running) can be handed over to a project search item with
//! [`Collector::take_handoff`] instead of searching again.
//!
//! The pass ends, and Zed's search with it, when its [`Cancel`] is set, when the receiver is
//! gone, or when every file has been searched. A hand-off ends the pass too, but moves Zed's
//! search out first, so it keeps running for its new owner. Nothing is written anywhere.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use bongos_minibuffer::Candidate;
use bongos_minibuffer_model::Cancel;
use bongos_navigation_model::quick::{self, QuickQuery};
use bongos_navigation_model::rows;
use futures::channel::mpsc;
use futures::{FutureExt as _, select_biased};
use gpui::{App, AsyncApp, Entity, SharedString};
use language::{Bias, Buffer, Point};
use project::Project;
use project::project_search::SearchResults;
use project::search::{SearchQuery, SearchResult};
use search::project_search::{HandedOver, split_glob_patterns};
use text::{Anchor, ToPoint as _};
use util::paths::{PathMatcher, PathStyle};

/// Rows sent at most for one query; the matches past it are counted in a last [`QuickRow::More`].
pub const MAX_ROWS: usize = 2_000;
/// Characters of a line kept around its match.
pub const SNIPPET_CHARS: usize = 200;
/// Batches the receiver may hold before the search waits for it.
pub(crate) const BATCHES_IN_FLIGHT: usize = 16;

/// The matches of one search, grouped by buffer, in result order.
pub type Matches = Vec<(Entity<Buffer>, Vec<Range<Anchor>>)>;

/// What to search for, and where.
#[derive(Clone, Debug, Default)]
pub struct EngineRequest {
    /// The text (or pattern, with `regex`) to find. Empty finds nothing.
    pub text: String,
    pub regex: bool,
    /// Whether the search is case sensitive, smart case already applied.
    pub case_sensitive: bool,
    pub whole_word: bool,
    /// Include globs, as project paths. Empty includes every file.
    pub include: Vec<String>,
    /// Exclude globs, as project paths.
    pub exclude: Vec<String>,
    /// The only buffers searched, when set.
    pub buffers: Option<Vec<Entity<Buffer>>>,
}

impl EngineRequest {
    /// The request for `query`. Its comma-separated patterns are split, and its directory narrows
    /// the include patterns (every file under it when there are none). `buffers` are searched
    /// alone when the query is limited to open buffers.
    pub fn from_query(query: &QuickQuery, buffers: Vec<Entity<Buffer>>) -> Self {
        let include = patterns(&query.include);
        let include_refs: Vec<&str> = include.iter().map(String::as_str).collect();
        Self {
            text: query.text.clone(),
            regex: query.regex,
            case_sensitive: query.case_for_search(),
            whole_word: query.whole_word,
            include: quick::dir_globs(query.dir.as_deref(), &[], &include_refs),
            exclude: patterns(&query.exclude),
            buffers: query.open_buffers.then_some(buffers),
        }
    }

    /// The project search for this request, or the reason there is none.
    pub(crate) fn query(
        &self,
        full_paths: bool,
        path_style: PathStyle,
    ) -> Result<SearchQuery, SharedString> {
        let include = PathMatcher::new(self.include.clone(), path_style)
            .map_err(|error| SharedString::from(format!("Invalid glob: {error}")))?;
        let exclude = PathMatcher::new(self.exclude.clone(), path_style)
            .map_err(|error| SharedString::from(format!("Invalid glob: {error}")))?;
        if self.regex {
            SearchQuery::regex(
                &self.text,
                self.whole_word,
                self.case_sensitive,
                false,
                false,
                include,
                exclude,
                full_paths,
                self.buffers.clone(),
            )
            .map_err(|error| format!("Invalid regexp: {error}").into())
        } else {
            SearchQuery::text(
                &self.text,
                self.whole_word,
                self.case_sensitive,
                false,
                include,
                exclude,
                full_paths,
                self.buffers.clone(),
            )
            .map_err(|error| format!("Invalid search: {error}").into())
        }
    }
}

/// The comma-separated globs of `text`, trimmed, without empty ones.
fn patterns(text: &str) -> Vec<String> {
    split_glob_patterns(text)
        .into_iter()
        .map(str::trim)
        .filter(|pattern| !pattern.is_empty())
        .map(str::to_string)
        .collect()
}

/// The value of a result row.
#[derive(Clone, Debug)]
pub enum QuickRow {
    /// One match: its buffer, its range and its 1-based line.
    Match {
        buffer: Entity<Buffer>,
        range: Range<Anchor>,
        line: u32,
    },
    /// The matches past [`MAX_ROWS`], which are not shown. `at_least` is set when Zed's search
    /// hit its own cap, so `count` is a floor.
    More { count: usize, at_least: bool },
}

/// The text of the [`QuickRow::More`] row.
pub(crate) fn more_label(count: usize, at_least: bool) -> String {
    let plus = if at_least { "+" } else { "" };
    format!("{count}{plus} more matches: RET opens them all")
}

/// Where a search stands, for the session's status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuickStatus {
    /// The search runs; rows may still come.
    Searching,
    /// The search ended (or never started, for empty text).
    Done,
    /// No search was started: the request is not valid (`Invalid regexp: <reason>`).
    Invalid(SharedString),
}

impl QuickStatus {
    /// The text shown after the input.
    pub fn label(&self) -> SharedString {
        match self {
            QuickStatus::Searching => "searching".into(),
            QuickStatus::Done => SharedString::default(),
            QuickStatus::Invalid(reason) => reason.clone(),
        }
    }
}

/// Reports the status of one search. It is never called once the search's [`Cancel`] is set or
/// its receiver is gone, and never from inside `search` itself (the first report is deferred).
pub type StatusHandler = Rc<dyn Fn(QuickStatus, &mut App)>;

/// A whole search handed over: what it found so far and, while it runs, the rest of it.
pub struct Handoff {
    /// The query the matches answer.
    pub query: SearchQuery,
    /// Every match recorded so far, shown as a row or not.
    pub matches: Matches,
    /// The rest of the search when it still runs; `None` when it has ended.
    pub rest: Option<SearchResults<SearchResult>>,
    /// Whether Zed's search hit its cap of matches.
    pub limit_reached: bool,
}

impl From<Handoff> for HandedOver {
    fn from(handoff: Handoff) -> Self {
        HandedOver {
            query: handoff.query,
            matches: handoff.matches,
            rest: handoff.rest,
            limit_reached: handoff.limit_reached,
        }
    }
}

/// Where Zed's search behind a collector stands.
enum Live {
    /// No search was started (empty text or an invalid request).
    None,
    /// The search runs. The collector holds it, and a clone of its receiver, so that a hand-off
    /// can move both out.
    Running(SearchResults<SearchResult>),
    /// Every result has arrived.
    Ended,
    /// The pass ended before the search did, which stopped it.
    Dropped,
    /// The search was handed over.
    HandedOver,
}

/// Everything one pass's search found, as it arrives. Rows stop at [`MAX_ROWS`]; recording does
/// not. The collector holds Zed's search, so the search dies with the pass (when the pass ends
/// early, or when the last holder drops the collector) unless it was handed over.
pub struct Collector {
    state: RefCell<Recorded>,
    /// Set by a hand-off: it wakes the row loop and ends it.
    stop: Cancel,
}

struct Recorded {
    query: Option<SearchQuery>,
    matches: Matches,
    match_count: usize,
    limit_reached: bool,
    live: Live,
}

impl Collector {
    fn new(query: Option<SearchQuery>, live: Live) -> Rc<Self> {
        Rc::new(Self {
            state: RefCell::new(Recorded {
                query,
                matches: Vec::new(),
                match_count: 0,
                limit_reached: false,
                live,
            }),
            stop: Cancel::new(),
        })
    }

    /// The matches recorded so far.
    pub fn match_count(&self) -> usize {
        self.state.borrow().match_count
    }

    /// Whether Zed's search hit its cap of matches.
    pub fn limit_reached(&self) -> bool {
        self.state.borrow().limit_reached
    }

    /// Whether every result of the search has arrived.
    pub fn has_ended(&self) -> bool {
        matches!(self.state.borrow().live, Live::Ended)
    }

    /// The project search the matches answer, when one was started.
    pub fn query(&self) -> Option<SearchQuery> {
        self.state.borrow().query.clone()
    }

    /// Stops the row loop and moves the whole search out: the matches recorded so far and, when
    /// it still runs, the rest of it, which the row loop no longer reads. Ending the pass
    /// afterwards stops nothing that was handed over. `None` when no search was started, when the
    /// pass already stopped it, or when it was already handed over.
    pub fn take_handoff(&self) -> Option<Handoff> {
        let mut state = self.state.borrow_mut();
        if !matches!(state.live, Live::Running(_) | Live::Ended) {
            return None;
        }
        let query = state.query.clone()?;
        let rest = match std::mem::replace(&mut state.live, Live::HandedOver) {
            Live::Running(results) => Some(results),
            _ => None,
        };
        self.stop.cancel();
        Some(Handoff {
            query,
            matches: std::mem::take(&mut state.matches),
            rest,
            limit_reached: state.limit_reached,
        })
    }

    fn record(&self, buffer: &Entity<Buffer>, ranges: &[Range<Anchor>]) {
        let mut state = self.state.borrow_mut();
        state.match_count += ranges.len();
        state.matches.push((buffer.clone(), ranges.to_vec()));
    }

    fn set_limit_reached(&self) {
        self.state.borrow_mut().limit_reached = true;
    }

    fn set_ended(&self) {
        let mut state = self.state.borrow_mut();
        if matches!(state.live, Live::Running(_)) {
            state.live = Live::Ended;
        }
    }

    /// The pass is over: a search it still holds stops.
    fn release(&self) {
        let mut state = self.state.borrow_mut();
        if matches!(state.live, Live::Running(_)) {
            state.live = Live::Dropped;
        }
    }
}

/// Releases the collector's search when the row loop ends, however it ends.
struct ReleaseOnDrop(Rc<Collector>);

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        self.0.release();
    }
}

/// Starts the search for `request` at once and returns its rows as they are found, with the
/// collector of its matches: one batch per file, `path:line  snippet` rows with the match
/// highlighted, at most [`MAX_ROWS`] rows then one [`QuickRow::More`] row counting the rest.
/// `on_status` hears [`QuickStatus::Searching`] then [`QuickStatus::Done`] when the stream ends,
/// or only [`QuickStatus::Invalid`] (nothing is sent) or [`QuickStatus::Done`] (empty text) when
/// no search starts.
///
/// The search stops, dropping Zed's search, as soon as `cancel` is set; a dropped receiver is
/// noticed at the search's next result or its end. No row is sent once `cancel` is set.
pub fn search(
    project: &Entity<Project>,
    request: EngineRequest,
    cancel: Cancel,
    on_status: impl Fn(QuickStatus, &mut App) + 'static,
    cx: &mut App,
) -> (mpsc::Receiver<Vec<Candidate>>, Rc<Collector>) {
    let on_status: StatusHandler = Rc::new(on_status);
    if request.text.is_empty() {
        report_deferred(QuickStatus::Done, &cancel, &on_status, cx);
        return (
            mpsc::channel(BATCHES_IN_FLIGHT).1,
            Collector::new(None, Live::None),
        );
    }
    let (full_paths, path_style) = {
        let project = project.read(cx);
        (
            project.visible_worktrees(cx).nth(1).is_some(),
            project.path_style(cx),
        )
    };
    let query = match request.query(full_paths, path_style) {
        Ok(query) => query,
        Err(reason) => {
            report_deferred(QuickStatus::Invalid(reason), &cancel, &on_status, cx);
            return (
                mpsc::channel(BATCHES_IN_FLIGHT).1,
                Collector::new(None, Live::None),
            );
        }
    };
    report_deferred(QuickStatus::Searching, &cancel, &on_status, cx);
    let results = project.update(cx, |project, cx| project.search(query.clone(), cx));
    start_stream(results, query, cancel, full_paths, on_status, cx)
}

fn report_deferred(status: QuickStatus, cancel: &Cancel, on_status: &StatusHandler, cx: &mut App) {
    let cancel = cancel.clone();
    let on_status = on_status.clone();
    cx.defer(move |cx| {
        if !cancel.is_cancelled() {
            on_status(status, cx);
        }
    });
}

/// Streams the rows of `results`, the search for `query`, and records its matches.
pub(crate) fn start_stream(
    results: SearchResults<SearchResult>,
    query: SearchQuery,
    cancel: Cancel,
    full_paths: bool,
    on_status: StatusHandler,
    cx: &mut App,
) -> (mpsc::Receiver<Vec<Candidate>>, Rc<Collector>) {
    let (tx, rx) = mpsc::channel(BATCHES_IN_FLIGHT);
    let SearchResults {
        task_handle,
        rx: results,
    } = results;
    let collector = Collector::new(
        Some(query),
        Live::Running(SearchResults {
            task_handle,
            rx: results.clone(),
        }),
    );
    let pass = collector.clone();
    cx.spawn(async move |cx| {
        let pass = ReleaseOnDrop(pass);
        stream(results, tx, cancel, full_paths, on_status, &pass.0, cx).await
    })
    .detach();
    (rx, collector)
}

/// Turns the results of a project search into batches of rows on `tx`, recording each result in
/// `collector` as it arrives. It ends when the search ends, when `cancel` is set or the
/// collector hands the search over (at once), or when the receiver is gone (at the next result).
/// The results are read only here, and `recv` is cancel-safe, so a hand-off loses no result.
async fn stream(
    results: async_channel::Receiver<SearchResult>,
    mut tx: mpsc::Sender<Vec<Candidate>>,
    cancel: Cancel,
    full_paths: bool,
    on_status: StatusHandler,
    collector: &Collector,
    cx: &mut AsyncApp,
) {
    let stopped = || cancel.is_cancelled() || collector.stop.is_cancelled();
    let stale = |tx: &mpsc::Sender<Vec<Candidate>>| stopped() || tx.is_closed();
    let mut shown = 0;
    let mut more = 0;
    // Zed stops its search at a cap of matches; the count of the rest is then a floor.
    let mut limit_reached = false;
    loop {
        let next = select_biased! {
            _ = cancel.cancelled().fuse() => return,
            _ = collector.stop.cancelled().fuse() => return,
            next = results.recv().fuse() => next,
        };
        if stale(&tx) {
            return;
        }
        let Ok(result) = next else {
            collector.set_ended();
            break;
        };
        let (buffer, ranges) = match result {
            SearchResult::Buffer { buffer, ranges } => (buffer, ranges),
            SearchResult::LimitReached => {
                limit_reached = true;
                collector.set_limit_reached();
                continue;
            }
            SearchResult::WaitingForScan | SearchResult::Searching => continue,
        };
        // Recorded before any row is sent: a hand-off while the rows wait for room keeps it.
        collector.record(&buffer, &ranges);
        let room = MAX_ROWS - shown;
        let batch = cx.update(|cx| buffer_rows(&buffer, &ranges, room, full_paths, cx));
        shown += batch.len();
        more += ranges.len() - batch.len();
        if !batch.is_empty() && !send(&mut tx, batch, &cancel, &collector.stop).await {
            return;
        }
    }
    if more > 0 {
        let row = Candidate::new(
            more_label(more, limit_reached),
            QuickRow::More {
                count: more,
                at_least: limit_reached,
            },
        );
        if !send(&mut tx, vec![row], &cancel, &collector.stop).await {
            return;
        }
    }
    if !stale(&tx) {
        cx.update(|cx| on_status(QuickStatus::Done, cx));
    }
}

/// Sends `batch` when the receiver has room for it, unless `cancel` or `stop` is set first or the
/// receiver is gone. Returns whether it was sent.
async fn send(
    tx: &mut mpsc::Sender<Vec<Candidate>>,
    batch: Vec<Candidate>,
    cancel: &Cancel,
    stop: &Cancel,
) -> bool {
    let ready = select_biased! {
        _ = cancel.cancelled().fuse() => false,
        _ = stop.cancelled().fuse() => false,
        ready = futures::future::poll_fn(|cx| tx.poll_ready(cx)).fuse() => ready.is_ok(),
    };
    // Checked again right before sending: nothing of a cancelled query is ever sent.
    ready && !cancel.is_cancelled() && !stop.is_cancelled() && tx.start_send(batch).is_ok()
}

/// The rows of one file's matches, at most `room` of them.
fn buffer_rows(
    buffer: &Entity<Buffer>,
    ranges: &[Range<Anchor>],
    room: usize,
    full_paths: bool,
    cx: &App,
) -> Vec<Candidate> {
    if room == 0 || ranges.is_empty() {
        return Vec::new();
    }
    let buffer_ref = buffer.read(cx);
    let path: String = match buffer_ref.file() {
        Some(file) if full_paths => file.full_path(cx).to_string_lossy().into_owned(),
        Some(file) => file.path().display(file.path_style(cx)).into_owned(),
        None => "untitled".to_string(),
    };
    let snapshot = buffer_ref.snapshot();
    ranges
        .iter()
        .take(room)
        .map(|range| {
            let start = range.start.to_point(&snapshot);
            let end = range.end.to_point(&snapshot);
            let line_len = snapshot.line_len(start.row);
            let match_end = if end.row == start.row {
                end.column
            } else {
                line_len
            };
            // Only the bytes around the match are copied, so a huge line costs no more than a
            // short one. The window holds more than the snippet can use on each side (a character
            // is at most 4 bytes), so the snippet reads as it would from the whole line.
            let reach = (SNIPPET_CHARS * 4 + 4) as u32;
            let match_end = match_end.min(start.column.saturating_add(reach));
            let from = snapshot.clip_point(
                Point::new(start.row, start.column.saturating_sub(reach)),
                Bias::Right,
            );
            let to = snapshot.clip_point(
                Point::new(start.row, match_end.saturating_add(reach).min(line_len)),
                Bias::Left,
            );
            let line: String = snapshot.text_for_range(from..to).collect();
            let snippet = rows::snippet(
                &line,
                (start.column - from.column) as usize..(match_end - from.column) as usize,
                SNIPPET_CHARS,
            );
            let line_number = start.row + 1;
            let primary = rows::match_row(&path, line_number, &snippet.text);
            let prefix = primary.len() - snippet.text.len();
            let highlights = snippet
                .ranges
                .iter()
                .map(|range| range.start + prefix..range.end + prefix)
                .collect();
            Candidate::new(
                primary,
                QuickRow::Match {
                    buffer: buffer.clone(),
                    range: range.clone(),
                    line: line_number,
                },
            )
            .highlights(highlights)
        })
        .collect()
}

#[cfg(test)]
#[path = "engine_tests.rs"]
mod engine_tests;

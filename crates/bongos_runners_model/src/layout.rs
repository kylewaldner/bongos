//! Pure layout of the chart: runs in, text lines with style spans and row keys out.
//!
//! Columns are `char`s and every glyph is one column wide. A line is `gutter (2) | label |
//! tag (8) | chart`. Below the width that leaves a 20-column chart the layout falls back to one
//! list line per run.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::model::{ChartRun, RowKey};
use crate::state::{ColorRole, RunState, RunSystem};

const GUTTER_WIDTH: usize = 2;
const TAG_WIDTH: usize = 8;
/// Drawn after the tag of a hosted row whose runner clock is ahead of the remote's.
const SKEW_GLYPH: &str = "^";
const MIN_CHART_WIDTH: usize = 20;
const MIN_LABEL_WIDTH: usize = 14;
const MAX_LABEL_WIDTH: usize = 32;
const WIDE_WIDTH: usize = 80;
const TICK_LABEL_WIDTH: usize = 5;
const TICK_SPACING: usize = 6;
const MS_PER_MINUTE: i64 = 60_000;
/// The widest layout drawn; a wider request is capped to this many columns.
const MAX_WIDTH: usize = 4096;
const MIN_SPAN_MINUTES: u32 = 5;
const MAX_SPAN_MINUTES: u32 = 7 * 24 * 60;
const TICK_STEPS_MINUTES: [i64; 11] = [1, 2, 5, 10, 15, 30, 60, 120, 360, 720, 1440];

/// The group id of runs that have no task.
pub const NO_TASK_GROUP: &str = "(no task)";

/// What the user chose to look at: the time window, folded groups and titles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewState {
    /// The width of the window, in minutes.
    pub span_minutes: u32,
    /// How far the window end lies before now, in minutes; 0 follows now.
    pub offset_minutes: u32,
    /// The task ids of the groups drawn as one summary row.
    pub folded: HashSet<String>,
    /// The title of each task, by task id.
    pub titles: HashMap<String, String>,
    /// The local time zone's offset from UTC, in minutes, for tick labels.
    pub utc_offset_minutes: i32,
}

impl ViewState {
    /// A view following now with a window of `span_minutes`, clamped to the allowed range.
    pub fn new(span_minutes: u32) -> Self {
        Self {
            span_minutes: span_minutes.clamp(MIN_SPAN_MINUTES, MAX_SPAN_MINUTES),
            offset_minutes: 0,
            folded: HashSet::new(),
            titles: HashMap::new(),
            utc_offset_minutes: 0,
        }
    }

    /// The view with half the span, at least 5 minutes.
    pub fn zoom_in(&self) -> Self {
        Self {
            span_minutes: (self.span_minutes / 2).max(MIN_SPAN_MINUTES),
            ..self.clone()
        }
    }

    /// The view with twice the span, at most 7 days.
    pub fn zoom_out(&self) -> Self {
        Self {
            span_minutes: self.span_minutes.saturating_mul(2).min(MAX_SPAN_MINUTES),
            ..self.clone()
        }
    }

    /// The view scrolled back in time by half a span.
    pub fn scroll_back(&self) -> Self {
        Self {
            offset_minutes: self
                .offset_minutes
                .saturating_add((self.span_minutes / 2).max(1)),
            ..self.clone()
        }
    }

    /// The view scrolled forward by half a span, stopping at now.
    pub fn scroll_forward(&self) -> Self {
        Self {
            offset_minutes: self
                .offset_minutes
                .saturating_sub((self.span_minutes / 2).max(1)),
            ..self.clone()
        }
    }

    /// The view following now.
    pub fn follow(&self) -> Self {
        Self {
            offset_minutes: 0,
            ..self.clone()
        }
    }
}

impl Default for ViewState {
    fn default() -> Self {
        Self::new(60)
    }
}

/// A style slot of a span. It never changes the text; the view maps it to a theme color.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpanSlot {
    /// The color of a run state.
    State(RunState),
    /// A color role, such as `Placeholder` for the label of a stale row.
    Role(ColorRole),
    /// A group heading.
    Heading,
    /// The time axis.
    Axis,
    /// The bracket joining hosted rows in the gutter.
    Gutter,
}

/// A styled range of columns on one line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StyleSpan {
    /// The first column, counted in chars.
    pub start: usize,
    /// One past the last column.
    pub end: usize,
    /// The style slot.
    pub slot: SpanSlot,
}

/// The laid out chart. The three vectors have the same length.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Page {
    /// The text lines, each at most `width` columns.
    pub lines: Vec<String>,
    /// The style spans of each line.
    pub spans: Vec<Vec<StyleSpan>>,
    /// The key of each line: `None` for the axis. A group heading and a folded group's summary
    /// row both carry `RowKey::group(task)`; a run row carries `RowKey::run(task, run key)`.
    pub keys: Vec<Option<RowKey>>,
}

impl Page {
    fn push(&mut self, line: Line, key: Option<RowKey>, width: usize) {
        let text: String = line.chars.iter().take(width).collect();
        let spans = line
            .spans
            .into_iter()
            .filter_map(|span| {
                let end = span.end.min(width);
                (span.start < end).then_some(StyleSpan { end, ..span })
            })
            .collect();
        self.lines.push(text);
        self.spans.push(spans);
        self.keys.push(key);
    }
}

struct Line {
    chars: Vec<char>,
    spans: Vec<StyleSpan>,
}

impl Line {
    fn blank(columns: usize) -> Self {
        Self {
            chars: vec![' '; columns],
            spans: Vec::new(),
        }
    }

    fn put(&mut self, column: usize, text: &str) -> usize {
        let mut count = 0;
        for (index, ch) in text.chars().enumerate() {
            if let Some(slot) = self.chars.get_mut(column + index) {
                *slot = ch;
                count += 1;
            }
        }
        count
    }

    fn span(&mut self, start: usize, end: usize, slot: SpanSlot) {
        if start < end {
            self.spans.push(StyleSpan { start, end, slot });
        }
    }
}

struct Geometry {
    label_width: usize,
    chart_width: usize,
    window_start: i64,
    window_end: i64,
}

impl Geometry {
    fn chart_column(&self) -> usize {
        GUTTER_WIDTH + self.label_width + TAG_WIDTH
    }

    /// The cell range `[first, last)` that covers `start..end`, at least one cell wide.
    fn cells(&self, start: i64, end: i64) -> (usize, usize) {
        let window_start = i128::from(self.window_start);
        let span = (i128::from(self.window_end) - window_start).max(1);
        let width = self.chart_width as i128;
        let first = ((i128::from(start).max(window_start) - window_start) * width / span)
            .clamp(0, width - 1);
        let last_ms = (i128::from(end.min(self.window_end)) - window_start).max(0);
        let last = (last_ms * width + span - 1) / span;
        let last = last.clamp(first + 1, width);
        (first as usize, last as usize)
    }
}

fn run_end(run: &ChartRun, now: i64) -> i64 {
    run.end.unwrap_or(now).max(run.start)
}

fn is_open_ended(run: &ChartRun) -> bool {
    run.stale && run.system == RunSystem::Github
}

fn group_id(run: &ChartRun) -> &str {
    run.task.as_deref().unwrap_or(NO_TASK_GROUP)
}

struct Group<'a> {
    id: &'a str,
    rows: Vec<&'a ChartRun>,
    live: bool,
    first_start: i64,
}

/// Groups the runs that intersect the window, in display order. Live groups come first, then by
/// earliest start, then by task id; rows sort by start, then key.
fn build_groups<'a>(runs: &'a [ChartRun], window: (i64, i64), now: i64) -> Vec<Group<'a>> {
    let mut by_task: BTreeMap<&str, Vec<&ChartRun>> = BTreeMap::new();
    for run in runs {
        if run.start <= window.1 && run_end(run, now) >= window.0 {
            by_task.entry(group_id(run)).or_default().push(run);
        }
    }
    let mut groups: Vec<Group<'a>> = by_task
        .into_iter()
        .map(|(id, mut rows)| {
            rows.sort_by(|a, b| a.start.cmp(&b.start).then_with(|| a.key.cmp(&b.key)));
            Group {
                id,
                live: rows.iter().any(|run| run.state.is_live()),
                first_start: rows.first().map_or(0, |run| run.start),
                rows,
            }
        })
        .collect();
    groups.sort_by(|a, b| {
        b.live
            .cmp(&a.live)
            .then(a.first_start.cmp(&b.first_start))
            .then(a.id.cmp(b.id))
    });
    groups
}

enum Slot<'a> {
    Single(&'a ChartRun),
    Cluster(Vec<&'a ChartRun>),
}

/// Keeps overlapping hosted rows adjacent. A cluster sits at the position of its earliest member.
/// The rows arrive sorted by start, so only the latest cluster can still overlap a new row.
fn cluster_rows<'a>(rows: &[&'a ChartRun], now: i64) -> Vec<Slot<'a>> {
    let mut slots: Vec<Slot<'a>> = Vec::new();
    let mut open: Option<(usize, i64)> = None;
    for &run in rows {
        if run.system != RunSystem::Github {
            slots.push(Slot::Single(run));
            continue;
        }
        let end = run_end(run, now);
        match open {
            Some((index, cluster_end)) if run.start <= cluster_end => {
                match &mut slots[index] {
                    Slot::Single(first) => {
                        let first = *first;
                        slots[index] = Slot::Cluster(vec![first, run]);
                    }
                    Slot::Cluster(members) => members.push(run),
                }
                open = Some((index, cluster_end.max(end)));
            }
            _ => {
                slots.push(Slot::Single(run));
                open = Some((slots.len() - 1, end));
            }
        }
    }
    slots
}

pub(crate) fn truncate(text: &str, columns: usize) -> String {
    if text.chars().count() <= columns {
        return text.to_string();
    }
    let mut out: String = text.chars().take(columns.saturating_sub(1)).collect();
    if columns > 0 {
        out.push('…');
    }
    out
}

fn system_name(system: RunSystem) -> &'static str {
    match system {
        RunSystem::Github => "gh",
        RunSystem::Local => "local",
    }
}

/// The label of a run's row: its system, lane and, for a hosted run, its step.
fn run_label(run: &ChartRun) -> String {
    let mut label = format!("{} {}", system_name(run.system), run.lane);
    if let Some(step) = &run.step {
        label.push(' ');
        label.push_str(step);
    }
    label
}

fn render_run(run: &ChartRun, bracket: Option<char>, geometry: &Geometry, now: i64) -> Line {
    let chart_column = geometry.chart_column();
    let mut line = Line::blank(chart_column + geometry.chart_width);
    if let Some(bracket) = bracket {
        line.chars[0] = bracket;
        line.span(0, 1, SpanSlot::Gutter);
    }
    let label = truncate(&run_label(run), geometry.label_width - 1);
    let label_len = line.put(GUTTER_WIDTH, &label);
    if run.stale {
        line.span(
            GUTTER_WIDTH,
            GUTTER_WIDTH + label_len,
            SpanSlot::Role(ColorRole::Placeholder),
        );
    } else if run.dimmed {
        line.span(
            GUTTER_WIDTH,
            GUTTER_WIDTH + label_len,
            SpanSlot::Role(ColorRole::Disabled),
        );
    }
    let tag_column = GUTTER_WIDTH + geometry.label_width;
    let tag_len = line.put(tag_column, run.state.tag());
    line.span(tag_column, tag_column + tag_len, SpanSlot::State(run.state));
    if run.skewed && run.system == RunSystem::Github {
        line.put(tag_column + tag_len, SKEW_GLYPH);
    }

    let (first, last) = geometry.cells(run.start, run_end(run, now));
    let open_ended = is_open_ended(run);
    for cell in first..last {
        line.chars[chart_column + cell] = if open_ended { '~' } else { run.state.fill() };
    }
    if !open_ended && run.state == RunState::Running {
        line.chars[chart_column + last - 1] = '>';
    }
    let bar_slot = if run.dimmed {
        SpanSlot::Role(ColorRole::Disabled)
    } else {
        SpanSlot::State(run.state)
    };
    line.span(chart_column + first, chart_column + last, bar_slot);
    line
}

/// The state a folded group's bar is drawn in: the first live state in display order, else the
/// state of the group's last run.
fn significant_state(rows: &[&ChartRun]) -> RunState {
    RunState::ALL
        .into_iter()
        .find(|state| state.is_live() && rows.iter().any(|run| run.state == *state))
        .or_else(|| rows.last().map(|run| run.state))
        .unwrap_or(RunState::Finished)
}

/// Draws the single row of a folded group: its state counts, the most significant state's tag, and
/// one bar from the group's first start to its last end.
fn render_summary(group: &Group<'_>, geometry: &Geometry, now: i64) -> Line {
    let chart_column = geometry.chart_column();
    let mut line = Line::blank(chart_column + geometry.chart_width);
    let counts: Vec<String> = RunState::ALL
        .into_iter()
        .filter_map(|state| {
            let count = group.rows.iter().filter(|run| run.state == state).count();
            (count > 0).then(|| format!("{count} {}", state.tag()))
        })
        .collect();
    line.put(
        GUTTER_WIDTH,
        &truncate(&counts.join(", "), geometry.label_width - 1),
    );
    let state = significant_state(&group.rows);
    let tag_column = GUTTER_WIDTH + geometry.label_width;
    let tag_len = line.put(tag_column, state.tag());
    line.span(tag_column, tag_column + tag_len, SpanSlot::State(state));

    let start = group.first_start;
    let end = if group.rows.iter().any(|run| run.end.is_none()) {
        now
    } else {
        group
            .rows
            .iter()
            .map(|run| run_end(run, now))
            .max()
            .unwrap_or(now)
    };
    let (first, last) = geometry.cells(start, end.max(start));
    for cell in first..last {
        line.chars[chart_column + cell] = state.fill();
    }
    line.span(
        chart_column + first,
        chart_column + last,
        SpanSlot::State(state),
    );
    line
}

fn render_heading(group: &Group<'_>, view: &ViewState, columns: usize) -> Line {
    let text = match view.titles.get(group.id) {
        Some(title) => format!("{}  {title}", group.id),
        None => group.id.to_string(),
    };
    let mut line = Line::blank(columns);
    line.put(0, &text);
    line.span(0, columns, SpanSlot::Heading);
    line
}

fn format_clock(local_ms: i128) -> String {
    let minutes = local_ms
        .div_euclid(i128::from(MS_PER_MINUTE))
        .rem_euclid(24 * 60);
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

fn render_axis(geometry: &Geometry, view: &ViewState) -> Line {
    let chart_column = geometry.chart_column();
    let mut line = Line::blank(chart_column + geometry.chart_width);
    let window_start = i128::from(geometry.window_start);
    let window_end = i128::from(geometry.window_end);
    let span_ms = (window_end - window_start).max(1);
    let chart_cells = geometry.chart_width as i128;
    let step_minutes = TICK_STEPS_MINUTES
        .into_iter()
        .find(|step| {
            i128::from(*step) * i128::from(MS_PER_MINUTE) * chart_cells / span_ms
                >= TICK_SPACING as i128
        })
        .unwrap_or(1440);
    let step = i128::from(step_minutes) * i128::from(MS_PER_MINUTE);
    let offset = i128::from(view.utc_offset_minutes) * i128::from(MS_PER_MINUTE);
    let mut tick = (window_start + offset).div_euclid(step) * step;
    if tick < window_start + offset {
        tick += step;
    }
    // One past the end of the last label drawn, so labels keep a gap; a label that would overlap it is skipped.
    let mut free_from = 0;
    while tick - offset < window_end {
        let column = ((tick - offset - window_start) * chart_cells / span_ms) as usize;
        if column >= free_from && column + TICK_LABEL_WIDTH <= geometry.chart_width {
            free_from = column + line.put(chart_column + column, &format_clock(tick)) + 1;
        }
        tick += step;
    }
    line.span(
        chart_column,
        chart_column + geometry.chart_width,
        SpanSlot::Axis,
    );
    line
}

pub(crate) fn format_age(milliseconds: i64) -> String {
    let minutes = milliseconds.max(0) / MS_PER_MINUTE;
    match minutes {
        0..60 => format!("{minutes}m"),
        60..1440 => format!("{}h", minutes / 60),
        _ => format!("{}d", minutes / 1440),
    }
}

fn render_list(groups: &[Group<'_>], now: i64, width: usize) -> Page {
    let mut page = Page::default();
    for group in groups {
        for run in &group.rows {
            let mut line = Line::blank(0);
            let task = run.task.as_deref().unwrap_or("-");
            let text = format!(
                "{} {} {} {} {}",
                run.state.tag(),
                system_name(run.system),
                run.lane,
                task,
                format_age(now.saturating_sub(run.start))
            );
            line.chars = text.chars().collect();
            let tag_len = run.state.tag().chars().count();
            line.span(0, tag_len, SpanSlot::State(run.state));
            page.push(line, Some(RowKey::run(group.id, run.key.clone())), width);
        }
    }
    page
}

/// Lays out `runs` for a view and a width, with `now` in Unix milliseconds.
///
/// The window ends at `now` minus the view's offset and spans the view's span. Runs outside it
/// are not drawn, and a group with nothing in the window is not drawn. Runs without a task form
/// the group `NO_TASK_GROUP`. A bar covers the cells from its start to its end, at least one;
/// a running bar ends in `>`, and a stale hosted bar is filled with `~` and has no `>`. At widths too small for a
/// 20-column chart the result is one list line per run and has no axis.
pub fn layout(runs: &[ChartRun], view: &ViewState, width: usize, now: i64) -> Page {
    let width = width.min(MAX_WIDTH);
    let window_end = now.saturating_sub(i64::from(view.offset_minutes) * MS_PER_MINUTE);
    let window_start =
        window_end.saturating_sub(i64::from(view.span_minutes.max(1)) * MS_PER_MINUTE);
    let groups = build_groups(runs, (window_start, window_end), now);

    let label_width = if width >= WIDE_WIDTH {
        MAX_LABEL_WIDTH
    } else {
        (MAX_LABEL_WIDTH.saturating_sub(WIDE_WIDTH - width)).max(MIN_LABEL_WIDTH)
    };
    let chart_width = width.saturating_sub(GUTTER_WIDTH + label_width + TAG_WIDTH);
    if chart_width < MIN_CHART_WIDTH {
        return render_list(&groups, now, width);
    }
    let geometry = Geometry {
        label_width,
        chart_width,
        window_start,
        window_end,
    };

    let mut page = Page::default();
    page.push(render_axis(&geometry, view), None, width);
    for group in &groups {
        page.push(
            render_heading(group, view, width),
            Some(RowKey::group(group.id)),
            width,
        );
        if view.folded.contains(group.id) {
            page.push(
                render_summary(group, &geometry, now),
                Some(RowKey::group(group.id)),
                width,
            );
            continue;
        }
        for slot in cluster_rows(&group.rows, now) {
            match slot {
                Slot::Single(run) => page.push(
                    render_run(run, None, &geometry, now),
                    Some(RowKey::run(group.id, run.key.clone())),
                    width,
                ),
                Slot::Cluster(members) => {
                    let last = members.len() - 1;
                    for (index, run) in members.into_iter().enumerate() {
                        let bracket = match index {
                            0 => '┌',
                            index if index == last => '└',
                            _ => '│',
                        };
                        page.push(
                            render_run(run, Some(bracket), &geometry, now),
                            Some(RowKey::run(group.id, run.key.clone())),
                            width,
                        );
                    }
                }
            }
        }
    }
    page
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::RunKey;

    /// 2026-01-01 12:00:00 UTC, in Unix milliseconds.
    const NOW: i64 = 1_767_268_800_000;
    const MINUTE: i64 = MS_PER_MINUTE;
    /// A width with a 32-column label and a 60-column chart.
    const WIDTH: usize = 102;
    const CHART: usize = 60;
    const CHART_COLUMN: usize = 42;

    #[test]
    fn format_age_writes_the_largest_whole_unit() {
        assert_eq!(format_age(0), "0m");
        assert_eq!(format_age(-5 * MINUTE), "0m");
        assert_eq!(format_age(MINUTE - 1), "0m");
        assert_eq!(format_age(59 * MINUTE), "59m");
        assert_eq!(format_age(60 * MINUTE), "1h");
        assert_eq!(format_age(1439 * MINUTE), "23h");
        assert_eq!(format_age(1440 * MINUTE), "1d");
        assert_eq!(format_age(3 * 1440 * MINUTE + 59 * MINUTE), "3d");
    }

    fn run(
        id: &str,
        task: &str,
        state: RunState,
        start_ago: i64,
        end_ago: Option<i64>,
    ) -> ChartRun {
        ChartRun {
            key: RunKey::Local(id.to_string()),
            system: RunSystem::Local,
            lane: id.to_string(),
            engine: None,
            task: Some(task.to_string()),
            step: None,
            state,
            start: NOW - start_ago * MINUTE,
            end: end_ago.map(|ago| NOW - ago * MINUTE),
            run_id: None,
            run_url: None,
            stale: false,
            dimmed: false,
            skewed: false,
        }
    }

    fn hosted(id: &str, task: &str, step: &str, start_ago: i64, end_ago: Option<i64>) -> ChartRun {
        ChartRun {
            key: RunKey::Url(id.to_string()),
            system: RunSystem::Github,
            step: Some(step.to_string()),
            state: if end_ago.is_some() {
                RunState::Finished
            } else {
                RunState::Running
            },
            ..run(id, task, RunState::Finished, start_ago, end_ago)
        }
    }

    fn chart_of(page: &Page, index: usize) -> String {
        page.lines[index].chars().skip(CHART_COLUMN).collect()
    }

    fn index_of(page: &Page, key: &RowKey) -> usize {
        page.keys
            .iter()
            .position(|candidate| candidate.as_ref() == Some(key))
            .expect("row key present")
    }

    #[test]
    fn groups_sort_live_before_ended_then_by_start() {
        let runs = vec![
            run("a", "t-ended-early", RunState::Finished, 50, Some(40)),
            run("b", "t-ended-late", RunState::Finished, 30, Some(20)),
            run("c", "t-live", RunState::Running, 10, None),
        ];
        let page = layout(&runs, &ViewState::default(), WIDTH, NOW);
        let headings: Vec<&str> = page
            .keys
            .iter()
            .flatten()
            .filter(|key| key.run.is_none())
            .map(|key| key.task.as_str())
            .collect();
        assert_eq!(headings, ["t-live", "t-ended-early", "t-ended-late"]);
    }

    #[test]
    fn hosted_rows_of_one_task_are_adjacent_and_bracketed() {
        let runs = vec![
            hosted("h1", "t1", "build", 40, Some(10)),
            run("local", "t1", RunState::Running, 35, None),
            hosted("h2", "t1", "test", 30, Some(5)),
        ];
        let page = layout(&runs, &ViewState::default(), WIDTH, NOW);
        let first = index_of(&page, &RowKey::run("t1", RunKey::Url("h1".into())));
        let second = index_of(&page, &RowKey::run("t1", RunKey::Url("h2".into())));
        assert_eq!(second, first + 1);
        assert!(page.lines[first].starts_with('┌'));
        assert!(page.lines[second].starts_with('└'));
        assert!(page.lines[first].contains("gh h1 build"));
        assert!(page.lines[second].contains("gh h2 test"));
        let local = index_of(&page, &RowKey::run("t1", RunKey::Local("local".into())));
        assert!(!page.lines[local].starts_with(['┌', '│', '└']));
        assert!(page.spans[first].contains(&StyleSpan {
            start: 0,
            end: 1,
            slot: SpanSlot::Gutter
        }));
    }

    #[test]
    fn a_hosted_row_alone_has_no_bracket() {
        let runs = vec![
            hosted("h1", "t1", "build", 40, Some(30)),
            hosted("h2", "t1", "test", 20, Some(10)),
        ];
        let page = layout(&runs, &ViewState::default(), WIDTH, NOW);
        assert!(
            page.lines
                .iter()
                .all(|line| !line.starts_with(['┌', '│', '└']))
        );
    }

    #[test]
    fn a_bar_spans_start_to_end_in_cells() {
        let runs = vec![
            run("done", "t1", RunState::Finished, 30, Some(10)),
            run("live", "t1", RunState::Running, 20, None),
        ];
        let page = layout(&runs, &ViewState::default(), WIDTH, NOW);
        let done = index_of(&page, &RowKey::run("t1", RunKey::Local("done".into())));
        let expected = format!("{}{}{}", " ".repeat(30), "-".repeat(20), " ".repeat(10));
        assert_eq!(chart_of(&page, done), expected);
        let live = index_of(&page, &RowKey::run("t1", RunKey::Local("live".into())));
        let expected = format!("{}{}>", " ".repeat(40), "=".repeat(19));
        assert_eq!(chart_of(&page, live), expected);
        assert_eq!(chart_of(&page, live).chars().count(), CHART);
    }

    #[test]
    fn a_stale_hosted_running_bar_ends_open() {
        let mut stale = hosted("h1", "t1", "build", 20, None);
        stale.stale = true;
        let page = layout(&[stale], &ViewState::default(), WIDTH, NOW);
        let row = index_of(&page, &RowKey::run("t1", RunKey::Url("h1".into())));
        let expected = format!("{}{}", " ".repeat(40), "~".repeat(20));
        assert_eq!(chart_of(&page, row), expected);
        assert!(page.spans[row].contains(&StyleSpan {
            start: GUTTER_WIDTH,
            end: GUTTER_WIDTH + "gh h1 build".len(),
            slot: SpanSlot::Role(ColorRole::Placeholder)
        }));
    }

    #[test]
    fn stale_waiting_and_hold_hosted_bars_are_hatched_too() {
        for state in [RunState::Waiting, RunState::Hold] {
            let mut stale = hosted("h1", "t1", "build", 20, Some(10));
            stale.state = state;
            stale.stale = true;
            let page = layout(&[stale], &ViewState::default(), WIDTH, NOW);
            let row = index_of(&page, &RowKey::run("t1", RunKey::Url("h1".into())));
            let expected = format!("{}{}{}", " ".repeat(40), "~".repeat(10), " ".repeat(10));
            assert_eq!(chart_of(&page, row), expected);
        }
    }

    #[test]
    fn an_ended_run_is_dimmed_and_a_live_one_is_not() {
        let mut ended = run("done", "t1", RunState::Finished, 30, Some(10));
        ended.dimmed = true;
        let live = run("live", "t1", RunState::Running, 20, None);
        let page = layout(&[ended, live], &ViewState::default(), WIDTH, NOW);
        let done = index_of(&page, &RowKey::run("t1", RunKey::Local("done".into())));
        let live = index_of(&page, &RowKey::run("t1", RunKey::Local("live".into())));
        let dimmed = SpanSlot::Role(ColorRole::Disabled);
        assert!(page.spans[done].iter().any(|span| span.slot == dimmed));
        assert!(page.spans[live].iter().all(|span| span.slot != dimmed));
    }

    #[test]
    fn a_skewed_hosted_row_has_a_caret_after_its_tag() {
        let mut skewed = hosted("h1", "t1", "build", 20, Some(10));
        skewed.skewed = true;
        let plain = hosted("h2", "t1", "test", 20, Some(10));
        let mut local = run("local", "t1", RunState::Finished, 20, Some(10));
        local.skewed = true;
        let page = layout(&[skewed, plain, local], &ViewState::default(), WIDTH, NOW);
        let tag_end = GUTTER_WIDTH + MAX_LABEL_WIDTH + "done".len();
        let after_tag = |key: RowKey| -> char {
            let row = index_of(&page, &key);
            page.lines[row].chars().nth(tag_end).expect("a column")
        };
        assert_eq!(after_tag(RowKey::run("t1", RunKey::Url("h1".into()))), '^');
        assert_eq!(after_tag(RowKey::run("t1", RunKey::Url("h2".into()))), ' ');
        assert_eq!(
            after_tag(RowKey::run("t1", RunKey::Local("local".into()))),
            ' '
        );
    }

    #[test]
    fn a_short_bar_still_draws_and_shows_its_tag() {
        let runs = vec![
            run("short", "t1", RunState::Finished, 30, Some(29)),
            run("tiny", "t1", RunState::Waiting, 30, Some(30)),
        ];
        let page = layout(&runs, &ViewState::default(), WIDTH, NOW);
        let short = index_of(&page, &RowKey::run("t1", RunKey::Local("short".into())));
        let tag: String = page.lines[short]
            .chars()
            .skip(GUTTER_WIDTH + MAX_LABEL_WIDTH)
            .take(TAG_WIDTH)
            .collect();
        assert_eq!(tag.trim(), "done");
        assert_eq!(chart_of(&page, short).matches('-').count(), 1);
        let tiny = index_of(&page, &RowKey::run("t1", RunKey::Local("tiny".into())));
        assert!(page.lines[tiny].contains("wait"));
        assert_eq!(chart_of(&page, tiny).matches('.').count(), 1);
    }

    #[test]
    fn zoom_halves_and_doubles_within_limits() {
        let view = ViewState::new(60);
        assert_eq!(view.zoom_in().span_minutes, 30);
        assert_eq!(view.zoom_out().span_minutes, 120);
        let mut small = view.clone();
        for _ in 0..10 {
            small = small.zoom_in();
        }
        assert_eq!(small.span_minutes, 5);
        let mut large = view;
        for _ in 0..20 {
            large = large.zoom_out();
        }
        assert_eq!(large.span_minutes, 7 * 24 * 60);
    }

    #[test]
    fn scrolling_moves_by_half_a_span_and_stops_at_now() {
        let view = ViewState::new(60).scroll_back().scroll_back();
        assert_eq!(view.offset_minutes, 60);
        assert_eq!(view.scroll_forward().offset_minutes, 30);
        assert_eq!(
            view.scroll_forward()
                .scroll_forward()
                .scroll_forward()
                .offset_minutes,
            0
        );
        assert_eq!(view.follow().offset_minutes, 0);
    }

    #[test]
    fn scrolled_back_the_axis_ends_at_the_offset() {
        let mut view = ViewState::new(60);
        view.offset_minutes = 90;
        view.utc_offset_minutes = 330;
        let page = layout(&[], &view, WIDTH, NOW);
        // The window ends at 10:30 UTC, which is 16:00 local at UTC+5:30.
        let axis = chart_of(&page, 0);
        assert!(page.keys[0].is_none());
        let labels: Vec<&str> = axis.split_whitespace().collect();
        assert_eq!(labels.last().copied(), Some("15:50"));
        assert!(labels.first().is_some_and(|label| *label >= "15:00"));
        assert!(!axis.contains("17:") && !axis.contains("16:0"));
    }

    #[test]
    fn a_folded_group_draws_one_summary_row_and_one_bar() {
        let runs = vec![
            run("a", "t1", RunState::Running, 40, None),
            run("b", "t1", RunState::Running, 30, None),
            run("c", "t1", RunState::Waiting, 20, None),
        ];
        let mut view = ViewState::default();
        view.folded.insert("t1".to_string());
        let page = layout(&runs, &view, WIDTH, NOW);
        assert_eq!(page.lines.len(), 3);
        assert!(page.lines[2].contains("2 run, 1 wait"));
        assert_eq!(page.keys[1], Some(RowKey::group("t1")));
        assert_eq!(page.keys[2], Some(RowKey::group("t1")));
        let bar = chart_of(&page, 2);
        assert_eq!(bar, format!("{}{}", " ".repeat(20), "=".repeat(40)));
    }

    #[test]
    fn groups_outside_the_window_are_not_drawn() {
        let runs = vec![
            run("old", "t-old", RunState::Finished, 300, Some(200)),
            run("new", "t-new", RunState::Finished, 30, Some(20)),
        ];
        let page = layout(&runs, &ViewState::default(), WIDTH, NOW);
        assert!(page.keys.iter().flatten().all(|key| key.task != "t-old"));
        assert!(page.keys.iter().flatten().any(|key| key.task == "t-new"));
    }

    #[test]
    fn overlapping_local_bars_keep_their_own_rows() {
        let runs = vec![
            run("a", "t1", RunState::Running, 30, None),
            run("b", "t1", RunState::Running, 20, None),
        ];
        let page = layout(&runs, &ViewState::default(), WIDTH, NOW);
        assert_eq!(page.lines.len(), 4);
    }

    #[test]
    fn runs_without_a_task_share_one_group_and_titles_show() {
        let mut orphan = run("a", "x", RunState::Running, 10, None);
        orphan.task = None;
        let mut view = ViewState::default();
        view.titles.insert("t1".into(), "Do it".into());
        let runs = vec![orphan, run("b", "t1", RunState::Running, 10, None)];
        let page = layout(&runs, &view, WIDTH, NOW);
        assert!(page.lines.iter().any(|line| line.starts_with("t1  Do it")));
        assert!(
            page.lines
                .iter()
                .any(|line| line.starts_with(NO_TASK_GROUP))
        );
    }

    #[test]
    fn extreme_inputs_do_not_panic() {
        let runs = vec![
            run("a", "t1", RunState::Running, 30, None),
            hosted("h1", "t1", "build", 40, Some(10)),
        ];
        let mut extreme = runs.clone();
        extreme[0].start = i64::MIN;
        extreme[1].start = i64::MAX;
        extreme[1].end = Some(i64::MAX);
        for now in [i64::MIN, 0, NOW, i64::MAX] {
            for span in [0, 1, u32::MAX] {
                for offset in [0, u32::MAX] {
                    let mut view = ViewState::default();
                    view.span_minutes = span;
                    view.offset_minutes = offset;
                    for set in [&runs, &extreme] {
                        for width in [0, 10, 44, 80, usize::MAX] {
                            let page = layout(set, &view, width, now);
                            assert_eq!(page.keys.len(), page.lines.len());
                            assert_eq!(page.spans.len(), page.lines.len());
                            let width = width.min(MAX_WIDTH);
                            assert!(page.lines.iter().all(|l| l.chars().count() <= width));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn axis_labels_never_overlap_on_a_long_span() {
        let mut view = ViewState::default();
        view.span_minutes = 7 * 1440;
        let page = layout(&[], &view, 44, NOW);
        let axis = &page.lines[0];
        assert!(!axis.contains("::"), "{axis:?}");
        assert_eq!(axis.matches(':').count(), axis.split_whitespace().count());
    }

    #[test]
    fn every_width_gives_consistent_bounded_pages() {
        let mut stale = hosted("h3", "t1", "a very long step name indeed", 25, None);
        stale.stale = true;
        let runs = vec![
            run("a", "t1", RunState::Running, 30, None),
            hosted("h1", "t1", "build", 40, Some(10)),
            hosted("h2", "t1", "test", 30, Some(5)),
            stale,
            run(
                "a-lane-with-a-very-long-name-indeed",
                "t2",
                RunState::Failed,
                50,
                Some(45),
            ),
        ];
        for width in [0, 10, 44, 60, 80, 120] {
            let page = layout(&runs, &ViewState::default(), width, NOW);
            assert_eq!(page.keys.len(), page.lines.len());
            assert_eq!(page.spans.len(), page.lines.len());
            for (line, spans) in page.lines.iter().zip(&page.spans) {
                assert!(line.chars().count() <= width, "width {width}: {line:?}");
                assert!(
                    spans
                        .iter()
                        .all(|span| span.start < span.end && span.end <= width)
                );
            }
            if width >= 44 {
                assert!(page.keys[0].is_none());
            }
        }
        let narrow = layout(&runs, &ViewState::default(), 40, NOW);
        assert!(narrow.lines.iter().all(|line| line.chars().count() <= 40));
        assert_eq!(narrow.lines.len(), 5);
    }
}

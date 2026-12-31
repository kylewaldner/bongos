//! Review threads in the diff: where each thread's block goes, how tall it is, the order `]` and
//! `[` walk the threads in, and how a block is drawn.
//!
//! [`plan_blocks`] turns threads into one [`ThreadBlockPlan`] each, using the pure
//! [`anchor_threads`] of the model to decide the anchor: a thread is never dropped, so the plan has
//! exactly as many entries as there are threads. [`navigation_order`] and [`step`] are the walk
//! over threads across files. A file that left the diff but still has threads is listed by
//! [`outdated_only_files`]. All of it is tested without a window.

use std::collections::BTreeSet;
use std::time::SystemTime;

use bongos_review_model::{
    FileStatus, PrFile, Side, Thread, ThreadPlace, ThreadState, anchor_threads,
};
use gpui::{AnyElement, App, Pixels, div, prelude::*, px};
use theme::ActiveTheme as _;
use ui::{StyledTypography as _, h_flex, v_flex};

use crate::threads_list::thread_status;

/// How far a block is indented from the left, in pixels: it starts under the code.
pub const BLOCK_INDENT: f32 = 88.0;
/// The margin right of a block, in pixels.
pub const BLOCK_MARGIN_RIGHT: f32 = 12.0;
/// The vertical margin above and below a block, in pixels.
const BLOCK_MARGIN_Y: f32 = 3.0;
/// The most lines of one comment a block shows.
const MAX_BODY_LINES: usize = 8;
/// The most lines of the quoted diff hunk a block shows.
const MAX_QUOTE_LINES: usize = 6;

/// Where a thread's block sits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlockSpot {
    /// Below line `line` (1-based) of `side`: the new line for [`Side::Right`], the removed row
    /// for [`Side::Left`].
    Line { line: u32, side: Side },
    /// At the top of the file, quoting the thread's diff hunk.
    FileTop,
    /// The file is no longer in the diff: the block is shown alone.
    FileOnly,
}

/// One thread's block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadBlockPlan {
    pub thread_id: String,
    pub path: String,
    pub spot: BlockSpot,
    /// A resolved thread shows as one line.
    pub collapsed: bool,
    /// What the header says about the place: `outdated, originally line 16`.
    pub note: Option<String>,
    /// The diff hunk quoted in the block, when the thread has no line to sit on.
    pub quote: Option<String>,
    /// The height of the block, in editor lines.
    pub rows: u32,
}

/// The plans of `threads`, in the same order: one per thread. `files` are the files of the current
/// diff; `texts` gives a path's text at head and at the merge base.
pub fn plan_blocks<'a>(
    threads: &[Thread],
    files: &'a [PrFile],
    texts: impl Fn(&str) -> (&'a str, &'a str),
) -> Vec<ThreadBlockPlan> {
    let anchors = anchor_threads(threads, |thread| {
        let (head, base) = texts(&thread.path);
        (
            files.iter().find(|file| file.path == thread.path),
            head,
            base,
        )
    });
    threads
        .iter()
        .zip(anchors)
        .map(|(thread, anchor)| {
            let (spot, note, quote) = match anchor.place {
                ThreadPlace::Line { line, side, label } => {
                    (BlockSpot::Line { line, side }, label, None)
                }
                ThreadPlace::FileTop { quote } => (
                    BlockSpot::FileTop,
                    Some("line not found, diff hunk quoted".to_string()),
                    Some(quote),
                ),
                ThreadPlace::FileOnly { label } => (
                    BlockSpot::FileOnly,
                    Some(label.to_string()),
                    Some(thread.diff_hunk.clone()),
                ),
            };
            let collapsed = thread.state == ThreadState::Resolved;
            let quote = quote.filter(|quote| !quote.trim().is_empty());
            let quote_lines = quote.as_deref().map_or(0, |quote| quote_of(quote).len());
            ThreadBlockPlan {
                thread_id: thread.id.clone(),
                path: thread.path.clone(),
                spot,
                collapsed,
                note,
                quote,
                rows: block_rows(thread, collapsed, quote_lines),
            }
        })
        .collect()
}

/// The last lines of a quoted diff hunk that a block shows.
pub fn quote_of(quote: &str) -> Vec<&str> {
    let lines: Vec<&str> = quote.lines().collect();
    lines[lines.len().saturating_sub(MAX_QUOTE_LINES)..].to_vec()
}

fn body_lines(body: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = body.lines().take(MAX_BODY_LINES).collect();
    if lines.is_empty() {
        lines.push("");
    }
    lines
}

/// The height of a thread's block in editor lines: one line collapsed; else a header, the quoted
/// lines, the lines of every comment and a footer of key hints.
pub fn block_rows(thread: &Thread, collapsed: bool, quote_lines: usize) -> u32 {
    if collapsed {
        return 1;
    }
    let comments: usize = thread
        .comments
        .iter()
        .map(|comment| body_lines(&comment.body).len())
        .sum();
    (2 + quote_lines + comments) as u32
}

/// The paths of `threads` that are not among `files`, as synthetic files for the files column. A
/// synthetic file has no blobs: [`is_outdated_only`] tells it from a real one.
pub fn outdated_only_files(files: &[PrFile], threads: &[Thread]) -> Vec<PrFile> {
    let in_diff: BTreeSet<&str> = files.iter().map(|file| file.path.as_str()).collect();
    let paths: BTreeSet<&str> = threads
        .iter()
        .map(|thread| thread.path.as_str())
        .filter(|path| !in_diff.contains(path))
        .collect();
    paths
        .into_iter()
        .map(|path| PrFile {
            path: path.to_string(),
            old_path: None,
            status: FileStatus::Modified,
            added: 0,
            removed: 0,
            old_oid: String::new(),
            new_oid: String::new(),
            binary: false,
        })
        .collect()
}

/// Whether `file` is a synthetic one made by [`outdated_only_files`].
pub fn is_outdated_only(file: &PrFile) -> bool {
    file.old_oid.is_empty() && file.new_oid.is_empty()
}

/// A thread as `]` and `[` visit it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stop {
    pub id: String,
    pub path: String,
    /// The line the thread is on now, else the one it was made on.
    pub line: Option<u32>,
}

/// Every thread in the order of the walk: files in path order, threads in line order (a thread
/// with no line first), the order of `threads` breaking ties.
pub fn navigation_order(threads: &[Thread]) -> Vec<Stop> {
    let mut stops: Vec<Stop> = threads
        .iter()
        .map(|thread| Stop {
            id: thread.id.clone(),
            path: thread.path.clone(),
            line: thread.line.or(thread.original_line),
        })
        .collect();
    // A stable sort keeps the order of `threads` among equal keys.
    stops.sort_by(|a, b| (&a.path, a.line).cmp(&(&b.path, b.line)));
    stops
}

/// Where the walk starts from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum At<'a> {
    /// The thread last visited.
    Thread(&'a str),
    /// A line of a file, when no thread was visited.
    Position { path: &'a str, line: u32 },
}

/// The stop `delta` threads after `at` (before it when `delta` is negative). The walk does not
/// wrap: past the last or first thread it stays on that one, and it returns `None` when there is
/// nowhere to go.
pub fn step<'a>(order: &'a [Stop], at: At<'_>, delta: isize) -> Option<&'a Stop> {
    if order.is_empty() || delta == 0 {
        return None;
    }
    let last = order.len() as isize - 1;
    let target = match at {
        At::Thread(id) => {
            let index = order.iter().position(|stop| stop.id == id)? as isize;
            let target = (index + delta).clamp(0, last);
            if target == index {
                return None;
            }
            target
        }
        At::Position { path, line } => {
            let before = |stop: &Stop| (stop.path.as_str(), stop.line.unwrap_or(0)) < (path, line);
            let at_or_before =
                |stop: &Stop| (stop.path.as_str(), stop.line.unwrap_or(0)) <= (path, line);
            if delta > 0 {
                let first_after = order.iter().position(|stop| !at_or_before(stop))? as isize;
                (first_after + delta - 1).clamp(0, last)
            } else {
                let last_before = order.iter().rposition(before)? as isize;
                (last_before + delta + 1).clamp(0, last)
            }
        }
    };
    order.get(target as usize)
}

/// `then` (RFC 3339, as GitHub writes it) as an age at `now`: `now`, `5m`, `3h`, `2d`, `6w`, `3y`.
/// Empty when `then` does not parse.
pub fn short_age(then: &str, now: SystemTime) -> String {
    let Some(then) = parse_rfc3339(then) else {
        return String::new();
    };
    let now = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64);
    let seconds = (now - then).max(0);
    match seconds {
        0..60 => "now".to_string(),
        60..3_600 => format!("{}m", seconds / 60),
        3_600..86_400 => format!("{}h", seconds / 3_600),
        86_400..604_800 => format!("{}d", seconds / 86_400),
        604_800..31_536_000 => format!("{}w", seconds / 604_800),
        _ => format!("{}y", seconds / 31_536_000),
    }
}

/// Seconds since the Unix epoch of an RFC 3339 time: `2020-01-01T10:00:00Z`, a fraction of a
/// second and a `+hh:mm` offset allowed.
pub fn parse_rfc3339(text: &str) -> Option<i64> {
    let (date, rest) = text.split_once(['T', 't', ' '])?;
    let mut parts = date.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let split = rest.find(['Z', 'z', '+', '-']).unwrap_or(rest.len());
    let (clock, zone) = rest.split_at(split);
    let mut fields = clock.split(':');
    let hour: i64 = fields.next()?.parse().ok()?;
    let minute: i64 = fields.next()?.parse().ok()?;
    let second: i64 = fields.next()?.split('.').next()?.parse().ok()?;
    let offset = match zone.chars().next() {
        None | Some('Z' | 'z') => 0,
        Some(sign) => {
            let (h, m) = zone[1..].split_once(':')?;
            let seconds = h.parse::<i64>().ok()? * 3_600 + m.parse::<i64>().ok()? * 60;
            if sign == '-' { -seconds } else { seconds }
        }
    };
    // Days from the civil date (Howard Hinnant's algorithm).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second - offset)
}

/// `1 reply` or `3 replies`.
/// The place note in a thread block's header: the badge already says `outdated`, so an outdated
/// thread anchored on its original code reads `on the original line`.
pub fn header_note(note: &str) -> String {
    if note == "outdated" || note.starts_with("outdated, originally") {
        "on the original line".to_string()
    } else {
        note.to_string()
    }
}

pub fn replies_text(count: usize) -> String {
    match count {
        1 => "1 reply".to_string(),
        n => format!("{n} replies"),
    }
}

/// Draws the block of `thread`. Every color comes from the theme. `line_height` is the height of
/// an editor line; the block is `plan.rows` of them tall.
pub fn render_thread_block(
    thread: &Thread,
    plan: &ThreadBlockPlan,
    now: SystemTime,
    line_height: Pixels,
    cx: &App,
) -> AnyElement {
    let colors = cx.theme().colors();
    let status = cx.theme().status();
    let word = thread_status(thread);
    let badge_color = if word == "resolved" {
        status.success
    } else {
        status.warning
    };
    let badge = div()
        .px(px(5.))
        .rounded(px(8.))
        .bg(badge_color.opacity(0.16))
        .text_color(badge_color)
        .text_xs()
        .child(word);
    let author = thread
        .comments
        .first()
        .map(|comment| comment.author.clone())
        .unwrap_or_default();
    let replies = thread.comments.len().saturating_sub(1);
    // The block is `plan.rows` lines tall with a margin above and below and a border around it, so
    // each row gives up its share of them and the last row is not cut off.
    let row_height = line_height - px((2.0 * BLOCK_MARGIN_Y + 2.0) / plan.rows.max(1) as f32);
    let row = move || {
        h_flex()
            .h(row_height)
            .w_full()
            .flex_none()
            .px_2()
            .gap_2()
            .items_center()
            .overflow_hidden()
            .whitespace_nowrap()
    };
    let mut shell = v_flex()
        .size_full()
        .overflow_hidden()
        .rounded(px(6.))
        .border_1()
        .border_color(colors.border)
        .bg(colors.elevated_surface_background);
    if thread.outdated {
        shell = shell.border_dashed();
    }

    if plan.collapsed {
        let first_line = thread
            .comments
            .first()
            .and_then(|comment| comment.body.lines().next())
            .unwrap_or_default()
            .to_string();
        let mut line = row()
            .text_sm()
            .child(badge)
            .child(div().text_color(colors.text_muted).child(author))
            .child(div().min_w_0().text_ellipsis().child(first_line));
        if replies > 0 {
            line = line.child(
                div()
                    .text_xs()
                    .text_color(colors.text_muted)
                    .child(replies_text(replies)),
            );
        }
        return block_frame(shell.child(line), plan, line_height);
    }

    let mut parts = vec![author];
    if replies > 0 {
        parts.push(replies_text(replies));
    }
    if let Some(note) = &plan.note {
        parts.push(header_note(note));
    }
    if let Some(first) = thread.comments.first() {
        let age = short_age(&first.created_at, now);
        if !age.is_empty() {
            parts.push(if age == "now" {
                age
            } else {
                format!("{age} ago")
            });
        }
    }
    let header = row()
        .text_xs()
        .text_color(colors.text_muted)
        .child(badge)
        .child(parts.join(" · "));
    let mut shell = shell.child(header);
    if let Some(quote) = &plan.quote {
        for line in quote_of(quote) {
            shell = shell.child(
                row()
                    .text_xs()
                    .font_buffer(cx)
                    .text_color(colors.text_muted)
                    .bg(colors.panel_background)
                    .child(line.to_string()),
            );
        }
    }
    for comment in &thread.comments {
        for (index, line) in body_lines(&comment.body).into_iter().enumerate() {
            let mut line_row = row().text_sm().text_color(colors.text);
            if index == 0 {
                line_row = line_row.child(
                    div()
                        .font_weight(gpui::FontWeight::BOLD)
                        .child(comment.author.clone()),
                );
            }
            line_row = line_row.child(div().min_w_0().text_ellipsis().child(line.to_string()));
            if index == 0 {
                line_row = line_row.child(div().flex_1()).child(
                    div()
                        .text_xs()
                        .text_color(colors.text_muted)
                        .child(short_age(&comment.created_at, now)),
                );
            }
            shell = shell.child(line_row);
        }
    }
    shell = shell.child(
        row()
            .text_xs()
            .font_buffer(cx)
            .text_color(colors.text_muted)
            .border_t_1()
            .border_color(colors.border_variant)
            .child("C-c r r reply")
            .child("C-c r X resolve"),
    );
    block_frame(shell, plan, line_height)
}

/// The margins around a drawn block.
fn block_frame(shell: gpui::Div, plan: &ThreadBlockPlan, line_height: Pixels) -> AnyElement {
    div()
        .w_full()
        .h(line_height * plan.rows as f32)
        .pl(px(BLOCK_INDENT))
        .pr(px(BLOCK_MARGIN_RIGHT))
        .py(px(BLOCK_MARGIN_Y))
        .child(shell)
        .into_any_element()
}

//! The public surface of the Review tab, for other features: reveal a place in the diff, list the
//! files and the hunks, hear when the tab opens, focuses a file or sees the head move, and find the
//! tab of a task.

use std::ops::Range;

use bongos_review_model::{FileStatus, PrFile};
use gpui::{App, Entity, Global, WeakEntity};

use crate::view::ReviewView;

pub use bongos_review_model::Side;

/// A place in a file's diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RevealTarget {
    pub file: String,
    /// A line, 1-based, on `side`.
    pub line: Option<u32>,
    pub side: Side,
    /// A hunk of the file, by its index; wins over `line`.
    pub hunk: Option<usize>,
}

/// The chip a Review tab shows while it follows a box of a diagram: its title and the places of
/// the box's hunks, in the order `n` and `p` step through them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeChip {
    pub title: String,
    pub hunks: Vec<RevealTarget>,
}

/// Why a place cannot be revealed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RevealError {
    #[error("{0} is not a file of this pull request")]
    NoSuchFile(String),
    #[error("{file} has no hunk {index}")]
    NoSuchHunk { file: String, index: usize },
    #[error("the diff is not open yet")]
    NoDiff,
}

/// A changed file, as other features see it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrFileSummary {
    pub path: String,
    pub old_path: Option<String>,
    pub status: FileStatus,
    pub added: u64,
    pub removed: u64,
    pub binary: bool,
}

impl From<&PrFile> for PrFileSummary {
    fn from(file: &PrFile) -> Self {
        Self {
            path: file.path.clone(),
            old_path: file.old_path.clone(),
            status: file.status,
            added: file.added,
            removed: file.removed,
            binary: file.binary,
        }
    }
}

/// A hunk of a loaded file. The ranges are 1-based lines, the end excluded: a hunk that only adds
/// lines has an empty `old_range`, one that only removes lines an empty `new_range`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HunkSummary {
    pub index: usize,
    pub old_range: Range<u32>,
    pub new_range: Range<u32>,
}

/// The events of the Review tab for other features.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewEvent {
    /// The diff of the tab is ready.
    Opened,
    /// A file was chosen or revealed.
    FileFocused(String),
    /// The head of the pull request moved.
    HeadMoved { old: String, new: String },
}

/// The Review tabs that are alive, by task.
#[derive(Default)]
struct Registry(Vec<(String, WeakEntity<ReviewView>)>);

impl Global for Registry {}

/// Finds the Review tab of a task.
pub struct ReviewSurface;

impl ReviewSurface {
    /// The newest live Review tab of `task_id`.
    pub fn for_task(task_id: &str, cx: &App) -> Option<Entity<ReviewView>> {
        cx.try_global::<Registry>()?
            .0
            .iter()
            .rev()
            .filter(|(id, _)| id == task_id)
            .find_map(|(_, view)| view.upgrade())
    }

    pub(crate) fn register(task_id: &str, view: WeakEntity<ReviewView>, cx: &mut App) {
        let registry = cx.default_global::<Registry>();
        registry.0.retain(|(_, weak)| weak.upgrade().is_some());
        registry.0.push((task_id.to_string(), view));
    }
}

/// The 1-based line number of the byte `offset` of `text`.
fn line_of_offset(text: &str, offset: usize) -> u32 {
    let offset = offset.min(text.len());
    text.as_bytes()[..offset]
        .iter()
        .filter(|byte| **byte == b'\n')
        .count() as u32
        + 1
}

/// The summaries of hunks given as (rows of the head, byte range of the base text). `rows` are
/// 0-based and the end is excluded; a range that ends in the middle of a line (a last line with no
/// newline) counts that line.
pub fn hunk_summaries(
    base: &str,
    hunks: impl IntoIterator<Item = (Range<(u32, u32)>, Range<usize>)>,
) -> Vec<HunkSummary> {
    hunks
        .into_iter()
        .enumerate()
        .map(|(index, (head, base_range))| {
            let new_start = head.start.0 + 1;
            let new_end = head.end.0 + 1 + u32::from(head.end.1 > 0);
            let old_start = line_of_offset(base, base_range.start);
            let ends_mid_line = base_range.end > base_range.start
                && base.as_bytes().get(base_range.end - 1) != Some(&b'\n');
            let old_end = if base_range.end > base_range.start {
                line_of_offset(base, base_range.end) + u32::from(ends_mid_line)
            } else {
                old_start
            };
            HunkSummary {
                index,
                old_range: old_start..old_end,
                new_range: new_start..new_end.max(new_start),
            }
        })
        .collect()
}

/// The rows drawn around one shown stretch (excerpt) of a file's diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HunkRows {
    /// The header above it: `@@ -14,9 +14,14 @@`.
    pub header: String,
    /// How many unchanged lines are hidden after it, up to the next stretch or the end of the
    /// file; 0 for none.
    pub folded_after: u32,
}

/// The header and fold rows of the shown stretches of a file. `shown` are the head lines each
/// stretch shows (1-based, the end excluded, in order); `line_count` is the number of lines of the
/// head; `hunks` are the file's hunks. A stretch's base lines are its head lines shifted by the
/// hunks before it, less what its own hunks added, plus what they removed.
pub fn hunk_rows(hunks: &[HunkSummary], shown: &[Range<u32>], line_count: u32) -> Vec<HunkRows> {
    shown
        .iter()
        .enumerate()
        .map(|(index, stretch)| {
            let mut shift: i64 = 0;
            let mut added: i64 = 0;
            let mut removed: i64 = 0;
            for hunk in hunks {
                let new_len = i64::from(hunk.new_range.end - hunk.new_range.start);
                let old_len = i64::from(hunk.old_range.end - hunk.old_range.start);
                let pure_removal = hunk.new_range.is_empty();
                let before = if pure_removal {
                    hunk.new_range.start < stretch.start
                } else {
                    hunk.new_range.end <= stretch.start
                };
                let inside = if pure_removal {
                    hunk.new_range.start >= stretch.start && hunk.new_range.start <= stretch.end
                } else {
                    hunk.new_range.start < stretch.end && hunk.new_range.end > stretch.start
                };
                if before {
                    shift += old_len - new_len;
                } else if inside {
                    added += new_len;
                    removed += old_len;
                }
            }
            let new_count = i64::from(stretch.end.saturating_sub(stretch.start));
            let old_start = (i64::from(stretch.start) + shift).max(1);
            let old_count = (new_count - added + removed).max(0);
            let next = shown
                .get(index + 1)
                .map_or(line_count + 1, |next| next.start);
            HunkRows {
                header: format!(
                    "@@ -{old_start},{old_count} +{},{new_count} @@",
                    stretch.start
                ),
                folded_after: next.saturating_sub(stretch.end),
            }
        })
        .collect()
}

/// The fold row after a stretch: `⋯ 6 unchanged lines (RET to expand)`.
pub fn fold_row_text(lines: u32) -> String {
    let noun = if lines == 1 { "line" } else { "lines" };
    format!("⋯ {lines} unchanged {noun} (RET to expand)")
}

/// The line of the head that shows the base line `line` in a unified diff: a removed line shows
/// at the start of the hunk that removed it, an unchanged one is shifted by the hunks before it.
pub fn left_line_to_head(hunks: &[HunkSummary], line: u32) -> u32 {
    let mut shift: i64 = 0;
    for hunk in hunks {
        if hunk.old_range.contains(&line) {
            return hunk.new_range.start;
        }
        if hunk.old_range.end > line {
            break;
        }
        shift += i64::from(hunk.new_range.end - hunk.new_range.start)
            - i64::from(hunk.old_range.end - hunk.old_range.start);
    }
    (i64::from(line) + shift).max(1) as u32
}

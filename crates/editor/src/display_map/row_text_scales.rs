//! Rows whose text is drawn, measured and soft-wrapped at a multiple of the editor font size.
//!
//! The line height never changes: a scaled row stays one display row (or one display row per
//! soft-wrapped piece) of the uniform line height.
//!
//! Which rows a range scales: every buffer row from the row of the range's start to the row of
//! its end, except an end at column 0 of a later row (the newline before it ends the range). All
//! display rows of a soft-wrapped buffer row share its scale. When ranges of different keys touch
//! the same row, the largest scale wins. Within one key the ranges must not overlap.

use std::{ops::Range, sync::Arc};

use collections::HashMap;
use multi_buffer::{Anchor, MultiBufferSnapshot, ToPoint as _};

use super::HighlightKey;

/// Text scales by key, each key's ranges sorted by start.
#[derive(Clone, Default, Debug)]
pub(crate) struct RowTextScales(Arc<HashMap<HighlightKey, Arc<[(Range<Anchor>, f32)]>>>);

/// A run of buffer rows (or tab rows) and their scale.
pub(crate) type ScaledRows = (Range<u32>, f32);

impl RowTextScales {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// These scales with `key`'s ranges replaced by `ranges` (removed when empty). Scales that are
    /// not finite and positive are dropped.
    pub(crate) fn with(
        &self,
        key: HighlightKey,
        mut ranges: Vec<(Range<Anchor>, f32)>,
        buffer: &MultiBufferSnapshot,
    ) -> Self {
        ranges.retain(|(_, scale)| scale.is_finite() && *scale > 0.);
        let mut map = (*self.0).clone();
        if ranges.is_empty() {
            map.remove(&key);
        } else {
            ranges.sort_by(|(a, _), (b, _)| a.start.cmp(&b.start, buffer));
            map.insert(key, ranges.into());
        }
        Self(Arc::new(map))
    }

    /// The scaled buffer rows of `key`, in order.
    pub(crate) fn rows_of(
        &self,
        key: HighlightKey,
        buffer: &MultiBufferSnapshot,
    ) -> Vec<ScaledRows> {
        self.0.get(&key).map_or_else(Vec::new, |ranges| {
            ranges
                .iter()
                .map(|(range, scale)| (row_span(range, buffer), *scale))
                .collect()
        })
    }

    /// The scaled buffer rows that touch the buffer rows `rows`, sorted by start row.
    pub(crate) fn rows_in(
        &self,
        rows: Range<u32>,
        buffer: &MultiBufferSnapshot,
    ) -> Vec<ScaledRows> {
        let mut found = Vec::new();
        for ranges in self.0.values() {
            // The ranges of one key do not overlap, so their ends are sorted like their starts.
            let first =
                ranges.partition_point(|(range, _)| row_span(range, buffer).end <= rows.start);
            for (range, scale) in &ranges[first..] {
                let span = row_span(range, buffer);
                if span.start >= rows.end {
                    break;
                }
                found.push((span, *scale));
            }
        }
        found.sort_by_key(|(span, _)| span.start);
        found
    }
}

/// The scale of `row` among `scaled` (rows in the same coordinates): the largest scale touching
/// it, or 1.
pub(crate) fn scale_at(scaled: &[ScaledRows], row: u32) -> f32 {
    scaled
        .iter()
        .take_while(|(span, _)| span.start <= row)
        .filter(|(span, _)| span.contains(&row))
        .map(|(_, scale)| *scale)
        .reduce(f32::max)
        .unwrap_or(1.)
}

fn row_span(range: &Range<Anchor>, buffer: &MultiBufferSnapshot) -> Range<u32> {
    let start = range.start.to_point(buffer);
    let end = range.end.to_point(buffer);
    let last = if end.column == 0 && end.row > start.row {
        end.row - 1
    } else {
        end.row.max(start.row)
    };
    start.row..last + 1
}

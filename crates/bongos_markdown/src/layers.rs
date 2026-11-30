//! The live view's layers and the window they work on (design D8). A layer draws one kind of
//! decoration (styles, heading sizes and spacers, images, table grids and conceals) from the index over the window: the
//! buffer rows on screen plus one screen above and one below. The addon refreshes every layer on a
//! scroll, a selection change, a new index and a resize, and clears every layer in source mode and
//! on detach.

use std::ops::Range;

use bongos_markdown_model::{MarkdownIndex, TextSlices};
use editor::display_map::DisplayRow;
use editor::{
    Anchor, Bias, DisplayPoint, Editor, MultiBufferOffset, MultiBufferSnapshot, ToOffset as _,
};
use gpui::Context;
use language::Point;

use crate::conceals::{ConcealLayer, LoadedImages};
use crate::headings::HeadingLayer;
use crate::images::ImageLayer;
use crate::styles::StyleLayer;
use crate::tables::{TableLayer, TablePads};

/// The screen height, in rows, used before the editor's first layout tells the real one.
pub const FALLBACK_SCREEN_ROWS: u32 = 40;

/// What a layer refreshes from.
pub struct LiveContext<'a> {
    /// The index in the offsets of `snapshot`.
    pub index: &'a MarkdownIndex,
    /// Bumped on every new parse result.
    pub generation: u64,
    pub snapshot: &'a language::BufferSnapshot,
    /// The window, in buffer offsets of `snapshot`.
    pub window: Range<usize>,
    /// Set when something besides the index, the text and the window changed (the theme, the
    /// mode), so a layer must not skip the refresh on its own cache.
    pub force: bool,
}

/// One kind of live decoration.
pub trait LiveLayer {
    /// Brings the layer's decorations in line with the index over the window.
    fn refresh(&mut self, live: &LiveContext<'_>, editor: &mut Editor, cx: &mut Context<Editor>);

    /// Removes everything the layer put on the editor.
    fn clear(&mut self, editor: &mut Editor, cx: &mut Context<Editor>);
}

/// The layers a new addon starts with, in refresh order. The image, table and conceal layers
/// share one [`LoadedImages`] set, and the image layer comes first so a refresh that places an
/// image's block hides its link in the same pass. The table layer comes before the conceal layer,
/// which draws the table pipes as wide as the table layer measured them in the same pass.
pub fn default_layers() -> Vec<Box<dyn LiveLayer>> {
    let images = LoadedImages::default();
    let pads = TablePads::default();
    vec![
        Box::new(StyleLayer::default()),
        Box::new(HeadingLayer::default()),
        Box::new(ImageLayer::new(images.clone())),
        Box::new(TableLayer::new(images.clone(), pads.clone())),
        Box::new(ConcealLayer::new(images, pads)),
    ]
}

/// The window of `editor`: the buffer rows on screen plus one screen above and one below, as
/// buffer offsets.
pub fn window(editor: &mut Editor, cx: &mut Context<Editor>) -> Range<usize> {
    let display = editor.display_snapshot(cx);
    let top = editor.scroll_position(cx).y.max(0.0).floor() as u32;
    let screen = editor
        .visible_line_count()
        .map_or(FALLBACK_SCREEN_ROWS, |lines| lines.ceil() as u32)
        .max(1);
    let max_row = display.max_point().row().0;
    let first = top.saturating_sub(screen).min(max_row);
    let last = top.saturating_add(screen.saturating_mul(2));
    let buffer = display.buffer_snapshot();
    let start = display.display_point_to_point(DisplayPoint::new(DisplayRow(first), 0), Bias::Left);
    let start = buffer.point_to_offset(start).0;
    let end = if last > max_row {
        buffer.len().0
    } else {
        let end =
            display.display_point_to_point(DisplayPoint::new(DisplayRow(last), 0), Bias::Left);
        buffer.point_to_offset(end).0
    };
    start..end.max(start)
}

/// `range` anchored so that text typed at either end stays outside it.
pub(crate) fn anchor_range(snapshot: &MultiBufferSnapshot, range: &Range<usize>) -> Range<Anchor> {
    snapshot.anchor_after(MultiBufferOffset(range.start))
        ..snapshot.anchor_before(MultiBufferOffset(range.end))
}

/// Whether the anchors [`anchor_range`] gives for sorted `ranges` are in buffer order, start to
/// end, so [`offsets`] can resolve them in one pass: no range is empty or overlaps the next.
/// Anchors keep their order as the text changes, so this holds for as long as they live.
pub(crate) fn in_order(ranges: &[Range<usize>]) -> bool {
    ranges.iter().all(|range| !range.is_empty())
        && ranges.windows(2).all(|pair| pair[0].end <= pair[1].start)
}

/// The offsets of `ranges` in `snapshot`: in one pass when `in_order` (see [`in_order`]), one at
/// a time otherwise.
pub(crate) fn offsets<'a>(
    snapshot: &MultiBufferSnapshot,
    ranges: impl IntoIterator<Item = &'a Range<Anchor>>,
    in_order: bool,
) -> Vec<Range<usize>> {
    if !in_order {
        return ranges
            .into_iter()
            .map(|range| range.start.to_offset(snapshot).0..range.end.to_offset(snapshot).0)
            .collect();
    }
    let ends = snapshot.summaries_for_anchors::<MultiBufferOffset, _>(
        ranges
            .into_iter()
            .flat_map(|range| [&range.start, &range.end]),
    );
    ends.chunks_exact(2)
        .map(|pair| pair[0].0..pair[1].0)
        .collect()
}

/// The whole lines of `snapshot` that `ranges` touch, read once each, for the model's planning.
pub fn held_text(
    snapshot: &language::BufferSnapshot,
    ranges: impl IntoIterator<Item = Range<usize>>,
) -> TextSlices {
    let len = snapshot.len();
    let lines: Vec<Range<usize>> = ranges
        .into_iter()
        .map(|range| {
            let start = snapshot.offset_to_point(range.start.min(len));
            let end = snapshot.offset_to_point(range.end.min(len).max(range.start.min(len)));
            snapshot.point_to_offset(Point::new(start.row, 0))
                ..snapshot.point_to_offset(Point::new(end.row, snapshot.line_len(end.row)))
        })
        .collect();
    TextSlices::new(len, lines, |range| snapshot.text_for_range(range).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use editor::MultiBuffer;
    use gpui::TestAppContext;

    #[gpui::test]
    fn offsets_resolve_out_of_order_anchors_one_at_a_time(cx: &mut TestAppContext) {
        let buffer = cx.update(|cx| MultiBuffer::build_simple("0123456789abcdef", cx));
        // An empty range and an overlap: the one-pass resolution cannot take these.
        let ranges = vec![2..6, 4..4, 5..9, 12..14];
        assert!(!in_order(&ranges));
        assert!(in_order(&[2..6, 6..9, 12..14]));
        let anchors: Vec<Range<Anchor>> = cx.update(|cx| {
            let snapshot = buffer.read(cx).snapshot(cx);
            ranges
                .iter()
                .map(|range| anchor_range(&snapshot, range))
                .collect()
        });
        let resolved = cx.update(|cx| offsets(&buffer.read(cx).snapshot(cx), &anchors, false));
        assert_eq!(resolved, ranges);

        // After an edit before them all, every range moves by the inserted length.
        cx.update(|cx| {
            buffer.update(cx, |buffer, cx| {
                buffer.edit(
                    [(MultiBufferOffset(0)..MultiBufferOffset(0), "xyz")],
                    None,
                    cx,
                )
            })
        });
        let resolved = cx.update(|cx| offsets(&buffer.read(cx).snapshot(cx), &anchors, false));
        let moved: Vec<Range<usize>> = ranges
            .iter()
            .map(|range| range.start + 3..range.end + 3)
            .collect();
        assert_eq!(resolved, moved);
    }
}

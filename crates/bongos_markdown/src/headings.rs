//! The heading layer: headings of levels 1 to 3 in the window are drawn at a multiple of the body
//! font size ([`heading_scale`]), and headings of levels 1 and 2 get a one-row spacer block above
//! them. The line height stays the one of the body text, so a scaled heading stays one row.
//!
//! Point never rests in a spacer: the editor's line moves clip a row inside a block forward (down)
//! or back (up), so `C-n` and `C-p` cross the spacer in one press.

use std::ops::Range;

use bongos_markdown_model::ElementKind;
use collections::HashSet;
use editor::display_map::{BlockPlacement, BlockProperties, BlockStyle, CustomBlockId};
use editor::{Anchor, Editor, HighlightKey, MultiBufferOffset, ToOffset as _};
use gpui::{Context, IntoElement as _, Styled as _, div};

use crate::layers::{LiveContext, LiveLayer};

/// The key the heading scales are set under.
pub const HEADING_SCALE_KEY: HighlightKey = HighlightKey::MarkdownLive(u8::MAX);

/// The text scale of a heading of `level`: 1.875, 1.5 and 1.25 for levels 1 to 3, none for the
/// others.
pub fn heading_scale(level: u8) -> Option<f32> {
    match level {
        1 => Some(1.875),
        2 => Some(1.5),
        3 => Some(1.25),
        _ => None,
    }
}

/// Whether a heading of `level` gets a spacer row above it.
pub fn has_spacer(level: u8) -> bool {
    matches!(level, 1 | 2)
}

/// A spacer the layer put on the editor.
struct Spacer {
    /// The start of the heading; the block sits above its row.
    anchor: Anchor,
    block: CustomBlockId,
}

/// The heading layer of one editor.
#[derive(Default)]
pub struct HeadingLayer {
    /// The scales set under [`HEADING_SCALE_KEY`].
    scales: Vec<(Range<Anchor>, f32)>,
    spacers: Vec<Spacer>,
    /// The index generation, buffer version and window of the last refresh.
    last: Option<(u64, clock::Global, Range<usize>)>,
}

impl LiveLayer for HeadingLayer {
    fn refresh(&mut self, live: &LiveContext<'_>, editor: &mut Editor, cx: &mut Context<Editor>) {
        let key = (
            live.generation,
            live.snapshot.version().clone(),
            live.window.clone(),
        );
        if !live.force && self.last.as_ref() == Some(&key) {
            return;
        }
        self.last = Some(key);

        let mut scales: Vec<(Range<usize>, f32)> = Vec::new();
        let mut spacers: Vec<usize> = Vec::new();
        for element in live.index.elements_in(live.window.clone()) {
            let ElementKind::Heading(level) = element.kind else {
                continue;
            };
            if let Some(scale) = heading_scale(level) {
                scales.push((element.range.clone(), scale));
            }
            if has_spacer(level) {
                spacers.push(element.range.start);
            }
        }
        scales.sort_by_key(|(range, _)| (range.start, range.end));

        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let offset = |anchor: &Anchor| anchor.to_offset(&snapshot).0;
        let applied: Vec<(Range<usize>, f32)> = self
            .scales
            .iter()
            .map(|(range, scale)| (offset(&range.start)..offset(&range.end), *scale))
            .collect();
        if applied != scales {
            self.scales = scales
                .into_iter()
                .map(|(range, scale)| {
                    (
                        snapshot.anchor_after(MultiBufferOffset(range.start))
                            ..snapshot.anchor_before(MultiBufferOffset(range.end)),
                        scale,
                    )
                })
                .collect();
            editor.set_row_text_scales(HEADING_SCALE_KEY, self.scales.clone(), cx);
        }

        let mut kept = vec![false; spacers.len()];
        let mut removed = HashSet::default();
        self.spacers.retain(|spacer| {
            let at = offset(&spacer.anchor);
            match (0..spacers.len()).find(|&ix| !kept[ix] && spacers[ix] == at) {
                Some(ix) => {
                    kept[ix] = true;
                    true
                }
                None => {
                    removed.insert(spacer.block);
                    false
                }
            }
        });
        if !removed.is_empty() {
            editor.remove_blocks(removed, None, cx);
        }
        let anchors: Vec<Anchor> = spacers
            .into_iter()
            .zip(kept)
            .filter(|(_, kept)| !kept)
            .map(|(start, _)| snapshot.anchor_after(MultiBufferOffset(start)))
            .collect();
        if !anchors.is_empty() {
            let properties = anchors.iter().map(|anchor| BlockProperties {
                placement: BlockPlacement::Above(*anchor),
                height: Some(1),
                style: BlockStyle::Spacer,
                render: std::sync::Arc::new(|cx: &mut editor::display_map::BlockContext| {
                    div()
                        .w_full()
                        .h(cx.line_height * cx.height as f32)
                        .into_any_element()
                }),
                priority: 0,
            });
            let blocks = editor.insert_blocks(properties, None, cx);
            self.spacers.extend(
                anchors
                    .into_iter()
                    .zip(blocks)
                    .map(|(anchor, block)| Spacer { anchor, block }),
            );
        }
    }

    fn clear(&mut self, editor: &mut Editor, cx: &mut Context<Editor>) {
        if !self.scales.is_empty() {
            self.scales.clear();
            editor.clear_row_text_scales(HEADING_SCALE_KEY, cx);
        }
        let blocks: HashSet<CustomBlockId> =
            self.spacers.drain(..).map(|spacer| spacer.block).collect();
        if !blocks.is_empty() {
            editor.remove_blocks(blocks, None, cx);
        }
        self.last = None;
    }
}

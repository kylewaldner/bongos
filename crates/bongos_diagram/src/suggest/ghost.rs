//! Ghosts: the suggestions a diagram tab shows over its canvas, never in the diagram. A
//! [`GhostState`] on each [`DiagramView`] holds the proposals offered, which one shows, and a title
//! ghost: the gray rest of a title being typed. Ghosts never touch the diagram, what the tab shows
//! of it ([`DiagramView::shown`]), the store, the layout or the scene, so saving writes the same
//! bytes with or without them.
//!
//! The proposal shown is painted after the scene: a box to add is a dashed box beside its anchor,
//! in a free spot found by [`place_ghost`] (it never moves a box), with its title, its kind and a
//! dashed edge from the anchor carrying the edge's label; an edge to add is a dashed edge between
//! its two boxes; a new kind is a ghost badge on its box. With nothing selected an "after <title>"
//! tag names the anchor. A ghost whose boxes are gone from the diagram is cleared on the next
//! paint.
//!
//! An edit of the diagram (by this tab or another one), a change of the selection, Esc and typing
//! a title dismiss the ghosts. While a canvas ghost shows, a review canvas's key context gains
//! `suggestion` (see [`key_context`]).

use bongos_diagram_model::layout::{Point, Rect};
use bongos_suggest_model::types::{Proposal, SuggestOp};
use gpui::{AnyElement, Context, Hsla, PathBuilder, Pixels, canvas, div, point, prelude::*, px};
use theme::ActiveTheme as _;
use util::ResultExt as _;

use crate::paint::{CanvasScene, ViewportTransform};
use crate::view::DiagramView;

/// The size of a ghost box, in diagram units.
pub const GHOST_SIZE: (f64, f64) = (160.0, 60.0);
/// The room between a ghost box and its anchor (and any other box), in diagram units.
pub const GHOST_GAP: f64 = 40.0;
/// How many rings of spots around the anchor [`place_ghost`] tries before it gives up on them.
const PLACEMENT_RINGS: usize = 8;
/// The key context word a review canvas gains while a ghost shows.
pub const SUGGESTION_CONTEXT: &str = "suggestion";
/// The dash pattern of the ghost edge, in pixels.
const GHOST_DASH: [f32; 2] = [6.0, 4.0];
/// The width of the ghost edge, in pixels.
const GHOST_EDGE_WIDTH: f32 = 1.0;
/// The length of the ghost edge's arrowhead, in pixels.
const GHOST_ARROW: f32 = 8.0;

/// The gray rest of a title being typed, and the box whose title it continues.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TitleGhost {
    pub box_id: String,
    pub text: String,
}

/// The ghosts of one tab: see the module documentation.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GhostState {
    proposals: Vec<Proposal>,
    index: usize,
    title: Option<TitleGhost>,
    /// The title completion being looked up; dropped (and so cancelled) with the ghosts.
    title_query: TitleQuery,
}

/// The running lookup of a title completion. Clones to none, compares equal and prints as a
/// flag, so [`GhostState`] keeps its derives.
#[derive(Default)]
pub struct TitleQuery(Option<gpui::Task<()>>);

impl Clone for TitleQuery {
    fn clone(&self) -> Self {
        Self(None)
    }
}

impl PartialEq for TitleQuery {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl std::fmt::Debug for TitleQuery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TitleQuery({})", self.0.is_some())
    }
}

impl GhostState {
    /// Replaces the title lookup; the one it replaces is dropped, which cancels it.
    pub fn set_title_query(&mut self, query: Option<gpui::Task<()>>) {
        self.title_query = TitleQuery(query);
    }

    /// Takes the running title lookup out, leaving none.
    pub fn take_title_query(&mut self) -> Option<gpui::Task<()>> {
        self.title_query.0.take()
    }

    /// Whether a title lookup is running.
    pub fn has_title_query(&self) -> bool {
        self.title_query.0.is_some()
    }

    /// Shows `proposals`, the one at `index` (held inside the list). No proposals shows none.
    pub fn show(&mut self, proposals: Vec<Proposal>, index: usize) {
        self.index = index.min(proposals.len().saturating_sub(1));
        self.proposals = proposals;
    }

    /// Clears every ghost; true when one showed.
    pub fn clear(&mut self) -> bool {
        let showed = self.is_showing() || self.title.is_some();
        *self = Self::default();
        showed
    }

    /// Whether a canvas ghost (a proposal, not a title ghost) shows.
    pub fn is_showing(&self) -> bool {
        !self.proposals.is_empty()
    }

    pub fn proposals(&self) -> &[Proposal] {
        &self.proposals
    }

    /// The index of the proposal shown.
    pub fn index(&self) -> usize {
        self.index
    }

    /// The proposal shown.
    pub fn current(&self) -> Option<&Proposal> {
        self.proposals.get(self.index)
    }

    pub fn title(&self) -> Option<&TitleGhost> {
        self.title.as_ref()
    }

    pub fn set_title(&mut self, title: Option<TitleGhost>) {
        self.title = title;
    }

    /// Drops the ghosts whose boxes are not among `exists`: true when one was dropped.
    pub fn retain_existing(&mut self, exists: impl Fn(&str) -> bool) -> bool {
        let mut dropped = false;
        if let Some(current) = self.current()
            && !boxes_of(&current.op).into_iter().all(&exists)
        {
            self.proposals.clear();
            self.index = 0;
            dropped = true;
        }
        if let Some(title) = &self.title
            && !exists(&title.box_id)
        {
            self.title = None;
            dropped = true;
        }
        dropped
    }

    /// The state as `diagram: dump state` writes it down.
    pub fn dump_json(&self) -> serde_json::Value {
        serde_json::json!({
            "showing": self.is_showing(),
            "index": self.index,
            "proposals": self.proposals,
            "title": self.title.as_ref().map(|title| serde_json::json!({
                "box": title.box_id,
                "text": title.text,
            })),
        })
    }
}

/// The boxes a proposal is about, which must all exist for it to show; the anchor first.
pub fn boxes_of(op: &SuggestOp) -> Vec<&str> {
    match op {
        SuggestOp::AddBox { anchor, .. } => vec![anchor.as_str()],
        SuggestOp::AddEdge { from, to, .. } => vec![from.as_str(), to.as_str()],
        SuggestOp::SetKind { id, .. } => vec![id.as_str()],
    }
}

/// The key context of a tab's root: focus mode, then a title being typed, then freeform, then a
/// review canvas, which alone gains [`SUGGESTION_CONTEXT`] while a canvas ghost shows.
pub fn key_context(focus: bool, editing_title: bool, freeform: bool, ghost: bool) -> &'static str {
    if focus {
        "DiagramCanvas DiagramFocus"
    } else if freeform && editing_title {
        // A title is being typed: the canvas keys must not take the letters.
        "DiagramEditing"
    } else if freeform {
        crate::freeform::KEY_CONTEXT
    } else if ghost {
        "DiagramCanvas suggestion"
    } else {
        "DiagramCanvas"
    }
}

fn overlaps(a: &Rect, b: &Rect) -> bool {
    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
}

/// `rect` grown by `by` on every side.
fn inflate(rect: &Rect, by: f64) -> Rect {
    Rect {
        x: rect.x - by,
        y: rect.y - by,
        width: rect.width + 2.0 * by,
        height: rect.height + 2.0 * by,
    }
}

/// Where a ghost box of `width` by `height` goes beside `anchor`: the first spot of the right,
/// below, left and above it, [`GHOST_GAP`] away and then a box further at a time, that is at least
/// [`GHOST_GAP`] from every one of `occupied`; else to the right of everything, [`GHOST_GAP`]
/// from the rightmost.
pub fn place_ghost(anchor: Rect, width: f64, height: f64, occupied: &[Rect]) -> Rect {
    let free = |rect: &Rect| {
        !occupied
            .iter()
            .any(|other| overlaps(rect, &inflate(other, GHOST_GAP)))
    };
    for ring in 0..PLACEMENT_RINGS {
        let across = GHOST_GAP + ring as f64 * (width + GHOST_GAP);
        let down = GHOST_GAP + ring as f64 * (height + GHOST_GAP);
        let spots = [
            (anchor.right() + across, anchor.y),
            (anchor.x, anchor.bottom() + down),
            (anchor.x - across - width, anchor.y),
            (anchor.x, anchor.y - down - height),
        ];
        for (x, y) in spots {
            let rect = Rect {
                x,
                y,
                width,
                height,
            };
            if free(&rect) {
                return rect;
            }
        }
    }
    let right = occupied
        .iter()
        .map(Rect::right)
        .fold(anchor.right(), f64::max);
    Rect {
        x: right + GHOST_GAP,
        y: anchor.y,
        width,
        height,
    }
}

/// Where the line from the center of `rect` toward `toward` leaves it.
fn border_point(rect: &Rect, toward: Point) -> Point {
    let center = rect.center();
    let (dx, dy) = (toward.x - center.x, toward.y - center.y);
    if dx == 0.0 && dy == 0.0 {
        return center;
    }
    let sx = if dx == 0.0 {
        f64::INFINITY
    } else {
        rect.width / 2.0 / dx.abs()
    };
    let sy = if dy == 0.0 {
        f64::INFINITY
    } else {
        rect.height / 2.0 / dy.abs()
    };
    let s = sx.min(sy).min(1.0);
    Point::new(center.x + dx * s, center.y + dy * s)
}

/// A ghost edge, in diagram units.
#[derive(Clone, Debug, PartialEq)]
pub struct GhostEdge {
    pub from: Point,
    pub to: Point,
    pub label: Option<String>,
}

/// What the ghost shown draws, in diagram units.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GhostLayout {
    /// The box to add, with its title and kind.
    pub ghost_box: Option<(Rect, String, Option<String>)>,
    pub edge: Option<GhostEdge>,
    /// A new kind, on the box it would change.
    pub badge: Option<(Rect, String)>,
    /// The "after <title>" tag and the rectangle it sits above.
    pub after: Option<(Rect, String)>,
}

/// What the proposal shown in `ghosts` draws over `scene`; `None` when nothing shows or one of its
/// boxes is not in the scene. `selected` is the selected box: without one, the anchor is named.
pub fn layout(
    scene: &CanvasScene,
    ghosts: &GhostState,
    selected: Option<&str>,
) -> Option<GhostLayout> {
    let proposal = ghosts.current()?;
    let find = |id: &str| scene.boxes.iter().find(|b| b.id.as_ref() == id);
    let anchor_id = *boxes_of(&proposal.op).first()?;
    let anchor = find(anchor_id)?;
    let mut layout = GhostLayout::default();
    let mut tag_over = anchor.rect;
    match &proposal.op {
        SuggestOp::AddBox {
            title,
            kind,
            edge_label,
            ..
        } => {
            // Groups that hold the anchor do not push the ghost out of them.
            let occupied: Vec<Rect> = scene
                .boxes
                .iter()
                .map(|b| b.rect)
                .filter(|rect| !(rect.contains(&anchor.rect) && *rect != anchor.rect))
                .collect();
            let rect = place_ghost(anchor.rect, GHOST_SIZE.0, GHOST_SIZE.1, &occupied);
            layout.edge = Some(GhostEdge {
                from: border_point(&anchor.rect, rect.center()),
                to: border_point(&rect, anchor.rect.center()),
                label: edge_label.clone(),
            });
            layout.ghost_box = Some((rect, title.clone(), kind.clone()));
            tag_over = rect;
        }
        SuggestOp::AddEdge { to, label, .. } => {
            let to = find(to)?;
            layout.edge = Some(GhostEdge {
                from: border_point(&anchor.rect, to.rect.center()),
                to: border_point(&to.rect, anchor.rect.center()),
                label: label.clone(),
            });
        }
        SuggestOp::SetKind { kind, .. } => {
            layout.badge = Some((anchor.rect, kind.clone()));
        }
    }
    if selected.is_none() {
        layout.after = Some((tag_over, format!("after {}", anchor.title)));
    }
    Some(layout)
}

/// Where the title ghost goes: below the box whose title it continues, and its text.
pub fn title_layout(scene: &CanvasScene, ghosts: &GhostState) -> Option<(Rect, String)> {
    let title = ghosts.title()?;
    let scene_box = scene.boxes.iter().find(|b| b.id.as_ref() == title.box_id)?;
    Some((scene_box.rect, title.text.clone()))
}

impl DiagramView {
    /// The ghosts of the tab.
    pub fn ghosts(&self) -> &GhostState {
        &self.ghosts
    }

    /// Shows `proposals` as ghosts, the one at `index`.
    pub fn show_ghosts(&mut self, proposals: Vec<Proposal>, index: usize, cx: &mut Context<Self>) {
        self.ghosts.show(proposals, index);
        cx.notify();
    }

    /// Shows (or clears) the gray rest of a title being typed.
    pub fn set_title_ghost(&mut self, title: Option<TitleGhost>, cx: &mut Context<Self>) {
        if self.ghosts.title() != title.as_ref() {
            self.ghosts.set_title(title);
            cx.notify();
        }
    }

    /// Clears every ghost; true when one showed.
    pub fn clear_ghosts(&mut self, cx: &mut Context<Self>) -> bool {
        let cleared = self.ghosts.clear();
        if cleared {
            cx.notify();
        }
        cleared
    }

    /// Clears the ghosts whose boxes are gone from the diagram, as a paint does.
    pub(crate) fn validate_ghosts(&mut self) -> bool {
        let shown = self.shown().cloned();
        self.ghosts.retain_existing(|id| {
            shown
                .as_ref()
                .is_some_and(|shown| shown.nodes.iter().any(|node| node.id == id))
        })
    }
}

/// The ghosts drawn over the canvas, after the scene. The ghosts whose boxes are gone are cleared
/// first. `None` when nothing shows.
pub fn overlay(view: &mut DiagramView, cx: &Context<DiagramView>) -> Option<AnyElement> {
    view.validate_ghosts();
    let transform = view.transform();
    let layout = layout(&view.scene, &view.ghosts, view.selected());
    if layout.is_none() && view.ghosts.is_showing() {
        // The anchor is in the diagram but the scene cannot draw it: no invisible ghost keeps the
        // `suggestion` key context.
        view.ghosts.show(Vec::new(), 0);
    }
    let title = title_layout(&view.scene, &view.ghosts);
    if layout.is_none() && title.is_none() {
        return None;
    }
    let colors = cx.theme().colors();
    let (muted, border, fill) = (
        colors.text_muted,
        colors.border_variant,
        colors.ghost_element_background,
    );
    let mut root = div().absolute().top_0().left_0().size_full();
    if let Some(layout) = layout {
        if let Some(edge) = &layout.edge {
            root = root.child(edge_element(edge, &transform, muted));
            if let Some(label) = &edge.label {
                let middle = Point::new(
                    (edge.from.x + edge.to.x) / 2.0,
                    (edge.from.y + edge.to.y) / 2.0,
                );
                let at = transform.to_screen(middle);
                root = root.child(
                    div()
                        .absolute()
                        .left(at.x)
                        .top(at.y)
                        .text_xs()
                        .italic()
                        .text_color(muted)
                        .child(label.clone()),
                );
            }
        }
        if let Some((rect, title, kind)) = &layout.ghost_box {
            let bounds = transform.rect_to_screen(rect);
            root = root.child(
                div()
                    .absolute()
                    .left(bounds.origin.x)
                    .top(bounds.origin.y)
                    .w(bounds.size.width)
                    .h(bounds.size.height)
                    .p_1()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .items_center()
                    .overflow_hidden()
                    .rounded_sm()
                    .border_1()
                    .border_dashed()
                    .border_color(border)
                    .bg(fill)
                    .text_sm()
                    .italic()
                    .text_color(muted)
                    .child(title.clone())
                    .children(kind.clone().map(|kind| badge(kind, border, muted))),
            );
        }
        if let Some((rect, kind)) = &layout.badge {
            let bounds = transform.rect_to_screen(rect);
            root = root.child(
                div()
                    .absolute()
                    .left(bounds.origin.x + bounds.size.width - px(4.0))
                    .top(bounds.origin.y - px(10.0))
                    .child(badge(kind.clone(), border, muted)),
            );
        }
        if let Some((rect, tag)) = &layout.after {
            let bounds = transform.rect_to_screen(rect);
            root = root.child(
                div()
                    .absolute()
                    .left(bounds.origin.x)
                    .top(bounds.origin.y - px(18.0))
                    .text_xs()
                    .text_color(muted)
                    .child(tag.clone()),
            );
        }
    }
    if let Some((rect, text)) = title {
        let bounds = transform.rect_to_screen(&rect);
        root = root.child(
            div()
                .absolute()
                .left(bounds.origin.x)
                .top(bounds.origin.y + bounds.size.height + px(2.0))
                .text_sm()
                .text_color(muted)
                .child(text),
        );
    }
    Some(root.into_any_element())
}

/// A ghost kind badge.
fn badge(kind: String, border: Hsla, text: Hsla) -> impl IntoElement {
    div()
        .px_1()
        .rounded_sm()
        .border_1()
        .border_dashed()
        .border_color(border)
        .text_xs()
        .text_color(text)
        .child(kind)
}

/// The dashed ghost edge with an arrowhead at its end, painted on a canvas over the tab's.
fn edge_element(edge: &GhostEdge, transform: &ViewportTransform, color: Hsla) -> AnyElement {
    let (from, to) = (transform.to_screen(edge.from), transform.to_screen(edge.to));
    canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            let shift = |p: gpui::Point<Pixels>| p + bounds.origin;
            let dash = GHOST_DASH.map(px);
            let mut line = PathBuilder::stroke(px(GHOST_EDGE_WIDTH)).dash_array(&dash);
            line.move_to(shift(from));
            line.line_to(shift(to));
            if let Some(path) = line.build().log_err() {
                window.paint_path(path, color);
            }
            let (dx, dy) = (f32::from(to.x - from.x), f32::from(to.y - from.y));
            let length = (dx * dx + dy * dy).sqrt();
            if length > GHOST_ARROW {
                let (ux, uy) = (dx / length, dy / length);
                let base = point(to.x - px(ux * GHOST_ARROW), to.y - px(uy * GHOST_ARROW));
                let half = GHOST_ARROW / 2.0;
                let left = point(base.x - px(uy * half), base.y + px(ux * half));
                let right = point(base.x + px(uy * half), base.y - px(ux * half));
                let mut head = PathBuilder::fill();
                head.add_polygon(&[shift(to), shift(left), shift(right)], true);
                if let Some(path) = head.build().log_err() {
                    window.paint_path(path, color);
                }
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
    .into_any_element()
}

#[cfg(test)]
#[path = "ghost_tests.rs"]
mod tests;

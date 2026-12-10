//! Pointer gestures of a freeform diagram, dispatched on the active tool through
//! [`ToolGesture`](super::ToolGesture). Each function says whether the freeform mode took the event;
//! false leaves it to the review canvas.
//!
//! * The box tool: a drag draws a box of that size, a click makes the default size, and the new box
//!   is edited at once.
//! * The text tool: a click makes a text node there and edits it.
//! * The select tool: a press on a box moves the selection (shift-click toggles), a press on a
//!   handle of the one selected box resizes it, and a press on empty canvas draws a rubber band.
//! * The note tool: a click is a note on the box there, or a sticky note on empty canvas
//!   ([`sticky`](super::sticky)).
//!
//! A drag moves the boxes in the shown scene in place and changes nothing else: the diagram shown,
//! the store and the history stay as they were. The drop commits once through the funnel, so a
//! gesture is one step. Snapping goes to the grid and to the other boxes (guides are drawn); Alt held
//! or `diagram.snap` off skips it.

use std::rc::Rc;

use bongos_diagram_model::geometry::{
    self, Axis, GroupFrame, Guide, Handle, MIN_HEIGHT, MIN_WIDTH, Membership, Size,
};
use bongos_diagram_model::layout::{Point, Rect};
use bongos_diagram_model::{Diagram, Node, NodeType};
use gpui::{
    AnyElement, App, Context, Div, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Window,
    div, prelude::*, px,
};
use settings::Settings as _;
use theme::ActiveTheme as _;

use super::tools::{self, Tool};
use super::{ToolGesture, arrange, arrows, select, title_edit};
use crate::DiagramSettings;
use crate::paint::CanvasScene;
use crate::store::edit::DiagramEdit;
use crate::view::{DRAG_THRESHOLD, DiagramView};

/// The size of a box a click of the box tool makes, in diagram units.
const NEW_BOX_SIZE: (f64, f64) = (160.0, 60.0);

/// How close, in pixels, the pointer must be to a corner or an edge to take it as a handle.
const CORNER_PIXELS: f64 = 6.0;
const EDGE_PIXELS: f64 = 4.0;

/// What is drawn over the canvas while a gesture goes on.
#[derive(Clone, Copy)]
struct Preview {
    rect: Rect,
    /// A rubber band, else a box being drawn.
    band: bool,
}

/// What every freeform tab keeps for this part.
#[derive(Default)]
pub struct State {
    active: Option<Box<dyn ToolGesture>>,
    guides: Vec<Guide>,
    preview: Option<Preview>,
}

/// Registers this part at start-up.
pub fn register(_cx: &mut App) {}

/// Adds this part's actions and listeners to the root `div` of a freeform tab.
pub fn bind(root: Div, _cx: &Context<DiagramView>) -> Div {
    root
}

/// What this part adds to the paint of a freeform tab: the guides of a snap, the box being drawn
/// and the rubber band.
pub fn overlay(view: &DiagramView, cx: &Context<DiagramView>) -> Option<AnyElement> {
    let state = &view.freeform.pointer;
    if state.guides.is_empty() && state.preview.is_none() {
        return None;
    }
    let transform = view.transform();
    let colors = cx.theme().colors();
    let mut layer = div().absolute().left(px(0.0)).top(px(0.0)).size_full();
    for guide in &state.guides {
        let line = div().absolute().bg(colors.text_accent);
        layer = layer.child(match guide.axis {
            Axis::X => line
                .left(px(
                    ((guide.position - transform.pan.x) * transform.zoom) as f32
                ))
                .top(px(0.0))
                .w(px(1.0))
                .h_full(),
            Axis::Y => line
                .top(px(
                    ((guide.position - transform.pan.y) * transform.zoom) as f32
                ))
                .left(px(0.0))
                .h(px(1.0))
                .w_full(),
        });
    }
    if let Some(preview) = state.preview {
        let screen = transform.rect_to_screen(&preview.rect);
        layer = layer.child(
            div()
                .absolute()
                .left(screen.origin.x)
                .top(screen.origin.y)
                .w(screen.size.width)
                .h(screen.size.height)
                .border_1()
                .border_color(colors.border_focused)
                .bg(colors
                    .border_focused
                    .opacity(if preview.band { 0.08 } else { 0.15 })),
        );
    }
    Some(layer.into_any_element())
}

/// Draws `rect` as the frame of the gesture going on (a group being drawn).
pub(super) fn show_preview(view: &mut DiagramView, rect: Rect) {
    view.freeform.pointer.preview = Some(Preview { rect, band: false });
}

/// The guides of the snap going on.
pub fn guides(view: &DiagramView) -> &[Guide] {
    &view.freeform.pointer.guides
}

/// Whether a gesture is going on.
pub fn is_active(view: &DiagramView) -> bool {
    view.freeform.pointer.active.is_some()
}

/// A press of the left button; true when the active tool took it. A press ends a title edit going
/// on first.
pub fn press(
    view: &mut DiagramView,
    event: &MouseDownEvent,
    window: &mut Window,
    cx: &mut Context<DiagramView>,
) -> bool {
    cancel(view, cx);
    title_edit::commit_focus(view, window, cx);
    let text_click = tools::active(view) == Tool::Text && view.box_at(event.position).is_none();
    let click = text_click || tools::active(view) == Tool::Note;
    let mut gesture: Box<dyn ToolGesture> = match tools::active(view) {
        Tool::Box => Box::new(CreateGesture::default()),
        Tool::Text if view.box_at(event.position).is_none() => Box::new(TextGesture),
        Tool::Select | Tool::Text => Box::new(SelectGesture::default()),
        Tool::Arrow => Box::new(arrows::ArrowGesture::default()),
        Tool::Group => Box::new(super::groups::GroupGesture::default()),
        Tool::Note => Box::new(super::sticky::NoteGesture),
    };
    if !gesture.press(view, event, window, cx) {
        return false;
    }
    // A click of the text or note tool is over at once; the other gestures go on until the
    // release.
    if !click {
        view.freeform.pointer.active = Some(gesture);
    }
    true
}

/// The pointer moved; true when a gesture is going on and took it.
pub fn drag(view: &mut DiagramView, event: &MouseMoveEvent, cx: &mut Context<DiagramView>) -> bool {
    let Some(mut gesture) = view.freeform.pointer.active.take() else {
        return false;
    };
    if event.pressed_button.is_none() {
        // The button went up where this tab did not see it.
        gesture.cancel(view, cx);
        clear_marks(view, cx);
        return true;
    }
    gesture.drag(view, event, cx);
    view.freeform.pointer.active = Some(gesture);
    true
}

/// The button was released; true when a gesture was going on and took it.
pub fn release(
    view: &mut DiagramView,
    event: &MouseUpEvent,
    window: &mut Window,
    cx: &mut Context<DiagramView>,
) -> bool {
    let Some(mut gesture) = view.freeform.pointer.active.take() else {
        return false;
    };
    clear_marks(view, cx);
    gesture.release(view, event, window, cx);
    true
}

/// Ends the gesture going on, if any, and puts the boxes back; nothing is committed.
pub fn cancel(view: &mut DiagramView, cx: &mut Context<DiagramView>) {
    if let Some(mut gesture) = view.freeform.pointer.active.take() {
        gesture.cancel(view, cx);
        clear_marks(view, cx);
    }
}

fn clear_marks(view: &mut DiagramView, cx: &mut Context<DiagramView>) {
    view.freeform.pointer.guides.clear();
    view.freeform.pointer.preview = None;
    cx.notify();
}

/// Where `position` (in the window) is on the diagram.
pub(super) fn world(view: &DiagramView, position: gpui::Point<Pixels>) -> Point {
    let transform = view.transform();
    let on_canvas = position - view.viewport.get().origin;
    Point::new(
        transform.pan.x + f64::from(on_canvas.x) / transform.zoom,
        transform.pan.y + f64::from(on_canvas.y) / transform.zoom,
    )
}

/// Whether the pointer moved far enough from `start` to be a drag and not a click.
pub(super) fn past_threshold(start: gpui::Point<Pixels>, now: gpui::Point<Pixels>) -> bool {
    let delta = now - start;
    let threshold = px(DRAG_THRESHOLD);
    delta.x.abs() >= threshold || delta.y.abs() >= threshold
}

/// The rectangle with the corners `a` and `b`.
pub(super) fn spanning(a: Point, b: Point) -> Rect {
    Rect {
        x: a.x.min(b.x),
        y: a.y.min(b.y),
        width: (a.x - b.x).abs(),
        height: (a.y - b.y).abs(),
    }
}

/// Whether this drag snaps: snapping is on for the tab (`diagram.snap`, or `toggle snap`) and Alt
/// is not held.
fn snapping(view: &DiagramView, event: &MouseMoveEvent, cx: &Context<DiagramView>) -> bool {
    arrange::snap_enabled(view, cx) && !event.modifiers.alt
}

/// Moves the boxes of the shown scene to `places`, in place; the diagram, the store and the history
/// are not touched.
fn place_live(view: &mut DiagramView, places: &[(String, Rect)]) {
    if Rc::get_mut(&mut view.scene).is_none() {
        // The last frame still holds the scene: make another, from the diagram as shown.
        let Some(shown) = view.shown().cloned() else {
            return;
        };
        view.scene = Rc::new(CanvasScene::freeform(&shown));
    }
    if let Some(scene) = Rc::get_mut(&mut view.scene) {
        let places: Vec<(&str, Rect)> = places
            .iter()
            .map(|(id, rect)| (id.as_str(), *rect))
            .collect();
        scene.place_boxes(&places);
    }
}

/// The rectangle of the box `id` in the scene.
fn scene_rect(view: &DiagramView, id: &str) -> Option<Rect> {
    view.scene
        .boxes
        .iter()
        .find(|scene_box| scene_box.id.as_ref() == id)
        .map(|scene_box| scene_box.rect)
}

/// The boxes of the scene but `except`, for a snap to follow.
fn neighbors(view: &DiagramView, except: &[String]) -> Vec<(String, Rect)> {
    view.scene
        .boxes
        .iter()
        .filter(|scene_box| !except.iter().any(|id| id.as_str() == scene_box.id.as_ref()))
        .map(|scene_box| (scene_box.id.to_string(), scene_box.rect))
        .collect()
}

pub(super) fn rounded(rect: Rect) -> (i64, i64, i64, i64) {
    (
        rect.x.round() as i64,
        rect.y.round() as i64,
        rect.width.round() as i64,
        rect.height.round() as i64,
    )
}

// The box tool.

/// Draws a box: a drag sizes it, a click makes the default size.
#[derive(Default)]
struct CreateGesture {
    start: Option<(gpui::Point<Pixels>, Point)>,
    drawn: Option<Rect>,
}

impl ToolGesture for CreateGesture {
    fn press(
        &mut self,
        view: &mut DiagramView,
        event: &MouseDownEvent,
        _window: &mut Window,
        _cx: &mut Context<DiagramView>,
    ) -> bool {
        self.start = Some((event.position, world(view, event.position)));
        true
    }

    fn drag(
        &mut self,
        view: &mut DiagramView,
        event: &MouseMoveEvent,
        cx: &mut Context<DiagramView>,
    ) {
        let Some((start_px, start)) = self.start else {
            return;
        };
        if self.drawn.is_none() && !past_threshold(start_px, event.position) {
            return;
        }
        let rect = spanning(start, world(view, event.position));
        self.drawn = Some(rect);
        view.freeform.pointer.preview = Some(Preview { rect, band: false });
        cx.notify();
    }

    fn release(
        &mut self,
        view: &mut DiagramView,
        _event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<DiagramView>,
    ) {
        let Some((_, start)) = self.start else {
            return;
        };
        let rect = match self.drawn {
            Some(drawn) => Rect {
                width: drawn.width.max(MIN_WIDTH),
                height: drawn.height.max(MIN_HEIGHT),
                ..drawn
            },
            None => Rect {
                x: start.x - NEW_BOX_SIZE.0 / 2.0,
                y: start.y - NEW_BOX_SIZE.1 / 2.0,
                width: NEW_BOX_SIZE.0,
                height: NEW_BOX_SIZE.1,
            },
        };
        let Some(shown) = view.shown().cloned() else {
            return;
        };
        let id = title_edit::fresh_id(&shown);
        let (x, y, width, height) = rounded(rect);
        let node = Node::new(&id, NodeType::Text, x, y, width, height);
        if super::commit::commit(view, "add box", vec![DiagramEdit::AddNode(node)], cx).is_err() {
            return;
        }
        select::select(view, &id, cx);
        tools::after_use(view, cx);
        title_edit::begin(view, &id, window, cx);
    }

    fn cancel(&mut self, _view: &mut DiagramView, _cx: &mut Context<DiagramView>) {}
}

// The text tool.

/// A click of the text tool: a text node there, edited at once.
struct TextGesture;

impl ToolGesture for TextGesture {
    fn press(
        &mut self,
        view: &mut DiagramView,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<DiagramView>,
    ) -> bool {
        title_edit::text_tool_click(view, event.position, window, cx);
        true
    }

    fn drag(&mut self, _: &mut DiagramView, _: &MouseMoveEvent, _: &mut Context<DiagramView>) {}

    fn release(
        &mut self,
        _: &mut DiagramView,
        _: &MouseUpEvent,
        _: &mut Window,
        _: &mut Context<DiagramView>,
    ) {
    }

    fn cancel(&mut self, _: &mut DiagramView, _: &mut Context<DiagramView>) {}
}

// The select tool.

enum Mode {
    /// Nothing goes on (a shift-click was handled at the press).
    Idle,
    /// The selection moves.
    Move {
        /// The box pressed; it is the one that snaps.
        pressed: String,
        /// Every box that moves, with where it began: the selection and what its groups hold.
        origins: Vec<(String, Rect)>,
        /// The boxes the user selected.
        roots: Vec<String>,
        /// Where the boxes are now.
        target: Vec<(String, Rect)>,
        start: gpui::Point<Pixels>,
        moved: bool,
    },
    /// A rubber band on empty canvas.
    Band {
        start_px: gpui::Point<Pixels>,
        start: Point,
        /// What was selected before, kept when shift is held.
        base: Vec<String>,
        band: Option<Rect>,
    },
    /// A handle of the one selected box.
    Resize {
        id: String,
        handle: Handle,
        origin: Rect,
        target: Rect,
        start: gpui::Point<Pixels>,
        moved: bool,
    },
}

struct SelectGesture {
    mode: Mode,
}

impl Default for SelectGesture {
    fn default() -> Self {
        Self { mode: Mode::Idle }
    }
}

/// The handle of `rect` under `position`, if any.
fn handle_at(view: &DiagramView, position: gpui::Point<Pixels>, rect: &Rect) -> Option<Handle> {
    let on_canvas = position - view.viewport.get().origin;
    let (x, y) = (f64::from(on_canvas.x), f64::from(on_canvas.y));
    let bounds = view.transform().rect_to_screen(rect);
    let (left, top) = (f64::from(bounds.origin.x), f64::from(bounds.origin.y));
    let right = left + f64::from(bounds.size.width);
    let bottom = top + f64::from(bounds.size.height);
    let near = |value: f64, target: f64, within: f64| (value - target).abs() <= within;
    let (at_left, at_right) = (near(x, left, CORNER_PIXELS), near(x, right, CORNER_PIXELS));
    let (at_top, at_bottom) = (near(y, top, CORNER_PIXELS), near(y, bottom, CORNER_PIXELS));
    match (at_left, at_right, at_top, at_bottom) {
        (true, _, true, _) => return Some(Handle::NorthWest),
        (_, true, true, _) => return Some(Handle::NorthEast),
        (true, _, _, true) => return Some(Handle::SouthWest),
        (_, true, _, true) => return Some(Handle::SouthEast),
        _ => {}
    }
    let across = x >= left && x <= right;
    let down = y >= top && y <= bottom;
    if across && near(y, top, EDGE_PIXELS) {
        Some(Handle::North)
    } else if across && near(y, bottom, EDGE_PIXELS) {
        Some(Handle::South)
    } else if down && near(x, left, EDGE_PIXELS) {
        Some(Handle::West)
    } else if down && near(x, right, EDGE_PIXELS) {
        Some(Handle::East)
    } else {
        None
    }
}

/// `ids` and every box inside a group among them, to any depth.
fn with_contents(shown: &Diagram, ids: &[String]) -> Vec<String> {
    let mut all = ids.to_vec();
    loop {
        let more: Vec<String> = shown
            .nodes
            .iter()
            .filter(|node| {
                !all.contains(&node.id)
                    && parent_of(node).is_some_and(|parent| all.iter().any(|id| id == parent))
            })
            .map(|node| node.id.clone())
            .collect();
        if more.is_empty() {
            return all;
        }
        all.extend(more);
    }
}

fn parent_of(node: &Node) -> Option<&str> {
    node.bongos.as_ref().and_then(|meta| meta.parent.as_deref())
}

impl ToolGesture for SelectGesture {
    fn press(
        &mut self,
        view: &mut DiagramView,
        event: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<DiagramView>,
    ) -> bool {
        let shift = event.modifiers.shift;
        // A handle of the one selected box comes before the box.
        let selected = select::node_ids(view);
        if let [only] = selected.as_slice()
            && let Some(rect) = scene_rect(view, only)
            && let Some(handle) = handle_at(view, event.position, &rect)
        {
            self.mode = Mode::Resize {
                id: only.clone(),
                handle,
                origin: rect,
                target: rect,
                start: event.position,
                moved: false,
            };
            return true;
        }
        if let Some(id) = view.box_at(event.position) {
            if shift {
                select::shift_click(view, &id, cx);
                return true;
            }
            if !selected.contains(&id) {
                select::select(view, &id, cx);
            }
            let Some(shown) = view.shown().cloned() else {
                return true;
            };
            let roots = select::node_ids(view);
            let origins: Vec<(String, Rect)> = with_contents(&shown, &roots)
                .into_iter()
                .filter_map(|id| scene_rect(view, &id).map(|rect| (id, rect)))
                .collect();
            self.mode = Mode::Move {
                pressed: id,
                target: origins.clone(),
                origins,
                roots,
                start: event.position,
                moved: false,
            };
            return true;
        }
        if !shift && let Some(edge) = arrows::edge_at(view, event.position) {
            // A click on an arrow selects it.
            select::select_edge(view, &edge, cx);
            return true;
        }
        let base = if shift {
            select::node_ids(view)
        } else {
            select::clear(view, cx);
            Vec::new()
        };
        self.mode = Mode::Band {
            start_px: event.position,
            start: world(view, event.position),
            base,
            band: None,
        };
        true
    }

    fn drag(
        &mut self,
        view: &mut DiagramView,
        event: &MouseMoveEvent,
        cx: &mut Context<DiagramView>,
    ) {
        let transform = view.transform();
        let grid = f64::from(DiagramSettings::get_global(cx).grid_size);
        let snap_on = snapping(view, event, cx);
        match &mut self.mode {
            Mode::Idle => {}
            Mode::Move {
                pressed,
                origins,
                target,
                start,
                moved,
                ..
            } => {
                if !*moved && !past_threshold(*start, event.position) {
                    return;
                }
                *moved = true;
                let delta = event.position - *start;
                let (dx, dy) = (
                    f64::from(delta.x) / transform.zoom,
                    f64::from(delta.y) / transform.zoom,
                );
                let Some((_, first)) = origins.iter().find(|(id, _)| id == pressed) else {
                    return;
                };
                let candidate = Point::new(first.x + dx, first.y + dy);
                let moving: Vec<String> = origins.iter().map(|(id, _)| id.clone()).collect();
                let snapped = geometry::snap(
                    candidate,
                    Size {
                        width: first.width,
                        height: first.height,
                    },
                    &neighbors(view, &moving),
                    grid,
                    transform.zoom,
                    snap_on,
                );
                let (sx, sy) = (
                    snapped.position.x - candidate.x,
                    snapped.position.y - candidate.y,
                );
                *target = origins
                    .iter()
                    .map(|(id, rect)| {
                        (
                            id.clone(),
                            Rect {
                                x: rect.x + dx + sx,
                                y: rect.y + dy + sy,
                                ..*rect
                            },
                        )
                    })
                    .collect();
                let places = target.clone();
                view.freeform.pointer.guides = snapped.guides;
                place_live(view, &places);
            }
            Mode::Band {
                start_px,
                start,
                band,
                ..
            } => {
                if band.is_none() && !past_threshold(*start_px, event.position) {
                    return;
                }
                let rect = spanning(*start, world(view, event.position));
                *band = Some(rect);
                view.freeform.pointer.preview = Some(Preview { rect, band: true });
            }
            Mode::Resize {
                id,
                handle,
                origin,
                target,
                start,
                moved,
            } => {
                if !*moved && !past_threshold(*start, event.position) {
                    return;
                }
                *moved = true;
                let delta = event.position - *start;
                let resized = geometry::resize(
                    *origin,
                    *handle,
                    Point::new(
                        f64::from(delta.x) / transform.zoom,
                        f64::from(delta.y) / transform.zoom,
                    ),
                    &neighbors(view, std::slice::from_ref(id)),
                    grid,
                    transform.zoom,
                    snap_on,
                );
                *target = resized.rect;
                let places = vec![(id.clone(), resized.rect)];
                view.freeform.pointer.guides = resized.guides;
                place_live(view, &places);
            }
        }
        cx.notify();
    }

    fn release(
        &mut self,
        view: &mut DiagramView,
        _event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<DiagramView>,
    ) {
        match std::mem::replace(&mut self.mode, Mode::Idle) {
            Mode::Idle => {}
            Mode::Move {
                pressed,
                origins,
                roots,
                target,
                moved,
                ..
            } => {
                if !moved {
                    // A click on one of several selected boxes selects only it.
                    if roots.len() > 1 {
                        select::select(view, &pressed, cx);
                    }
                    return;
                }
                drop_move(view, &origins, &roots, &target, cx);
            }
            Mode::Band { band: None, .. } => {}
            Mode::Band {
                base,
                band: Some(band),
                ..
            } => {
                let mut ids = base;
                let inside: Vec<String> = view
                    .scene
                    .boxes
                    .iter()
                    .filter(|scene_box| band.contains(&scene_box.rect))
                    .map(|scene_box| scene_box.id.to_string())
                    .collect();
                for id in inside {
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                }
                select::clear(view, cx);
                for id in &ids {
                    select::toggle(view, id, cx);
                }
            }
            Mode::Resize {
                id,
                origin,
                target,
                moved,
                ..
            } => {
                if !moved || rounded(target) == rounded(origin) {
                    place_live(view, &[(id, origin)]);
                    return;
                }
                let (x, y, width, height) = rounded(target);
                let edit = DiagramEdit::Place {
                    id,
                    x,
                    y,
                    width,
                    height,
                };
                super::commit::commit(view, "resize", vec![edit], cx).ok();
            }
        }
    }

    fn cancel(&mut self, view: &mut DiagramView, _cx: &mut Context<DiagramView>) {
        match std::mem::replace(&mut self.mode, Mode::Idle) {
            Mode::Move { origins, moved, .. } if moved => place_live(view, &origins),
            Mode::Resize {
                id, origin, moved, ..
            } if moved => place_live(view, &[(id, origin)]),
            _ => {}
        }
    }
}

/// The drop of a move: one commit with every box's new place and the group each root joined or
/// left.
fn drop_move(
    view: &mut DiagramView,
    origins: &[(String, Rect)],
    roots: &[String],
    target: &[(String, Rect)],
    cx: &mut Context<DiagramView>,
) {
    let Some(shown) = view.shown().cloned() else {
        return;
    };
    let mut edits = Vec::new();
    for (id, rect) in target {
        let before = origins.iter().find(|(other, _)| other == id).map(|o| o.1);
        let (x, y, _, _) = rounded(*rect);
        if before.is_none_or(|before| (rounded(before).0, rounded(before).1) != (x, y)) {
            edits.push(DiagramEdit::MoveTo {
                id: id.clone(),
                x,
                y,
            });
        }
    }
    // What a collapsed group holds is not in the scene, and moves with it all the same.
    for root in roots {
        let before = origins.iter().find(|(id, _)| id == root);
        let after = target.iter().find(|(id, _)| id == root);
        let (Some((_, before)), Some((_, after))) = (before, after) else {
            continue;
        };
        let (dx, dy) = (
            rounded(*after).0 - rounded(*before).0,
            rounded(*after).1 - rounded(*before).1,
        );
        if dx == 0 && dy == 0 {
            continue;
        }
        for id in with_contents(&shown, std::slice::from_ref(root)) {
            let hidden = !origins.iter().any(|(other, _)| *other == id);
            if let Some(node) = shown.nodes.iter().find(|node| node.id == id)
                && hidden
            {
                edits.push(DiagramEdit::MoveTo {
                    id,
                    x: node.x().round() as i64 + dx,
                    y: node.y().round() as i64 + dy,
                });
            }
        }
    }
    // Group membership: what a root joins or leaves; a box inside a group that moves with it stays.
    let moving: Vec<&str> = origins.iter().map(|(id, _)| id.as_str()).collect();
    let frames: Vec<GroupFrame> = shown
        .nodes
        .iter()
        .filter(|node| node.node_type == NodeType::Group && !moving.contains(&node.id.as_str()))
        .map(|node| GroupFrame {
            id: node.id.clone(),
            rect: Rect {
                x: node.x(),
                y: node.y(),
                width: node.width(),
                height: node.height(),
            },
            has_parent: parent_of(node).is_some(),
        })
        .collect();
    for id in roots {
        let Some(node) = shown.nodes.iter().find(|node| &node.id == id) else {
            continue;
        };
        let Some((_, rect)) = target.iter().find(|(other, _)| other == id) else {
            continue;
        };
        let (x, y, width, height) = rounded(*rect);
        let dropped = Rect {
            x: x as f64,
            y: y as f64,
            width: width as f64,
            height: height as f64,
        };
        let is_group = node.node_type == NodeType::Group;
        // A sticky note dropped on a box anchors to it; elsewhere it goes by the groups.
        let anchor = super::sticky::anchor_after_drop(view, node, dropped, &moving);
        let parent = match anchor {
            Some(anchor) => Some(anchor),
            None => match geometry::membership_after_drop(id, dropped, is_group, &frames) {
                Membership::Join(group) => Some(group),
                Membership::Leave => None,
                Membership::Refused => continue,
            },
        };
        if parent.as_deref() != parent_of(node) {
            edits.push(DiagramEdit::SetParent {
                id: id.clone(),
                parent,
            });
        }
    }
    if edits.is_empty() {
        place_live(view, origins);
        return;
    }
    super::commit::commit(view, "move", edits, cx).ok();
}

//! Group frames: wrapping a selection, membership and nesting.
//!
//! `diagram: group` with boxes selected wraps them in a frame fitted around them (a `group` node
//! whose members get `SetParent`) as one step and edits the frame's title; with nothing selected it
//! makes the group tool active. The group tool's drag draws a frame, and the boxes inside it become
//! its members. Moving a group moves its members (the select gesture of [`pointer`](super::pointer)
//! carries them). Groups nest one level: a wrap that would make a third level is refused, by the
//! rule of [`membership_after_drop`]. Collapsing and expanding are the review actions.

use bongos_diagram_model::geometry::{
    GroupFrame, MIN_HEIGHT, MIN_WIDTH, Membership, membership_after_drop,
};
use bongos_diagram_model::layout::{GROUP_PADDING, Point, Rect};
use bongos_diagram_model::{Diagram, Node, NodeType};
use gpui::{
    AnyElement, App, Context, Div, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Window,
};

use super::tools::{self, Tool};
use super::{ToolGesture, pointer, select, title_edit};
use crate::actions::Group;
use crate::store::edit::DiagramEdit;
use crate::view::DiagramView;

/// Extra room above the boxes of a fitted frame, for the title.
const TITLE_BAND: f64 = 28.0;

/// What every freeform tab keeps for this part.
#[derive(Default)]
pub struct State;

/// Registers this part at start-up.
pub fn register(_cx: &mut App) {}

/// Adds this part's actions and listeners to the root `div` of a freeform tab.
pub fn bind(root: Div, cx: &Context<DiagramView>) -> Div {
    use gpui::InteractiveElement as _;
    root.on_action(cx.listener(|this, _: &Group, window, cx| group_action(this, window, cx)))
}

/// What this part adds to the paint of a freeform tab: nothing, the frame is a box of the scene.
pub fn overlay(_view: &DiagramView, _cx: &Context<DiagramView>) -> Option<AnyElement> {
    None
}

/// `diagram: group` (and `g`): wraps the selected boxes in a group, else makes the group tool
/// active.
pub fn group_action(view: &mut DiagramView, window: &mut Window, cx: &mut Context<DiagramView>) {
    let selected = select::node_ids(view);
    if selected.is_empty() {
        tools::activate(view, Tool::Group, cx);
        return;
    }
    title_edit::commit_edit(view, cx);
    wrap(view, &selected, None, window, cx);
}

fn rect_of(node: &Node) -> Rect {
    Rect {
        x: node.x(),
        y: node.y(),
        width: node.width(),
        height: node.height(),
    }
}

fn parent_of(node: &Node) -> Option<&str> {
    node.bongos.as_ref().and_then(|meta| meta.parent.as_deref())
}

/// The frame that fits `rects`, with room for the title, in whole units.
fn fitted(rects: &[Rect]) -> Option<Rect> {
    let first = rects.first()?;
    let (mut left, mut top, mut right, mut bottom) =
        (first.x, first.y, first.right(), first.bottom());
    for rect in rects {
        left = left.min(rect.x);
        top = top.min(rect.y);
        right = right.max(rect.right());
        bottom = bottom.max(rect.bottom());
    }
    Some(Rect {
        x: (left - GROUP_PADDING).floor(),
        y: (top - GROUP_PADDING - TITLE_BAND).floor(),
        width: (right - left + 2.0 * GROUP_PADDING).ceil(),
        height: (bottom - top + 2.0 * GROUP_PADDING + TITLE_BAND).ceil(),
    })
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

/// The edits that wrap the boxes `ids` in a new group, with the id of the group: the group (in
/// `frame`, else fitted around the boxes), the group it joins when its center lies in one, and the
/// membership of each box that is not already carried by a group among `ids`. `None` when there is
/// nothing to wrap, or the wrap would nest groups three deep.
pub fn wrap_edits(
    shown: &Diagram,
    ids: &[String],
    frame: Option<Rect>,
) -> Option<(String, Vec<DiagramEdit>)> {
    let wrapped: Vec<&Node> = shown
        .nodes
        .iter()
        .filter(|node| ids.contains(&node.id))
        .collect();
    let roots: Vec<&Node> = wrapped
        .iter()
        .copied()
        .filter(|node| parent_of(node).is_none_or(|parent| !ids.iter().any(|id| id == parent)))
        .collect();
    let rects: Vec<Rect> = roots.iter().map(|node| rect_of(node)).collect();
    let mut frame = frame.or_else(|| fitted(&rects))?;
    frame.width = frame.width.max(MIN_WIDTH);
    frame.height = frame.height.max(MIN_HEIGHT);
    let group_id = title_edit::fresh_id(shown);

    // A root group that already holds a group is two levels deep: a third is refused.
    let holds_group = |root: &Node| {
        root.node_type == NodeType::Group
            && shown
                .nodes
                .iter()
                .any(|node| node.node_type == NodeType::Group && parent_of(node) == Some(&root.id))
    };
    if roots.iter().any(|root| holds_group(root)) {
        return None;
    }

    // The group the new one joins: by its center, among the groups it does not hold.
    let root_ids: Vec<String> = roots.iter().map(|node| node.id.clone()).collect();
    let held = with_contents(shown, &root_ids);
    let frames: Vec<GroupFrame> = shown
        .nodes
        .iter()
        .filter(|node| node.node_type == NodeType::Group && !held.contains(&node.id))
        .map(|node| GroupFrame {
            id: node.id.clone(),
            rect: rect_of(node),
            has_parent: parent_of(node).is_some(),
        })
        .collect();
    let joins = match membership_after_drop(&group_id, frame, true, &frames) {
        Membership::Join(parent) => Some(parent),
        Membership::Leave => None,
        Membership::Refused => return None,
    };
    // A group wrapped into a group that sits in another is the third level.
    if joins.is_some() && roots.iter().any(|root| root.node_type == NodeType::Group) {
        return None;
    }

    let mut group = Node::new(
        &group_id,
        NodeType::Group,
        frame.x as i64,
        frame.y as i64,
        frame.width as i64,
        frame.height as i64,
    );
    group.label = None;
    let mut edits = vec![DiagramEdit::AddNode(group)];
    if let Some(parent) = joins {
        edits.push(DiagramEdit::SetParent {
            id: group_id.clone(),
            parent: Some(parent),
        });
    }
    for root in roots {
        edits.push(DiagramEdit::SetParent {
            id: root.id.clone(),
            parent: Some(group_id.clone()),
        });
    }
    Some((group_id, edits))
}

/// Wraps the boxes `ids` in a new group as one step, selects it and edits its title. False when
/// the wrap was refused or there was nothing to wrap.
pub fn wrap(
    view: &mut DiagramView,
    ids: &[String],
    frame: Option<Rect>,
    window: &mut Window,
    cx: &mut Context<DiagramView>,
) -> bool {
    let Some(shown) = view.shown().cloned() else {
        return false;
    };
    let Some((id, edits)) = wrap_edits(&shown, ids, frame) else {
        return false;
    };
    if super::commit::commit(view, "group", edits, cx).is_err() {
        return false;
    }
    select::select(view, &id, cx);
    tools::after_use(view, cx);
    title_edit::begin(view, &id, window, cx)
}

/// The group tool's gesture: a drag draws a frame, and the boxes inside it become its members.
#[derive(Default)]
pub struct GroupGesture {
    start: Option<(gpui::Point<Pixels>, Point)>,
    drawn: Option<Rect>,
}

impl ToolGesture for GroupGesture {
    fn press(
        &mut self,
        view: &mut DiagramView,
        event: &MouseDownEvent,
        _window: &mut Window,
        _cx: &mut Context<DiagramView>,
    ) -> bool {
        self.start = Some((event.position, pointer::world(view, event.position)));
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
        if self.drawn.is_none() && !pointer::past_threshold(start_px, event.position) {
            return;
        }
        let rect = pointer::spanning(start, pointer::world(view, event.position));
        self.drawn = Some(rect);
        pointer::show_preview(view, rect);
        cx.notify();
    }

    fn release(
        &mut self,
        view: &mut DiagramView,
        _event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<DiagramView>,
    ) {
        // A click without a drag draws nothing.
        let Some(drawn) = self.drawn else {
            return;
        };
        let (x, y, width, height) = pointer::rounded(drawn);
        let frame = Rect {
            x: x as f64,
            y: y as f64,
            width: (width as f64).max(MIN_WIDTH),
            height: (height as f64).max(MIN_HEIGHT),
        };
        let inside: Vec<String> = view
            .scene
            .boxes
            .iter()
            .filter(|scene_box| frame.contains(&scene_box.rect))
            .map(|scene_box| scene_box.id.to_string())
            .collect();
        wrap(view, &inside, Some(frame), window, cx);
    }

    fn cancel(&mut self, _view: &mut DiagramView, _cx: &mut Context<DiagramView>) {}
}

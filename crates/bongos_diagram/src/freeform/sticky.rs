//! Sticky notes of a freeform diagram. They are box notes like any other, so the notes list, the
//! badges and the agents see them:
//!
//! * The note tool on a box or a group is `diagram: add note` on it (its note is
//!   `notes/<slug>/<id>.md`), and the note's first lines are painted as a card beside the box.
//! * The note tool on empty canvas writes a new note `notes/<slug>/sticky-<n>.md` with
//!   [`notes::create_sticky`] (never over another file: a number another writer took meanwhile is
//!   skipped) and only then adds a `file` node with the `sticky` role there whose id is the file's
//!   stem, `sticky-<n>`, so the note is that node's. A failed note write adds nothing; a failed
//!   canvas write leaves the note, listed under "Unattached".
//! * Dropping a sticky node onto a box anchors it there (its `parent` is the box), so it moves with
//!   the box; dropping it on empty canvas lets go.
//! * Nothing here deletes a note: deleting a sticky node or a box leaves its note, listed under
//!   "Unattached".

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::Arc;

use bongos_diagram_model::layout::{Point, Rect};
use bongos_diagram_model::notes::NoteHeader;
use bongos_diagram_model::{Node, NodeMeta, NodeRole, NodeType};
use gpui::{
    AnyElement, App, Context, Div, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Task, Window, div,
    prelude::*, px,
};
use theme::ActiveTheme as _;

use super::{ToolGesture, pointer, select, tools};
use crate::notes::{self, Sticky};
use crate::paint::Shape;
use crate::store::edit::DiagramEdit;
use crate::view::{CanvasMode, DiagramView};

/// The size of a new sticky node, in diagram units.
const STICKY_SIZE: (f64, f64) = (200.0, 120.0);
/// The size of the card beside a box, and its gap from the box, in diagram units.
const CARD_SIZE: (f64, f64) = (160.0, 90.0);
const CARD_GAP: f64 = 12.0;
/// How many lines of a note a card shows.
const CARD_LINES: usize = 4;

type AfterListing = Arc<dyn Fn() -> io::Result<()> + Send + Sync>;
type WriteNew = Arc<dyn Fn(&Path, &[u8]) -> io::Result<()> + Send + Sync>;

/// What every freeform tab keeps for this part.
pub struct State {
    /// The first lines of each note a card shows, by the note's path.
    lines: HashMap<String, String>,
    reading: Option<Task<()>>,
    /// The note of a box the note tool is writing, after any it wrote before.
    adding: Option<Task<()>>,
    /// A sticky note is being created.
    creating: bool,
    after_listing: AfterListing,
    write: WriteNew,
}

impl Default for State {
    fn default() -> Self {
        Self {
            lines: HashMap::new(),
            reading: None,
            adding: None,
            creating: false,
            after_listing: Arc::new(|| Ok(())),
            write: Arc::new(|path, bytes| crate::write_new::write_new(path, bytes)),
        }
    }
}

/// Registers this part at start-up.
pub fn register(_cx: &mut App) {}

/// Adds this part's actions and listeners to the root `div` of a freeform tab.
pub fn bind(root: Div, _cx: &Context<DiagramView>) -> Div {
    root
}

/// A card: the first lines of the note of a box, on the sticky node itself or beside the box.
#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub box_id: String,
    /// Where it is painted, in diagram units.
    pub rect: Rect,
    pub text: String,
    /// On a sticky node, not beside a box.
    pub on_sticky: bool,
}

/// The cards of the boxes shown that have a note.
pub fn cards(view: &DiagramView) -> Vec<Card> {
    let state = &view.freeform.sticky;
    let mut cards = Vec::new();
    for group in &view.notes().boxes {
        let Some(path) = view.notes().note_of(&group.box_id) else {
            continue;
        };
        let Some(text) = state.lines.get(path).filter(|text| !text.is_empty()) else {
            continue;
        };
        let Some(scene_box) = view
            .scene
            .boxes
            .iter()
            .find(|scene_box| scene_box.id.as_ref() == group.box_id)
        else {
            continue;
        };
        let on_sticky = scene_box.shape == Shape::Sticky;
        let rect = if on_sticky {
            scene_box.rect
        } else {
            Rect {
                x: scene_box.rect.x + scene_box.rect.width + CARD_GAP,
                y: scene_box.rect.y,
                width: CARD_SIZE.0,
                height: CARD_SIZE.1,
            }
        };
        cards.push(Card {
            box_id: group.box_id.clone(),
            rect,
            text: text.clone(),
            on_sticky,
        });
    }
    cards
}

/// The text of the card of the box `box_id`, if it has one.
pub fn card_text(view: &DiagramView, box_id: &str) -> Option<String> {
    cards(view)
        .into_iter()
        .find(|card| card.box_id == box_id)
        .map(|card| card.text)
}

/// What this part adds to the paint of a freeform tab: the cards.
pub fn overlay(view: &DiagramView, cx: &Context<DiagramView>) -> Option<AnyElement> {
    let cards = cards(view);
    if cards.is_empty() {
        return None;
    }
    let transform = view.transform();
    let colors = cx.theme().colors();
    let sticky = cx.theme().status().warning_background;
    let mut layer = div().absolute().left(px(0.0)).top(px(0.0)).size_full();
    for card in cards {
        let screen = transform.rect_to_screen(&card.rect);
        let mut element = div()
            .absolute()
            .left(screen.origin.x)
            .top(screen.origin.y)
            .w(screen.size.width)
            .h(screen.size.height)
            .overflow_hidden()
            .p_1()
            .text_xs()
            .text_color(colors.text)
            .whitespace_normal();
        if !card.on_sticky {
            element = element
                .bg(sticky)
                .border_1()
                .border_color(colors.border)
                .rounded_sm();
        }
        layer = layer.child(element.child(card.text));
    }
    Some(layer.into_any_element())
}

/// The first lines of a note for its card: no header line, no blank line, headings without their
/// `#`s.
pub fn first_lines(text: &str) -> String {
    text.lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty() && NoteHeader::parse(line).is_none())
        .map(|line| {
            if line.starts_with('#') {
                line.trim_start_matches('#').trim_start()
            } else {
                line
            }
        })
        .take(CARD_LINES)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The notes of the tab were read: reads the first lines of each box's note for its card, off
/// the main thread. The newest read wins.
pub fn notes_read(view: &mut DiagramView, cx: &mut Context<DiagramView>) {
    if view.mode() != CanvasMode::Freeform {
        return;
    }
    let paths: Vec<String> = view
        .notes()
        .boxes
        .iter()
        .filter_map(|group| group.notes.first().map(|row| row.path.clone()))
        .collect();
    let task_dir = view.task_dir().clone();
    let read = cx.background_spawn(async move {
        paths
            .into_iter()
            .filter_map(|path| {
                let file = notes::note_file(&task_dir, &path)?;
                let text = std::fs::read_to_string(file).ok()?;
                Some((path, first_lines(&text)))
            })
            .collect::<HashMap<_, _>>()
    });
    view.freeform.sticky.reading = Some(cx.spawn(async move |this, cx| {
        let lines = read.await;
        this.update(cx, |view, cx| {
            if view.freeform.sticky.lines != lines {
                view.freeform.sticky.lines = lines;
                cx.notify();
            }
        })
        .ok();
    }));
}

/// Whether `node` is a sticky note.
pub fn is_sticky(node: &Node) -> bool {
    node.bongos
        .as_ref()
        .and_then(|meta| meta.role.as_ref())
        .is_some_and(|role| *role == NodeRole::Sticky)
}

/// The box a sticky note `node` dropped at `dropped` anchors to: the one under its center that is
/// not a group, not a sticky note and not moving. `None` for any other node, and when no box is
/// there (the drop goes by groups then).
pub fn anchor_after_drop(
    view: &DiagramView,
    node: &Node,
    dropped: Rect,
    moving: &[&str],
) -> Option<String> {
    if !is_sticky(node) {
        return None;
    }
    let center = Point::new(
        dropped.x + dropped.width / 2.0,
        dropped.y + dropped.height / 2.0,
    );
    view.scene
        .boxes
        .iter()
        .rev()
        .filter(|scene_box| {
            !matches!(scene_box.shape, Shape::Group | Shape::Sticky)
                && !moving.contains(&scene_box.id.as_ref())
        })
        .find(|scene_box| {
            let rect = scene_box.rect;
            center.x >= rect.x
                && center.x <= rect.x + rect.width
                && center.y >= rect.y
                && center.y <= rect.y + rect.height
        })
        .map(|scene_box| scene_box.id.to_string())
}

/// Sets what runs between the listing of the notes folder and the write of a new sticky note, and
/// the write itself: the seams the tests use for a racing writer and a failed write.
#[cfg(test)]
pub(crate) fn set_seams(
    view: &mut DiagramView,
    after_listing: impl Fn() -> io::Result<()> + Send + Sync + 'static,
    write: impl Fn(&Path, &[u8]) -> io::Result<()> + Send + Sync + 'static,
) {
    view.freeform.sticky.after_listing = Arc::new(after_listing);
    view.freeform.sticky.write = Arc::new(write);
}

/// The writes of box notes the note tool started, to wait for.
#[cfg(test)]
pub(crate) fn take_adding(view: &mut DiagramView) -> Option<Task<()>> {
    view.freeform.sticky.adding.take()
}

/// Whether a sticky note is being created.
pub fn is_creating(view: &DiagramView) -> bool {
    view.freeform.sticky.creating
}

/// Creates a sticky note centered on `at`: the note first, off the main thread, then its node.
pub fn create_at(view: &mut DiagramView, at: Point, cx: &mut Context<DiagramView>) {
    if view.freeform.sticky.creating {
        return;
    }
    let Some(shown) = view.shown().cloned() else {
        return;
    };
    let taken: Vec<String> = shown.nodes.iter().map(|node| node.id.clone()).collect();
    let (task_dir, slug) = (view.task_dir().clone(), view.row().slug);
    let (after_listing, write) = (
        view.freeform.sticky.after_listing.clone(),
        view.freeform.sticky.write.clone(),
    );
    view.freeform.sticky.creating = true;
    view.error = None;
    let made = cx.background_spawn(async move {
        notes::create_sticky_with(&task_dir, &slug, &taken, &*after_listing, &*write)
    });
    cx.spawn(async move |this, cx| {
        let made = made.await;
        this.update(cx, |view, cx| finish(view, at, made, cx)).ok();
    })
    .detach();
}

/// The note is written, or failed: adds its node, or shows why nothing was added.
fn finish(
    view: &mut DiagramView,
    at: Point,
    made: io::Result<Sticky>,
    cx: &mut Context<DiagramView>,
) {
    view.freeform.sticky.creating = false;
    let sticky = match made {
        Ok(sticky) => sticky,
        Err(error) => {
            view.error = Some(format!("Could not save the sticky note: {error}"));
            cx.notify();
            return;
        }
    };
    let (width, height) = STICKY_SIZE;
    let mut node = Node::new(
        &sticky.id,
        NodeType::File,
        (at.x - width / 2.0).round() as i64,
        (at.y - height / 2.0).round() as i64,
        width as i64,
        height as i64,
    );
    node.file = Some(sticky.path.clone());
    node.bongos = Some(NodeMeta {
        role: Some(NodeRole::Sticky),
        ..NodeMeta::default()
    });
    match super::commit::commit(
        view,
        "add sticky note",
        vec![DiagramEdit::AddNode(node)],
        cx,
    ) {
        Ok(_) => select::select(view, &sticky.id, cx),
        Err(error) => {
            view.error = Some(format!(
                "The sticky note {} is saved but could not be put on the canvas: {error}",
                sticky.path
            ));
            view.read_notes(cx);
            cx.notify();
        }
    }
}

/// A click of the note tool: on a box, its note; on empty canvas, a new sticky note there.
pub(super) struct NoteGesture;

impl ToolGesture for NoteGesture {
    fn press(
        &mut self,
        view: &mut DiagramView,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<DiagramView>,
    ) -> bool {
        match view.box_at(event.position) {
            Some(id) => {
                select::select(view, &id, cx);
                // Kept, after the one before, so a test can wait for it; never dropped part way.
                let previous = view.freeform.sticky.adding.take();
                let add = view.add_note(window, cx);
                view.freeform.sticky.adding = Some(cx.spawn(async move |_, _| {
                    if let Some(previous) = previous {
                        previous.await;
                    }
                    add.await;
                }));
            }
            None => {
                let at = pointer::world(view, event.position);
                create_at(view, at, cx);
            }
        }
        tools::after_use(view, cx);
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

#[cfg(test)]
#[path = "sticky_tests.rs"]
mod tests;

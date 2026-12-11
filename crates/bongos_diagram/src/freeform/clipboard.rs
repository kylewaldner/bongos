//! Copy, cut, paste and duplicate of the selected boxes of a freeform diagram.
//!
//! `copy` keeps the selected boxes, the members of selected groups and the arrows among them as a
//! [`Fragment`], and pushes its outline text to the kill ring, so a yank in an editor or a chat
//! inserts what was copied in words. The fragment itself is kept for this session in a global with
//! the generation of the kill ring after the push. `paste` uses the fragment while the kill ring
//! is still where the copy left it, in any freeform tab, with fresh ids and one grid step further
//! right and down per paste; after another kill (or a text copied in another app) it pastes the
//! newest kill ring text as one text label instead. `cut` is a copy and a delete, and its first
//! paste lands where the boxes were. `duplicate` pastes a copy of the selection one grid step away
//! without touching the kill ring. Every paste, cut and duplicate is one step of the history,
//! through [`commit`](super::commit::commit).

use bongos_diagram_model::clip::{self, Fragment, Paste};
use bongos_diagram_model::{Diagram, Node, NodeMeta, NodeRole, NodeType};
use editor::kill_ring;
use gpui::{AnyElement, App, Context, Div, Global, Window};
use workspace::Workspace;

use super::{commit, pointer, select};
use crate::actions::{CopySelection, CutSelection, DuplicateSelection, PasteClipboard, show_toast};
use crate::store::edit::DiagramEdit;
use crate::view::DiagramView;

/// What paste says when the kill ring is empty.
pub const NOTHING_TO_PASTE: &str = "Nothing to paste";

/// What copy, cut and duplicate say when no box is selected.
pub const NOTHING_SELECTED: &str = "Select boxes first";

/// The size of the text label a paste of plain text makes.
const LABEL_SIZE: (i64, i64) = (160, 28);

/// What every freeform tab keeps for this part.
#[derive(Default)]
pub struct State {
    /// The last thing said to the person.
    notice: Option<String>,
}

/// The fragment copied last, for the whole session.
struct Copied {
    fragment: Fragment,
    /// The outline text pushed to the kill ring.
    text: String,
    /// The generation of the kill ring right after the push.
    generation: u64,
    /// The repeat of the next paste: 1 after a copy, 0 after a cut (the first paste goes back where
    /// the boxes were).
    next_repeat: u32,
}

#[derive(Default)]
struct Clipboard(Option<Copied>);

impl Global for Clipboard {}

/// Registers this part at start-up.
pub fn register(cx: &mut App) {
    cx.default_global::<Clipboard>();
}

/// Adds this part's actions and listeners to the root `div` of a freeform tab.
pub fn bind(root: Div, cx: &Context<DiagramView>) -> Div {
    use gpui::InteractiveElement as _;
    root.on_action(cx.listener(|this, _: &CopySelection, window, cx| {
        copy(this, Some(window), cx);
    }))
    .on_action(cx.listener(|this, _: &CutSelection, window, cx| {
        cut(this, Some(window), cx);
    }))
    .on_action(cx.listener(|this, _: &PasteClipboard, window, cx| {
        paste(this, Some(window), cx);
    }))
    .on_action(cx.listener(|this, _: &DuplicateSelection, window, cx| {
        duplicate(this, Some(window), cx);
    }))
}

/// What this part adds to the paint of a freeform tab.
pub fn overlay(_view: &DiagramView, _cx: &Context<DiagramView>) -> Option<AnyElement> {
    None
}

/// The last message this part said to the person, if any.
pub fn notice(view: &DiagramView) -> Option<&str> {
    view.freeform.clipboard.notice.as_deref()
}

/// Says `message` to the person: a toast when there is a window, and kept for [`notice`].
fn say(
    view: &mut DiagramView,
    message: &str,
    window: Option<&mut Window>,
    cx: &mut Context<DiagramView>,
) {
    view.freeform.clipboard.notice = Some(message.to_string());
    if let Some(window) = window
        && let Some(workspace) = Workspace::for_window(window, cx)
    {
        let message = message.to_string();
        workspace.update(cx, |workspace, cx| show_toast(workspace, message, cx));
    }
    cx.notify();
}

/// The selected boxes as a fragment; `None` when nothing is selected.
fn selection(view: &DiagramView) -> Option<(std::sync::Arc<Diagram>, Fragment)> {
    let shown = view.shown()?.clone();
    let ids = select::node_ids(view);
    let fragment = clip::extract(&shown, &ids);
    (!fragment.nodes.is_empty()).then_some((shown, fragment))
}

/// Keeps `fragment` and pushes its outline to the kill ring (and the clipboard).
fn remember(fragment: Fragment, next_repeat: u32, cx: &mut App) {
    let text = clip::outline_of(&fragment);
    // A text copied in another app keeps its own entry, as a kill does.
    kill_ring::capture_clipboard(cx);
    kill_ring::push_plain_text(text.clone(), cx);
    kill_ring::write_newest_to_clipboard(cx);
    let generation = kill_ring::generation(cx);
    cx.default_global::<Clipboard>().0 = Some(Copied {
        fragment,
        text,
        generation,
        next_repeat,
    });
}

/// `copy`: the selected boxes go to the kill ring as an outline, and stay for a paste.
pub fn copy(
    view: &mut DiagramView,
    window: Option<&mut Window>,
    cx: &mut Context<DiagramView>,
) -> bool {
    let Some((_, fragment)) = selection(view) else {
        say(view, NOTHING_SELECTED, window, cx);
        return false;
    };
    let count = fragment.nodes.len();
    remember(fragment, 1, cx);
    say(view, &format!("Copied {}", boxes(count)), window, cx);
    true
}

/// `cut`: a copy, then the boxes and every arrow to or from them are deleted, as one step.
pub fn cut(
    view: &mut DiagramView,
    window: Option<&mut Window>,
    cx: &mut Context<DiagramView>,
) -> bool {
    if pointer::is_active(view) {
        return false;
    }
    let Some((shown, fragment)) = selection(view) else {
        say(view, NOTHING_SELECTED, window, cx);
        return false;
    };
    let gone = |id: &str| fragment.nodes.iter().any(|node| node.id == id);
    let mut edits: Vec<DiagramEdit> = shown
        .edges
        .iter()
        .filter(|edge| gone(&edge.from_node) || gone(&edge.to_node))
        .map(|edge| DiagramEdit::RemoveEdge {
            id: edge.id.clone(),
        })
        .collect();
    // Members before their groups.
    let mut nodes: Vec<&Node> = fragment.nodes.iter().collect();
    nodes.sort_by_key(|node| node.node_type == NodeType::Group);
    edits.extend(nodes.into_iter().map(|node| DiagramEdit::RemoveNode {
        id: node.id.clone(),
    }));
    let label = format!("cut {}", boxes(fragment.nodes.len()));
    if commit::commit(view, &label, edits, cx).is_err() {
        return false;
    }
    remember(fragment, 0, cx);
    select::clear(view, cx);
    true
}

/// `paste`: the fragment copied last while the kill ring is where the copy left it, else the
/// newest kill ring text as one text label. One step either way.
pub fn paste(
    view: &mut DiagramView,
    window: Option<&mut Window>,
    cx: &mut Context<DiagramView>,
) -> bool {
    if pointer::is_active(view) {
        return false;
    }
    let Some(shown) = view.shown().cloned() else {
        return false;
    };
    // A yank takes a text copied in another app since the last kill; so does this paste.
    kill_ring::capture_clipboard(cx);
    let generation = kill_ring::generation(cx);
    let text = kill_ring::yank_text(cx);
    let copied = cx
        .default_global::<Clipboard>()
        .0
        .as_ref()
        .filter(|copied| copied.generation == generation && text.as_ref() == Some(&copied.text))
        .map(|copied| (copied.fragment.clone(), copied.next_repeat));
    if let Some((fragment, repeat)) = copied {
        if !paste_fragment(view, &fragment, &shown, repeat, "paste", cx) {
            return false;
        }
        if let Some(copied) = cx.default_global::<Clipboard>().0.as_mut() {
            copied.next_repeat = repeat + 1;
        }
        return true;
    }
    match text.filter(|text| !text.trim().is_empty()) {
        Some(text) => paste_text(view, &shown, text, cx),
        None => {
            say(view, NOTHING_TO_PASTE, window, cx);
            false
        }
    }
}

/// `duplicate`: a copy of the selected boxes one grid step away, selected, as one step. The kill
/// ring is not touched.
pub fn duplicate(
    view: &mut DiagramView,
    window: Option<&mut Window>,
    cx: &mut Context<DiagramView>,
) -> bool {
    if pointer::is_active(view) {
        return false;
    }
    let Some((shown, fragment)) = selection(view) else {
        say(view, NOTHING_SELECTED, window, cx);
        return false;
    };
    paste_fragment(view, &fragment, &shown, 1, "duplicate", cx)
}

/// Adds `fragment` to the diagram with fresh ids, `repeat` grid steps away, as one step named
/// after `verb`, and selects the new boxes.
fn paste_fragment(
    view: &mut DiagramView,
    fragment: &Fragment,
    shown: &Diagram,
    repeat: u32,
    verb: &str,
    cx: &mut Context<DiagramView>,
) -> bool {
    let pasted = clip::paste(fragment, shown, Paste { repeat });
    let ids: Vec<String> = pasted.nodes.iter().map(|node| node.id.clone()).collect();
    let label = format!("{verb} {}", boxes(pasted.nodes.len()));
    let edits = pasted
        .nodes
        .into_iter()
        .map(DiagramEdit::AddNode)
        .chain(pasted.edges.into_iter().map(DiagramEdit::AddEdge))
        .collect();
    if commit::commit(view, &label, edits, cx).is_err() {
        return false;
    }
    select::clear(view, cx);
    for id in ids.iter().filter(|id| is_top_level(fragment, &ids, id)) {
        select::toggle(view, id, cx);
    }
    true
}

/// Whether the pasted box `id` is not inside another pasted box (a member of a pasted group is
/// selected through its group).
fn is_top_level(fragment: &Fragment, ids: &[String], id: &str) -> bool {
    let Some(at) = ids.iter().position(|pasted| pasted == id) else {
        return false;
    };
    let parent = fragment
        .nodes
        .get(at)
        .and_then(|node| node.bongos.as_ref())
        .and_then(|meta| meta.parent.as_deref());
    !parent.is_some_and(|parent| fragment.nodes.iter().any(|node| node.id == parent))
}

/// Adds `text` as one text label at the center of the view, as one step, and selects it.
fn paste_text(
    view: &mut DiagramView,
    shown: &Diagram,
    text: String,
    cx: &mut Context<DiagramView>,
) -> bool {
    let transform = view.transform();
    let size = view.viewport.get().size;
    let x = transform.pan.x + f64::from(size.width) / transform.zoom / 2.0;
    let y = transform.pan.y + f64::from(size.height) / transform.zoom / 2.0;
    let id = super::title_edit::fresh_id(shown);
    let mut node = Node::new(
        &id,
        NodeType::Text,
        (x - LABEL_SIZE.0 as f64 / 2.0).round() as i64,
        (y - LABEL_SIZE.1 as f64 / 2.0).round() as i64,
        LABEL_SIZE.0,
        LABEL_SIZE.1,
    );
    node.text = Some(text);
    node.bongos = Some(NodeMeta {
        role: Some(NodeRole::Label),
        ..Default::default()
    });
    if commit::commit(view, "paste text", vec![DiagramEdit::AddNode(node)], cx).is_err() {
        return false;
    }
    select::select(view, &id, cx);
    true
}

/// "1 box", "3 boxes".
fn boxes(count: usize) -> String {
    if count == 1 {
        "1 box".to_string()
    } else {
        format!("{count} boxes")
    }
}

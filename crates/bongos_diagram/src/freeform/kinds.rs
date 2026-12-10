//! The kind of a box (`service`, `db` and the rest) and its pick list.
//!
//! `set kind` asks which kind the selected boxes are, in the same pick the diagram uses elsewhere
//! (the minibuffer, or the picker a test supplies), and writes it as one `SetKind` step through
//! [`commit`](super::commit::commit). `none` clears the kind. `C-k` in a title edit commits the
//! title first and then asks for the kind of the box edited ([`from_title_edit`]).

use bongos_diagram_model::{Kind, NodeType};
use gpui::{AnyElement, App, Context, Div, Window};

use super::{select, title_edit};
use crate::actions::SetKind;
use crate::select::EdgeChoice;
use crate::store::edit::DiagramEdit;
use crate::view::DiagramView;

/// The kinds the pick offers, in order, and the word each shows. `none` is last.
pub const CHOICES: [(&str, Option<Kind>); 6] = [
    ("service", Some(Kind::Service)),
    ("queue", Some(Kind::Queue)),
    ("db", Some(Kind::Db)),
    ("external", Some(Kind::External)),
    ("step", Some(Kind::Step)),
    ("none", None),
];

/// What every freeform tab keeps for this part.
#[derive(Default)]
pub struct State;

/// Registers this part at start-up.
pub fn register(_cx: &mut App) {}

/// Adds this part's actions and listeners to the root `div` of a freeform tab.
pub fn bind(root: Div, cx: &Context<DiagramView>) -> Div {
    use gpui::InteractiveElement as _;
    root.on_action(cx.listener(|this, _: &SetKind, window, cx| {
        // C-k in a title edit commits the title and asks for the kind of that box.
        if !from_title_edit(this, window, cx) {
            ask(this, None, window, cx);
        }
    }))
}

/// What this part adds to the paint of a freeform tab: nothing, the pick is the minibuffer's.
pub fn overlay(_view: &DiagramView, _cx: &Context<DiagramView>) -> Option<AnyElement> {
    None
}

/// `C-k` in a title edit: commits the title, then asks for the kind of the box that was edited.
/// False when no title is being edited.
pub fn from_title_edit(
    view: &mut DiagramView,
    window: &mut Window,
    cx: &mut Context<DiagramView>,
) -> bool {
    let Some(id) = title_edit::editing(view).map(str::to_string) else {
        return false;
    };
    title_edit::commit_focus(view, window, cx);
    ask(view, Some(vec![id]), window, cx);
    true
}

/// Asks for a kind and sets it on `targets`, else on the selected boxes.
fn ask(
    view: &mut DiagramView,
    targets: Option<Vec<String>>,
    window: &mut Window,
    cx: &mut Context<DiagramView>,
) {
    let targets = targets.unwrap_or_else(|| select::node_ids(view));
    if targets.is_empty() {
        return;
    }
    let choices = CHOICES
        .iter()
        .map(|(word, _)| EdgeChoice {
            edge: String::new(),
            target: (*word).to_string(),
            label: (*word).to_string(),
        })
        .collect();
    view.pick_with(
        choices,
        "Kind: ",
        move |this, word, _window, cx| {
            if let Some((_, kind)) = CHOICES.iter().find(|(name, _)| *name == word) {
                set_kind(this, &targets, kind.clone(), cx);
            }
        },
        window,
        cx,
    );
}

/// Sets the kind of the boxes `ids` (none clears it) as one step. A group has no kind, so groups
/// among `ids` are left alone. False when nothing changed.
pub fn set_kind(
    view: &mut DiagramView,
    ids: &[String],
    kind: Option<Kind>,
    cx: &mut Context<DiagramView>,
) -> bool {
    let Some(shown) = view.shown().cloned() else {
        return false;
    };
    let edits: Vec<DiagramEdit> = ids
        .iter()
        .filter_map(|id| shown.nodes.iter().find(|node| &node.id == id))
        .filter(|node| node.node_type != NodeType::Group)
        .filter(|node| node.bongos.as_ref().and_then(|meta| meta.kind.as_ref()) != kind.as_ref())
        .map(|node| DiagramEdit::SetKind {
            id: node.id.clone(),
            kind: kind.clone(),
        })
        .collect();
    if edits.is_empty() {
        return false;
    }
    super::commit::commit(view, "set kind", edits, cx).is_ok()
}

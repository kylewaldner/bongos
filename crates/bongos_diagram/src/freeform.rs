//! Freeform diagrams: sketches drawn by hand on the diagram canvas. A freeform tab is a
//! [`DiagramView`] in [`CanvasMode::Freeform`], chosen when the file says `kind: freeform` and
//! `diagram.freeform` is true; its key context is `DiagramCanvas freeform`.
//!
//! Everything freeform lives in the submodules, one file per part. Each has a `State` (kept in
//! [`State`] on the tab), a `register` (called once at start-up), a `bind` (adds the part's
//! listeners to the tab's root `div`) and an `overlay` (what it adds to the paint), so `view.rs`
//! only calls [`bind`], [`overlays`] and the pointer functions of [`pointer`]. Every change of the
//! diagram goes through [`commit::commit`].

use gpui::{AnyElement, App, Context, Div, Window};
use workspace::Workspace;

use crate::view::{CanvasMode, DiagramView};

pub mod arrange;
pub mod arrows;
pub mod clipboard;
pub mod commit;
pub mod export;
pub mod groups;
pub mod handoff;
pub mod keyflow;
pub mod kinds;
pub mod lifecycle;
pub mod outline_file;
pub mod palette;
pub mod pointer;
pub mod select;
pub mod sticky;
pub mod title_edit;
pub mod tools;
pub mod undo;

/// The key context of a freeform tab.
pub const KEY_CONTEXT: &str = "DiagramCanvas freeform";

/// One pointer gesture of a tool. The tool modules implement it, and [`pointer`] hands each event
/// of the pointer to the gesture of the active tool.
pub trait ToolGesture {
    /// The button went down at `event`; false when the tool has nothing to do there.
    fn press(
        &mut self,
        view: &mut DiagramView,
        event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<DiagramView>,
    ) -> bool;

    /// The pointer moved with the button down.
    fn drag(
        &mut self,
        view: &mut DiagramView,
        event: &gpui::MouseMoveEvent,
        cx: &mut Context<DiagramView>,
    );

    /// The button went up: the gesture ends, and commits what it drew.
    fn release(
        &mut self,
        view: &mut DiagramView,
        event: &gpui::MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<DiagramView>,
    );

    /// The gesture was interrupted (Esc, a lost window): nothing is committed.
    fn cancel(&mut self, view: &mut DiagramView, cx: &mut Context<DiagramView>);
}

/// What a freeform tab keeps, one `State` per part.
#[derive(Default)]
pub struct State {
    pub commit: commit::State,
    pub select: select::State,
    pub tools: tools::State,
    pub palette: palette::State,
    pub title_edit: title_edit::State,
    pub pointer: pointer::State,
    pub keyflow: keyflow::State,
    pub arrows: arrows::State,
    pub kinds: kinds::State,
    pub groups: groups::State,
    pub arrange: arrange::State,
    pub clipboard: clipboard::State,
    pub undo: undo::State,
    pub sticky: sticky::State,
    pub lifecycle: lifecycle::State,
    pub outline_file: outline_file::State,
    pub handoff: handoff::State,
    pub export: export::State,
}

/// Registers every part of freeform diagrams.
pub fn register(cx: &mut App) {
    commit::register(cx);
    select::register(cx);
    tools::register(cx);
    palette::register(cx);
    title_edit::register(cx);
    pointer::register(cx);
    keyflow::register(cx);
    arrows::register(cx);
    kinds::register(cx);
    groups::register(cx);
    arrange::register(cx);
    clipboard::register(cx);
    undo::register(cx);
    sticky::register(cx);
    lifecycle::register(cx);
    outline_file::register(cx);
    handoff::register(cx);
    export::register(cx);
}

/// Adds the listeners of every part to the root `div` of a freeform tab.
pub fn bind(root: Div, cx: &Context<DiagramView>) -> Div {
    let root = commit::bind(root, cx);
    let root = select::bind(root, cx);
    let root = tools::bind(root, cx);
    let root = palette::bind(root, cx);
    let root = title_edit::bind(root, cx);
    let root = pointer::bind(root, cx);
    let root = keyflow::bind(root, cx);
    let root = arrows::bind(root, cx);
    let root = kinds::bind(root, cx);
    let root = groups::bind(root, cx);
    let root = arrange::bind(root, cx);
    let root = clipboard::bind(root, cx);
    let root = undo::bind(root, cx);
    let root = sticky::bind(root, cx);
    let root = lifecycle::bind(root, cx);
    let root = outline_file::bind(root, cx);
    let root = handoff::bind(root, cx);
    let root = export::bind(root, cx);
    root
}

/// What every part adds to the paint of a freeform tab.
pub fn overlays(view: &DiagramView, cx: &Context<DiagramView>) -> Vec<AnyElement> {
    if view.mode() != CanvasMode::Freeform {
        return Vec::new();
    }
    [
        commit::overlay(view, cx),
        select::overlay(view, cx),
        tools::overlay(view, cx),
        palette::overlay(view, cx),
        title_edit::overlay(view, cx),
        pointer::overlay(view, cx),
        keyflow::overlay(view, cx),
        arrows::overlay(view, cx),
        kinds::overlay(view, cx),
        groups::overlay(view, cx),
        arrange::overlay(view, cx),
        clipboard::overlay(view, cx),
        undo::overlay(view, cx),
        sticky::overlay(view, cx),
        lifecycle::overlay(view, cx),
        outline_file::overlay(view, cx),
        handoff::overlay(view, cx),
        export::overlay(view, cx),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The retry button of the error banner: an undo or redo whose write failed is tried again, else
/// the batches not written yet are sent again. False when there was nothing to try.
pub fn retry(view: &mut DiagramView, cx: &mut Context<DiagramView>) -> bool {
    undo::retry(view, cx) || commit::retry(view, cx)
}

/// Runs the workspace's part of the freeform action `action` (the canvas ones are the tab's, through
/// [`bind`]). True when a part took it.
pub fn handle(
    workspace: &mut Workspace,
    action: &dyn std::any::Any,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> bool {
    lifecycle::handle(workspace, action, window, cx)
        || export::handle(workspace, action, window, cx)
}

#[cfg(test)]
#[path = "freeform_tests.rs"]
mod tests;

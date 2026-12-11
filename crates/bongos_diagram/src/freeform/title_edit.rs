//! Inline title editing and the text tool of a freeform diagram. A multi-line [`Editor`] is
//! overlaid on the box being edited, in key context `DiagramTitleEdit`, and follows the box under
//! pan and zoom: its font is the title font of the zoom bucket, set on the editor itself. Enter
//! inserts a line break. Esc, a click elsewhere and a pan that takes the box off the view commit
//! the text as one `SetText` (a box or text node) or `SetLabel` (a group) step, through
//! [`commit`](super::commit::commit), and no step at all when the text is unchanged.
//!
//! Other parts start an edit with [`begin`] (a box made by the mouse or the keyboard), ask
//! [`is_editing`] and call [`commit_edit`] before they act (Tab, Up on the first line, C-k), so the
//! edit is never lost. The text tool's click makes a bare `label` text node and edits it.

use bongos_diagram_model::layout::Rect;
use bongos_diagram_model::{Node, NodeMeta, NodeRole, NodeType};
use editor::{Editor, EditorEvent};
use gpui::{
    AnyElement, App, Context, Div, Entity, FocusHandle, Focusable as _, MouseButton, Pixels,
    Subscription, TextStyleRefinement, Window, div, prelude::*, px,
};
use theme::ActiveTheme as _;

use super::tools::{self, Tool};
use crate::paint::TITLE_FONT_SIZE;
use crate::store::edit::DiagramEdit;
use crate::text_cache::{bucket_zoom, zoom_bucket};
use crate::view::DiagramView;

/// The key context of the overlaid editor.
pub const KEY_CONTEXT: &str = "DiagramTitleEdit";

/// The size of a box the text tool makes, in diagram units.
const NEW_TEXT_SIZE: (i64, i64) = (160, 28);

/// What the box edited is, so the commit writes the right field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Text,
    Label,
}

struct Session {
    id: String,
    field: Field,
    /// The text when the edit began.
    original: String,
    editor: Entity<Editor>,
    _blur: Subscription,
}

/// What every freeform tab keeps for this part.
#[derive(Default)]
pub struct State {
    session: Option<Session>,
}

/// Registers this part at start-up.
pub fn register(_cx: &mut App) {}

/// Adds this part's actions and listeners to the root `div` of a freeform tab.
pub fn bind(root: Div, cx: &Context<DiagramView>) -> Div {
    use gpui::InteractiveElement as _;
    // A click outside the editor (the editor stops its own) ends the edit; the pointer part does
    // that, and the text tool's click, as it takes the press (see `pointer::press`).
    root.on_action(
        cx.listener(|this, _: &crate::actions::EditTitle, window, cx| {
            // RET of a connect in progress connects instead of editing the title.
            if !super::arrows::finish_pending(this, cx) {
                begin_selected(this, window, cx);
            }
        }),
    )
}

/// What this part adds to the paint of a freeform tab: the editor over its box.
pub fn overlay(view: &DiagramView, cx: &Context<DiagramView>) -> Option<AnyElement> {
    use gpui::InteractiveElement as _;
    let session = view.freeform.title_edit.session.as_ref()?;
    let rect = box_rect(view, &session.id)?;
    let screen = view.transform().rect_to_screen(&rect);
    let colors = cx.theme().colors();
    Some(
        div()
            .absolute()
            .left(screen.origin.x)
            .top(screen.origin.y)
            .w(screen.size.width)
            .min_h(screen.size.height)
            .key_context(KEY_CONTEXT)
            .bg(colors.editor_background)
            .border_1()
            .border_color(colors.border_focused)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .capture_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    commit_focus(this, window, cx);
                    cx.stop_propagation();
                } else if event.keystroke.key == "k"
                    && event.keystroke.modifiers.control
                    && !event.keystroke.modifiers.alt
                    && !event.keystroke.modifiers.shift
                {
                    // C-k commits the title and opens the kind pick, instead of kill-line.
                    super::kinds::from_title_edit(this, window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(session.editor.clone())
            .into_any_element(),
    )
}

/// Moves the cursor of the title one line up or down when it is not on the first line (up) or the
/// last (down). False when it is on that line, so the key goes on to make a sibling.
pub fn move_inside(
    view: &mut DiagramView,
    up: bool,
    window: &mut Window,
    cx: &mut Context<DiagramView>,
) -> bool {
    let Some(editor) = editor(view) else {
        return false;
    };
    editor.update(cx, |editor, cx| {
        let display = editor.display_snapshot(cx);
        let row = editor.selections.newest_display(&display).head().row().0;
        let at_edge = if up {
            row == 0
        } else {
            row >= display.max_point().row().0
        };
        if !at_edge {
            if up {
                editor.move_up(&zed_actions::editor::MoveUp, window, cx);
            } else {
                editor.move_down(&zed_actions::editor::MoveDown, window, cx);
            }
        }
        !at_edge
    })
}

/// Where the box `id` is, in diagram units.
fn box_rect(view: &DiagramView, id: &str) -> Option<Rect> {
    view.scene
        .boxes
        .iter()
        .find(|scene_box| scene_box.id.as_ref() == id)
        .map(|scene_box| scene_box.rect)
}

/// Whether a title is being edited.
pub fn is_editing(view: &DiagramView) -> bool {
    view.freeform.title_edit.session.is_some()
}

/// The box being edited.
pub fn editing(view: &DiagramView) -> Option<&str> {
    view.freeform
        .title_edit
        .session
        .as_ref()
        .map(|session| session.id.as_str())
}

/// The editor of the edit going on, for the text under it.
pub fn editor(view: &DiagramView) -> Option<Entity<Editor>> {
    view.freeform
        .title_edit
        .session
        .as_ref()
        .map(|session| session.editor.clone())
}

/// The focus handle of the editor, while editing.
pub fn focus_handle(view: &DiagramView, cx: &App) -> Option<FocusHandle> {
    editor(view).map(|editor| editor.focus_handle(cx))
}

/// The font size of the editor at `zoom`: the title font of the zoom bucket, as painted.
pub fn font_size(zoom: f64) -> Pixels {
    px((TITLE_FONT_SIZE * bucket_zoom(zoom_bucket(zoom))) as f32)
}

fn style_for(zoom: f64) -> TextStyleRefinement {
    TextStyleRefinement {
        font_size: Some(font_size(zoom).into()),
        ..Default::default()
    }
}

/// RET or a double click on the selected box: starts editing its title.
pub fn begin_selected(
    view: &mut DiagramView,
    window: &mut Window,
    cx: &mut Context<DiagramView>,
) -> bool {
    match view.selected().map(str::to_string) {
        Some(id) => begin(view, &id, window, cx),
        None => false,
    }
}

/// Starts editing the title of the box `id` (the text of a text node, the label of a group). Any
/// edit going on is committed first. False when the box is not there or has no title to edit
/// (a file or link box).
pub fn begin(
    view: &mut DiagramView,
    id: &str,
    window: &mut Window,
    cx: &mut Context<DiagramView>,
) -> bool {
    commit_edit(view, cx);
    let Some(node) = view
        .shown()
        .and_then(|shown| shown.nodes.iter().find(|node| node.id == id))
    else {
        return false;
    };
    let (field, original) = match node.node_type {
        NodeType::Text => (Field::Text, node.text.clone().unwrap_or_default()),
        NodeType::Group => (Field::Label, node.label.clone().unwrap_or_default()),
        _ => return false,
    };
    let zoom = view.transform().zoom;
    let editor = cx.new(|cx| {
        let mut editor = Editor::multi_line(window, cx);
        editor.set_show_gutter(false, cx);
        editor.set_soft_wrap();
        editor.set_text_style_refinement(style_for(zoom));
        editor.set_text(original.clone(), window, cx);
        editor.move_to_end(&editor::actions::MoveToEnd, window, cx);
        editor
    });
    let blur = cx.subscribe_in(&editor, window, {
        let editor = editor.clone();
        move |this, _, event: &EditorEvent, window, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                // Typing dismisses the suggestions shown; a title ghost is made again for the
                // new text. A lookup running is the new text's and stays.
                let query = this.ghosts.take_title_query();
                this.clear_ghosts(cx);
                this.ghosts.set_title_query(query);
                crate::suggest::schedule::cancel(this, cx);
            }
            if matches!(event, EditorEvent::Edited { .. }) {
                // The ghosts go first, then the lookup for the new text starts.
                this.clear_ghosts(cx);
                crate::suggest::title_complete::on_edit(this, cx);
            }
            if matches!(event, EditorEvent::Blurred) {
                // Deferred, so a click on the editor itself does not end the edit.
                let editor = editor.clone();
                cx.defer_in(window, move |this, window, cx| {
                    let current = this
                        .freeform
                        .title_edit
                        .session
                        .as_ref()
                        .is_some_and(|session| session.editor == editor);
                    if current && !editor.focus_handle(cx).is_focused(window) {
                        commit_edit(this, cx);
                    }
                });
            }
        }
    });
    // Deferred: a press that began the edit takes the focus for the tab after its handlers ran.
    let focus = editor.focus_handle(cx);
    cx.defer_in(window, move |_, window, cx| window.focus(&focus, cx));
    view.select_box(Some(id.to_string()), false, cx);
    view.freeform.title_edit.session = Some(Session {
        id: id.to_string(),
        field,
        original,
        editor,
        _blur: blur,
    });
    cx.notify();
    true
}

/// Ends the edit going on and commits it: one step when the text changed, none when it did not.
/// True when there was an edit. The tab's focus is not moved; see [`commit_focus`].
pub fn commit_edit(view: &mut DiagramView, cx: &mut Context<DiagramView>) -> bool {
    let Some(session) = view.freeform.title_edit.session.take() else {
        return false;
    };
    view.set_title_ghost(None, cx);
    crate::suggest::title_complete::cancel(view);
    let text = session.editor.read(cx).text(cx);
    if text != session.original
        && view
            .shown()
            .is_some_and(|shown| shown.nodes.iter().any(|node| node.id == session.id))
    {
        let value = (!text.is_empty()).then_some(text);
        let edit = match session.field {
            Field::Text => DiagramEdit::SetText {
                id: session.id,
                text: value,
            },
            Field::Label => DiagramEdit::SetLabel {
                id: session.id,
                label: value,
            },
        };
        super::commit::commit(view, "edit title", vec![edit], cx).ok();
    }
    cx.notify();
    true
}

/// Like [`commit_edit`], and the tab takes the focus back, so the keys reach the canvas again.
pub fn commit_focus(
    view: &mut DiagramView,
    window: &mut Window,
    cx: &mut Context<DiagramView>,
) -> bool {
    let editing = commit_edit(view, cx);
    if editing {
        window.focus(&view.focus_handle(cx), cx);
    }
    editing
}

/// The view moved or zoomed: the editor's font follows the zoom bucket, and a box that left the
/// view ends the edit.
pub fn on_transform(view: &mut DiagramView, cx: &mut Context<DiagramView>) {
    let Some(session) = &view.freeform.title_edit.session else {
        return;
    };
    let (id, editor) = (session.id.clone(), session.editor.clone());
    let size = view.viewport.get().size;
    if size.width > px(0.0)
        && size.height > px(0.0)
        && let Some(rect) = box_rect(view, &id)
    {
        let seen = view.transform().visible(size);
        let apart = rect.x + rect.width < seen.x
            || rect.x > seen.x + seen.width
            || rect.y + rect.height < seen.y
            || rect.y > seen.y + seen.height;
        if apart {
            commit_edit(view, cx);
            return;
        }
    }
    let style = style_for(view.transform().zoom);
    editor.update(cx, |editor, cx| {
        if editor.text_style_refinement() != Some(&style) {
            editor.set_text_style_refinement(style);
            cx.notify();
        }
    });
}

/// A click of the text tool at `position` (in the window) on empty canvas: makes a text node with
/// the role `label` (no border) there and edits it. False when the tool is not the text tool.
pub fn text_tool_click(
    view: &mut DiagramView,
    position: gpui::Point<Pixels>,
    window: &mut Window,
    cx: &mut Context<DiagramView>,
) -> bool {
    if tools::active(view) != Tool::Text {
        return false;
    }
    let Some(shown) = view.shown().cloned() else {
        return false;
    };
    let transform = view.transform();
    let on_canvas = position - view.viewport.get().origin;
    let x = (transform.pan.x + f64::from(on_canvas.x) / transform.zoom).round() as i64;
    let y = (transform.pan.y + f64::from(on_canvas.y) / transform.zoom).round() as i64;
    let id = fresh_id(&shown);
    let mut node = Node::new(&id, NodeType::Text, x, y, NEW_TEXT_SIZE.0, NEW_TEXT_SIZE.1);
    node.bongos = Some(NodeMeta {
        role: Some(NodeRole::Label),
        ..Default::default()
    });
    if super::commit::commit(view, "add text", vec![DiagramEdit::AddNode(node)], cx).is_err() {
        return false;
    }
    tools::after_use(view, cx);
    begin(view, &id, window, cx)
}

/// An id no box of `diagram` has: `n1`, `n2` and so on.
pub fn fresh_id(diagram: &bongos_diagram_model::Diagram) -> String {
    (1..)
        .map(|n| format!("n{n}"))
        .find(|id| diagram.nodes.iter().all(|node| &node.id != id))
        .unwrap_or_default()
}

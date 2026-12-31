//! The `*Help*` buffer: one read-only buffer in `help-mode`, shown with the `Twice` rule, that
//! `help: describe mode` refreshes in place.

use std::rc::Rc;

use bongos_buffers_core::live::{self, BufferKind, LiveBuffers, ReportKind};
use bongos_buffers_model::{BufferId, ModeName};
use editor::{Editor, EditorEvent};
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, Global,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Task, Window, div,
};
use language::Buffer;
use workspace::Workspace;
use workspace::item::{Item, ItemBufferKind, ItemEvent, ItemHandle};

/// The name of the help buffer.
pub const HELP_BUFFER_NAME: &str = "*Help*";
/// The major mode of the help buffer.
pub const HELP_MODE: &str = "help-mode";

/// The one help buffer of the app: its id in the live registry and its text.
struct HelpBuffer {
    id: BufferId,
    text: Entity<Buffer>,
}

impl Global for HelpBuffer {}

fn help_kind(text: Entity<Buffer>) -> ReportKind {
    ReportKind::new(
        "help",
        |_| HELP_BUFFER_NAME.into(),
        ModeName::new(HELP_MODE),
        move |_, window, cx| {
            let text = text.clone();
            let view = cx.new(|cx| HelpView::new(text, window, cx));
            Some(Box::new(view))
        },
    )
}

/// A view of the help buffer: a read-only editor.
pub struct HelpView {
    editor: Entity<Editor>,
}

impl HelpView {
    fn new(text: Entity<Buffer>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            let mut editor = Editor::for_buffer(text, None, window, cx);
            editor.set_read_only(true);
            editor
        });
        cx.subscribe(&editor, |_, _, event: &EditorEvent, cx| {
            cx.emit(event.clone())
        })
        .detach();
        Self { editor }
    }

    /// The read-only editor that shows the text.
    pub fn editor(&self) -> &Entity<Editor> {
        &self.editor
    }

    /// The text of the help buffer.
    pub fn text(&self, cx: &App) -> String {
        self.editor.read(cx).text(cx)
    }
}

/// The help view `item` is, if it is one.
pub fn help_view_of(item: &dyn ItemHandle, cx: &App) -> Option<Entity<HelpView>> {
    item.act_as::<HelpView>(cx)
}

impl EventEmitter<EditorEvent> for HelpView {}

impl Focusable for HelpView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for HelpView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.editor.clone())
    }
}

impl Item for HelpView {
    type Event = EditorEvent;

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        HELP_BUFFER_NAME.into()
    }

    fn to_item_events(event: &EditorEvent, f: &mut dyn FnMut(ItemEvent)) {
        Editor::to_item_events(event, f)
    }

    fn buffer_kind(&self, _: &App) -> ItemBufferKind {
        ItemBufferKind::Singleton
    }

    fn major_mode(&self, _: &App) -> Option<ModeName> {
        Some(ModeName::new(HELP_MODE))
    }

    fn is_dirty(&self, _: &App) -> bool {
        false
    }
}

/// Puts `text` in the help buffer, making the buffer first when none exists, and shows it in
/// the active pane of `workspace`.
pub(crate) fn show_help(
    workspace: &Entity<Workspace>,
    text: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(buffer) = help_buffer(cx) else {
        return;
    };
    buffer.1.update(cx, |buffer, cx| {
        buffer.set_text(text, cx);
    });
    let pane = workspace.read(cx).active_pane().clone();
    live::show(buffer.0, workspace, &pane, window, cx);
}

/// The id and text of the help buffer, registered on first use or after a kill.
fn help_buffer(cx: &mut App) -> Option<(BufferId, Entity<Buffer>)> {
    let registry = LiveBuffers::global(cx)?;
    if let Some(help) = cx.try_global::<HelpBuffer>()
        && registry.read(cx).kind(help.id).is_some()
    {
        return Some((help.id, help.text.clone()));
    }
    let text = cx.new(|cx| Buffer::local("", cx));
    let kind: Rc<dyn BufferKind> = Rc::new(help_kind(text.clone()));
    let id = live::register(kind, None, cx)?;
    cx.set_global(HelpBuffer {
        id,
        text: text.clone(),
    });
    Some((id, text))
}

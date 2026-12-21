//! The tab of a scratch note and the commands that open one.
//!
//! A [`NoteView`] wraps a full [`Editor`] over the note's one shared buffer, held from the
//! [`ScratchNotes`] registry. The note saves itself, so the tab is never dirty: no marker, no
//! prompt on close or quit, and a save only flushes the note's pending edits. The view acts as
//! its editor for callers that look for one, and the focus is in the editor. Note tabs are not
//! restored after a restart.

use std::any::{Any, TypeId};
use std::sync::Arc;

use anyhow::Result;
use bongos_scratch_model::{NoteId, title_of};
use editor::{Editor, EditorEvent};
use gpui::{
    AnyEntity, App, AppContext as _, Context, Entity, EntityId, EventEmitter, FocusHandle,
    Focusable, IntoElement, ParentElement as _, Pixels, Point, Render, SharedString, Styled as _,
    Subscription, Task, Window, div,
};
use language::{Buffer, BufferEvent};
use project::Project;
use workspace::item::{Item, ItemBufferKind, ItemEvent, ItemHandle, SaveOptions};
use workspace::searchable::SearchableItemHandle;
use workspace::{ItemNavHistory, MultiWorkspace, Pane, SaveIntent, Workspace};

use crate::{ScratchNotes, ScratchNotesEvent};

/// What the tab of a note with no title reads.
pub const UNTITLED_NOTE: &str = "Untitled note";

/// How much of the start of a note is read for its title.
const TITLE_SCAN_LIMIT: usize = 64 * 1024;

/// The tab of one scratch note.
pub struct NoteView {
    id: NoteId,
    editor: Entity<Editor>,
    title: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl NoteView {
    /// A view of the note `id` over `buffer`, one view the registry has handed out; the view
    /// gives it back when it is dropped.
    fn new(
        id: NoteId,
        buffer: Entity<Buffer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| Editor::for_buffer(buffer.clone(), None, window, cx));
        let mut subscriptions = vec![
            cx.subscribe(&editor, |_, _, event: &EditorEvent, cx| {
                cx.emit(event.clone())
            }),
            cx.subscribe(&buffer, |this, buffer, event, cx| {
                if let BufferEvent::Edited { .. } = event {
                    this.refresh_title(&buffer, cx);
                }
            }),
            // A tab gaining focus reloads a clean note that another process changed.
            cx.on_focus_in(&editor.focus_handle(cx), window, |this, _, cx| {
                if let Some(notes) = ScratchNotes::global(cx) {
                    notes.update(cx, |notes, cx| notes.check_disk(&this.id, cx));
                }
            }),
        ];
        if let Some(notes) = ScratchNotes::global(cx) {
            // A refused write moves the note to a new id; the tab follows it.
            subscriptions.push(cx.subscribe(&notes, |this, _, event, cx| {
                if let ScratchNotesEvent::Moved { from, to } = event
                    && this.id == *from
                {
                    this.id = to.clone();
                    cx.notify();
                }
            }));
        }
        cx.on_release(|this, cx| {
            if let Some(notes) = ScratchNotes::global(cx) {
                notes.update(cx, |notes, cx| notes.release(&this.id, cx));
            }
        })
        .detach();
        Self {
            id,
            editor,
            title: title_for(buffer.read(cx)),
            _subscriptions: subscriptions,
        }
    }

    /// The id of the note.
    pub fn id(&self) -> &NoteId {
        &self.id
    }

    /// The editor of the note.
    pub fn editor(&self) -> &Entity<Editor> {
        &self.editor
    }

    fn refresh_title(&mut self, buffer: &Entity<Buffer>, cx: &mut Context<Self>) {
        let title = title_for(buffer.read(cx));
        if title != self.title {
            self.title = title;
            cx.emit(EditorEvent::TitleChanged);
        }
    }
}

/// The title of the text of `buffer`, read from its first [`TITLE_SCAN_LIMIT`] bytes only.
fn title_for(buffer: &Buffer) -> Option<SharedString> {
    let mut head = String::new();
    for chunk in buffer.as_rope().chunks() {
        head.push_str(chunk);
        if head.len() >= TITLE_SCAN_LIMIT {
            break;
        }
    }
    title_of(&head).map(SharedString::from)
}

impl EventEmitter<EditorEvent> for NoteView {}

impl Focusable for NoteView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for NoteView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.editor.clone())
    }
}

impl Item for NoteView {
    type Event = EditorEvent;

    fn major_mode(&self, _: &gpui::App) -> Option<bongos_buffers_model::ModeName> {
        Some(bongos_buffers_model::ModeName::new(NOTES_MODE))
    }

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        self.title
            .clone()
            .unwrap_or_else(|| SharedString::new_static(UNTITLED_NOTE))
    }

    fn to_item_events(event: &EditorEvent, f: &mut dyn FnMut(ItemEvent)) {
        Editor::to_item_events(event, f)
    }

    fn buffer_kind(&self, _: &App) -> ItemBufferKind {
        ItemBufferKind::Singleton
    }

    fn added_to_workspace(
        &mut self,
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor.update(cx, |editor, cx| {
            Item::added_to_workspace(editor, workspace, window, cx)
        });
    }

    fn deactivated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |editor, cx| Item::deactivated(editor, window, cx));
    }

    fn workspace_deactivated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| {
            Item::workspace_deactivated(editor, window, cx)
        });
    }

    fn set_nav_history(
        &mut self,
        history: ItemNavHistory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor.update(cx, |editor, cx| {
            Item::set_nav_history(editor, history, window, cx)
        });
    }

    fn navigate(
        &mut self,
        data: Arc<dyn Any + Send>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.editor
            .update(cx, |editor, cx| Item::navigate(editor, data, window, cx))
    }

    // The note saves itself: the tab is never dirty, so closing or quitting never asks.
    fn is_dirty(&self, _: &App) -> bool {
        false
    }

    fn can_save(&self, _: &App) -> bool {
        true
    }

    fn can_save_as(&self, _: &App) -> bool {
        false
    }

    fn save(
        &mut self,
        _: SaveOptions,
        _: Entity<Project>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        if let Some(notes) = ScratchNotes::global(cx) {
            notes.update(cx, |notes, cx| notes.flush(&self.id, cx));
        }
        Task::ready(Ok(()))
    }

    // A close without saving reloads; the buffer already is the note.
    fn reload(
        &mut self,
        _: Entity<Project>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Task<Result<()>> {
        Task::ready(Ok(()))
    }

    fn act_as_type<'a>(
        &'a self,
        type_id: TypeId,
        self_handle: &'a Entity<Self>,
        _: &'a App,
    ) -> Option<AnyEntity> {
        if type_id == TypeId::of::<Self>() {
            Some(self_handle.clone().into())
        } else if type_id == TypeId::of::<Editor>() {
            Some(self.editor.clone().into())
        } else {
            None
        }
    }

    fn as_searchable(&self, _: &Entity<Self>, _: &App) -> Option<Box<dyn SearchableItemHandle>> {
        Some(Box::new(self.editor.clone()))
    }

    fn pixel_position_of_cursor(&self, cx: &App) -> Option<Point<Pixels>> {
        Item::pixel_position_of_cursor(self.editor.read(cx), cx)
    }
}

/// The mode of a note tab, and the kind its restorer registers under.
pub const NOTES_MODE: &str = "notes-mode";

/// The payload a note tab records: the id of its note.
pub(crate) fn note_record(item: &dyn ItemHandle, cx: &App) -> Option<serde_json::Value> {
    let view = item.downcast::<NoteView>()?;
    Some(serde_json::json!({ "note": view.read(cx).id.as_str() }))
}

/// Rebuilds a note tab from its recorded note: the view holds the note's saved text.
fn restore_note(
    payload: &serde_json::Value,
    _: &Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<Box<dyn ItemHandle>>> {
    let Some(id) = payload["note"].as_str().and_then(NoteId::parse) else {
        return Task::ready(Err(anyhow::anyhow!("the record names no note")));
    };
    let Some(notes) = ScratchNotes::global(cx) else {
        return Task::ready(Err(anyhow::anyhow!("scratch notes are not set up")));
    };
    let open = notes.update(cx, |notes, cx| notes.open_buffer(id.clone(), cx));
    window.spawn(cx, async move |cx| {
        let buffer = open.await?;
        let view = cx.update(|window, cx| cx.new(|cx| NoteView::new(id, buffer, window, cx)))?;
        Ok(Box::new(view) as Box<dyn ItemHandle>)
    })
}

/// Registers the restorer of note tabs.
pub(crate) fn register_restorer(cx: &mut App) {
    bongos_buffers::kinds::item::register_item_restorer(
        NOTES_MODE,
        bongos_buffers::kinds::item::ItemRestorer {
            record: note_record,
            restore: restore_note,
        },
        cx,
    );
}

/// The tab of note `id` in `pane`, if it has one.
pub fn note_tab(pane: &Entity<Pane>, id: &NoteId, cx: &App) -> Option<Entity<NoteView>> {
    pane.read(cx)
        .items_of_type::<NoteView>()
        .find(|view| view.read(cx).id == *id)
}

/// Closes every tab of note `id`, in every pane of every workspace window, without saving. The
/// tasks finish when the tabs are closed.
pub(crate) fn close_note_tabs(id: &NoteId, cx: &mut App) -> Vec<Task<Result<()>>> {
    let mut closing = Vec::new();
    for window in cx.windows() {
        let Some(window) = window.downcast::<MultiWorkspace>() else {
            continue;
        };
        window
            .update(cx, |multi_workspace, window, cx| {
                let workspaces: Vec<Entity<Workspace>> =
                    multi_workspace.workspaces().cloned().collect();
                for workspace in workspaces {
                    let panes = workspace.read(cx).panes().to_vec();
                    for pane in panes {
                        let tabs: Vec<EntityId> = pane
                            .read(cx)
                            .items_of_type::<NoteView>()
                            .filter(|view| view.read(cx).id == *id)
                            .map(|view| view.entity_id())
                            .collect();
                        for tab in tabs {
                            closing.push(pane.update(cx, |pane, cx| {
                                pane.close_item_by_id(tab, SaveIntent::Skip, window, cx)
                            }));
                        }
                    }
                }
            })
            .ok();
    }
    closing
}

/// Opens note `id` in `pane`, focused: activates the note's tab there, or adds one and records
/// the note as opened (an index write only; the note's file and modified date are untouched).
pub fn open_note(
    workspace: &mut Workspace,
    pane: Entity<Pane>,
    id: NoteId,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Task<Result<Entity<NoteView>>> {
    if let Some(view) = note_tab(&pane, &id, cx) {
        pane.update(cx, |pane, cx| {
            if let Some(index) = pane.index_for_item(&view) {
                pane.activate_item(index, true, true, window, cx);
            }
        });
        return Task::ready(Ok(view));
    }
    let Some(notes) = ScratchNotes::global(cx) else {
        return Task::ready(Err(anyhow::anyhow!("scratch notes are not set up")));
    };
    notes.update(cx, |notes, cx| notes.mark_opened(&id, cx));
    add_note_tab(workspace, pane, id, notes, window, cx)
}

/// Starts a new note in the active pane, focused. Nothing is written until it has text.
pub(crate) fn new_note(
    workspace: &mut Workspace,
    notes: Entity<ScratchNotes>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Task<Result<Entity<NoteView>>> {
    let id = notes.update(cx, |notes, cx| notes.new_note(cx));
    let pane = workspace.active_pane().clone();
    add_note_tab(workspace, pane, id, notes, window, cx)
}

/// Adds a tab of note `id` to `pane` once its buffer is ready, and focuses it.
fn add_note_tab(
    _: &mut Workspace,
    pane: Entity<Pane>,
    id: NoteId,
    notes: Entity<ScratchNotes>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Task<Result<Entity<NoteView>>> {
    let open = notes.update(cx, |notes, cx| notes.open_buffer(id.clone(), cx));
    cx.spawn_in(window, async move |workspace, cx| {
        let buffer = open.await?;
        let added = workspace.update_in(cx, |workspace, window, cx| {
            let view = cx.new(|cx| NoteView::new(id.clone(), buffer, window, cx));
            workspace.add_item(pane, Box::new(view.clone()), None, true, true, window, cx);
            view
        });
        if added.is_err() {
            // No view was made, so the one asked for is given back here.
            notes.update(cx, |notes, cx| notes.release(&id, cx));
        }
        added
    })
}

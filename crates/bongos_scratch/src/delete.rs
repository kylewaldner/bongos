//! `scratch: delete`: deletes the note on the list's current row, or the note of the active tab,
//! after a strict `yes or no` question.

use bongos_scratch_model::NoteId;
use gpui::{App, Context, Entity, SharedString, Window};
use workspace::Workspace;
use workspace::item::Item as _;

use crate::{NoteView, ScratchListView, ScratchNotes};

/// The host name of the question, listed in `minibuffer.enabled_for`.
pub const DELETE_HOST: &str = "scratch_delete";

/// What `scratch: delete` says where there is no note to delete.
pub const NO_NOTE_MESSAGE: &str = "No scratch note here.";

/// The question `scratch: delete` asks about the note titled `title`.
pub fn delete_prompt(title: &str) -> String {
    format!("Delete note \"{title}\"? (yes or no) ")
}

/// The note `scratch: delete` acts on.
pub(crate) enum Target {
    /// A row of the list. Its id is the note's own, even when this process moved a note away
    /// from it after a refused write: the row's file is the other process's text.
    Row(NoteId),
    /// A tab. Its note may move to a new id after a refused write while the question is open.
    Tab(NoteId),
}

impl Target {
    /// The note's id now, when the answer arrives.
    pub(crate) fn resolve(&self, notes: &ScratchNotes) -> NoteId {
        match self {
            Target::Row(id) => id.clone(),
            Target::Tab(id) => notes.current_id(id),
        }
    }
}

/// The note on the active list's current row or in the active tab, with its title.
pub(crate) fn target(workspace: &Workspace, cx: &App) -> Option<(Target, SharedString)> {
    let item = workspace.active_item(cx)?;
    if let Some(list) = item.downcast::<ScratchListView>() {
        let list = list.read(cx);
        let row = list.model()?.rows.get(list.cursor())?;
        return Some((Target::Row(row.id.clone()), row.preview.clone().into()));
    }
    let view = item.downcast::<NoteView>()?;
    let view = view.read(cx);
    Some((Target::Tab(view.id().clone()), view.tab_content_text(0, cx)))
}

/// `scratch: delete`: asks, then deletes the note on the list's row or in the active tab. Only
/// `yes` deletes; `no` and a cancel change nothing.
pub(crate) fn delete(
    workspace: &mut Workspace,
    notes: Entity<ScratchNotes>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((target, title)) = target(workspace, cx) else {
        bongos_minibuffer::message(window, cx, NO_NOTE_MESSAGE);
        return;
    };
    bongos_minibuffer::strict_yes_or_no(
        workspace,
        DELETE_HOST,
        delete_prompt(&title),
        move |answer, _, cx| {
            if answer != Some(true) {
                return;
            }
            notes.update(cx, |notes, cx| {
                // The id is resolved now, when the answer arrives.
                let id = target.resolve(notes);
                notes.delete_note(id, cx).detach();
            });
        },
        window,
        cx,
    );
}

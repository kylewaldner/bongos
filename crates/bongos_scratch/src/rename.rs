//! `scratch: rename`: renames the note on the list's current row, or the note of the active tab.
//! The name is asked for in a prompt that starts with the note's current name and refuses an
//! invalid or taken name, keeping the prompt open for another try.

use bongos_minibuffer::{Outcome, Session};
use gpui::{Context, Entity, Window};
use workspace::Workspace;

use crate::ScratchNotes;
use crate::delete::{self, NO_NOTE_MESSAGE};

/// The host name of the prompt, listed in `minibuffer.enabled_for`.
pub const RENAME_HOST: &str = "scratch_rename";

/// The prompt of `scratch: rename`.
pub fn rename_prompt() -> &'static str {
    "Rename note to: "
}

/// `scratch: rename`: asks for the new name of the note on the list's row or in the active tab,
/// then renames it. A failed rename echoes why.
pub(crate) fn rename(
    workspace: &mut Workspace,
    notes: Entity<ScratchNotes>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((target, title)) = delete::target(workspace, cx) else {
        bongos_minibuffer::message(window, cx, NO_NOTE_MESSAGE);
        return;
    };
    let (check, current) = {
        let notes = notes.read(cx);
        let id = target.resolve(notes);
        let current = notes
            .note_name(&id)
            .map(|name| name.to_string())
            .unwrap_or_else(|| title.to_string());
        (notes.name_check(&id), current)
    };
    let session = Session::completing_read(RENAME_HOST, rename_prompt())
        .inline()
        .free_input(true)
        .initial_input(current)
        .select_initial_input()
        .no_history()
        .check(check)
        .on_confirm(move |outcome, window, cx| {
            let Outcome::Input(name) = outcome else {
                return;
            };
            // The id is resolved now, when the answer arrives.
            let renamed = notes.update(cx, |notes, cx| {
                let id = target.resolve(notes);
                notes.rename_note(&id, name, cx)
            });
            window
                .spawn(cx, async move |cx| {
                    if let Err(error) = renamed.await {
                        cx.update(|window, cx| {
                            bongos_minibuffer::message(window, cx, error.to_string())
                        })
                        .ok();
                    }
                })
                .detach();
        });
    bongos_minibuffer::open(workspace, session, window, cx);
}

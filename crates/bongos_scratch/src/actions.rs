use std::any::TypeId;

use bongos_emacs::prefix_arg::{self, Meaning};
use bongos_scratch_model::SortKey;
use command_palette_hooks::CommandPaletteFilter;
use gpui::{Action, App, Context, Entity, Window};
use settings::{Settings as _, SettingsStore};
use workspace::Workspace;

use crate::{ScratchNotes, ScratchSettings, list_view, note_view};

pub mod scratch {
    use gpui::actions;

    actions!(
        scratch,
        [
            /// Starts a new scratch note.
            New,
            /// Lists the scratch notes.
            List,
            /// Sorts the scratch notes, asking by which field.
            Sort,
            /// Sorts the scratch notes by when they were created.
            SortByCreated,
            /// Sorts the scratch notes by when they were last changed.
            SortByModified,
            /// Sorts the scratch notes by when they were last opened.
            SortByLastOpened,
            /// Deletes a scratch note.
            Delete,
        ]
    );
}

pub mod scratch_list {
    use gpui::actions;

    actions!(
        scratch_list,
        [
            /// Opens the scratch note on the current row.
            Open,
            /// Reads the scratch notes again.
            Refresh,
            /// Closes the scratch note list.
            Close,
        ]
    );
}

/// What a scratch command says while `scratch.enabled` is false.
pub const OFF_MESSAGE: &str = "Scratch notes are off (scratch.enabled)";

/// What a scratch command says while `scratch.enabled` is true, until the notes are built.
pub const NOT_AVAILABLE_MESSAGE: &str = "Scratch notes are not available yet.";

/// The action names of the `scratch` namespace that take the prefix argument.
fn reading_names() -> [&'static str; 4] {
    [
        scratch::Sort::name_for_type(),
        scratch::SortByCreated::name_for_type(),
        scratch::SortByModified::name_for_type(),
        scratch::SortByLastOpened::name_for_type(),
    ]
}

/// The action names of the `scratch` namespace that ignore the prefix argument.
fn ignoring_names() -> [&'static str; 3] {
    [
        scratch::New::name_for_type(),
        scratch::List::name_for_type(),
        scratch::Delete::name_for_type(),
    ]
}

/// Every `scratch` action, registered on each workspace.
pub fn action_types() -> Vec<TypeId> {
    vec![
        TypeId::of::<scratch::New>(),
        TypeId::of::<scratch::List>(),
        TypeId::of::<scratch::Sort>(),
        TypeId::of::<scratch::SortByCreated>(),
        TypeId::of::<scratch::SortByModified>(),
        TypeId::of::<scratch::SortByLastOpened>(),
        TypeId::of::<scratch::Delete>(),
    ]
}

/// Every action of scratch notes, `scratch_list` ones included, for hiding them from the palette.
fn palette_types() -> Vec<TypeId> {
    let mut types = action_types();
    types.extend([
        TypeId::of::<scratch_list::Open>(),
        TypeId::of::<scratch_list::Refresh>(),
        TypeId::of::<scratch_list::Close>(),
    ]);
    types
}

/// Declares what each `scratch` and `scratch_list` action does with a prefix argument.
pub(crate) fn declare_prefix_meanings(cx: &mut App) {
    for name in reading_names() {
        prefix_arg::declare(cx, name, Meaning::Reads);
    }
    let ignored = ignoring_names().into_iter().chain([
        scratch_list::Open::name_for_type(),
        scratch_list::Refresh::name_for_type(),
        scratch_list::Close::name_for_type(),
    ]);
    for name in ignored {
        prefix_arg::declare(cx, name, Meaning::Ignored);
    }
}

/// Hides the actions of scratch notes from the command palette while `scratch.enabled` is false
/// and shows them while it is true. Call after `command_palette_hooks::init` and [`crate::init`].
pub fn init_palette(cx: &mut App) {
    sync_palette(cx);
    cx.observe_global::<SettingsStore>(sync_palette).detach();
}

fn sync_palette(cx: &mut App) {
    let enabled = ScratchSettings::get_global(cx).enabled;
    let types = palette_types();
    CommandPaletteFilter::update_global(cx, |filter, _| {
        if enabled {
            filter.show_action_types(&types);
        } else {
            filter.hide_action_types(&types);
        }
    });
}

fn register_action<A: Action>(workspace: &mut Workspace) {
    workspace.register_action(
        |_: &mut Workspace, _: &A, window: &mut Window, cx: &mut Context<Workspace>| {
            let message = if ScratchSettings::get_global(cx).enabled {
                NOT_AVAILABLE_MESSAGE
            } else {
                OFF_MESSAGE
            };
            bongos_minibuffer::message(window, cx, message);
        },
    );
}

/// `scratch: new`: a new note in the active pane, focused. While the notes are off, or before
/// they are set up, it echoes as the other commands do.
fn new_note(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let notes = ScratchNotes::global(cx);
    let Some(notes) = notes.filter(|_| ScratchSettings::get_global(cx).enabled) else {
        let message = if ScratchSettings::get_global(cx).enabled {
            NOT_AVAILABLE_MESSAGE
        } else {
            OFF_MESSAGE
        };
        bongos_minibuffer::message(window, cx, message);
        return;
    };
    let opened = note_view::new_note(workspace, notes, window, cx);
    cx.spawn_in(window, async move |_, cx| {
        if let Err(error) = opened.await {
            log::error!("scratch notes: opening a new note failed: {error:#}");
            cx.update(|window, cx| bongos_minibuffer::message(window, cx, error.to_string()))
                .ok();
        }
    })
    .detach();
}

/// Registers the handlers of the `scratch` actions on `workspace`.
pub fn register(workspace: &mut Workspace) {
    workspace
        .register_action(|workspace, _: &scratch::New, window, cx| new_note(workspace, window, cx));
    workspace.register_action(|workspace, _: &scratch::List, window, cx| {
        if let Some(notes) = ready_notes(window, cx) {
            list_view::show_list(workspace, notes, window, cx);
        }
    });
    workspace.register_action(|workspace, _: &scratch::Sort, window, cx| {
        if let Some(notes) = ready_notes(window, cx) {
            list_view::sort(workspace, notes, window, cx);
        }
    });
    workspace.register_action(|_, _: &scratch::SortByCreated, window, cx| {
        if ready_notes(window, cx).is_some() {
            list_view::sort_by(SortKey::Created, window, cx);
        }
    });
    workspace.register_action(|_, _: &scratch::SortByModified, window, cx| {
        if ready_notes(window, cx).is_some() {
            list_view::sort_by(SortKey::Modified, window, cx);
        }
    });
    workspace.register_action(|_, _: &scratch::SortByLastOpened, window, cx| {
        if ready_notes(window, cx).is_some() {
            list_view::sort_by(SortKey::Opened, window, cx);
        }
    });
    register_action::<scratch::Delete>(workspace);
}

/// The registry while scratch notes are on and set up; otherwise echoes why not and gives `None`.
fn ready_notes(window: &mut Window, cx: &mut App) -> Option<Entity<ScratchNotes>> {
    let enabled = ScratchSettings::get_global(cx).enabled;
    let notes = ScratchNotes::global(cx).filter(|_| enabled);
    if notes.is_none() {
        let message = if enabled {
            NOT_AVAILABLE_MESSAGE
        } else {
            OFF_MESSAGE
        };
        bongos_minibuffer::message(window, cx, message);
    }
    notes
}

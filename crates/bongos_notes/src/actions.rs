use std::any::TypeId;

use bongos_emacs::prefix_arg::{self, Meaning};
use command_palette_hooks::CommandPaletteFilter;
use gpui::{Action, App, Window};
use settings::{Settings as _, SettingsStore};
use workspace::Workspace;

use crate::NotesSettings;

pub mod notes {
    use gpui::actions;

    actions!(
        notes,
        [
            /// Lists the notes of the focused task or project.
            List,
            /// Starts a new note.
            New,
            /// Adds a link to a note.
            AddLink,
            /// Opens the default note.
            OpenDefault,
            /// Sets the default note.
            SetDefault,
            /// Renames a note's title.
            Rename,
            /// Renames a note's file.
            RenameFile,
            /// Deletes a note.
            Delete,
            /// Opens a link note in the browser.
            OpenInBrowser,
            /// Opens the notes folder.
            OpenFolder,
            /// Reveals the notes folder in the file manager.
            RevealInFileManager,
            /// Moves a note to a project.
            MoveToProject,
            /// Moves a note to a task.
            MoveToTask,
            /// Inserts a reference to a note.
            InsertReference,
        ]
    );
}

/// What a notes command says while `notes.enabled` is false.
pub const OFF_MESSAGE: &str = "Notes are off (notes.enabled)";

/// What a notes command says while notes are on but the command has no behavior yet.
pub const NOT_AVAILABLE_MESSAGE: &str = "Not available yet.";

/// Every `notes` action, registered on each workspace.
pub fn action_types() -> Vec<TypeId> {
    vec![
        TypeId::of::<notes::List>(),
        TypeId::of::<notes::New>(),
        TypeId::of::<notes::AddLink>(),
        TypeId::of::<notes::OpenDefault>(),
        TypeId::of::<notes::SetDefault>(),
        TypeId::of::<notes::Rename>(),
        TypeId::of::<notes::RenameFile>(),
        TypeId::of::<notes::Delete>(),
        TypeId::of::<notes::OpenInBrowser>(),
        TypeId::of::<notes::OpenFolder>(),
        TypeId::of::<notes::RevealInFileManager>(),
        TypeId::of::<notes::MoveToProject>(),
        TypeId::of::<notes::MoveToTask>(),
        TypeId::of::<notes::InsertReference>(),
    ]
}

/// The action names that take the prefix argument.
pub(crate) fn reading_names() -> [&'static str; 6] {
    [
        notes::List::name_for_type(),
        notes::New::name_for_type(),
        notes::AddLink::name_for_type(),
        notes::OpenDefault::name_for_type(),
        notes::OpenFolder::name_for_type(),
        notes::RevealInFileManager::name_for_type(),
    ]
}

/// The action names that ignore the prefix argument.
pub(crate) fn ignoring_names() -> [&'static str; 8] {
    [
        notes::SetDefault::name_for_type(),
        notes::Rename::name_for_type(),
        notes::RenameFile::name_for_type(),
        notes::Delete::name_for_type(),
        notes::OpenInBrowser::name_for_type(),
        notes::MoveToProject::name_for_type(),
        notes::MoveToTask::name_for_type(),
        notes::InsertReference::name_for_type(),
    ]
}

/// Declares what each `notes` action does with a prefix argument.
pub(crate) fn declare_prefix_meanings(cx: &mut App) {
    for name in reading_names() {
        prefix_arg::declare(cx, name, Meaning::Reads);
    }
    for name in ignoring_names() {
        prefix_arg::declare(cx, name, Meaning::Ignored);
    }
}

/// Hides the notes actions from the command palette while `notes.enabled` is false and shows
/// them while it is true. Call after `command_palette_hooks::init` and [`crate::init`].
pub fn init_palette(cx: &mut App) {
    sync_palette(cx);
    cx.observe_global::<SettingsStore>(sync_palette).detach();
}

fn sync_palette(cx: &mut App) {
    let enabled = NotesSettings::get_global(cx).enabled;
    let types = action_types();
    CommandPaletteFilter::update_global(cx, |filter, _| {
        if enabled {
            filter.show_action_types(&types);
        } else {
            filter.hide_action_types(&types);
        }
    });
}

/// Echoes why a notes command does nothing yet.
fn say(window: &mut Window, cx: &mut App) {
    let message = if NotesSettings::get_global(cx).enabled {
        NOT_AVAILABLE_MESSAGE
    } else {
        OFF_MESSAGE
    };
    bongos_minibuffer::message(window, cx, message);
}

/// Registers the handlers of the `notes` actions on `workspace`.
pub fn register(workspace: &mut Workspace) {
    macro_rules! register_all {
        ($($action:ident),* $(,)?) => {
            $(workspace.register_action(|_, _: &notes::$action, window, cx| say(window, cx));)*
        };
    }
    workspace.register_action(|workspace, _: &notes::List, window, cx| {
        crate::list::list(workspace, window, cx)
    });
    workspace.register_action(|workspace, _: &notes::New, window, cx| {
        crate::commands::new(workspace, window, cx)
    });
    workspace.register_action(|workspace, _: &notes::AddLink, window, cx| {
        crate::commands::add_link_command(workspace, window, cx)
    });
    workspace.register_action(|workspace, _: &notes::OpenDefault, window, cx| {
        crate::commands::open_default(workspace, window, cx)
    });
    register_all!(
        SetDefault,
        Rename,
        RenameFile,
        Delete,
        OpenInBrowser,
        OpenFolder,
        RevealInFileManager,
        MoveToProject,
        MoveToTask,
        InsertReference,
    );
}

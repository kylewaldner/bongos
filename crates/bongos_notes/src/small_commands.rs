//! The small `notes` commands: `open in browser`, `open folder`, `reveal in file manager` and
//! `insert reference`, with the two that work on one note also offered under M-o in the list.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use bongos_emacs::prefix_arg;
use bongos_notes_model::{Entry, NoteKind, NoteLink};
use editor::Editor;
use gpui::{App, Context, Global, TaskExt as _, Window};
use settings::Settings as _;
use workspace::Workspace;

use crate::NotesSettings;
use crate::actions::{OFF_MESSAGE, notes};
use crate::list::{ListAction, add_list_action, entry_path, pick, window_workspace};
use crate::scope::{Scope, ScopeKind, resolve};

/// What `open in browser` says for a note that has no url.
pub const NO_LINK_MESSAGE: &str = "This note has no link.";

/// What `insert reference` says when no editor can take the text.
pub const NO_EDITOR_MESSAGE: &str = "No editor to insert into.";

/// What `open folder` and `reveal in file manager` say when there is no notes folder to work on.
pub const NO_FOLDER_MESSAGE: &str = "No notes folder to open.";

/// What they say when the notes folder cannot be created.
pub const FOLDER_ERROR_MESSAGE: &str = "Cannot create the notes folder.";

type SystemOpener = Arc<dyn Fn(&Path)>;

struct GlobalSystemOpener(SystemOpener);

impl Global for GlobalSystemOpener {}

/// Replaces how a folder is handed to the system (the default is `App::open_with_system`), so a
/// test can observe the call.
pub fn set_system_opener(opener: SystemOpener, cx: &mut App) {
    cx.set_global(GlobalSystemOpener(opener));
}

fn open_with_system(path: &Path, cx: &App) {
    match cx.try_global::<GlobalSystemOpener>() {
        Some(opener) => (opener.0)(path),
        None => cx.open_with_system(path),
    }
}

/// The url `entry` stands for: a link note's url, or the page a pulled Notion note came from.
pub fn url_of(scope: &Scope, entry: &Entry) -> Option<String> {
    match &entry.kind {
        NoteKind::NotionLocal { url } => Some(url.clone()),
        NoteKind::Link | NoteKind::NotionPage | NoteKind::NotionDatabase => {
            std::fs::read_to_string(entry_path(scope, entry))
                .ok()
                .and_then(|text| NoteLink::parse(&text).ok())
                .map(|link| link.url)
        }
        NoteKind::Text => None,
    }
}

/// Opens the url of `entry` in the browser, or says the note has none.
pub fn open_in_browser(scope: &Scope, entry: &Entry, window: &mut Window, cx: &mut App) {
    match url_of(scope, entry) {
        Some(url) if !crate::commands::is_openable_url(&url) => {
            bongos_minibuffer::message(window, cx, crate::commands::BAD_URL_MESSAGE)
        }
        Some(url) => cx.open_url(&url),
        None => bongos_minibuffer::message(window, cx, NO_LINK_MESSAGE),
    }
}

/// The task scope of the focused task, when there is one.
fn focused_task_scope(cx: &App) -> Option<Scope> {
    let tree = bongos_work::WorkStore::global(cx).and_then(|store| store.read(cx).snapshot())?;
    let focus = bongos_work::focused(&tree, cx);
    resolve(&tree, focus.as_deref(), None).task
}

/// How a note is referred to: `notes/<path>`, except for a project note a note of the same name
/// in the focused task shadows, which goes by its absolute path.
pub fn reference_for(scope: &Scope, entry: &Entry, task: Option<&Scope>) -> String {
    let shadowed = scope.kind == ScopeKind::Project
        && task.is_some_and(|task| entry_path(task, entry).exists());
    if shadowed {
        entry_path(scope, entry).to_string_lossy().into_owned()
    } else {
        entry.path.clone()
    }
}

/// Inserts the reference to `entry` at the cursor of the active editor of the window.
pub fn insert_reference(
    scope: &Scope,
    entry: &Entry,
    task: Option<&Scope>,
    window: &mut Window,
    cx: &mut App,
) {
    let editor = window_workspace(window, cx)
        .and_then(|workspace| workspace.read(cx).active_item_as::<Editor>(cx));
    match editor {
        Some(editor) => {
            let text = reference_for(scope, entry, task);
            editor.update(cx, |editor, cx| editor.insert(&text, window, cx));
        }
        None => bongos_minibuffer::message(window, cx, NO_EDITOR_MESSAGE),
    }
}

/// Creates the notes folder of `scope` when it is missing.
fn ensure_folder(scope: &Scope) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(&scope.directory)?;
    Ok(scope.directory.clone())
}

fn enabled(window: &mut Window, cx: &mut App) -> bool {
    let enabled = NotesSettings::get_global(cx).enabled;
    if !enabled {
        bongos_minibuffer::message(window, cx, OFF_MESSAGE);
    }
    enabled
}

/// The scope whose notes folder a folder command works on, with the folder created: the task, or
/// the project under a prefix argument.
fn folder_scope(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Option<Scope> {
    if !enabled(window, cx) {
        return None;
    }
    let prefix = prefix_arg::take(window, cx);
    let tree = bongos_work::ready(workspace, cx)?;
    let focus = bongos_work::focused(&tree, cx);
    let scopes = resolve(&tree, focus.as_deref(), prefix);
    if let Some(error) = scopes.error {
        bongos_minibuffer::message(window, cx, error);
        return None;
    }
    let Some(scope) = scopes.chosen.into_iter().next() else {
        bongos_minibuffer::message(window, cx, NO_FOLDER_MESSAGE);
        return None;
    };
    if ensure_folder(&scope).is_err() {
        bongos_minibuffer::message(window, cx, FOLDER_ERROR_MESSAGE);
        return None;
    }
    Some(scope)
}

/// Adds the notes folder of `scope` to the project as a visible folder and reveals it in the
/// project panel, through the project's reveal event the panel listens to.
pub fn open_folder(
    scope: &Scope,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Err(error) = ensure_folder(scope) {
        log::error!(
            "notes: cannot create {}: {error}",
            scope.directory.display()
        );
        bongos_minibuffer::message(window, cx, FOLDER_ERROR_MESSAGE);
        return;
    }
    let added = workspace.project().update(cx, |project, cx| {
        project.find_or_create_worktree(&scope.directory, true, cx)
    });
    cx.spawn_in(window, async move |workspace, cx| {
        let (worktree, _) = added.await?;
        workspace.update(cx, |workspace, cx| {
            let root = worktree.read(cx).root_entry().map(|entry| entry.id);
            if let Some(root) = root {
                workspace.project().update(cx, |_, cx| {
                    cx.emit(project::Event::RevealInProjectPanel(root))
                });
            }
        })
    })
    .detach_and_log_err(cx);
}

/// Hands the notes folder of `scope`, created when missing, to the system.
pub fn reveal_in_file_manager(scope: &Scope, window: &mut Window, cx: &mut App) {
    match ensure_folder(scope) {
        Ok(folder) => open_with_system(&folder, cx),
        Err(_) => bongos_minibuffer::message(window, cx, FOLDER_ERROR_MESSAGE),
    }
}

/// Registers the handlers of the commands of this module on `workspace`.
pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &notes::OpenInBrowser, window, cx| {
        if enabled(window, cx) {
            let chosen = Rc::new(
                |scope: &Scope, entry: &Entry, window: &mut Window, cx: &mut App| {
                    open_in_browser(scope, entry, window, cx)
                },
            );
            pick(workspace, window, cx, None, chosen);
        }
    });
    workspace.register_action(|workspace, _: &notes::InsertReference, window, cx| {
        if enabled(window, cx) {
            let chosen = Rc::new(
                |scope: &Scope, entry: &Entry, window: &mut Window, cx: &mut App| {
                    let task = focused_task_scope(cx);
                    insert_reference(scope, entry, task.as_ref(), window, cx)
                },
            );
            pick(workspace, window, cx, None, chosen);
        }
    });
    workspace.register_action(|workspace, _: &notes::OpenFolder, window, cx| {
        if let Some(scope) = folder_scope(workspace, window, cx) {
            open_folder(&scope, workspace, window, cx);
        }
    });
    workspace.register_action(|workspace, _: &notes::RevealInFileManager, window, cx| {
        if let Some(scope) = folder_scope(workspace, window, cx) {
            reveal_in_file_manager(&scope, window, cx);
        }
    });
}

fn browser_applies(_: &Scope, entry: &Entry, _: &App) -> bool {
    !matches!(entry.kind, NoteKind::Text)
}

fn always(_: &Scope, _: &Entry, _: &App) -> bool {
    true
}

/// Adds `open in browser` and `insert reference` to the M-o actions of the list.
pub(crate) fn init(cx: &mut App) {
    add_list_action(
        ListAction {
            name: "open in browser",
            applies: browser_applies,
            run: Arc::new(|scope, entry, window, cx| open_in_browser(scope, entry, window, cx)),
        },
        cx,
    );
    add_list_action(
        ListAction {
            name: "insert reference",
            applies: always,
            run: Arc::new(|scope, entry, window, cx| {
                let task = focused_task_scope(cx);
                insert_reference(scope, entry, task.as_ref(), window, cx)
            }),
        },
        cx,
    );
}

//! `notes: move to project` and `notes: move to task`: a note of the focused task moves to its
//! project, or a note of the project moves to the focused task.
//!
//! A move is one turn of the Work store's writer: the target task's artifact entry for the note's
//! new name is written first, with the visibility and description the note has in the source;
//! then, only when that entry was applied, the note and its sidecars move and the source's default
//! is cleared when it was the moved note; then the tree is read again before any other command
//! runs. So a human-only note is human-only in the target before its file is there, and a command
//! queued right after the move sees the note with its entry. When the entry is refused, fails, or
//! waits to land, nothing moves.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use bongos_emacs_model::prefix_arg::PrefixArg;
use bongos_notes_model::ops::{move_note_as, move_target_name, set_default};
use bongos_notes_model::{Entry, scan};
use bongos_work::model::PersonAtKeyboard;
use bongos_work::model::commands::{self, Context as WorkContext, Outcome};
use bongos_work::{WorkStore, WriteError, WriteOutcome};
use bongos_work_model::Visibility;
use bongos_work_model::artifacts::merge;
use bongos_work_model::layout::NOTES_DIR;
use bongos_work_model::notes::default_note;
use bongos_work_model::store::{Task as WorkTask, WorkTree};
use db::kvp::KeyValueStore;
use editor::Editor;
use gpui::{App, Context, Window};
use settings::Settings as _;
use workspace::Workspace;
use workspace::item::ItemHandle as _;

use crate::NotesSettings;
use crate::actions::{OFF_MESSAGE, notes};
use crate::commands::{NO_FOLDER_MESSAGE, PENDING_MESSAGE};
use crate::list::{
    KV_NAMESPACE, ListAction, add_list_action, entry_path, last_opened_key, pick, read_last_opened,
    scope_dir, window_workspace,
};
use crate::rewriters::rewrite_references;
use crate::scope::{NO_PROJECT_MESSAGE, Scope, ScopeKind, Scopes, resolve};

/// What a move says when no task is focused.
pub const NO_TASK_MESSAGE: &str = "No focused task.";

/// What a move says when the target's entry would wait to land.
pub const LANDING_MESSAGE: &str = "The target task has changes waiting to land; try again later.";

/// What `move to project` says about a note that is already a project note.
pub const IN_PROJECT_MESSAGE: &str = "This note is already in the project.";

/// What `move to task` says about a note that is already a task note.
pub const IN_TASK_MESSAGE: &str = "This note is already in a task.";

/// Where a note moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Destination {
    /// The project of the focused task.
    Project,
    /// The focused task.
    Task,
}

/// The scopes of the focused task, by the store's snapshot.
fn focused_scopes(cx: &App) -> Option<Scopes> {
    let tree = WorkStore::global(cx)?.read(cx).snapshot()?;
    let focus = bongos_work::focused(&tree, cx);
    Some(resolve(&tree, focus.as_deref(), None))
}

/// The scope a note of `source` moves to, or what to say about why it cannot move there.
fn target_for(
    destination: Destination,
    source: &Scope,
    scopes: &Scopes,
) -> Result<Scope, &'static str> {
    match destination {
        Destination::Project => {
            if source.kind != ScopeKind::Task {
                return Err(IN_PROJECT_MESSAGE);
            }
            if scopes.task.is_none() {
                return Err(NO_TASK_MESSAGE);
            }
            scopes.projects.first().cloned().ok_or(NO_PROJECT_MESSAGE)
        }
        Destination::Task => {
            let task = scopes.task.clone().ok_or(NO_TASK_MESSAGE)?;
            if source.kind != ScopeKind::Project {
                return Err(IN_TASK_MESSAGE);
            }
            Ok(task)
        }
    }
}

/// The visibility and description the artifact `key` of `task` has, resolved as the merged list
/// resolves it (an entry without a visibility, or no entry, takes the task's default).
fn resolved_entry(task: &WorkTask, key: &str) -> (Visibility, String) {
    let default = task
        .file
        .as_ref()
        .map_or(Visibility::HumanOnly, |file| file.default_visibility);
    merge(&[key.to_string()], task.artifacts.as_ref(), default)
        .artifacts
        .into_iter()
        .next()
        .map(|artifact| {
            (
                artifact.visibility.unwrap_or(Visibility::HumanOnly),
                artifact.description,
            )
        })
        .unwrap_or((Visibility::HumanOnly, String::new()))
}

/// The names under `notes/` that `task`'s files and manifest entries already use.
pub(crate) fn taken_names(task: &WorkTask) -> Vec<String> {
    let files = task
        .files
        .keys()
        .filter_map(|path| path.strip_prefix(NOTES_DIR).ok())
        .filter_map(|path| path.to_str())
        .map(str::to_string);
    let keys = task
        .artifacts
        .iter()
        .flat_map(|manifest| manifest.artifacts.iter())
        .filter_map(|entry| entry.path.strip_prefix(&format!("{NOTES_DIR}/")))
        .map(str::to_string);
    files.chain(keys).collect()
}

/// The writer's command: picks the note's name in the target and writes its entry there with the
/// source's visibility and description. The chosen name is left in `chosen` for the file move.
fn entry_command(
    source_dir: PathBuf,
    key: String,
    target_dir: PathBuf,
    target_id: String,
    chosen: Arc<Mutex<Option<String>>>,
) -> impl Fn(&WorkTree, &WorkContext) -> Outcome + Send + 'static {
    move |tree, ctx| {
        if let Ok(mut chosen) = chosen.lock() {
            *chosen = None;
        }
        let source = tree
            .task_by_dir(&source_dir)
            .ok_or_else(|| format!("{} is not a task", source_dir.display()))?;
        source
            .check_writable()
            .map_err(|refused| refused.to_string())?;
        if !target_dir.is_dir() {
            return Err(NO_FOLDER_MESSAGE.to_string());
        }
        let target = tree
            .task_by_dir(&target_dir)
            .ok_or_else(|| NO_FOLDER_MESSAGE.to_string())?;
        if source.pending.is_some() || target.pending.is_some() {
            return Err(PENDING_MESSAGE.to_string());
        }
        let (visibility, description) = resolved_entry(source, &key);
        let rel = key.strip_prefix(&format!("{NOTES_DIR}/")).unwrap_or(&key);
        let name = move_target_name(&target_dir, rel, &taken_names(target))
            .map_err(|error| error.to_string())?;
        let outcome = commands::artifact_set_entry(
            tree,
            ctx,
            &target_id,
            &format!("{NOTES_DIR}/{name}"),
            visibility,
            &description,
        )?;
        if let Ok(mut chosen) = chosen.lock() {
            *chosen = Some(name);
        }
        Ok(outcome)
    }
}

/// The writer's file operation: moves the note to the name the command chose. The target's
/// default note is kept as it was, so a moved `task.md` never becomes the target's default by
/// the folder fallback.
fn move_files(
    source_dir: &Path,
    rel: &str,
    target_dir: &Path,
    chosen: &Mutex<Option<String>>,
) -> Result<PathBuf, WriteError> {
    let failed = |error: std::io::Error| WriteError::Failed(error.to_string());
    let name = chosen
        .lock()
        .ok()
        .and_then(|chosen| chosen.clone())
        .ok_or_else(|| WriteError::Failed("The note's new name was not chosen.".to_string()))?;
    if !target_dir.is_dir() {
        return Err(WriteError::Failed(NO_FOLDER_MESSAGE.to_string()));
    }
    let target_default = default_note(target_dir);
    let moved = move_note_as(source_dir, rel, target_dir, &name).map_err(failed)?;
    if default_note(target_dir) != target_default {
        let notes = target_dir.join(NOTES_DIR);
        let relative = target_default
            .as_deref()
            .and_then(|path| path.strip_prefix(&notes).ok())
            .and_then(Path::to_str)
            .map(str::to_string);
        set_default(target_dir, relative.as_deref()).map_err(failed)?;
    }
    Ok(moved)
}

/// The file name of `path`, for echoes.
fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn scope_label(scope: &Scope) -> &str {
    if scope.title.is_empty() {
        &scope.id
    } else {
        &scope.title
    }
}

/// Whether an editor of the window has unsaved changes to the file at `path`.
fn has_dirty_editor(path: &Path, window: &Window, cx: &App) -> bool {
    let Some(workspace) = window_workspace(window, cx) else {
        return false;
    };
    let workspace = workspace.read(cx);
    let project = workspace.project().read(cx);
    workspace.items_of_type::<Editor>(cx).any(|editor| {
        editor.is_dirty(cx)
            && editor
                .project_path(cx)
                .and_then(|project_path| project.absolute_path(&project_path, cx))
                .is_some_and(|opened| opened == path)
    })
}

/// Moves the note `entry` of `source` to `destination`, saying what happened.
pub fn move_entry(
    source: &Scope,
    entry: &Entry,
    destination: Destination,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(store) = WorkStore::global(cx) else {
        bongos_minibuffer::error(window, cx, WriteError::Off.to_string());
        return;
    };
    let Some(scopes) = focused_scopes(cx) else {
        bongos_minibuffer::error(window, cx, WriteError::Off.to_string());
        return;
    };
    let target = match target_for(destination, source, &scopes) {
        Ok(target) => target,
        Err(message) => {
            bongos_minibuffer::message(window, cx, message);
            return;
        }
    };
    let old_path = entry_path(source, entry);
    if has_dirty_editor(&old_path, window, cx) {
        let message = format!("Save {} first.", file_name(&old_path));
        bongos_minibuffer::message(window, cx, message);
        return;
    }
    let source_dir = scope_dir(source);
    let target_dir = scope_dir(&target);
    let rel = entry
        .path
        .strip_prefix(&format!("{NOTES_DIR}/"))
        .unwrap_or(&entry.path)
        .to_string();
    let target_id = match store.read(cx).snapshot().and_then(|tree| {
        tree.task_by_dir(&target_dir)
            .and_then(|task| task.id().map(str::to_string))
    }) {
        Some(id) => id,
        None => {
            bongos_minibuffer::message(window, cx, NO_FOLDER_MESSAGE);
            return;
        }
    };

    let chosen = Arc::new(Mutex::new(None));
    let command = entry_command(
        source_dir.clone(),
        entry.path.clone(),
        target_dir.clone(),
        target_id,
        chosen.clone(),
    );
    let op = {
        let rel = rel.clone();
        move || move_files(&source_dir, &rel, &target_dir, &chosen)
    };
    let context = WorkContext::at_keyboard(PersonAtKeyboard::from_action(window, cx));
    let task = store.update(cx, |store, cx| {
        store.write_with_files(context, command, op, cx)
    });
    let source = source.clone();
    window
        .spawn(cx, async move |cx| {
            let result = task.await;
            cx.update(|window, cx| finish(result, &source, &target, &old_path, &rel, window, cx))
                .ok();
        })
        .detach();
}

/// After the writer's turn: the last-opened record and the reference rewriters, then the echo.
fn finish(
    result: Result<(WriteOutcome, Option<PathBuf>), WriteError>,
    source: &Scope,
    target: &Scope,
    old_path: &Path,
    old_rel: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let new_path = match result {
        Ok((WriteOutcome::Applied(_), Some(new_path))) => new_path,
        Ok((WriteOutcome::Landing { .. }, _)) => {
            bongos_minibuffer::message(window, cx, LANDING_MESSAGE);
            return;
        }
        Ok((WriteOutcome::Applied(_), None)) => {
            bongos_minibuffer::error(window, cx, "The note was not moved.");
            return;
        }
        Err(error) => {
            bongos_minibuffer::error(window, cx, error.to_string());
            return;
        }
    };
    let new_rel = new_path
        .strip_prefix(&target.directory)
        .ok()
        .and_then(Path::to_str)
        .map(str::to_string)
        .unwrap_or_else(|| file_name(&new_path));
    record_move(source, old_rel, target, &new_rel, cx);
    rewrite_references(&scope_dir(source), old_path, &new_path, cx);
    let old_name = file_name(old_path);
    let new_name = file_name(&new_path);
    let message = if old_name == new_name {
        format!("Moved {old_name} to {}", scope_label(target))
    } else {
        format!("Moved {old_name} to {} as {new_name}", scope_label(target))
    };
    bongos_minibuffer::message(window, cx, message);
}

/// When the source remembers the moved note as its last opened one, the target remembers it
/// under its new path instead. `old_rel` and `new_rel` are relative to the notes folders.
pub fn record_move(source: &Scope, old_rel: &str, target: &Scope, new_rel: &str, cx: &mut App) {
    let store = KeyValueStore::global(cx);
    if read_last_opened(&store, &source.id).as_deref() != Some(old_rel) {
        return;
    }
    let source_key = last_opened_key(&source.id);
    let target_key = last_opened_key(&target.id);
    let new_rel = new_rel.to_string();
    db::write_and_log(cx, move || async move {
        let scoped = store.scoped(KV_NAMESPACE);
        scoped.delete(source_key).await?;
        scoped.write(target_key, new_rel).await
    });
}

/// The note open in the active editor, when it is a note of one of `scopes`.
fn active_note(workspace: &Workspace, scopes: &Scopes, cx: &App) -> Option<(Scope, Entry)> {
    let item = workspace.active_item(cx)?;
    item.downcast::<Editor>()?;
    let project_path = item.project_path(cx)?;
    let path = workspace
        .project()
        .read(cx)
        .absolute_path(&project_path, cx)?;
    scopes
        .task
        .iter()
        .chain(scopes.projects.iter())
        .filter(|scope| path.starts_with(&scope.directory))
        .find_map(|scope| {
            scan(&scope_dir(scope))
                .entries
                .into_iter()
                .find(|entry| entry_path(scope, entry) == path)
                .map(|entry| (scope.clone(), entry))
        })
}

fn enabled(window: &mut Window, cx: &mut App) -> bool {
    let enabled = NotesSettings::get_global(cx).enabled;
    if !enabled {
        bongos_minibuffer::message(window, cx, OFF_MESSAGE);
    }
    enabled
}

/// `notes: move to project` and `notes: move to task`: the note in the active editor, else the
/// one picked in the list of the notes that can move there.
fn run_command(
    destination: Destination,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !enabled(window, cx) {
        return;
    }
    let Some(tree) = bongos_work::ready(workspace, cx) else {
        return;
    };
    let focus = bongos_work::focused(&tree, cx);
    let scopes = resolve(&tree, focus.as_deref(), None);
    if scopes.task.is_none() {
        bongos_minibuffer::message(window, cx, NO_TASK_MESSAGE);
        return;
    }
    if scopes.projects.is_empty() {
        bongos_minibuffer::message(window, cx, NO_PROJECT_MESSAGE);
        return;
    }
    if let Some((scope, entry)) = active_note(workspace, &scopes, cx) {
        // Deferred, because the move reads the workspace this action is still updating.
        window.defer(cx, move |window, cx| {
            move_entry(&scope, &entry, destination, window, cx)
        });
        return;
    }
    // `C-u` lists the task's notes only, `C-u C-u` the project's only.
    let mut prefix = PrefixArg::universal();
    if destination == Destination::Task {
        prefix.press_universal();
    }
    pick(
        workspace,
        window,
        cx,
        Some(prefix),
        Rc::new(move |scope, entry, window, cx| move_entry(scope, entry, destination, window, cx)),
    );
}

/// Registers the handlers of the move commands on `workspace`.
pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &notes::MoveToProject, window, cx| {
        run_command(Destination::Project, workspace, window, cx)
    });
    workspace.register_action(|workspace, _: &notes::MoveToTask, window, cx| {
        run_command(Destination::Task, workspace, window, cx)
    });
}

/// `move to project` applies to a note of the focused task when it is in a project.
fn project_applies(scope: &Scope, _: &Entry, cx: &App) -> bool {
    scope.kind == ScopeKind::Task
        && focused_scopes(cx).is_some_and(|scopes| {
            scopes
                .task
                .as_ref()
                .is_some_and(|task| task.directory == scope.directory)
                && !scopes.projects.is_empty()
        })
}

/// `move to task` applies to a project note while a task of that project is focused.
fn task_applies(scope: &Scope, _: &Entry, cx: &App) -> bool {
    scope.kind == ScopeKind::Project
        && focused_scopes(cx).is_some_and(|scopes| {
            scopes.task.is_some()
                && scopes
                    .projects
                    .iter()
                    .any(|project| project.directory == scope.directory)
        })
}

/// Adds `move to project` and `move to task` to the M-o actions of the list.
pub(crate) fn init(cx: &mut App) {
    add_list_action(
        ListAction {
            name: "move to project",
            applies: project_applies,
            run: Arc::new(|scope, entry, window, cx| {
                move_entry(scope, entry, Destination::Project, window, cx)
            }),
        },
        cx,
    );
    add_list_action(
        ListAction {
            name: "move to task",
            applies: task_applies,
            run: Arc::new(|scope, entry, window, cx| {
                move_entry(scope, entry, Destination::Task, window, cx)
            }),
        },
        cx,
    );
}

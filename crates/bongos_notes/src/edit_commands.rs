//! The commands that change a note: `rename`, `rename file`, `delete` and `set default`, each
//! working on the note of the active editor, with the same four also offered under M-o in the
//! list. Every change to the files goes through the Work store's writer, never from the UI
//! thread; a rename of the file shares one writer turn with the manifest entry that follows it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_notes_model::ops::{rename_file, trash};
use bongos_notes_model::{Entry, NoteKind, NoteLink, rename_title, scan, set_default};
use bongos_work::{WorkStore, WriteError, WriteOutcome};
use bongos_work_model::artifacts::task_artifacts;
use bongos_work_model::commands::{self, Context as WorkContext};
use bongos_work_model::files::write_atomic;
use bongos_work_model::layout::NOTES_DIR;
use bongos_work_model::slug::slugify;
use bongos_work_model::store::WorkTree;
use bongos_work_model::{PersonAtKeyboard, Visibility};
use db::kvp::KeyValueStore;
use editor::{Editor, MultiBufferOffset, SelectionEffects};
use gpui::{App, Entity, EntityId, Task, TaskExt as _, Window};
use settings::Settings as _;
use workspace::item::ItemHandle;
use workspace::{Pane, SaveIntent, Workspace};

use crate::NotesSettings;
use crate::actions::{OFF_MESSAGE, notes};
use crate::list::{
    ListAction, add_list_action, entry_path, is_link, locked_in, read_last_opened, scope_dir,
    window_workspace, write_last_opened,
};
use crate::rewriters::rewrite_references;
use crate::scope::{Scope, scope_of};

/// The host of the question for a new title, listed in `minibuffer.enabled_for`.
pub const TITLE_HOST: &str = "notes_title";

/// The host of the question for the new default note.
pub const DEFAULT_HOST: &str = "notes_default";

/// The host of the delete question.
pub const DELETE_HOST: &str = "notes_delete";

/// What the commands say when there is no note to act on.
pub const NO_NOTE_MESSAGE: &str = "No note here.";

/// What `delete` says after it moved a human-only note to the trash.
pub const HUMAN_ONLY_TRASHED_MESSAGE: &str =
    "Moved to .trash. If you restore it by hand, hide it again (artifact: hide).";

/// What `set default` says for a note that is not a text note.
pub const NOT_TEXT_MESSAGE: &str = "Only a text note can be the default.";

/// The prompt that asks for a new title.
pub const TITLE_PROMPT: &str = "New title: ";

/// The prompt that asks for the note that becomes the default.
pub const DEFAULT_PROMPT: &str = "New default note: ";

/// The choice that leaves the scope with no default note.
pub const NONE_CHOICE: &str = "none";

/// What a command says when a buffer of the note has unsaved changes.
pub fn save_first_message(file: &str) -> String {
    format!("Save {file} first.")
}

/// The question `delete` asks about the note titled `title`.
pub fn delete_prompt(title: &str) -> String {
    format!("Delete note \"{title}\"? (yes or no) ")
}

fn is_text(kind: &NoteKind) -> bool {
    matches!(kind, NoteKind::Text | NoteKind::NotionLocal { .. })
}

/// The path of `entry` relative to the notes folder.
fn relative(entry: &Entry) -> String {
    entry
        .path
        .strip_prefix(&format!("{NOTES_DIR}/"))
        .unwrap_or(&entry.path)
        .to_string()
}

fn file_name(entry: &Entry) -> String {
    entry
        .path
        .rsplit('/')
        .next()
        .unwrap_or(&entry.path)
        .to_string()
}

fn failed(error: std::io::Error) -> WriteError {
    WriteError::Failed(error.to_string())
}

/// Where a note's file is open in the editors of the workspace: the pane, the tab index and the
/// item.
fn open_items(
    workspace: &Workspace,
    path: &Path,
    cx: &App,
) -> Vec<(Entity<Pane>, usize, Box<dyn ItemHandle>)> {
    let project = workspace.project().read(cx);
    let mut found = Vec::new();
    for pane in workspace.panes() {
        for (index, item) in pane.read(cx).items().enumerate() {
            let at = item
                .project_path(cx)
                .and_then(|project_path| project.absolute_path(&project_path, cx));
            if at.as_deref() == Some(path) {
                found.push((pane.clone(), index, item.boxed_clone()));
            }
        }
    }
    found
}

/// Echoes `Save <file> first.` and returns true when a buffer of the note has unsaved changes.
fn refuse_when_dirty(
    workspace: &Entity<Workspace>,
    scope: &Scope,
    entry: &Entry,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let path = entry_path(scope, entry);
    let dirty = open_items(workspace.read(cx), &path, cx)
        .iter()
        .any(|(_, _, item)| item.is_dirty(cx));
    if dirty {
        bongos_minibuffer::message(window, cx, save_first_message(&file_name(entry)));
    }
    dirty
}

/// The Work store, the tree and the id of the task whose directory holds the notes of `scope`.
fn store_and_task(
    scope: &Scope,
    window: &mut Window,
    cx: &mut App,
) -> Option<(Entity<WorkStore>, Arc<WorkTree>, String)> {
    let store = WorkStore::global(cx);
    let tree = store.as_ref().and_then(|store| store.read(cx).snapshot());
    let pending = tree.as_ref().is_some_and(|tree| {
        tree.task_by_dir(&scope_dir(scope))
            .is_some_and(|task| task.pending.is_some())
    });
    if pending {
        bongos_minibuffer::message(window, cx, crate::commands::PENDING_MESSAGE);
        return None;
    }
    let found = store.zip(tree).and_then(|(store, tree)| {
        let id = tree.task_by_dir(&scope_dir(scope))?.id()?.to_string();
        Some((store, tree, id))
    });
    if found.is_none() {
        bongos_minibuffer::message(window, cx, WriteError::Off.to_string());
    }
    found
}

fn keyboard(window: &Window, cx: &App) -> WorkContext {
    WorkContext::at_keyboard(PersonAtKeyboard::from_action(window, cx))
}

/// Sets the title of the note at `path`: the heading of a text note, the `title` of a link record.
fn write_title(path: &Path, title: &str, link: bool) -> std::io::Result<()> {
    if !link {
        return rename_title(path, title);
    }
    let text = std::fs::read_to_string(path)?;
    let mut record = NoteLink::parse(&text)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    record.title = title.to_string();
    let text = record
        .to_toml_string()
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    write_atomic(path, text.as_bytes())
}

fn clean_title(title: &str) -> String {
    title
        .split(['\n', '\r'])
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string()
}

/// Asks for a new title, with the current one as the input, and calls `then` with it.
fn ask_title(
    workspace: &Entity<Workspace>,
    entry: &Entry,
    then: impl FnOnce(String, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let session = bongos_minibuffer::Session::string(TITLE_HOST, TITLE_PROMPT)
        .initial_input(entry.title.clone())
        .select_initial_input()
        .on_confirm(move |outcome, window, cx| {
            if let bongos_minibuffer::Outcome::Input(input) = outcome {
                let title = clean_title(&input);
                if !title.is_empty() {
                    then(title, window, cx);
                }
            }
        });
    workspace.update(cx, |workspace, cx| {
        bongos_minibuffer::open(workspace, session, window, cx);
    });
}

/// `notes: rename`: asks for a new title and rewrites only the heading of a text note (adding one
/// at the top when there is none) or the `title` of a link record. The path stays; a clean editor
/// of the note reloads.
pub fn rename(scope: &Scope, entry: &Entry, window: &mut Window, cx: &mut App) {
    let Some(workspace) = window_workspace(window, cx) else {
        return;
    };
    if refuse_when_dirty(&workspace, scope, entry, window, cx) {
        return;
    }
    let (scope, entry) = (scope.clone(), entry.clone());
    let then = {
        let workspace = workspace.clone();
        let entry = entry.clone();
        move |title: String, window: &mut Window, cx: &mut App| {
            apply_title(&workspace, &scope, &entry, title, window, cx)
        }
    };
    ask_title(&workspace, &entry, then, window, cx);
}

fn apply_title(
    workspace: &Entity<Workspace>,
    scope: &Scope,
    entry: &Entry,
    title: String,
    window: &mut Window,
    cx: &mut App,
) {
    let Some((store, _, id)) = store_and_task(scope, window, cx) else {
        return;
    };
    let path = entry_path(scope, entry);
    let link = is_link(&entry.kind);
    let ctx = keyboard(window, cx);
    let written = {
        let path = path.clone();
        store.update(cx, |store, cx| {
            store.write_files(
                ctx,
                &id,
                move || write_title(&path, &title, link).map_err(failed),
                cx,
            )
        })
    };
    let workspace = workspace.clone();
    window
        .spawn(cx, async move |cx| {
            let result = written.await;
            cx.update(|window, cx| match result {
                Ok(()) => reload_editors(&workspace, &path, cx),
                Err(error) => bongos_minibuffer::message(window, cx, error.to_string()),
            })
            .ok();
        })
        .detach();
}

/// Reloads the clean editors of the file at `path` from the disk.
fn reload_editors(workspace: &Entity<Workspace>, path: &Path, cx: &mut App) {
    let buffers: Vec<_> = open_items(workspace.read(cx), path, cx)
        .into_iter()
        .filter(|(_, _, item)| !item.is_dirty(cx))
        .filter_map(|(_, _, item)| item.to_any_view().downcast::<Editor>().ok())
        .filter_map(|editor| editor.read(cx).buffer().read(cx).as_singleton())
        .collect();
    if buffers.is_empty() {
        return;
    }
    let project = workspace.read(cx).project().clone();
    project
        .update(cx, |project, cx| {
            project.reload_buffers(buffers.into_iter().collect(), false, cx)
        })
        .detach_and_log_err(cx);
}

/// A file name for a note titled `title` in the folder of `entry`: the slug of the title, made
/// unique against the folder.
fn unique_file_name(scope: &Scope, entry: &Entry, title: &str) -> String {
    let name = file_name(entry);
    let suffix = if name.ends_with(bongos_work_model::layout::LINK_SUFFIX) {
        bongos_work_model::layout::LINK_SUFFIX
    } else {
        ".md"
    };
    let folder = match relative(entry).rsplit_once('/') {
        Some((parent, _)) => scope.directory.join(parent),
        None => scope.directory.clone(),
    };
    let base = slugify(title);
    let candidate = |n: usize| {
        if n == 1 {
            format!("{base}{suffix}")
        } else {
            format!("{base}-{n}{suffix}")
        }
    };
    (1..)
        .map(candidate)
        .find(|candidate| *candidate == name || folder.join(candidate).symlink_metadata().is_err())
        .unwrap_or(name)
}

/// `notes: rename file`: like `rename`, and the file takes the slug of the new title. The manifest
/// entry of the new name (with the visibility and description of the old one) and the move of the
/// file and its sidecars are one writer turn; afterwards the last-opened record and the
/// references follow, and clean editors of the file reopen at the new path in the same place.
pub fn rename_note_file(scope: &Scope, entry: &Entry, window: &mut Window, cx: &mut App) {
    let Some(workspace) = window_workspace(window, cx) else {
        return;
    };
    if refuse_when_dirty(&workspace, scope, entry, window, cx) {
        return;
    }
    let (scope, entry) = (scope.clone(), entry.clone());
    let then = {
        let workspace = workspace.clone();
        let entry = entry.clone();
        move |title: String, window: &mut Window, cx: &mut App| {
            apply_file_rename(&workspace, &scope, &entry, title, window, cx)
        }
    };
    ask_title(&workspace, &entry, then, window, cx);
}

fn apply_file_rename(
    workspace: &Entity<Workspace>,
    scope: &Scope,
    entry: &Entry,
    title: String,
    window: &mut Window,
    cx: &mut App,
) {
    let new_name = unique_file_name(scope, entry, &title);
    if new_name == file_name(entry) {
        apply_title(workspace, scope, entry, title, window, cx);
        return;
    }
    let Some((store, tree, id)) = store_and_task(scope, window, cx) else {
        return;
    };
    let old_rel = relative(entry);
    let new_rel = match old_rel.rsplit_once('/') {
        Some((parent, _)) => format!("{parent}/{new_name}"),
        None => new_name.clone(),
    };
    let key = format!("{NOTES_DIR}/{new_rel}");
    let (visibility, description) = tree
        .task_by_id(&id)
        .and_then(|task| {
            task_artifacts(task)
                .artifacts
                .into_iter()
                .find(|artifact| artifact.path == entry.path)
        })
        .map(|artifact| {
            (
                artifact.visibility.unwrap_or(Visibility::HumanOnly),
                artifact.description,
            )
        })
        .unwrap_or((Visibility::HumanOnly, String::new()));
    let dir = scope_dir(scope);
    let link = is_link(&entry.kind);
    let old_path = entry_path(scope, entry);
    let ctx = keyboard(window, cx);
    let written = {
        let title = title.clone();
        store.update(cx, |store, cx| {
            store.write_with_files(
                ctx,
                move |tree, ctx| {
                    commands::artifact_set_entry(tree, ctx, &id, &key, visibility, &description)
                },
                move || -> Result<PathBuf, WriteError> {
                    let moved = rename_file(&dir, &old_rel, &new_name).map_err(failed)?;
                    write_title(&moved, &title, link).map_err(failed)?;
                    Ok(moved)
                },
                cx,
            )
        })
    };
    let (workspace, scope, entry) = (workspace.clone(), scope.clone(), entry.clone());
    window
        .spawn(cx, async move |cx| {
            let result = written.await;
            cx.update(|window, cx| match result {
                Ok((WriteOutcome::Applied(_), Some(new_path))) => renamed(
                    &workspace, &scope, &entry, &title, &new_path, &old_path, window, cx,
                ),
                Ok(_) => bongos_minibuffer::message(
                    window,
                    cx,
                    "The rename is waiting to land; the file was not moved.",
                ),
                Err(error) => bongos_minibuffer::message(window, cx, error.to_string()),
            })
            .ok();
        })
        .detach();
}

/// What follows a rename of the file: the last-opened record, the references and the editors.
fn renamed(
    workspace: &Entity<Workspace>,
    scope: &Scope,
    entry: &Entry,
    title: &str,
    new_path: &Path,
    old_path: &Path,
    window: &mut Window,
    cx: &mut App,
) {
    let mut moved = entry.clone();
    moved.title = title.to_string();
    moved.path = match new_path.strip_prefix(scope_dir(scope)) {
        Ok(relative) => relative.to_string_lossy().into_owned(),
        Err(_) => entry.path.clone(),
    };
    let store = KeyValueStore::global(cx);
    if read_last_opened(&store, &scope.id) == Some(relative(entry)) {
        let scope = scope.clone();
        db::write_and_log(cx, move || async move {
            write_last_opened(&store, &scope, &moved).await
        });
    }
    rewrite_references(&scope_dir(scope), old_path, new_path, cx);
    reopen_editors(workspace, old_path, new_path, window, cx).detach_and_log_err(cx);
}

/// A clean tab of a note: its pane, its index there, the item and its cursor.
pub struct OpenNoteTab {
    pane: Entity<Pane>,
    index: usize,
    item_id: EntityId,
    cursor: Option<MultiBufferOffset>,
}

impl OpenNoteTab {
    /// The id of the item the tab shows.
    pub fn item_id(&self) -> EntityId {
        self.item_id
    }
}

/// The tabs of the workspace that show the file at `path` with no unsaved changes, with their
/// cursors, for [`reopen_tabs`].
pub fn clean_tabs_of(workspace: &Entity<Workspace>, path: &Path, cx: &mut App) -> Vec<OpenNoteTab> {
    let items: Vec<(Entity<Pane>, usize, Box<dyn ItemHandle>)> =
        open_items(workspace.read(cx), path, cx)
            .into_iter()
            .filter(|(_, _, item)| !item.is_dirty(cx))
            .collect();
    items
        .into_iter()
        .map(|(pane, index, item)| {
            let cursor = item.act_as::<Editor>(cx).map(|editor| {
                editor.update(cx, |editor, cx| {
                    let snapshot = editor.display_snapshot(cx);
                    editor
                        .selections
                        .newest::<MultiBufferOffset>(&snapshot)
                        .head()
                })
            });
            OpenNoteTab {
                pane,
                index,
                item_id: item.item_id(),
                cursor,
            }
        })
        .collect()
}

/// Closes the clean editors of `old` and opens `new` in the same panes at the same tab indexes,
/// with the same cursors. The task ends once every pane has been handled.
pub fn reopen_editors(
    workspace: &Entity<Workspace>,
    old: &Path,
    new: &Path,
    window: &mut Window,
    cx: &mut App,
) -> Task<anyhow::Result<()>> {
    let tabs = clean_tabs_of(workspace, old, cx);
    reopen_tabs(workspace, tabs, new, window, cx)
}

/// Opens `new` in place of each of `tabs` (gathered by [`clean_tabs_of`] before the file moved),
/// at the same index with the same cursor, and closes the old item. The task ends once every
/// pane has been handled; the first failure is returned.
pub fn reopen_tabs(
    workspace: &Entity<Workspace>,
    tabs: Vec<OpenNoteTab>,
    new: &Path,
    window: &mut Window,
    cx: &mut App,
) -> Task<anyhow::Result<()>> {
    let mut reopening = Vec::new();
    for tab in tabs {
        let workspace = workspace.clone();
        let found = workspace.update(cx, |workspace, cx| {
            workspace.project().update(cx, |project, cx| {
                project.find_or_create_worktree(new, false, cx)
            })
        });
        reopening.push(window.spawn(cx, async move |cx| -> anyhow::Result<()> {
            let OpenNoteTab {
                pane,
                index,
                item_id: old_id,
                cursor,
            } = tab;
            let (worktree, rel) = found.await?;
            let worktree_id = cx.update(|_, cx| worktree.read(cx).id())?;
            let opened = cx.update(|window, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.open_path(
                        project::ProjectPath {
                            worktree_id,
                            path: rel,
                        },
                        Some(pane.downgrade()),
                        true,
                        window,
                        cx,
                    )
                })
            })?;
            let item = opened.await?;
            cx.update(|window, cx| {
                pane.update(cx, |pane, cx| {
                    pane.close_item_by_id(old_id, SaveIntent::Skip, window, cx)
                        .detach_and_log_err(cx);
                    pane.add_item(item.boxed_clone(), true, true, Some(index), window, cx);
                });
                if let (Some(cursor), Some(editor)) = (cursor, item.act_as::<Editor>(cx)) {
                    editor.update(cx, |editor, cx| {
                        editor.change_selections(
                            SelectionEffects::default(),
                            window,
                            cx,
                            |selections| selections.select_ranges([cursor..cursor]),
                        )
                    });
                }
            })?;
            Ok(())
        }));
    }
    window.spawn(cx, async move |_| {
        let mut first_error = None;
        for task in reopening {
            if let Err(error) = task.await {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    })
}

/// The text notes of the scope other than `entry`, as candidates for the new default.
fn default_candidates(scope: &Scope, entry: &Entry) -> Vec<Entry> {
    scan(&scope_dir(scope))
        .entries
        .into_iter()
        .filter(|other| other.path != entry.path && is_text(&other.kind))
        .collect()
}

/// The answer of the question for the new default: the note's path relative to the notes folder,
/// or none.
struct DefaultChoice(Option<String>);

fn ask_default(
    workspace: &Entity<Workspace>,
    candidates: Vec<Entry>,
    then: impl FnOnce(Option<String>, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let mut choices: Vec<bongos_minibuffer::Candidate> = candidates
        .iter()
        .map(|note| {
            bongos_minibuffer::Candidate::new(
                note.title.clone(),
                DefaultChoice(Some(relative(note))),
            )
            .secondary(note.path.clone())
        })
        .collect();
    choices.push(bongos_minibuffer::Candidate::new(
        NONE_CHOICE,
        DefaultChoice(None),
    ));
    let session = bongos_minibuffer::Session::completing_read(DEFAULT_HOST, DEFAULT_PROMPT)
        .source(bongos_minibuffer::Source::Fixed(choices))
        .on_confirm(move |outcome, window, cx| {
            if let bongos_minibuffer::Outcome::Candidate(value) = outcome {
                if let Some(choice) = value.downcast_ref::<DefaultChoice>() {
                    let choice = choice.0.clone();
                    window.defer(cx, move |window, cx| then(choice, window, cx));
                }
            }
        });
    workspace.update(cx, |workspace, cx| {
        bongos_minibuffer::open(workspace, session, window, cx);
    });
}

/// `notes: delete`: after a strict yes or no, moves a text note and its sidecars to
/// `notes/.trash/` and removes a link record. Deleting the default note first asks which note
/// becomes the default; C-g there cancels the delete.
pub fn delete(scope: &Scope, entry: &Entry, window: &mut Window, cx: &mut App) {
    let Some(workspace) = window_workspace(window, cx) else {
        return;
    };
    if refuse_when_dirty(&workspace, scope, entry, window, cx) {
        return;
    }
    let (scope, entry) = (scope.clone(), entry.clone());
    let candidates = if entry.is_default && is_text(&entry.kind) {
        default_candidates(&scope, &entry)
    } else {
        Vec::new()
    };
    if candidates.is_empty() {
        confirm_delete(&workspace, &scope, &entry, None, window, cx);
        return;
    }
    let then = {
        let workspace = workspace.clone();
        let (scope, entry) = (scope.clone(), entry.clone());
        move |choice: Option<String>, window: &mut Window, cx: &mut App| {
            confirm_delete(&workspace, &scope, &entry, choice, window, cx)
        }
    };
    ask_default(&workspace, candidates, then, window, cx);
}

fn confirm_delete(
    workspace: &Entity<Workspace>,
    scope: &Scope,
    entry: &Entry,
    new_default: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let (scope, entry) = (scope.clone(), entry.clone());
    let prompt = delete_prompt(&entry.title);
    let target = workspace.clone();
    workspace.update(cx, |workspace, cx| {
        bongos_minibuffer::strict_yes_or_no(
            workspace,
            DELETE_HOST,
            prompt,
            move |answer, window, cx| {
                if answer == Some(true) {
                    apply_delete(&target, &scope, &entry, new_default, window, cx);
                }
            },
            window,
            cx,
        );
    });
}

fn apply_delete(
    workspace: &Entity<Workspace>,
    scope: &Scope,
    entry: &Entry,
    new_default: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some((store, tree, id)) = store_and_task(scope, window, cx) else {
        return;
    };
    let human_only = locked_in(&tree, scope, entry);
    let dir = scope_dir(scope);
    let path = entry_path(scope, entry);
    let rel = relative(entry);
    let link = is_link(&entry.kind);
    let ctx = keyboard(window, cx);
    let written = {
        let path = path.clone();
        store.update(cx, |store, cx| {
            store.write_files(
                ctx,
                &id,
                move || -> Result<(), WriteError> {
                    if link {
                        return std::fs::remove_file(&path).map_err(failed);
                    }
                    trash(&dir, &rel).map_err(failed)?;
                    if let Some(next) = &new_default {
                        set_default(&dir, Some(next)).map_err(failed)?;
                    }
                    Ok(())
                },
                cx,
            )
        })
    };
    let workspace = workspace.clone();
    window
        .spawn(cx, async move |cx| {
            let result = written.await;
            cx.update(|window, cx| match result {
                Ok(()) => {
                    close_editors(&workspace, &path, window, cx);
                    if human_only && !link {
                        bongos_minibuffer::message(window, cx, HUMAN_ONLY_TRASHED_MESSAGE);
                    }
                }
                Err(error) => bongos_minibuffer::message(window, cx, error.to_string()),
            })
            .ok();
        })
        .detach();
}

/// Closes the clean editors of the file at `path`.
fn close_editors(workspace: &Entity<Workspace>, path: &Path, window: &mut Window, cx: &mut App) {
    for (pane, _, item) in open_items(workspace.read(cx), path, cx) {
        if item.is_dirty(cx) {
            continue;
        }
        let id = item.item_id();
        pane.update(cx, |pane, cx| {
            pane.close_item_by_id(id, SaveIntent::Skip, window, cx)
                .detach_and_log_err(cx);
        });
    }
}

/// `notes: set default`: makes a text note the default note of its scope.
pub fn set_default_note(scope: &Scope, entry: &Entry, window: &mut Window, cx: &mut App) {
    if !is_text(&entry.kind) {
        bongos_minibuffer::message(window, cx, NOT_TEXT_MESSAGE);
        return;
    }
    let Some((store, _, id)) = store_and_task(scope, window, cx) else {
        return;
    };
    let dir = scope_dir(scope);
    let rel = relative(entry);
    let ctx = keyboard(window, cx);
    let written = store.update(cx, |store, cx| {
        store.write_files(
            ctx,
            &id,
            move || set_default(&dir, Some(&rel)).map_err(failed),
            cx,
        )
    });
    let title = entry.title.clone();
    window
        .spawn(cx, async move |cx| {
            let result = written.await;
            cx.update(|window, cx| match result {
                Ok(()) => bongos_minibuffer::message(window, cx, format!("Default note: {title}")),
                Err(error) => bongos_minibuffer::message(window, cx, error.to_string()),
            })
            .ok();
        })
        .detach();
}

fn enabled(window: &mut Window, cx: &mut App) -> bool {
    let enabled = NotesSettings::get_global(cx).enabled;
    if !enabled {
        bongos_minibuffer::message(window, cx, OFF_MESSAGE);
    }
    enabled
}

/// The note open in the active editor, with its scope.
pub fn active_note(workspace: &Workspace, cx: &App) -> Option<(Scope, Entry)> {
    let tree = WorkStore::global(cx)?.read(cx).snapshot()?;
    let item = workspace.active_item(cx)?;
    let project_path = item.project_path(cx)?;
    let path = workspace
        .project()
        .read(cx)
        .absolute_path(&project_path, cx)?;
    tree.tasks().into_iter().find_map(|task| {
        let scope = scope_of(task, &tree);
        if !path.starts_with(&scope.directory) {
            return None;
        }
        let entry = scan(&scope_dir(&scope))
            .entries
            .into_iter()
            .find(|entry| entry_path(&scope, entry) == path)?;
        Some((scope, entry))
    })
}

type Command = fn(&Scope, &Entry, &mut Window, &mut App);
type ApplyFn = fn(&Scope, &Entry, &App) -> bool;

fn on_active_note(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut gpui::Context<Workspace>,
    command: Command,
) {
    if !enabled(window, cx) {
        return;
    }
    match active_note(workspace, cx) {
        // The commands read the workspace, which is being updated now: run them once it is not.
        Some((scope, entry)) => {
            let workspace = cx.entity();
            window.defer(cx, move |window, cx| {
                // The active note may have changed before the deferred command runs.
                let now = active_note(workspace.read(cx), cx);
                let same = now.is_some_and(|(now_scope, now_entry)| {
                    now_scope.id == scope.id
                        && entry_path(&now_scope, &now_entry) == entry_path(&scope, &entry)
                });
                if same {
                    command(&scope, &entry, window, cx)
                } else {
                    bongos_minibuffer::message(window, cx, NO_NOTE_MESSAGE);
                }
            })
        }
        None => bongos_minibuffer::message(window, cx, NO_NOTE_MESSAGE),
    }
}

/// Registers the handlers of the commands of this module on `workspace`.
pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &notes::Rename, window, cx| {
        on_active_note(workspace, window, cx, rename)
    });
    workspace.register_action(|workspace, _: &notes::RenameFile, window, cx| {
        on_active_note(workspace, window, cx, rename_note_file)
    });
    workspace.register_action(|workspace, _: &notes::Delete, window, cx| {
        on_active_note(workspace, window, cx, delete)
    });
    workspace.register_action(|workspace, _: &notes::SetDefault, window, cx| {
        on_active_note(workspace, window, cx, set_default_note)
    });
}

fn always(_: &Scope, _: &Entry, _: &App) -> bool {
    true
}

fn text_only(_: &Scope, entry: &Entry, _: &App) -> bool {
    is_text(&entry.kind)
}

/// Adds the four commands to the M-o actions of the list. They run after the list closes, so the
/// questions they ask are not replaced by it.
pub(crate) fn init(cx: &mut App) {
    let commands: [(&'static str, ApplyFn, Command); 4] = [
        ("rename", always, rename),
        ("rename file", always, rename_note_file),
        ("delete", always, delete),
        ("set default", text_only, set_default_note),
    ];
    for (name, applies, command) in commands {
        add_list_action(
            ListAction {
                name,
                applies,
                run: Arc::new(move |scope, entry, window, cx| {
                    let (scope, entry) = (scope.clone(), entry.clone());
                    window.defer(cx, move |window, cx| {
                        // The note may have gone before the deferred command runs.
                        let path = entry_path(&scope, &entry);
                        let here = scan(&scope_dir(&scope))
                            .entries
                            .iter()
                            .any(|current| entry_path(&scope, current) == path);
                        if here {
                            command(&scope, &entry, window, cx);
                        } else {
                            bongos_minibuffer::message(window, cx, NO_NOTE_MESSAGE);
                        }
                    });
                }),
            },
            cx,
        );
    }
}

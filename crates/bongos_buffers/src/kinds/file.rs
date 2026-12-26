//! File buffers: every singleton editor over a file is an entry of the live buffer registry, one
//! entry per buffer however many panes show it.
//!
//! A hidden clean file buffer may be released (see [`release`]): its views and its buffer are
//! dropped, and the entry keeps the path and the cursor offset. Showing it again loads the file
//! from disk and puts the cursor back at that offset.

use std::{
    cell::RefCell,
    collections::HashMap,
    path::PathBuf,
    rc::{Rc, Weak},
    sync::Arc,
};

use anyhow::{Result, anyhow};
use bongos_buffers_core::live::{self, BufferKind, LiveBuffers};
use bongos_buffers_model::{BufferId, KillCheck, Location, ModeName, RestoreRecord, ShowRule};
use editor::{
    Editor, MultiBufferOffset, SelectionEffects, ToOffset as _, items::buffer_major_mode,
};
use gpui::{
    App, AppContext as _, Context, Entity, EntityId, Global, SharedString, Subscription, Task,
    WeakEntity, Window,
};
use language::{Buffer, BufferEvent};
use project::{Project, ProjectPath};
use workspace::{Workspace, item::ItemHandle};

/// What a released file buffer keeps: enough to list it, restore it and load it again.
struct Released {
    id: BufferId,
    path: ProjectPath,
    abs_path: Option<PathBuf>,
    name: SharedString,
    mode: ModeName,
    cursor_offset: usize,
}

enum FileState {
    /// The buffer is in memory.
    Parsed {
        buffer: Entity<Buffer>,
        /// The editor that tells the cursor for the restore record.
        editor: WeakEntity<Editor>,
        /// The cursor offset the next new view starts at, after a reload.
        restore_cursor: Option<usize>,
    },
    /// The buffer was released; it loads from disk when shown.
    Released(Released),
}

/// The model of a file buffer: the buffer, shared by every editor that shows it, or what is kept
/// of it while it is released.
pub struct FileBuffer {
    project: WeakEntity<Project>,
    state: Rc<RefCell<FileState>>,
    watch: Rc<RefCell<Option<Watch>>>,
}

/// What follows the buffer of a watched file buffer: the registry's callback and the subscription
/// to the buffer it is called from.
struct Watch {
    changed: Rc<dyn Fn(&mut App)>,
    _buffer: Option<Subscription>,
}

/// Calls the watch callback of `watch`, if any, whenever `buffer` becomes or stops being modified
/// or its file handle changes.
fn follow(watch: &Rc<RefCell<Option<Watch>>>, buffer: &Entity<Buffer>, cx: &mut App) {
    let changed = match &*watch.borrow() {
        Some(watching) => watching.changed.clone(),
        None => return,
    };
    let subscription = cx.subscribe(buffer, move |_, event: &BufferEvent, cx| {
        if matches!(
            event,
            BufferEvent::DirtyChanged | BufferEvent::FileHandleChanged
        ) {
            changed(cx);
        }
    });
    if let Some(watching) = &mut *watch.borrow_mut() {
        watching._buffer = Some(subscription);
    }
}

impl FileBuffer {
    fn buffer(&self) -> Option<Entity<Buffer>> {
        match &*self.state.borrow() {
            FileState::Parsed { buffer, .. } => Some(buffer.clone()),
            FileState::Released(_) => None,
        }
    }
}

/// The offset of the newest cursor of `editor`.
fn cursor_offset(editor: &Entity<Editor>, cx: &App) -> usize {
    let editor = editor.read(cx);
    let snapshot = editor.buffer().read(cx).snapshot(cx);
    editor
        .selections
        .newest_anchor()
        .head()
        .to_offset(&snapshot)
        .0
}

impl BufferKind for FileBuffer {
    fn kind_name(&self) -> &'static str {
        "file"
    }

    fn name(&self, cx: &App) -> SharedString {
        match &*self.state.borrow() {
            FileState::Parsed { buffer, .. } => buffer
                .read(cx)
                .file()
                .map(|file| file.file_name(cx).to_string())
                .unwrap_or_default()
                .into(),
            FileState::Released(released) => released.name.clone(),
        }
    }

    fn location(&self, cx: &App) -> Location {
        match &*self.state.borrow() {
            FileState::Parsed { buffer, .. } => {
                let Some(file) = buffer.read(cx).file() else {
                    return Location::None;
                };
                Location::File {
                    relative: Arc::from(file.path().as_unix_str()),
                    absolute: file.as_local().map(|file| file.abs_path(cx)),
                }
            }
            FileState::Released(released) => Location::File {
                relative: Arc::from(released.path.path.as_unix_str()),
                absolute: released.abs_path.clone(),
            },
        }
    }

    fn watch(&self, changed: Rc<dyn Fn(&mut App)>, cx: &mut App) -> Option<Subscription> {
        *self.watch.borrow_mut() = Some(Watch {
            changed,
            _buffer: None,
        });
        if let Some(buffer) = self.buffer() {
            follow(&self.watch, &buffer, cx);
        }
        let watch = self.watch.clone();
        Some(Subscription::new(move || {
            watch.borrow_mut().take();
        }))
    }

    fn major_mode(&self, cx: &App) -> ModeName {
        match &*self.state.borrow() {
            FileState::Parsed { buffer, .. } => buffer_major_mode(buffer.read(cx), cx),
            FileState::Released(released) => released.mode.clone(),
        }
    }

    fn show_rule(&self) -> ShowRule {
        ShowRule::Twice
    }

    fn new_view(
        &self,
        workspace: &Entity<Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Box<dyn ItemHandle>> {
        let (buffer, restore_cursor) = match &mut *self.state.borrow_mut() {
            FileState::Parsed {
                buffer,
                restore_cursor,
                ..
            } => (buffer.clone(), restore_cursor.take()),
            FileState::Released(_) => return None,
        };
        let project = self
            .project
            .upgrade()
            .unwrap_or_else(|| workspace.read(cx).project().clone());
        let len = buffer.read(cx).len();
        let editor = cx.new(|cx| Editor::for_buffer(buffer, Some(project), window, cx));
        if let Some(offset) = restore_cursor {
            let offset = MultiBufferOffset(offset.min(len));
            editor.update(cx, |editor, cx| {
                editor.change_selections(SelectionEffects::default(), window, cx, |selections| {
                    selections.select_ranges([offset..offset])
                })
            });
            if let FileState::Parsed { editor: tells, .. } = &mut *self.state.borrow_mut() {
                *tells = editor.downgrade();
            }
        }
        Some(Box::new(editor))
    }

    fn kill_check(&self, cx: &App) -> KillCheck {
        if self
            .buffer()
            .is_some_and(|buffer| buffer.read(cx).is_dirty())
        {
            KillCheck::Modified
        } else {
            KillCheck::Clean
        }
    }

    fn kill(&self, _window: &mut Window, cx: &mut App) -> Task<Result<()>> {
        // The registry drops this model with the entry, and the buffer handle with it. The
        // session lets go of the buffer and its recovery file too: the kill already answered for
        // any unsaved edits.
        if let Some(buffer) = self.buffer() {
            workspace::forget_killed_session_buffer(&buffer, cx);
        }
        Task::ready(Ok(()))
    }

    fn has_live_process(&self, _cx: &App) -> bool {
        false
    }

    fn project_path(&self, cx: &App) -> Option<ProjectPath> {
        match &*self.state.borrow() {
            FileState::Parsed { buffer, .. } => {
                let file = buffer.read(cx).file()?;
                Some(ProjectPath {
                    worktree_id: file.worktree_id(cx),
                    path: file.path().clone(),
                })
            }
            FileState::Released(released) => Some(released.path.clone()),
        }
    }

    fn restore_record(&self, cx: &App) -> Option<RestoreRecord> {
        match &*self.state.borrow() {
            FileState::Parsed { buffer, editor, .. } => {
                let buffer = buffer.read(cx);
                let path = buffer.file()?.as_local()?.abs_path(cx);
                let cursor_offset = editor
                    .upgrade()
                    .map(|editor| cursor_offset(&editor, cx))
                    .unwrap_or(0);
                Some(RestoreRecord::File {
                    path: path.to_string_lossy().into_owned(),
                    cursor_offset,
                    unsaved_text: buffer.is_dirty().then(|| buffer.text()),
                })
            }
            FileState::Released(released) => Some(RestoreRecord::File {
                path: released.abs_path.as_ref()?.to_string_lossy().into_owned(),
                cursor_offset: released.cursor_offset,
                unsaved_text: None,
            }),
        }
    }

    fn prepare_show(&self, cx: &mut App) -> Option<Task<Result<()>>> {
        let (id, path) = match &*self.state.borrow() {
            FileState::Parsed { .. } => return None,
            FileState::Released(released) => (released.id, released.path.clone()),
        };
        let Some(project) = self.project.upgrade() else {
            return Some(Task::ready(Err(anyhow!("its project is closed"))));
        };
        let opening = project.update(cx, |project, cx| project.open_buffer(path, cx));
        let state = self.state.clone();
        let watch = self.watch.clone();
        Some(cx.spawn(async move |cx| {
            let buffer = opening.await?;
            cx.update(|cx| {
                let mut state = state.borrow_mut();
                // A second show may have loaded it meanwhile.
                let FileState::Released(released) = &*state else {
                    return;
                };
                let cursor = released.cursor_offset;
                cx.global_mut::<FileBuffers>()
                    .ids
                    .insert(buffer.entity_id(), id);
                follow(&watch, &buffer, cx);
                *state = FileState::Parsed {
                    buffer,
                    editor: WeakEntity::new_invalid(),
                    restore_cursor: Some(cursor),
                };
            });
            Ok(())
        }))
    }
}

/// The registry entry of every file buffer, by buffer.
#[derive(Default)]
struct FileBuffers {
    ids: HashMap<EntityId, BufferId>,
    /// Every file buffer's model, by entry, while the registry keeps it.
    kinds: HashMap<BufferId, Weak<FileBuffer>>,
}

impl Global for FileBuffers {}

/// Registers every singleton editor over a file as a file buffer when a pane of any workspace
/// gets it.
pub(crate) fn init(cx: &mut App) {
    cx.set_global(FileBuffers::default());
    cx.observe_new(
        |_: &mut Workspace, window: Option<&mut Window>, cx: &mut Context<Workspace>| {
            let Some(window) = window else {
                return;
            };
            let workspace = cx.entity();
            cx.subscribe_in(
                &workspace,
                window,
                |workspace, entity, event, window, cx| {
                    if let workspace::Event::ItemAdded { item } = event {
                        item_added(workspace, entity, item.as_ref(), window, cx);
                    }
                },
            )
            .detach();
        },
    )
    .detach();
}

fn item_added(
    workspace: &Workspace,
    entity: &Entity<Workspace>,
    item: &dyn ItemHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(editor) = item.downcast::<Editor>() else {
        return;
    };
    let Some(buffer) = editor.read(cx).buffer().read(cx).as_singleton() else {
        return;
    };
    if buffer.read(cx).file().is_none() {
        return;
    }
    let known = cx
        .global::<FileBuffers>()
        .ids
        .get(&buffer.entity_id())
        .copied();
    if known
        .is_some_and(|id| LiveBuffers::global(cx).is_some_and(|r| r.read(cx).kind(id).is_some()))
    {
        return;
    }
    let Some(pane) = workspace
        .panes()
        .iter()
        .find(|pane| {
            pane.read(cx)
                .items()
                .any(|held| held.item_id() == item.item_id())
        })
        .cloned()
    else {
        return;
    };
    // A released buffer of the same file, opened again some other way, takes this buffer.
    let path = buffer.read(cx).file().map(|file| ProjectPath {
        worktree_id: file.worktree_id(cx),
        path: file.path().clone(),
    });
    let released = cx
        .global::<FileBuffers>()
        .kinds
        .values()
        .filter_map(Weak::upgrade)
        .find_map(|kind| {
            let id = match &*kind.state.borrow() {
                FileState::Released(released) if Some(&released.path) == path.as_ref() => {
                    released.id
                }
                _ => return None,
            };
            Some((id, kind))
        });
    let id = if let Some((id, kind)) = released {
        *kind.state.borrow_mut() = FileState::Parsed {
            buffer: buffer.clone(),
            editor: editor.downgrade(),
            restore_cursor: None,
        };
        follow(&kind.watch, &buffer, cx);
        id
    } else {
        let kind = Rc::new(FileBuffer {
            project: workspace.project().downgrade(),
            state: Rc::new(RefCell::new(FileState::Parsed {
                buffer: buffer.clone(),
                editor: editor.downgrade(),
                restore_cursor: None,
            })),
            watch: Rc::default(),
        });
        let weak = Rc::downgrade(&kind);
        let Some(id) = live::register(kind, Some(workspace.project().downgrade()), cx) else {
            return;
        };
        let files = cx.global_mut::<FileBuffers>();
        files.kinds.retain(|_, kind| kind.strong_count() > 0);
        files.kinds.insert(id, weak);
        id
    };
    cx.global_mut::<FileBuffers>()
        .ids
        .insert(buffer.entity_id(), id);
    live::adopt_view(id, entity, &pane, item.boxed_clone(), window, cx);
}

/// Registers `buffer`, which no pane shows, as a hidden file buffer of `workspace`'s project, the
/// way a session restore brings one back; a new view puts its cursor at `cursor_offset`. A buffer
/// with unsaved changes gets a hidden held view in `pane`'s window (`pane` does not hold it), so
/// quitting asks about it. Returns the entry the buffer already has, when it has one.
pub(crate) fn register_hidden(
    workspace: &Entity<Workspace>,
    pane: &Entity<workspace::Pane>,
    buffer: Entity<Buffer>,
    cursor_offset: usize,
    window: &mut Window,
    cx: &mut App,
) -> Option<BufferId> {
    let known = cx
        .try_global::<FileBuffers>()?
        .ids
        .get(&buffer.entity_id())
        .copied();
    if let Some(id) = known
        && LiveBuffers::global(cx).is_some_and(|registry| registry.read(cx).kind(id).is_some())
    {
        return Some(id);
    }
    let project = workspace.read(cx).project().clone();
    let dirty = buffer.read(cx).is_dirty();
    let kind = Rc::new(FileBuffer {
        project: project.downgrade(),
        state: Rc::new(RefCell::new(FileState::Parsed {
            buffer: buffer.clone(),
            editor: WeakEntity::new_invalid(),
            restore_cursor: Some(cursor_offset),
        })),
        watch: Rc::default(),
    });
    let weak = Rc::downgrade(&kind);
    let id = live::register(kind.clone(), Some(project.downgrade()), cx)?;
    let files = cx.global_mut::<FileBuffers>();
    files.kinds.retain(|_, kind| kind.strong_count() > 0);
    files.kinds.insert(id, weak);
    files.ids.insert(buffer.entity_id(), id);
    if dirty && let Some(view) = kind.new_view(workspace, window, cx) {
        live::adopt_view(id, workspace, pane, view, window, cx);
    }
    Some(id)
}

/// The buffer of file buffer `id`, while it is parsed.
#[cfg(test)]
pub(crate) fn buffer_of(id: BufferId, cx: &App) -> Option<Entity<Buffer>> {
    file_kind(id, cx)?.buffer()
}

/// The file buffer entry that holds `buffer`, while the registry has it.
pub(crate) fn id_of(buffer: &Entity<Buffer>, cx: &App) -> Option<BufferId> {
    let id = *cx
        .try_global::<FileBuffers>()?
        .ids
        .get(&buffer.entity_id())?;
    file_kind(id, cx).is_some().then_some(id)
}

fn file_kind(id: BufferId, cx: &App) -> Option<Rc<FileBuffer>> {
    cx.try_global::<FileBuffers>()?.kinds.get(&id)?.upgrade()
}

/// Whether file buffer `id` holds its buffer in memory. False for a released file buffer and for
/// an id that is not a file buffer.
pub fn is_parsed(id: BufferId, cx: &App) -> bool {
    file_kind(id, cx).is_some_and(|kind| kind.buffer().is_some())
}

/// Releases file buffer `id`: drops its views and its buffer, and keeps its path and the cursor
/// offset of its most recent view, so showing it again loads it from disk. Returns false,
/// releasing nothing, when it is not a parsed file buffer, has unsaved changes, has no path, or a
/// pane shows it.
pub fn release(id: BufferId, cx: &mut App) -> bool {
    let Some(kind) = file_kind(id, cx) else {
        return false;
    };
    let (buffer, tells) = match &*kind.state.borrow() {
        FileState::Parsed { buffer, editor, .. } => (buffer.clone(), editor.clone()),
        FileState::Released(_) => return false,
    };
    if buffer.read(cx).is_dirty() {
        return false;
    }
    let Some(path) = kind.project_path(cx) else {
        return false;
    };
    // The cursor of the window's held view, else of the editor that tells the restore record.
    let cursor_offset = live::views_of(id, cx)
        .iter()
        .find_map(|(_, _, item)| item.downcast::<Editor>())
        .or_else(|| tells.upgrade())
        .map(|editor| cursor_offset(&editor, cx))
        .unwrap_or(0);
    let released = Released {
        id,
        path,
        abs_path: buffer
            .read(cx)
            .file()
            .and_then(|file| Some(file.as_local()?.abs_path(cx))),
        name: kind.name(cx),
        mode: kind.major_mode(cx),
        cursor_offset,
    };
    if !live::release_views(id, cx) {
        return false;
    }
    cx.global_mut::<FileBuffers>()
        .ids
        .remove(&buffer.entity_id());
    *kind.state.borrow_mut() = FileState::Released(released);
    true
}

#[cfg(test)]
#[path = "file_tests.rs"]
mod tests;

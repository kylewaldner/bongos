//! File buffers: every singleton editor over a file is an entry of the live buffer registry, one
//! entry per buffer however many panes show it.

use std::{collections::HashMap, rc::Rc};

use anyhow::Result;
use bongos_buffers_core::live::{self, BufferKind, LiveBuffers};
use bongos_buffers_model::{BufferId, KillCheck, ModeName, RestoreRecord, ShowRule};
use editor::{Editor, ToOffset as _, items::buffer_major_mode};
use gpui::{
    App, AppContext as _, Context, Entity, EntityId, Global, SharedString, Task, WeakEntity, Window,
};
use language::Buffer;
use project::{Project, ProjectPath};
use workspace::{Workspace, item::ItemHandle};

/// The model of a file buffer: the buffer, shared by every editor that shows it.
pub struct FileBuffer {
    buffer: Entity<Buffer>,
    project: WeakEntity<Project>,
    /// The editor that was registered, which tells the cursor for the restore record.
    editor: WeakEntity<Editor>,
}

impl BufferKind for FileBuffer {
    fn kind_name(&self) -> &'static str {
        "file"
    }

    fn name(&self, cx: &App) -> SharedString {
        self.buffer
            .read(cx)
            .file()
            .map(|file| file.file_name(cx).to_string())
            .unwrap_or_default()
            .into()
    }

    fn major_mode(&self, cx: &App) -> ModeName {
        buffer_major_mode(self.buffer.read(cx), cx)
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
        let project = self
            .project
            .upgrade()
            .unwrap_or_else(|| workspace.read(cx).project().clone());
        let buffer = self.buffer.clone();
        let editor = cx.new(|cx| Editor::for_buffer(buffer, Some(project), window, cx));
        Some(Box::new(editor))
    }

    fn kill_check(&self, cx: &App) -> KillCheck {
        if self.buffer.read(cx).is_dirty() {
            KillCheck::Modified
        } else {
            KillCheck::Clean
        }
    }

    fn kill(&self, _window: &mut Window, _cx: &mut App) -> Task<Result<()>> {
        // The registry drops this model with the entry, and the buffer handle with it.
        Task::ready(Ok(()))
    }

    fn has_live_process(&self, _cx: &App) -> bool {
        false
    }

    fn project_path(&self, cx: &App) -> Option<ProjectPath> {
        let file = self.buffer.read(cx).file()?;
        Some(ProjectPath {
            worktree_id: file.worktree_id(cx),
            path: file.path().clone(),
        })
    }

    fn restore_record(&self, cx: &App) -> Option<RestoreRecord> {
        let buffer = self.buffer.read(cx);
        let path = buffer.file()?.as_local()?.abs_path(cx);
        let cursor_offset = self
            .editor
            .upgrade()
            .map(|editor| {
                let editor = editor.read(cx);
                let snapshot = editor.buffer().read(cx).snapshot(cx);
                editor
                    .selections
                    .newest_anchor()
                    .head()
                    .to_offset(&snapshot)
                    .0
            })
            .unwrap_or(0);
        Some(RestoreRecord::File {
            path: path.to_string_lossy().into_owned(),
            cursor_offset,
            unsaved_text: buffer.is_dirty().then(|| buffer.text()),
        })
    }
}

/// The registry entry of every file buffer, by buffer.
#[derive(Default)]
struct FileBuffers {
    ids: HashMap<EntityId, BufferId>,
}

impl Global for FileBuffers {}

/// Registers every singleton editor over a file as a file buffer when a pane of any workspace
/// gets it, while `buffers.enabled` is on.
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
    if !live::enabled(cx) {
        return;
    }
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
    let kind = Rc::new(FileBuffer {
        buffer: buffer.clone(),
        project: workspace.project().downgrade(),
        editor: editor.downgrade(),
    });
    let Some(id) = live::register(kind, Some(workspace.project().downgrade()), cx) else {
        return;
    };
    cx.global_mut::<FileBuffers>()
        .ids
        .insert(buffer.entity_id(), id);
    live::adopt_view(id, entity, &pane, item.boxed_clone(), window, cx);
}

#[cfg(test)]
#[path = "file_tests.rs"]
mod tests;

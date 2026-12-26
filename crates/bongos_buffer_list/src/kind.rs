//! The buffer list as a buffer of the live registry, and its model.

use std::cell::Cell;
use std::rc::Rc;

use anyhow::Result;
use std::path::Path;
use std::sync::Arc;

use bongos_buffer_list_model::{GroupKey, ListState, Listing, Mark, Shown, Sort};
use bongos_buffers_core::live::{self, BufferKind, LiveBuffers, LiveBuffersEvent};
use bongos_buffers_model::{BufferId, KillCheck, ModeName, RestoreRecord, ShowRule};
use gpui::{
    App, AppContext as _, Context, Entity, Global, SharedString, Subscription, Task, Window,
};
use workspace::{Workspace, item::ItemHandle};

use crate::view::{BUFFER_LIST_MODE, BufferListView};

/// The name of the buffer list buffer.
pub const BUFFER_LIST_NAME: &str = "*Buffer List*";
/// The kind name of the buffer list in the live registry.
pub const BUFFER_LIST_KIND: &str = "buffer-list";

/// What the user controls about the list, shared by every view of the buffer.
pub struct BufferListModel {
    state: ListState,
    /// Set while `x` runs the marks; cleared by the run's guard however the run ends.
    pub(crate) running: Rc<Cell<bool>>,
    _removed: Option<Subscription>,
}

impl BufferListModel {
    fn new(cx: &mut Context<Self>) -> Self {
        let weak = cx.weak_entity();
        // A buffer gone from the registry loses its mark.
        let removed = live::subscribe(cx, move |event, cx| {
            if let LiveBuffersEvent::Removed(id) = event {
                let id = *id;
                weak.update(cx, |model, cx| model.drop_mark(id, cx)).ok();
            }
        });
        Self {
            state: ListState::default(),
            running: Rc::new(Cell::new(false)),
            _removed: removed,
        }
    }

    /// Sets or clears (`None`) the mark of every buffer of `ids`.
    pub(crate) fn set_marks(
        &mut self,
        ids: &[BufferId],
        mark: Option<Mark>,
        cx: &mut Context<Self>,
    ) {
        for id in ids {
            match mark {
                Some(mark) => {
                    self.state.marks.insert(*id, mark);
                }
                None => self.state.drop_mark(*id),
            }
        }
        cx.notify();
    }

    /// Drops the mark of buffer `id`, if it has one.
    pub(crate) fn drop_mark(&mut self, id: BufferId, cx: &mut Context<Self>) {
        if self.state.marks.contains_key(&id) {
            self.state.drop_mark(id);
            cx.notify();
        }
    }

    /// Drops the marks of buffers that are no longer live.
    pub(crate) fn prune_marks(&mut self, cx: &mut Context<Self>) {
        let before = self.state.marks.len();
        let live: Vec<BufferId> = live::list(cx).iter().map(|row| row.id).collect();
        self.state.prune_marks(live.into_iter());
        if self.state.marks.len() != before {
            cx.notify();
        }
    }

    /// Whether `x` is running the marks.
    pub fn is_running(&self) -> bool {
        self.running.get()
    }

    /// The state the listing is built from.
    pub fn state(&self) -> &ListState {
        &self.state
    }

    /// Sets the name filter; empty clears it.
    pub fn set_name_filter(&mut self, filter: String, cx: &mut Context<Self>) {
        if self.state.name_filter != filter {
            self.state.name_filter = filter;
            cx.notify();
        }
    }

    /// Puts the cursor on `line` of `listing` (clamped).
    pub(crate) fn move_cursor(&mut self, listing: &Listing, line: usize, cx: &mut Context<Self>) {
        self.state.move_cursor(listing, line);
        cx.notify();
    }

    /// Folds the group `key` when it is open and opens it when it is folded.
    pub(crate) fn toggle_fold(&mut self, key: GroupKey, cx: &mut Context<Self>) {
        if !self.state.folds.remove(&key) {
            self.state.folds.insert(key);
        }
        cx.notify();
    }

    /// Switches to the next sort order: recent, name, mode, then recent again.
    pub(crate) fn cycle_sort(&mut self, cx: &mut Context<Self>) {
        self.state.sort = match self.state.sort {
            Sort::Recent => Sort::Name,
            Sort::Name => Sort::Mode,
            Sort::Mode => Sort::Recent,
        };
        cx.notify();
    }

    /// Switches to the next shown set: all, shown, hidden, then all again.
    pub(crate) fn cycle_shown(&mut self, cx: &mut Context<Self>) {
        self.state.filters.shown = match self.state.filters.shown {
            Shown::All => Shown::Shown,
            Shown::Shown => Shown::Hidden,
            Shown::Hidden => Shown::All,
        };
        cx.notify();
    }

    pub(crate) fn set_mode_filter(&mut self, mode: Option<ModeName>, cx: &mut Context<Self>) {
        self.state.filters.mode = mode;
        cx.notify();
    }

    pub(crate) fn set_project_filter(&mut self, root: Option<Arc<Path>>, cx: &mut Context<Self>) {
        self.state.filters.project = root;
        cx.notify();
    }

    /// Clears the mode, project, name and shown filters.
    pub(crate) fn clear_filters(&mut self, cx: &mut Context<Self>) {
        self.state.filters = Default::default();
        self.state.name_filter.clear();
        cx.notify();
    }
}

/// The one buffer list of the app: its id in the live registry and its model.
struct BufferListBuffer {
    id: BufferId,
    model: Entity<BufferListModel>,
}

impl Global for BufferListBuffer {}

struct BufferListKind {
    model: Entity<BufferListModel>,
}

impl BufferKind for BufferListKind {
    fn kind_name(&self) -> &'static str {
        BUFFER_LIST_KIND
    }

    fn name(&self, _: &App) -> SharedString {
        BUFFER_LIST_NAME.into()
    }

    fn major_mode(&self, _: &App) -> ModeName {
        ModeName::new(BUFFER_LIST_MODE)
    }

    fn show_rule(&self) -> ShowRule {
        ShowRule::Twice
    }

    fn new_view(
        &self,
        workspace: &Entity<Workspace>,
        _: &mut Window,
        cx: &mut App,
    ) -> Option<Box<dyn ItemHandle>> {
        let model = self.model.clone();
        let workspace = workspace.downgrade();
        let view = cx.new(|cx| BufferListView::new(model, Some(workspace), cx));
        Some(Box::new(view))
    }

    fn kill_check(&self, _: &App) -> KillCheck {
        KillCheck::Clean
    }

    fn kill(&self, _: &mut Window, _: &mut App) -> Task<Result<()>> {
        Task::ready(Ok(()))
    }

    fn has_live_process(&self, _: &App) -> bool {
        false
    }

    fn restore_record(&self, _: &App) -> Option<RestoreRecord> {
        None
    }
}

/// The id of the live buffer list, or `None` when none exists or it was killed.
pub fn list_buffer_id(cx: &App) -> Option<BufferId> {
    let registry = LiveBuffers::global(cx)?;
    let list = cx.try_global::<BufferListBuffer>()?;
    registry.read(cx).kind(list.id).map(|_| list.id)
}

/// The id and model of the buffer list, registered on first use or after a kill.
pub(crate) fn ensure_list_buffer(cx: &mut App) -> Option<(BufferId, Entity<BufferListModel>)> {
    if let Some(id) = list_buffer_id(cx) {
        let model = cx.global::<BufferListBuffer>().model.clone();
        return Some((id, model));
    }
    let model = cx.new(BufferListModel::new);
    let kind: Rc<dyn BufferKind> = Rc::new(BufferListKind {
        model: model.clone(),
    });
    let id = live::register(kind, None, cx)?;
    cx.set_global(BufferListBuffer {
        id,
        model: model.clone(),
    });
    Some((id, model))
}

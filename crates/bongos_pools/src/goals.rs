//! The goals of tasks by id, for the holder labels ("check build of Invoice export, part 2",
//! "lane build-2, job on Invoice export"). The labels are made where no `App` can be borrowed (a
//! check part asks from inside an update), so the goals come from the Work store's last snapshot,
//! kept here each time the store publishes one.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use bongos_work_engine::WorkStore;
use bongos_work_model::store::WorkTree;
use gpui::App;

/// The last Work store snapshot seen; cheap to clone.
#[derive(Clone, Default)]
pub struct TaskGoals {
    tree: Rc<RefCell<Option<Arc<WorkTree>>>>,
    watching: Rc<Cell<bool>>,
}

impl TaskGoals {
    /// Starts keeping the Work store's snapshot, once the store exists; asking again once it
    /// watches does nothing.
    pub fn watch(&self, cx: &mut App) {
        if self.watching.get() {
            return;
        }
        let Some(store) = WorkStore::global(cx) else {
            return;
        };
        self.watching.set(true);
        *self.tree.borrow_mut() = store.read(cx).snapshot();
        let tree = self.tree.clone();
        cx.observe(&store, move |store, cx| {
            *tree.borrow_mut() = store.read(cx).snapshot();
        })
        .detach();
    }

    /// The goal of task `id` in the last snapshot; `None` when unknown or empty.
    pub fn goal(&self, id: &str) -> Option<String> {
        let tree = self.tree.borrow();
        let goal = tree.as_ref()?.task_by_id(id)?.goal();
        (!goal.is_empty()).then(|| goal.to_string())
    }
}

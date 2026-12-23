//! The live source of branch-owning groups: whether a group's finish has started, read from its
//! run record. The `group-branches` landing check asks it before a child is added under the
//! group. The source only reads; a group with no record (or no store) reads as not started.

use std::sync::Arc;

use bongos_project_repo_model::checks::LiveSource;
use bongos_work_model::groups::Phase;

use crate::group_store::GroupStore;

/// The name of the source in the live facts.
pub const SOURCE_NAME: &str = "groups";

type StoreOf = Box<dyn Fn() -> Option<Arc<GroupStore>> + Send + Sync>;

/// [`LiveSource::group_finish_started`] over the run records of a [`GroupStore`].
pub struct GroupLiveSource {
    store: StoreOf,
}

impl GroupLiveSource {
    /// A source over the store `store`.
    pub fn over(store: Arc<GroupStore>) -> Self {
        Self::lazy(move || Some(store.clone()))
    }

    /// A source that asks `store` for the store at each read, so it can follow a project whose
    /// authority system opens after the source is registered. `None` reads as no record.
    pub fn lazy(store: impl Fn() -> Option<Arc<GroupStore>> + Send + Sync + 'static) -> Self {
        Self {
            store: Box::new(store),
        }
    }
}

impl LiveSource for GroupLiveSource {
    fn name(&self) -> &str {
        SOURCE_NAME
    }

    fn started(&self, _task_id: &str) -> bool {
        false
    }

    /// The finish is started when its phase is running or done; not run and failed are not (a
    /// failed finish is released or retaken before it runs again).
    fn group_finish_started(&self, group_id: &str) -> bool {
        let Some(store) = (self.store)() else {
            return false;
        };
        match futures::executor::block_on(store.read(group_id)) {
            Ok(record) => matches!(record.finish, Phase::Running { .. } | Phase::Done { .. }),
            Err(error) => {
                log::warn!("reading the run record of group {group_id}: {error:#}");
                false
            }
        }
    }
}

#[cfg(test)]
#[path = "group_live_tests.rs"]
mod tests;

//! The live facts of branch-owning groups: whether a group's finish has started, read from its
//! run record. The `group-branches` landing check asks them before a child is added under the
//! group. The records are read before the checks run ([`GroupFinishPrefetch`]), so no check
//! waits on a read that may go to a remote authority, and the checks see them as plain values
//! ([`GroupFinishes`]). A failed read fails the landing; a group with no record reads as not
//! started.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use bongos_project_repo::{LivePrefetch, ProjectRepo};
use bongos_project_repo_model::DefinitionTree;
use bongos_project_repo_model::checks::LiveSource;
use bongos_work_model::groups::{GroupRecord, Phase};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::BackgroundExecutor;

use crate::group_store::GroupStore;

/// The name of the source in the live facts.
pub const SOURCE_NAME: &str = "groups";

/// Whether the finish of each branch group read has started, by group id. A group not in it
/// reads as not started.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GroupFinishes(pub BTreeMap<String, bool>);

impl GroupFinishes {
    /// The finish is started when its phase is running or done; not run and failed are not (a
    /// failed finish is released or retaken before it runs again).
    pub fn of(records: &BTreeMap<String, GroupRecord>) -> Self {
        GroupFinishes(
            records
                .iter()
                .map(|(id, record)| {
                    let started =
                        matches!(record.finish, Phase::Running { .. } | Phase::Done { .. });
                    (id.clone(), started)
                })
                .collect(),
        )
    }

    /// The finishes of the branch groups of `new`, read from `store`.
    pub async fn read(store: &GroupStore, new: &DefinitionTree) -> Result<Self> {
        Self::read_groups(store, &branch_groups(new)).await
    }

    async fn read_groups(store: &GroupStore, groups: &[String]) -> Result<Self> {
        if groups.is_empty() {
            return Ok(Self::default());
        }
        let records = store
            .read_all(groups)
            .await
            .context("reading the run records of the branch groups")?;
        Ok(Self::of(&records))
    }
}

impl LiveSource for GroupFinishes {
    fn name(&self) -> &str {
        SOURCE_NAME
    }

    fn started(&self, _task_id: &str) -> bool {
        false
    }

    fn group_finish_started(&self, group_id: &str) -> bool {
        self.0.get(group_id).copied().unwrap_or(false)
    }
}

/// The ids of the tasks of `tree` that own a branch.
fn branch_groups(tree: &DefinitionTree) -> Vec<String> {
    tree.nodes()
        .into_iter()
        .filter(|node| node.definition.group_branch.is_some())
        .map(|node| node.definition.id.clone())
        .collect()
}

/// Reads the [`GroupFinishes`] of a change's new tree from the store of the project's authority
/// before its checks run. A project with no authority system open yet has no records to read.
pub struct GroupFinishPrefetch {
    executor: BackgroundExecutor,
}

impl GroupFinishPrefetch {
    pub fn new(executor: BackgroundExecutor) -> Self {
        Self { executor }
    }
}

impl LivePrefetch for GroupFinishPrefetch {
    fn fetch(
        &self,
        repo: &ProjectRepo,
        new: &DefinitionTree,
    ) -> BoxFuture<'static, Result<Arc<dyn LiveSource>>> {
        let groups = branch_groups(new);
        let store = if groups.is_empty() || repo.opened_authority().is_none() {
            None
        } else {
            match GroupStore::for_project(repo, self.executor.clone()) {
                Ok(store) => Some(store),
                Err(error) => return futures::future::ready(Err(error)).boxed(),
            }
        };
        async move {
            let finishes = match store {
                Some(store) => GroupFinishes::read_groups(&store, &groups).await?,
                None => GroupFinishes::default(),
            };
            Ok(Arc::new(finishes) as Arc<dyn LiveSource>)
        }
        .boxed()
    }
}

#[cfg(test)]
#[path = "group_live_tests.rs"]
mod tests;

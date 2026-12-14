//! The store a broker keeps its project pools in: the project's state store
//! ([`ProjectStore`]) under a local authority, or the remote's pool records
//! ([`RemotePoolStore`]) when the project's authority writes shared state with compare-and-swap.
//! Machine pools stay in the machine store either way.
//!
//! The local store is synchronous and the remote one async; [`ProjectPools`] gives the broker
//! one async shape over both. Its callers already run on the background executor, so the local
//! store is called exactly as before. A change handed to the remote store may run more than once
//! (a swap lost to another engine reads again and decides again), so every change is `FnMut`
//! and only touches the tables it is handed.

use std::sync::Arc;

use anyhow::Result;
use bongos_pools_model::PoolTable;

use crate::declare::{DeclareOutcome, PoolConfig};
use crate::project_store::ProjectStore;
use crate::remote_pools::RemotePoolStore;
use crate::store::{PoolStore as _, StoreContext, Transacted};

/// Where a broker's project pools live.
#[derive(Clone)]
pub enum ProjectPools {
    /// In the project's state store, written in its own transaction.
    Local(Arc<ProjectStore>),
    /// On the project's remote authority, one record per pool.
    Remote(Arc<RemotePoolStore>),
}

impl ProjectPools {
    pub fn context(&self) -> &StoreContext {
        match self {
            ProjectPools::Local(store) => store.context(),
            ProjectPools::Remote(store) => store.context(),
        }
    }

    pub fn is_remote(&self) -> bool {
        matches!(self, ProjectPools::Remote(_))
    }

    /// The table as last written (the local store) or as the last transaction left its cache
    /// (the remote store: the declared pools with this engine's holds and waiters).
    pub fn read(&self) -> Result<PoolTable> {
        match self {
            ProjectPools::Local(store) => store.read(),
            ProjectPools::Remote(store) => Ok(store.read()),
        }
    }

    /// Registers the project's pools in the store.
    pub async fn declare(&self, configs: &[PoolConfig]) -> Result<Transacted<DeclareOutcome>> {
        match self {
            ProjectPools::Local(store) => store.declare(configs),
            ProjectPools::Remote(store) => store.declare(configs).await,
        }
    }

    /// Runs one transaction of the store; see [`PoolStore::try_transact_full`] and
    /// [`RemotePoolStore::try_transact_full`].
    ///
    /// [`PoolStore::try_transact_full`]: crate::PoolStore::try_transact_full
    pub async fn try_transact_full<T>(
        &self,
        f: impl FnMut(&mut PoolTable) -> Result<T>,
    ) -> Result<Transacted<T>> {
        match self {
            ProjectPools::Local(store) => store.try_transact_full(f),
            ProjectPools::Remote(store) => store.try_transact_full(f).await,
        }
    }

    /// Runs one transaction whose change cannot fail.
    pub async fn transact<T>(&self, mut f: impl FnMut(&mut PoolTable) -> T) -> Result<T> {
        self.try_transact_full(|table| Ok(f(table)))
            .await
            .map(|done| done.value)
    }
}

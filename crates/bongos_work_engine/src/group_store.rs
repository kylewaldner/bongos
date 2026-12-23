//! The run records of branch-owning task groups ([`GroupRecord`]), one per group, keyed by the
//! group's task id.
//!
//! Under the local authority a record is kept in the `kv` namespace [`KV_NAMESPACE`] at
//! `group/<task id>` and written through [`StateWriter::transact`]. Under a remote authority the
//! record is the remote record [`RecordKey::Group`], read fresh and written with a compare and
//! swap ([`swap_with_retry`]): a lost swap reads the record again and decides the transition again
//! on what it finds. The store never reads or writes the group's task record
//! ([`RecordKey::Task`]), so a take-over or release of the group's task leaves its run record as
//! it was. A group with no record reads as [`GroupRecord::default`].

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow};
use bongos_authority::github::ExecutorRetryWaiter;
use bongos_project_repo::{
    Decision, ProjectRepo, RecordWrite, RetryWaiter, SharedState, SharedWrites, StateExporter,
    StateExporters, StateRead, StateTx, StateWriter, swap_with_retry,
};
use bongos_project_repo_model::authority::{RecordKey, RetryPolicy};
use bongos_work_model::groups::{GroupRecord, Transition};
use gpui::BackgroundExecutor;
use util::rel_path::{RelPath, RelPathBuf};

/// The `kv` namespace the local records are kept in, and the namespace of their exporter.
pub const KV_NAMESPACE: &str = "groups";

const KEY_PREFIX: &str = "group/";

/// The `kv` key of the record of the group `group`.
pub fn group_key(group: &str) -> String {
    format!("{KEY_PREFIX}{group}")
}

/// The remote record of the group `group`, refused for an id that cannot name a ref.
pub fn group_record_key(group: &str) -> Result<RecordKey> {
    Ok(RecordKey::Group(group.to_string()).validated()?)
}

/// Reads a record body (TOML) written by [`record_body`].
pub fn parse_record(body: &str) -> Result<GroupRecord> {
    toml::from_str(body).context("reading a group run record")
}

/// The TOML body of a record.
pub fn record_body(record: &GroupRecord) -> Result<String> {
    toml::to_string(record).context("writing a group run record")
}

/// A local record is kept as its TOML body, as the remote holds it: the `kv` values do not keep
/// TOML datetimes.
fn from_value(value: toml::Value) -> Result<GroupRecord> {
    match value {
        toml::Value::String(body) => parse_record(&body),
        _ => Err(anyhow!("a group run record is not a TOML body")),
    }
}

fn to_value(record: &GroupRecord) -> Result<toml::Value> {
    Ok(toml::Value::String(record_body(record)?))
}

/// Where the records live.
enum Backing {
    Local(Arc<StateWriter>),
    Remote {
        state: Arc<dyn SharedState>,
        retry: RetryPolicy,
        waiter: Arc<dyn RetryWaiter>,
    },
}

/// The run records of a project's branch-owning groups.
pub struct GroupStore {
    backing: Backing,
}

impl GroupStore {
    /// A store of records kept in the project's own state.
    pub fn local(writer: Arc<StateWriter>) -> Self {
        GroupStore {
            backing: Backing::Local(writer),
        }
    }

    /// A store of records kept on a remote authority's shared state.
    pub fn remote(
        state: Arc<dyn SharedState>,
        retry: RetryPolicy,
        waiter: Arc<dyn RetryWaiter>,
    ) -> Self {
        GroupStore {
            backing: Backing::Remote {
                state,
                retry,
                waiter,
            },
        }
    }

    /// The store of `repo`, by the authority system opened for it.
    pub fn for_project(repo: &ProjectRepo, executor: BackgroundExecutor) -> Result<Self> {
        let Some(system) = repo.opened_authority() else {
            // A project under the local authority opens no authority system: its records are in
            // its own state store.
            let local = repo
                .authority_record()
                .is_ok_and(|record| record.system == bongos_project_repo_model::authority::LOCAL);
            if local {
                return Self::local_of(repo);
            }
            return Err(anyhow!(
                "no authority system is open for {}",
                repo.location().id
            ));
        };
        match system.shared() {
            SharedWrites::Remote(state) => Ok(GroupStore::remote(
                state,
                repo.retry_policy(&RetryPolicy::default()),
                Arc::new(ExecutorRetryWaiter(executor)),
            )),
            SharedWrites::InTransaction => Self::local_of(repo),
        }
    }

    /// The store of the project's own state, when this process holds its writer.
    fn local_of(repo: &ProjectRepo) -> Result<Self> {
        let writer = repo
            .state()
            .and_then(|state| state.writer())
            .cloned()
            .ok_or_else(|| anyhow!("this project is open in another bongos process"))?;
        Ok(GroupStore::local(writer))
    }

    /// The record of the group `group`; the default when it has none.
    pub async fn read(&self, group: &str) -> Result<GroupRecord> {
        match &self.backing {
            Backing::Local(writer) => writer.read(|read| read_from(read, group)),
            Backing::Remote { state, .. } => {
                let key = group_record_key(group)?;
                let fresh = state.read_fresh(std::slice::from_ref(&key)).await?;
                match fresh.get(&key) {
                    Some(record) => parse_record(&record.body),
                    None => Ok(GroupRecord::default()),
                }
            }
        }
    }

    /// The records of the groups `groups` at once (one fresh read under a remote authority); a
    /// group with no record reads as the default. Any record that cannot be read fails it all.
    pub async fn read_all(&self, groups: &[String]) -> Result<BTreeMap<String, GroupRecord>> {
        match &self.backing {
            Backing::Local(writer) => writer.read(|read| {
                groups
                    .iter()
                    .map(|group| Ok((group.clone(), read_from(read, group)?)))
                    .collect()
            }),
            Backing::Remote { state, .. } => {
                let keys = groups
                    .iter()
                    .map(|group| group_record_key(group))
                    .collect::<Result<Vec<_>>>()?;
                let fresh = state.read_fresh(&keys).await?;
                groups
                    .iter()
                    .zip(&keys)
                    .map(|(group, key)| {
                        let record = match fresh.get(key) {
                            Some(record) => parse_record(&record.body)?,
                            None => GroupRecord::default(),
                        };
                        Ok((group.clone(), record))
                    })
                    .collect()
            }
        }
    }

    /// Applies the transition `transition` to the record of the group `group` and writes what it
    /// answers. A refusal writes nothing and is answered as is. Under a remote authority a swap
    /// lost to another writer reads the record again and decides again on the fresh record; an
    /// unreachable remote writes nothing and answers its error.
    pub async fn apply(
        &self,
        group: &str,
        mut transition: impl FnMut(&GroupRecord) -> Transition,
    ) -> Result<Transition> {
        match &self.backing {
            Backing::Local(writer) => writer.transact(|tx| {
                let record = Self::read_in(tx, group)?;
                let decided = transition(&record);
                if let Ok(next) = &decided
                    && *next != record
                {
                    Self::put_in(tx, group, next)?;
                }
                Ok(decided)
            }),
            Backing::Remote {
                state,
                retry,
                waiter,
            } => {
                let key = group_record_key(group)?;
                let mut decided: Option<Result<Transition>> = None;
                swap_with_retry(
                    state.as_ref(),
                    std::slice::from_ref(&key),
                    |fresh| {
                        let found = fresh.get(&key);
                        let record = match found.map(|found| parse_record(&found.body)) {
                            None => GroupRecord::default(),
                            Some(Ok(record)) => record,
                            Some(Err(error)) => {
                                decided = Some(Err(error));
                                return Decision::GiveUp;
                            }
                        };
                        let answer = transition(&record);
                        let write = match &answer {
                            Ok(next) if *next != record => Some(record_body(next)),
                            _ => None,
                        };
                        match write {
                            None => {
                                decided = Some(Ok(answer));
                                Decision::GiveUp
                            }
                            Some(Err(error)) => {
                                decided = Some(Err(error));
                                Decision::GiveUp
                            }
                            Some(Ok(body)) => {
                                decided = Some(Ok(answer));
                                Decision::Writes(vec![RecordWrite {
                                    key: key.clone(),
                                    expected: fresh.version(&key),
                                    body: Some(body),
                                }])
                            }
                        }
                    },
                    *retry,
                    waiter.as_ref(),
                )
                .await?;
                // `swap_with_retry` answers Ok only after a decision, so `decided` is set.
                decided.ok_or_else(|| anyhow!("the group run record was never read"))?
            }
        }
    }

    /// The record of the group `group` as `tx` holds it locally; the default when it has none.
    pub fn read_in(tx: &StateTx, group: &str) -> Result<GroupRecord> {
        read_from(&tx.as_read(), group)
    }

    /// Writes the record of the group `group` locally in `tx`.
    pub fn put_in(tx: &mut StateTx, group: &str, record: &GroupRecord) -> Result<()> {
        let value = to_value(record)?;
        tx.kv(KV_NAMESPACE).put(&group_key(group), value)
    }
}

fn read_from(read: &StateRead, group: &str) -> Result<GroupRecord> {
    match read.kv(KV_NAMESPACE).get(&group_key(group))? {
        Some(value) => from_value(value),
        None => Ok(GroupRecord::default()),
    }
}

/// Writes the local group records into a snapshot as `groups/<task id>.toml` and reads them back.
pub struct GroupsExporter;

impl GroupsExporter {
    /// Registers the exporter in the app's registry.
    pub fn register() {
        StateExporters::global().register(Arc::new(GroupsExporter));
    }
}

fn file_path(group: &str) -> Result<RelPathBuf> {
    Ok(RelPath::unix(&format!("{KV_NAMESPACE}/{group}.toml"))?.to_rel_path_buf())
}

impl StateExporter for GroupsExporter {
    fn namespace(&self) -> &str {
        KV_NAMESPACE
    }

    fn export(&self, read: &StateRead) -> Result<Vec<(RelPathBuf, String)>> {
        let mut files = Vec::new();
        for (key, value) in read.kv(KV_NAMESPACE).scan(KEY_PREFIX)? {
            let Some(group) = key.strip_prefix(KEY_PREFIX) else {
                continue;
            };
            files.push((file_path(group)?, record_body(&from_value(value)?)?));
        }
        Ok(files)
    }

    fn import(&self, tx: &mut StateTx, files: &[(RelPathBuf, String)]) -> Result<()> {
        let mut records = Vec::new();
        for (path, body) in files {
            let shown = path.as_unix_str();
            let group = shown
                .strip_prefix(&format!("{KV_NAMESPACE}/"))
                .and_then(|rest| rest.strip_suffix(".toml"))
                .filter(|group| !group.is_empty() && !group.contains('/'))
                .with_context(|| format!("{shown} is not a file of the groups state"))?;
            records.push((group.to_string(), parse_record(body)?));
        }
        tx.kv(KV_NAMESPACE).clear()?;
        for (group, record) in records {
            GroupStore::put_in(tx, &group, &record)?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "group_store_tests.rs"]
mod tests;

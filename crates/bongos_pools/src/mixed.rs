//! A request that names both a machine pool and a project pool, judged only by its own host with
//! both stores held: the machine store's `flock` first, then the project's state transaction
//! inside it. Both halves are converted together or not at all; the project transaction commits,
//! then `machine.toml` is written and the lock released. When the project transaction fails,
//! `machine.toml` is never written. When `machine.toml` cannot be written after the project
//! transaction committed, the error ([`MachineHalfUnwritten`]) carries the project grants, and the
//! next mixed transaction converts the machine halves of the requests the project table holds.
//! Under a remote authority [`transact_mixed_remote`] does the same with the remote's swap in
//! place of the project's state transaction.

use std::collections::BTreeSet;
use std::sync::Arc;

use anyhow::{Result, bail};
use bongos_pools_model::{Grant, HostRef, PoolTable, Pruned, RequestId, project_side_edges};
use gpui::{BackgroundExecutor, Task};

use crate::machine_store::MachineStore;
use crate::project_store::ProjectStore;
use crate::remote_pools::RemotePoolStore;
use crate::store::{StoreContext, mixed_requests};

/// What a transaction over both stores did, per store.
#[derive(Debug, Clone, PartialEq)]
pub struct MixedTransacted<T> {
    pub value: T,
    pub machine_pruned: Pruned,
    pub project_pruned: Pruned,
    pub machine_grants: Vec<Grant>,
    pub project_grants: Vec<Grant>,
    pub machine_generation: u64,
    pub project_generation: u64,
}

/// The project half of a mixed transaction committed, but `machine.toml` could not be written: the
/// machine half of every grant here is still a waiter, which the next mixed transaction converts.
#[derive(Debug, thiserror::Error)]
#[error("the project pools were written but machine.toml was not: {source}")]
pub struct MachineHalfUnwritten {
    /// The project grants that were committed.
    pub project_grants: Vec<Grant>,
    /// The project store's generation after its transaction.
    pub project_generation: u64,
    pub source: Box<dyn std::error::Error + Send + Sync + 'static>,
}

/// One transaction over both stores of this host: each is pruned, then `f` changes both tables
/// (the machine table first), then both are granted together, so a request with `mixed` waiters
/// in both tables is converted in both or in neither. An error from `f` or from the project
/// transaction writes nothing in either store; a failed write of `machine.toml` after the project
/// committed is a [`MachineHalfUnwritten`].
pub fn transact_mixed<T>(
    machine: &MachineStore,
    project: &ProjectStore,
    f: impl FnOnce(&mut PoolTable, &mut PoolTable) -> Result<T>,
) -> Result<MixedTransacted<T>> {
    let context = machine.context();
    if context.host != project.context().host {
        bail!("a mixed transaction needs both stores of one host");
    }
    let lock = machine.lock()?;
    let mut file = machine.read_file()?;
    let machine_pruned = context.prune(&mut file.table);
    let mut machine_grants = Vec::new();
    let (done, _) = project.writer().transact(|tx| {
        ProjectStore::transact_in(tx, |project_table| {
            let project_pruned = context.prune(project_table);
            let value = f(&mut file.table, project_table)?;
            let (machine, project) = joint_grant(context, &mut file.table, project_table);
            write_edges(context, &mut file.table, project_table);
            machine_grants = machine;
            Ok((value, project_pruned, project))
        })
    })?;
    project.note_generation(done.generation);
    file.generation += 1;
    if let Err(error) = machine.write_file(&lock, &file) {
        return Err(MachineHalfUnwritten {
            project_grants: done.grants,
            project_generation: done.generation,
            source: error.into(),
        }
        .into());
    }
    drop(lock);
    machine.note_generation(file.generation);
    Ok(MixedTransacted {
        value: done.value,
        machine_pruned,
        project_pruned: done.pruned,
        machine_grants,
        project_grants: done.grants,
        machine_generation: file.generation,
        project_generation: done.generation,
    })
}

/// [`transact_mixed`] with the project pools on a remote authority ([`RemotePoolStore`]). The
/// same order holds: the machine store's `flock` is taken first and kept while the remote swaps,
/// `f` changes both tables and both are granted together (the remote store converts no `mixed`
/// waiter on its own; this joint grant does, inside the remote transaction), the project half
/// lands on the remote, then `machine.toml` is written and the lock released. A swap lost to
/// another engine runs `f` and the joint grant again on a new read, from the machine table as
/// read under the lock, so `f` must only touch the tables it is handed. When the remote
/// transaction fails (unreachable, or contention past the retry policy) nothing is written in
/// either store; when `machine.toml` cannot be written after the remote took the project half,
/// the error is a [`MachineHalfUnwritten`] as for the local store.
pub async fn transact_mixed_remote<T>(
    machine: &MachineStore,
    project: &RemotePoolStore,
    mut f: impl FnMut(&mut PoolTable, &mut PoolTable) -> Result<T>,
) -> Result<MixedTransacted<T>> {
    let context = machine.context();
    if context.host != project.context().host {
        bail!("a mixed transaction needs both stores of one host");
    }
    let lock = machine.lock()?;
    let mut file = machine.read_file()?;
    let machine_pruned = context.prune(&mut file.table);
    let base = file.table.clone();
    let done = project
        .try_transact_full(|project_table| {
            let mut machine_table = base.clone();
            let value = f(&mut machine_table, project_table)?;
            let (machine_grants, project_grants) =
                joint_grant(context, &mut machine_table, project_table);
            write_edges(context, &mut machine_table, project_table);
            Ok((value, machine_table, machine_grants, project_grants))
        })
        .await?;
    let (value, machine_table, machine_grants, mut project_grants) = done.value;
    project_grants.extend(done.grants);
    file.table = machine_table;
    file.generation += 1;
    if let Err(error) = machine.write_file(&lock, &file) {
        return Err(MachineHalfUnwritten {
            project_grants,
            project_generation: done.generation,
            source: error.into(),
        }
        .into());
    }
    drop(lock);
    machine.note_generation(file.generation);
    Ok(MixedTransacted {
        value,
        machine_pruned,
        project_pruned: done.pruned,
        machine_grants,
        project_grants,
        machine_generation: file.generation,
        project_generation: done.generation,
    })
}

/// [`transact_mixed`] on the background executor, where the machine lock may be waited for.
pub fn transact_mixed_in_background<T: Send + 'static>(
    machine: &Arc<MachineStore>,
    project: &Arc<ProjectStore>,
    executor: &BackgroundExecutor,
    f: impl FnOnce(&mut PoolTable, &mut PoolTable) -> Result<T> + Send + 'static,
) -> Task<Result<MixedTransacted<T>>> {
    let (machine, project) = (machine.clone(), project.clone());
    executor.spawn(async move { transact_mixed(&machine, &project, f) })
}

/// Writes into the machine table the project side of the wait-for graph of every `mixed` waiter
/// of this host and project still waiting there, in place of what was written for them
/// before, and drops the edges of mixed requests that wait no more.
fn write_edges(context: &StoreContext, machine: &mut PoolTable, project: &PoolTable) {
    let host = context.host;
    let own = context.project();
    let mine: BTreeSet<RequestId> = mixed_requests(project, &host, own)
        .intersection(&mixed_requests(machine, &host, own))
        .copied()
        .collect();
    machine.drop_stale_edges();
    machine
        .edges
        .retain(|edge| !(edge.owner_host == host && mine.contains(&edge.owner)));
    for request in mine {
        let edges = project_side_edges(project, machine, &host, request);
        machine.edges.extend(edges);
    }
}

/// The requests of `host` with a hold in `table`.
fn held_requests(table: &PoolTable, host: &HostRef) -> BTreeSet<RequestId> {
    table
        .pools
        .values()
        .flat_map(|pool| &pool.holds)
        .filter(|hold| hold.holder.host == *host)
        .map(|hold| hold.request)
        .collect()
}

/// Grants both tables for this host. A request with `mixed` waiters in both tables that one table
/// would convert and the other would not is held back in both (its pools stop their scan at it),
/// and the tables are judged again, until both agree. A `mixed` request with waiters in only one
/// table is judged there alone only when the other table already holds it (its other half was
/// converted before, by a transaction whose `machine.toml` write failed); otherwise its other half
/// is not queued yet, or is gone, and it is held back.
fn joint_grant(
    context: &StoreContext,
    machine: &mut PoolTable,
    project: &mut PoolTable,
) -> (Vec<Grant>, Vec<Grant>) {
    let host = context.host;
    let own = context.project();
    let in_machine = mixed_requests(machine, &host, own);
    let in_project = mixed_requests(project, &host, own);
    let joint: BTreeSet<RequestId> = in_machine.intersection(&in_project).copied().collect();
    let (held_in_machine, held_in_project) =
        (held_requests(machine, &host), held_requests(project, &host));
    let mut held: BTreeSet<RequestId> = in_machine
        .difference(&in_project)
        .filter(|request| !held_in_project.contains(request))
        .chain(
            in_project
                .difference(&in_machine)
                .filter(|request| !held_in_machine.contains(request)),
        )
        .copied()
        .collect();
    let now = context.now();
    loop {
        let is_held =
            |waiter: &bongos_pools_model::Waiter| waiter.mixed && held.contains(&waiter.request);
        let machine_grants = crate::store::grant_holding_back(machine, now, &host, own, is_held);
        let project_grants = crate::store::grant_holding_back(project, now, &host, own, is_held);
        let granted = |grants: &[Grant]| -> BTreeSet<RequestId> {
            grants.iter().map(|grant| grant.request).collect()
        };
        let (in_machine_grants, in_project_grants) =
            (granted(&machine_grants), granted(&project_grants));
        let split: Vec<RequestId> = joint
            .iter()
            .filter(|request| {
                !held.contains(request)
                    && in_machine_grants.contains(request) != in_project_grants.contains(request)
            })
            .copied()
            .collect();
        if split.is_empty() {
            machine.apply(&machine_grants);
            project.apply(&project_grants);
            return (machine_grants, project_grants);
        }
        held.extend(split);
    }
}

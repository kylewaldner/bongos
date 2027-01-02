//! The owner of a task's branch while a fix item works on it.
//!
//! A fix item filed from a stopped task may run on that task's branch instead of on the default
//! branch. While it does, the task's remote record names it as the branch's healer, so the task's
//! own run never starts beside it, and the fix's end says how the task goes on. [`HealOwner`] is
//! the seam the queues reach that record through; [`RemoteHealOwner`] writes it on the project's
//! remote authority ([`bongos_lanes::remote_claims::take_for_heal`] and
//! [`bongos_lanes::remote_claims::end_heal`]), and [`NoHealOwner`] refuses every take.

use std::sync::Arc;

use bongos_lanes::RemoteAuthority;
use bongos_lanes::remote_claims::{HealEnd, end_heal, take_for_heal};
use bongos_lanes_model::TaskId;
use bongos_project_repo::{RetryWaiter, StateError};
use bongos_project_repo_model::authority::UnixSeconds;
use futures::FutureExt as _;
use futures::future::BoxFuture;

/// Takes and ends the ownership of a task's branch by a fix item's run. By default every take and
/// every end is refused (`Ok(false)`), so the item runs as it does with no task branch.
pub trait HealOwner: Send + Sync {
    /// Holds `task`'s branch for `item`'s run `run`, starting from the branch tip `tip` at `at`;
    /// `Ok(false)` when the task is not kept halted and held by `item`, or another item heals it.
    fn take_for_heal<'a>(
        &'a self,
        _task: &'a TaskId,
        _item: &'a str,
        _run: &'a str,
        _tip: &'a str,
        _at: UnixSeconds,
    ) -> BoxFuture<'a, Result<bool, StateError>> {
        futures::future::ready(Ok(false)).boxed()
    }

    /// Ends `item`'s run `run` on `task`'s branch with `outcome`; `Ok(false)` when the branch is
    /// no longer held by that run (a person released the task).
    fn end_heal<'a>(
        &'a self,
        _task: &'a TaskId,
        _item: &'a str,
        _run: &'a str,
        _outcome: HealEnd,
    ) -> BoxFuture<'a, Result<bool, StateError>> {
        futures::future::ready(Ok(false)).boxed()
    }
}

/// The heal owner of a project with no remote authority: it refuses every take and end.
pub struct NoHealOwner;

impl HealOwner for NoHealOwner {}

/// The heal owner of a project on a remote authority: each take and end is one swap of the task's
/// record there.
pub struct RemoteHealOwner {
    pub remote: RemoteAuthority,
    pub waiter: Arc<dyn RetryWaiter + Send + Sync>,
}

impl HealOwner for RemoteHealOwner {
    fn take_for_heal<'a>(
        &'a self,
        task: &'a TaskId,
        item: &'a str,
        run: &'a str,
        tip: &'a str,
        at: UnixSeconds,
    ) -> BoxFuture<'a, Result<bool, StateError>> {
        take_for_heal(
            &*self.remote.state,
            task,
            item,
            run,
            tip,
            at,
            self.remote.retry,
            &*self.waiter,
        )
        .boxed()
    }

    fn end_heal<'a>(
        &'a self,
        task: &'a TaskId,
        item: &'a str,
        run: &'a str,
        outcome: HealEnd,
    ) -> BoxFuture<'a, Result<bool, StateError>> {
        end_heal(
            &*self.remote.state,
            task,
            item,
            run,
            outcome,
            self.remote.retry,
            &*self.waiter,
        )
        .boxed()
    }
}

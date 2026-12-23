//! Starting the finish run of a branch-owning group directly, for `task: ship group` where no
//! dispatcher runs to take the request.
//!
//! [`start_finish`] decides through a [`FinishHost`]: it asks for the start request of the
//! group's finish ([`crate::group_job_request`]), starts it, and writes the run into the group's
//! record. [`AppFinishHost`] is the app's host, and [`DirectFinish`] runs it on the foreground
//! for callers that cannot touch the app themselves.

use anyhow::{Context as _, Result, anyhow};
use bongos_work_engine::group_store::GroupStore;
use bongos_work_model::groups::{self, GroupRecord, GroupRunId};
use bongos_workflow::{StartRequest, WorkflowEngine};
use futures::channel::{mpsc, oneshot};
use futures::future::{BoxFuture, LocalBoxFuture};
use futures::{FutureExt as _, StreamExt as _};
use gpui::{App, AsyncApp};

/// What starting a finish run reaches.
pub trait FinishHost {
    /// The request that starts the finish of `group`; `None` when it has no finish workflow.
    fn request(&self, group: &str) -> LocalBoxFuture<'_, Result<Option<StartRequest>>>;
    /// Starts the run of `request`; its id.
    fn start(&self, request: StartRequest) -> LocalBoxFuture<'_, Result<String>>;
    /// Writes the started run `run` of the finish of `group` into its record.
    fn started(&self, group: &str, run: &str) -> LocalBoxFuture<'_, Result<()>>;
}

/// Starts the finish run of `group`; whether it started one (`false` leaves the request for the
/// next free lane).
pub async fn start_finish(host: &dyn FinishHost, group: &str) -> Result<bool> {
    let Some(request) = host.request(group).await? else {
        return Ok(false);
    };
    let run = host.start(request).await?;
    if let Err(error) = host.started(group, &run).await {
        log::error!(
            "the finish run {run} of {group} started, but its record was not written: {error:#}"
        );
    }
    Ok(true)
}

/// The app's host: the open work tree, the workflow engine and the group store of the project.
pub struct AppFinishHost(pub AsyncApp);

impl FinishHost for AppFinishHost {
    fn request(&self, group: &str) -> LocalBoxFuture<'_, Result<Option<StartRequest>>> {
        let group = group.to_string();
        async move {
            self.0.update(|cx| {
                let tree = bongos_work_engine::WorkStore::global(cx)
                    .and_then(|store| store.read(cx).snapshot())
                    .context("the work tree is not loaded")?;
                crate::group_jobs::finish_request(&tree, &group, cx)
            })
        }
        .boxed_local()
    }

    fn start(&self, request: StartRequest) -> LocalBoxFuture<'_, Result<String>> {
        async move {
            self.0.update(|cx| {
                let engine = cx
                    .try_global::<WorkflowEngine>()
                    .cloned()
                    .context("no workflow engine runs")?;
                engine
                    .start(request, cx)
                    .map_err(|refusal| anyhow!("{refusal}"))
            })
        }
        .boxed_local()
    }

    fn started(&self, group: &str, run: &str) -> LocalBoxFuture<'_, Result<()>> {
        let group = group.to_string();
        let run = run.to_string();
        async move {
            let store = self.0.update(|cx| -> Result<GroupStore> {
                let tree = bongos_work_engine::WorkStore::global(cx)
                    .and_then(|store| store.read(cx).snapshot())
                    .context("the work tree is not loaded")?;
                let task = tree.task_by_id(&group).context("that group is gone")?;
                let repo = bongos_work_engine::project_repos::project_repo_of(task, cx)
                    .context("the group's project is not in a repository that is open")?;
                GroupStore::for_project(&repo, cx.background_executor().clone())
            })?;
            let id = GroupRunId(run);
            store
                .apply(&group, move |record: &GroupRecord| {
                    groups::finish_started(record, id.clone())
                })
                .await?
                .map_err(|refusal| anyhow!("{refusal}"))?;
            Ok(())
        }
        .boxed_local()
    }
}

type Ask = (String, oneshot::Sender<Result<bool>>);

/// A handle that starts finish runs on the app's foreground, from any thread.
pub struct DirectFinish(mpsc::UnboundedSender<Ask>);

impl DirectFinish {
    /// Spawns the foreground task that answers the handle's requests.
    pub fn spawn(cx: &mut App) -> Self {
        let (sender, mut asks) = mpsc::unbounded::<Ask>();
        cx.spawn(async move |cx| {
            let host = AppFinishHost(cx.clone());
            while let Some((group, reply)) = asks.next().await {
                reply.send(start_finish(&host, &group).await).ok();
            }
        })
        .detach();
        Self(sender)
    }

    /// Starts the finish run of `group`; whether it started one.
    pub fn start(&self, group: String) -> BoxFuture<'static, Result<bool>> {
        let (reply, answer) = oneshot::channel();
        let sent = self.0.unbounded_send((group, reply));
        async move {
            sent.map_err(|_| anyhow!("the app is closing"))?;
            answer.await.map_err(|_| anyhow!("the app is closing"))?
        }
        .boxed()
    }
}

#[cfg(test)]
#[path = "group_finish_tests.rs"]
mod tests;

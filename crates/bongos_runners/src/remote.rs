//! The model's reads of its project's remote ledgers: one at open, one after each refresh of the
//! project's shared state, a newer one replacing one in flight. One [`AfterRefresh`] hook serves
//! every project: it only sends the project id to the main thread, where the project's model, when
//! it has a buffer, starts its own read. A project with no buffer reads nothing.

use std::sync::Arc;

use bongos_project_repo::{
    AfterRefresh, LedgerRead, ProjectRepo, RefreshReport, SharedWrites, StateError,
};
use bongos_project_repo_model::authority::{Provenance, UnixSeconds};
use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::{App, Context, Global, Task};

use super::RunnersModel;
use crate::buffers::RunnersBuffers;

/// The namespace every refresh fetches, whose provenance says when the remote was last read (the
/// one `ProjectRepo::source_note` words).
const READ_NAMESPACE: &str = "queues";

/// When the project's shared state was last read from the remote, and whether it answers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RemoteFacts {
    /// When the last refresh read the remote, `None` before one did.
    pub at: Option<UnixSeconds>,
    /// Whether the connection to the remote is down.
    pub unreachable: bool,
}

/// The remote facts of `repo` by its opened authority system; `None` under local authority and
/// before a system is opened.
pub(crate) fn remote_facts_of(repo: &ProjectRepo) -> Option<RemoteFacts> {
    let system = repo.opened_authority()?;
    let at = match system.provenance(READ_NAMESPACE) {
        Provenance::Live => return None,
        Provenance::Remote { at } => Some(at),
        Provenance::Cache { at } => at,
    };
    Some(RemoteFacts {
        at,
        unreachable: system.remote_unreachable().is_some(),
    })
}

/// A read of the remote ledgers of `repo` from `since`; `None` when its system keeps none here.
pub(crate) fn read_ledgers_of(
    repo: &ProjectRepo,
    since: UnixSeconds,
) -> Option<Task<Result<LedgerRead, StateError>>> {
    match repo.opened_authority()?.shared() {
        SharedWrites::Remote(state) => Some(state.read_ledgers(since)),
        SharedWrites::InTransaction => None,
    }
}

/// The model's remote reads: the last good one, the error of the last failed one, and the one in
/// flight.
#[derive(Default)]
pub(crate) struct RemoteReads {
    pub last: Option<LedgerRead>,
    pub error: Option<String>,
    started: usize,
    reading: Option<Task<()>>,
}

impl RunnersModel {
    /// Starts a read of the project's remote ledgers, dropping one in flight; a project that
    /// keeps none reads nothing.
    pub fn read_remote(&mut self, cx: &mut Context<Self>) {
        let since = UnixSeconds::try_from(self.since_ms().div_euclid(1000)).unwrap_or(0);
        let Some(task) = self.source.read_ledgers(since, cx) else {
            return;
        };
        self.remote.started += 1;
        self.remote.reading = Some(cx.spawn(async move |this, cx| {
            let read = task.await;
            this.update(cx, |this, cx| {
                match read {
                    Ok(read) => {
                        this.remote.last = Some(read);
                        this.remote.error = None;
                    }
                    // The previous read is kept; the header shows why this one failed.
                    Err(error) => this.remote.error = Some(format!("ledger read failed: {error}")),
                }
                this.remote.reading = None;
                this.request_redraw(cx);
            })
            .ok();
        }));
    }

    /// How many remote reads the model started.
    pub fn remote_reads(&self) -> usize {
        self.remote.started
    }

    /// Whether a remote read is in flight.
    pub fn remote_reading(&self) -> bool {
        self.remote.reading.is_some()
    }
}

/// The one hook: it sends the refreshed project's id to the main thread of the app that made it,
/// and does nothing more.
struct ReadAfterRefresh {
    sender: mpsc::UnboundedSender<String>,
}

impl AfterRefresh for ReadAfterRefresh {
    fn name(&self) -> &str {
        "read the runners chart's remote ledgers"
    }

    fn after_refresh(&self, project_id: &str, _: &RefreshReport) {
        // A dead receiver means the app is gone; there is nobody to tell.
        self.sender.unbounded_send(project_id.to_string()).ok();
    }
}

/// The receiver of the refreshed project ids, owned by the app.
struct RefreshReceiver(#[allow(dead_code)] Task<()>);

impl Global for RefreshReceiver {}

/// Registers the hook in the project hooks the engine installed, and this app's receiver, once
/// per app.
pub(crate) fn init(cx: &mut App) {
    if cx.has_global::<RefreshReceiver>() {
        return;
    }
    let (sender, mut receiver) = mpsc::unbounded::<String>();
    if let Some(hooks) = bongos_project_repo::project_hooks(cx) {
        hooks
            .after_refresh
            .push(Arc::new(ReadAfterRefresh { sender }));
    }
    let task = cx.spawn(async move |cx| {
        while let Some(project_id) = receiver.next().await {
            cx.update(|cx| refreshed(&project_id, cx));
        }
    });
    cx.set_global(RefreshReceiver(task));
}

/// Starts a read in the model of every live buffer of this app whose project is `project_id`.
/// Tests call it directly, so that no other app in the process sees their refresh.
pub(crate) fn refreshed(project_id: &str, cx: &mut App) {
    for model in RunnersBuffers::live_models(cx) {
        let matches = model.read(cx).source.project_id().as_deref() == Some(project_id);
        if matches {
            model.update(cx, |model, cx| model.read_remote(cx));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bongos_project_repo::ProjectHooks;
    use gpui::TestAppContext;

    fn hook() -> (ReadAfterRefresh, mpsc::UnboundedReceiver<String>) {
        let (sender, receiver) = mpsc::unbounded();
        (ReadAfterRefresh { sender }, receiver)
    }

    fn report() -> RefreshReport {
        RefreshReport {
            changed: Vec::new(),
            at: None,
        }
    }

    #[test]
    fn a_refresh_reaches_only_the_receiver_of_its_own_hook() {
        let (first, mut first_receiver) = hook();
        let (second, mut second_receiver) = hook();

        first.after_refresh("alpha", &report());
        assert_eq!(first_receiver.try_recv().ok().as_deref(), Some("alpha"));
        assert!(second_receiver.try_recv().is_err(), "nothing was sent");

        second.after_refresh("beta", &report());
        second.after_refresh("gamma", &report());
        assert_eq!(second_receiver.try_recv().ok().as_deref(), Some("beta"));
        assert_eq!(second_receiver.try_recv().ok().as_deref(), Some("gamma"));
        assert!(first_receiver.try_recv().is_err(), "nothing was sent");
    }

    #[test]
    fn a_hook_whose_receiver_is_gone_ignores_the_refresh() {
        let (dead, receiver) = hook();
        let (live, mut live_receiver) = hook();
        drop(receiver);
        dead.after_refresh("alpha", &report());
        live.after_refresh("alpha", &report());
        assert_eq!(live_receiver.try_recv().ok().as_deref(), Some("alpha"));
    }

    #[gpui::test]
    fn each_app_registers_one_hook_in_its_own_hooks_once(
        cx_a: &mut TestAppContext,
        cx_b: &mut TestAppContext,
    ) {
        let hooks_a = Arc::new(ProjectHooks::new());
        let hooks_b = Arc::new(ProjectHooks::new());
        for (cx, hooks) in [(&mut *cx_a, &hooks_a), (&mut *cx_b, &hooks_b)] {
            cx.update(|cx| {
                bongos_project_repo::set_project_hooks(hooks.clone(), cx);
                init(cx);
                init(cx);
            });
        }
        assert_eq!(hooks_a.after_refresh.len(), 1);
        assert_eq!(hooks_b.after_refresh.len(), 1);
    }
}

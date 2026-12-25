//! A workflow step's push onto a queue.
//!
//! [`PoolsQueuePush`] implements [`QueuePushSink`] over the project's [`Queues`]: one push through
//! [`Queues::push_shared_folding`], the push every other caller makes. The queue's declaration, the
//! field check, the secret check and the links are checked there, a queue that declares `dedupe`
//! folds a duplicate into the item already on it, and a remote queue is written with the same swap
//! and retry. Nothing is skipped for a step: a refusal is the reason the push gave, unchanged.
//!
//! Known limitation: a [`StepPush`] carries no project, so the queue is found through the single
//! open project that declares it. When no open project or more than one declares the queue, the
//! push is refused with the reason `app_queues` gives.

use std::rc::Rc;

use bongos_workflow::WorkflowsSettings;
use bongos_workflow::project_writes::{
    QueuePushSink, StepPush, StepPushReceipt, StepPushRefusal, clear_queue_push_sink,
    queue_push_sink, set_queue_push_sink,
};
use gpui::{App, Task};
use settings::Settings as _;

use crate::flaky_queue::{FlakyQueuesFor, app_queues};
use crate::queue_links::{Links, given_scope};

/// Pushes the items of workflow steps onto queues.
pub struct PoolsQueuePush {
    queues: FlakyQueuesFor,
}

impl PoolsQueuePush {
    /// A push sink over the queues `queues` gives for a queue name.
    pub fn new(queues: FlakyQueuesFor) -> PoolsQueuePush {
        PoolsQueuePush { queues }
    }

    /// The sink of this app: the queues of the one open project that declares the queue.
    pub fn for_app() -> PoolsQueuePush {
        PoolsQueuePush::new(Rc::new(app_queues))
    }
}

/// Makes the app's workflow steps push through [`PoolsQueuePush::for_app`] while
/// `workflows.project_writes` is true, and sets no sink while it is false: a push is then refused
/// "project writes are off". Called again on every settings change.
#[allow(clippy::arc_with_non_send_sync)] // the sink is a foreground global, shared as `Arc<dyn>`
pub fn follow_project_writes(cx: &mut App) {
    let on = WorkflowsSettings::try_get(cx).is_some_and(|settings| settings.project_writes);
    let set = queue_push_sink(cx).is_some();
    if on && !set {
        set_queue_push_sink(std::sync::Arc::new(PoolsQueuePush::for_app()), cx);
    } else if !on && set {
        clear_queue_push_sink(cx);
    }
}

fn refused(reason: impl ToString) -> StepPushRefusal {
    StepPushRefusal::Refused {
        reason: reason.to_string(),
    }
}

impl QueuePushSink for PoolsQueuePush {
    fn push(
        &self,
        request: StepPush,
        cx: &mut App,
    ) -> Task<Result<StepPushReceipt, StepPushRefusal>> {
        let queues = match (self.queues)(&request.queue, cx) {
            Ok(queues) => queues,
            Err(reason) => return Task::ready(Err(refused(reason))),
        };
        cx.foreground_executor().spawn(async move {
            let links = Links {
                scope: given_scope(&request.areas, &request.paths),
                areas: request.areas,
                paths: request.paths,
                before: request.before,
                after: request.after,
                stopped: false,
            };
            let pushed = queues
                .push_shared_folding(
                    &request.queue,
                    request.fields,
                    // A step's `unattended` is a plain flag, so `true` is the item's own choice
                    // and `false` states none: the queue's own default stands.
                    request.unattended.then_some(true),
                    links,
                    &request.by,
                )
                .await
                .map_err(refused)?;
            let item = format!("{}#{}", pushed.item.queue, pushed.item.seq);
            Ok(if pushed.folded {
                StepPushReceipt::Folded { item }
            } else {
                StepPushReceipt::Added { item }
            })
        })
    }
}

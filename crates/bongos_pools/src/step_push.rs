//! A workflow step's push onto a queue.
//!
//! [`PoolsQueuePush`] implements [`QueuePushSink`] over the project's [`Queues`]: one push through
//! [`Queues::push_shared_folding`], the push every other caller makes. The queue's declaration, the
//! field check, the secret check and the links are checked there, a queue that declares `dedupe`
//! folds a duplicate into the item already on it, and a remote queue is written with the same swap
//! and retry. Nothing is skipped for a step: a refusal is the reason the push gave, unchanged.

use std::rc::Rc;

use bongos_workflow::project_writes::{
    QueuePushSink, StepPush, StepPushReceipt, StepPushRefusal, set_queue_push_sink,
};
use gpui::{App, Task};

use crate::flaky_queue::{FlakyQueuesFor, app_queues};
use crate::queue_links::Links;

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

/// Makes the app's workflow steps push through [`PoolsQueuePush::for_app`].
#[allow(clippy::arc_with_non_send_sync)] // the sink is a foreground global, shared as `Arc<dyn>`
pub fn install(cx: &mut App) {
    set_queue_push_sink(std::sync::Arc::new(PoolsQueuePush::for_app()), cx);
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
                before: request.before,
                after: request.after,
                stopped: false,
            };
            let pushed = queues
                .push_shared_folding(
                    &request.queue,
                    request.fields,
                    // A step's plain `false` is no choice: the queue's own default stands.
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

//! The shipped `queue-push` program node: pushes one item onto a queue of the project through the
//! queue push sink ([`crate::project_writes`]).
//!
//! `with` keys, all expanded (`{{inputs.x}}`, `{{nodes.n.f}}`): `queue` (the queue's name),
//! `fields` (a table of text values, the item's fields) and the optional lists `before` and
//! `after` of `queue#seq` links to items the new one precedes or follows, and the optional lists
//! `areas` (area tags) and `paths` (path globs or files) the item's change touches.
//!
//! The result carries `item` (the item's reference) and `duplicate`: true when the push folded
//! into an item already on the queue. A refusal fails the try with `QueuePushRefused`; the queue
//! and the reason are in the detail. With no sink set (`workflows.project_writes` off) the try
//! fails "project writes are off".
//!
//! On a hosted job (a write filter is set, [`crate::project_writes::write_filter`]) a push while
//! project writes are on but no sink is set is refused [`POOLS_OFF`], naming `pools.enabled`; and
//! a refusal names the queue's fields by name only: each field's value reads `<field NAME>`, each
//! `before`/`after` link reads `<link N>`, and the detail is scrubbed through the filter's `text`.
//! When a link was given the sink's reason is dropped for "a link was refused", since it can name
//! a task a link resolved to.
//!
//! [`push`] is the one path the built-in and the engine's [`WorkflowEngine::push_queue_item`]
//! share: it names who pushed ([`pushed_by`]), hands the request to the sink and maps the receipt.
//!
//! [`WorkflowEngine::push_queue_item`]: crate::engine::WorkflowEngine::push_queue_item

use std::collections::BTreeMap;
use std::sync::Arc;

use bongos_workflow_model::{Failure, FailureReason, NodeKey};
use futures::StreamExt as _;
use futures::channel::oneshot;
use gpui::{App, Task};
use serde_json::{Value, json};
use settings::Settings as _;

use crate::builtin_nodes::{BuiltinNode, BuiltinNodes, BuiltinStart};
use crate::builtin_run::{Tries, binding, failure, invalid, node_with};
use crate::dispatch_program::expand_with;
use crate::project_writes::{
    POOLS_OFF, StepPush, StepPushReceipt, push_queue_item, queue_push_sink, replace_names,
    write_filter,
};
use crate::runtime::Finish;

/// The `use` name of the node.
pub const QUEUE_PUSH_USE: &str = bongos_workflow_model::validate::QUEUE_PUSH;

/// One item a try asks to push.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushRequest {
    pub run: String,
    pub workflow: String,
    pub key: NodeKey,
    /// Whether the run is unattended.
    pub unattended: bool,
    pub queue: String,
    pub fields: BTreeMap<String, String>,
    pub before: Vec<String>,
    pub after: Vec<String>,
    pub areas: Vec<String>,
    pub paths: Vec<String>,
}

/// What a push did: the item's reference, and whether it folded into an item already queued.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushOutcome {
    pub item: String,
    pub duplicate: bool,
}

impl PushOutcome {
    /// The node's result.
    pub fn result(&self) -> Value {
        json!({ "item": self.item, "duplicate": self.duplicate })
    }
}

/// Who a push is recorded as made by: `workflow <name> run <id> step <node>`.
pub fn pushed_by(workflow: &str, run: &str, key: &NodeKey) -> String {
    format!("workflow {workflow} run {run} step {}", key.node)
}

/// Pushes the item through the sink. A refusal is a failure of the node.
pub fn push(request: PushRequest, cx: &mut App) -> Task<Result<PushOutcome, Failure>> {
    let PushRequest {
        run,
        workflow,
        key,
        unattended,
        queue,
        fields,
        before,
        after,
        areas,
        paths,
    } = request;
    let by = pushed_by(&workflow, &run, &key);
    let filter = write_filter(cx);
    // What a refusal shows of the fields and links on a hosted job: the fields' names and the
    // links' places (`<link N>`, `before` then `after`, from 1), never their values.
    let labels: Vec<(String, String)> = fields
        .iter()
        .map(|(name, value)| (value.clone(), format!("<field {name}>")))
        .chain(
            before
                .iter()
                .chain(after.iter())
                .enumerate()
                .flat_map(|(index, link)| {
                    let label = format!("<link {}>", index + 1);
                    [
                        (link.clone(), label.clone()),
                        (link.trim().to_string(), label),
                    ]
                }),
        )
        .collect();
    let hosted_links = filter.is_some() && !(before.is_empty() && after.is_empty());
    let shown = move |detail: String| match &filter {
        Some(filter) => filter.text(&replace_names(&detail, &labels)),
        None => detail,
    };
    if shown_pools_off(cx) {
        return Task::ready(Err(failure(
            FailureReason::QueuePushRefused,
            &key,
            shown(format!("{queue}: {POOLS_OFF}")),
        )));
    }
    let pushing = push_queue_item(
        StepPush {
            queue: queue.clone(),
            fields,
            before,
            after,
            areas,
            paths,
            unattended,
            by,
        },
        cx,
    );
    cx.spawn(async move |_| match pushing.await {
        Ok(StepPushReceipt::Added { item }) => Ok(PushOutcome {
            item,
            duplicate: false,
        }),
        Ok(StepPushReceipt::Folded { item }) => Ok(PushOutcome {
            item,
            duplicate: true,
        }),
        Err(refusal) => {
            // The sink's text can name a task a link resolved to by its graph name, which no
            // relabeling of the link as written catches: with links on a hosted job it is dropped.
            let detail = if hosted_links {
                format!("{queue}: a link was refused")
            } else {
                format!("{queue}: {}", refusal.reason())
            };
            Err(failure(
                FailureReason::QueuePushRefused,
                &key,
                shown(detail),
            ))
        }
    })
}

/// Whether a push is refused [`POOLS_OFF`]: on a hosted job (a write filter is set) with project
/// writes on and no queue sink, which the pools set only while `pools.enabled` is on. A desktop
/// push with no sink keeps the refusal "project writes are off".
fn shown_pools_off(cx: &App) -> bool {
    write_filter(cx).is_some()
        && queue_push_sink(cx).is_none()
        && crate::WorkflowsSettings::try_get(cx).is_some_and(|settings| settings.project_writes)
}

/// One push the built-in asks the app to make.
pub struct PushJob {
    pub request: PushRequest,
    pub reply: oneshot::Sender<Result<PushOutcome, Failure>>,
}

/// Hands a job to whoever runs it on the app's thread.
pub type Submit = Arc<dyn Fn(PushJob) + Send + Sync>;

/// Registers the `queue-push` built-in. Its jobs run on the app's thread, in order.
pub fn register(cx: &mut App) {
    let (sender, mut receiver) = futures::channel::mpsc::unbounded::<PushJob>();
    let submit: Submit = Arc::new(move |job| {
        sender.unbounded_send(job).ok();
    });
    BuiltinNodes::register(QUEUE_PUSH_USE, Arc::new(QueuePushNode::new(submit)), cx);
    cx.spawn(async move |cx| {
        while let Some(job) = receiver.next().await {
            let task = cx.update(|cx| handle(job, cx));
            task.await;
        }
    })
    .detach();
}

/// Runs one job and replies with its outcome.
pub fn handle(job: PushJob, cx: &mut App) -> Task<()> {
    let PushJob { request, reply } = job;
    let pushing = push(request, cx);
    cx.spawn(async move |_| {
        reply.send(pushing.await).ok();
    })
}

/// The `queue-push` built-in.
pub struct QueuePushNode {
    submit: Submit,
    tries: Tries,
}

impl QueuePushNode {
    pub fn new(submit: Submit) -> Self {
        Self {
            submit,
            tries: Tries::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn wait_finished(&self, count: usize) -> Vec<Finish> {
        self.tries.wait_for(count)
    }

    fn plan(start: &BuiltinStart<'_>) -> Result<PushRequest, Failure> {
        let key = start.key;
        let binding = binding(start)?;
        let mut scope = crate::task_link::prompt_scope(&binding.inputs);
        crate::dispatch_agent::add_results(
            &mut scope,
            start.state,
            start.binding.map(|binding| binding.attempt_dir.as_path()),
        );
        let with = expand_with(node_with(start)?, &scope, true)
            .map_err(|error| invalid(key, format!("`with` cannot be expanded: {error}")))?;
        let queue = with
            .get("queue")
            .ok_or_else(|| invalid(key, "`with.queue` is required"))?
            .as_str()
            .map(str::trim)
            .filter(|queue| !queue.is_empty())
            .ok_or_else(|| invalid(key, "`with.queue` must be the name of a queue"))?
            .to_string();
        let fields = match with.get("fields") {
            None => BTreeMap::new(),
            Some(toml::Value::Table(table)) => table
                .iter()
                .map(|(name, value)| {
                    value
                        .as_str()
                        .map(|text| (name.clone(), text.to_string()))
                        .ok_or_else(|| invalid(key, format!("`with.fields.{name}` must be text")))
                })
                .collect::<Result<_, _>>()?,
            Some(_) => return Err(invalid(key, "`with.fields` must be a table of text")),
        };
        let links = |name: &str| -> Result<Vec<String>, Failure> {
            match with.get(name) {
                None => Ok(Vec::new()),
                Some(toml::Value::Array(items)) => items
                    .iter()
                    .map(|item| {
                        item.as_str().map(str::to_string).ok_or_else(|| {
                            invalid(key, format!("`with.{name}` must be a list of text"))
                        })
                    })
                    .collect(),
                Some(_) => Err(invalid(
                    key,
                    format!("`with.{name}` must be a list of text"),
                )),
            }
        };
        Ok(PushRequest {
            run: start.run.to_string(),
            workflow: binding.workflow.clone(),
            key: key.clone(),
            unattended: start.facts.unattended,
            queue,
            fields,
            before: links("before")?,
            after: links("after")?,
            areas: links("areas")?,
            paths: links("paths")?,
        })
    }
}

impl BuiltinNode for QueuePushNode {
    fn start(&self, start: BuiltinStart<'_>) -> Result<(), Failure> {
        let request = Self::plan(&start)?;
        let submit = self.submit.clone();
        let id = (start.run.to_string(), start.key.clone(), start.try_number);
        self.tries.spawn(id, move |_, _| {
            let key = request.key.clone();
            let (reply, answer) = oneshot::channel();
            submit(PushJob { request, reply });
            let outcome = futures::executor::block_on(answer).map_err(|_| {
                failure(
                    FailureReason::ServiceUnavailable,
                    &key,
                    "the item could not be handed to the app",
                )
            })??;
            Ok::<Value, Failure>(outcome.result())
        })
    }

    fn poll(&self) -> Vec<Finish> {
        self.tries.poll()
    }

    fn stop(&self, tries: &[(String, NodeKey)]) {
        self.tries.stop(tries);
    }
}

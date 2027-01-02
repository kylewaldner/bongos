//! The commands of `bongos pool`, `bongos queue` and `bongos trigger` as the writer serves them:
//! the extension commands `pool`, `queue` and `trigger` of the engine host, which the command line
//! and a window send with `EngineAccess::extension(namespace, payload)`. The payload names its
//! command in `verb`; each handler runs in the process that holds the project's writer, so a
//! push is in the store (and `queue list` shows it) the moment the push's answer is sent.
//!
//! - `pool`: `status` (the holds and waiters of the project's and the machine's pools, document
//!   [`POOLS_SCHEMA`]) and `release` (a hold released by hand).
//! - `queue`: `push`, `list` (document [`QUEUE_ITEMS_SCHEMA`]), `requeue` and `close`.
//! - `trigger`: `fire` (by hand, or with `scheduled` at the latest slot of the effective schedule
//!   within the tolerance; with no such slot the call is recorded in the trigger's history as
//!   "scheduled firing outside its slot" and nothing fires), `list` (document
//!   [`TRIGGERS_SCHEMA`]) and `record_result`.
//!
//! The `by` a command writes is the person's name when the peer may speak for a person (a window of
//! this executable, which sends the name in `person`), else `cli`. These are labels, not
//! approvals: nothing here decides anything by them.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail};
use bongos_engine_host::{HostCommands, MOVING_REFUSAL};
use bongos_lanes::hosted_write_filter::{ItemScrubSlot, item_scrub, item_scrub_slot};
use bongos_lanes_model::{PickGraph, from_work_tree, short_run};
use bongos_pools_model::{Action, Item, ItemStanding, ItemState, On, PoolTable, TriggerDecl};
use bongos_project_repo::{AuthoritySystem, PeerIdentity, ProjectRepositorySettings, StateWriter};
use bongos_project_repo_model::layout::PROJECT_FILE;
use bongos_work_engine::WorkStore;
use bongos_work_engine::project_repos::OpenProjectRepos;
use gpui::{App, Task};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use settings::Settings as _;

use crate::broker::PoolBroker;
use crate::queue_links::{Links, TasksSource, given_scope};
use crate::queues::{QueueBook, Queues, QueuesParts, RemoteQueues, state_name, system_clock};
use crate::scope_facts::ChecksSource;
use crate::triggers::{FireOutcome, Firing, TriggerRecord, Triggers, TriggersCommand, stamp};
use crate::{PoolsSettings, QueuesSettings, queue_book, trigger_book};

/// The namespace of the pools' host commands.
pub const POOL_NAMESPACE: &str = "pool";

/// The namespace of the queues' host commands.
pub const QUEUE_NAMESPACE: &str = "queue";

/// The schema `pool status --json` names.
pub const POOLS_SCHEMA: &str = "pools-status 1";

/// The schema `queue list --json` names.
pub const QUEUE_ITEMS_SCHEMA: &str = "queue-items 1";

/// The schema `trigger list --json` names.
pub const TRIGGERS_SCHEMA: &str = "triggers 1";

/// The text of the refusal while `pools.enabled` is off.
pub const POOLS_OFF: &str = "pools are off (pools.enabled)";

/// The `by` of a command that did not come from a window.
pub const CLI_BY: &str = "cli";

/// The commands of the `pool` namespace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verb", rename_all = "snake_case")]
pub enum PoolCommand {
    Status,
    /// Releases hold `hold` (`pool#ticket`, as the status names it) by hand; host command only.
    Release {
        hold: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        person: Option<String>,
    },
}

/// The commands of the `queue` namespace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verb", rename_all = "snake_case")]
pub enum QueueCommand {
    Push {
        queue: String,
        #[serde(default)]
        fields: BTreeMap<String, String>,
        /// The item's own unattended choice: a bool, or `"on"` or `"off"`.
        #[serde(default, deserialize_with = "on_off")]
        unattended: Option<bool>,
        /// What the item comes before: item references, task ids or task folder slugs.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        before: Vec<String>,
        /// What the item comes after.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        after: Vec<String>,
        /// Area tags the item touches: it waits on a started task group with a leaf in one of
        /// them (`--areas a,b`).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        areas: Vec<String>,
        /// Path globs the item touches (`--paths 'crates/foo/**'`, comma separated): it waits on
        /// a started task group that changed a file one matches. Hosted passes do not check them.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        paths: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        person: Option<String>,
    },
    /// Adds links to an item already in a queue: the one `reference` names, or the one the run
    /// `own` holds. Exactly one of the two is given.
    Link {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reference: Option<String>,
        /// The id of the run whose claimed item is linked.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        own: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        before: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        after: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        person: Option<String>,
    },
    List {
        #[serde(default)]
        queue: Option<String>,
        /// Only the items in this state (`open`, `claimed`, `done`, `exhausted`, `closed`).
        #[serde(default)]
        state: Option<String>,
    },
    Requeue {
        /// `<queue>#<seq>`, or an item id.
        item: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        person: Option<String>,
    },
    Close {
        item: String,
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        person: Option<String>,
    },
}

/// Reads an unattended choice written as a bool or as `on`/`off`.
fn on_off<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OnOff {
        Bool(bool),
        Text(String),
    }
    match Option::<OnOff>::deserialize(deserializer)? {
        None => Ok(None),
        Some(OnOff::Bool(value)) => Ok(Some(value)),
        Some(OnOff::Text(text)) => match text.as_str() {
            "on" => Ok(Some(true)),
            "off" => Ok(Some(false)),
            other => Err(serde::de::Error::custom(format!(
                "unattended is on or off, not {other}"
            ))),
        },
    }
}

/// Who a command is by: the person it names when the sender may speak for one, else `cli`.
pub fn by_of(person: Option<&str>, may_attest: bool) -> String {
    match person {
        Some(name) if may_attest && !name.trim().is_empty() => name.to_string(),
        _ => CLI_BY.to_string(),
    }
}

fn message(text: impl Into<String>) -> Value {
    json!({ "message": text.into() })
}

/// An item as its document shows it: its fields as stored, and `ref`, which the commands take.
fn item_json(item: &Item) -> Result<Value> {
    let mut value = serde_json::to_value(item)?;
    value["ref"] = json!(format!("{}#{}", item.queue, item.seq));
    Ok(value)
}

/// What the links of the queue items say about one item: what it waits on, the tasks it holds
/// back, and its link notes. The one source of the text the command line and the queue view show.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemReasons {
    /// Each reason the item waits, as `after Parser rework`.
    pub waits: Vec<String>,
    /// The names of the tasks the item holds back.
    pub holds: Vec<String>,
    /// The texts of the item's link notes, oldest first.
    pub notes: Vec<String>,
}

impl ItemReasons {
    /// The reasons as one text, none when there is nothing to say: the waits joined by `; `, the
    /// held tasks (`before: Parser rework (held)`) and the last link note.
    pub fn text(&self) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        if !self.waits.is_empty() {
            parts.push(self.waits.join("; "));
        }
        if !self.holds.is_empty() {
            let held: Vec<String> = self
                .holds
                .iter()
                .map(|task| format!("{task} (held)"))
                .collect();
            parts.push(format!("before: {}", held.join(", ")));
        }
        if let Some(note) = self.notes.last() {
            parts.push(format!("note: {note}"));
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join("  "))
        }
    }

    /// The reasons a `queue-items 1` item carries (none for a document without them).
    pub fn from_json(item: &Value) -> Self {
        let strings = |key: &str| -> Vec<String> {
            item[key]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|text| text.as_str().map(str::to_string))
                .collect()
        };
        Self {
            waits: strings("waits"),
            holds: strings("holds"),
            notes: strings("notes"),
        }
    }
}

/// The reasons of every item of `items` (all queues of a project) over `graph`, by item id.
pub fn item_reasons(graph: &PickGraph, items: &[Item]) -> BTreeMap<String, ItemReasons> {
    let facts = bongos_lanes::GraphFacts::new(graph);
    let plan = bongos_lanes::queue_plan(graph, items);
    let mut reasons: BTreeMap<String, ItemReasons> = items
        .iter()
        .map(|item| {
            let waits = match plan.items.get(&item.id) {
                Some(ItemStanding::Waits(waits)) => waits.iter().map(ToString::to_string).collect(),
                _ => Vec::new(),
            };
            let notes = item
                .link_notes
                .iter()
                .map(|note| note.text.clone())
                .collect();
            (
                item.id.clone(),
                ItemReasons {
                    waits,
                    holds: Vec::new(),
                    notes,
                },
            )
        })
        .collect();
    for (task, holds) in &plan.holds {
        let name = bongos_pools_model::links::TaskFacts::name(&facts, task)
            .unwrap_or_else(|| task.clone());
        for hold in holds {
            if let Some(reasons) = reasons.get_mut(&hold.item)
                && !reasons.holds.contains(&name)
            {
                reasons.holds.push(name.clone());
            }
        }
    }
    reasons
}

/// The `queue-items 1` document of `items`, as filtered by `queue` and `state`.
pub fn queue_items_doc(
    project: &str,
    items: &[Item],
    queue: Option<&str>,
    state: Option<&str>,
) -> Result<Value> {
    queue_items_doc_with(project, items, queue, state, None, &chrono::Utc, None)
}

/// [`queue_items_doc`] with the reasons of the items, which add to each item `before`, `after`
/// (empty lists when it has no links), `waits`, `holds`, `notes` and, when there is something to
/// say, `text`. With no reasons the document is as [`queue_items_doc`] makes it.
///
/// With `retry_rounds` (the scheduled rounds the settings allow, while retries are on) an item's
/// retry text ([`Item::retry_text`], with times in `zone`) follows its healing text in `text`, and
/// its `healing` object gains `retry_text` (the record's own `retry` holds the state itself).
pub fn queue_items_doc_with<Tz: chrono::TimeZone>(
    project: &str,
    items: &[Item],
    queue: Option<&str>,
    state: Option<&str>,
    reasons: Option<&BTreeMap<String, ItemReasons>>,
    zone: &Tz,
    retry_rounds: Option<u32>,
) -> Result<Value>
where
    Tz::Offset: std::fmt::Display,
{
    let shown = items
        .iter()
        .filter(|item| queue.is_none_or(|queue| item.queue == queue))
        .filter(|item| state.is_none_or(|state| state_name(item.state) == state))
        .map(|item| {
            let mut value = item_json(item)?;
            if let Some(reasons) = reasons {
                let own = reasons.get(&item.id).cloned().unwrap_or_default();
                value["before"] = value.get("before").cloned().unwrap_or_else(|| json!([]));
                value["after"] = value.get("after").cloned().unwrap_or_else(|| json!([]));
                value["waits"] = json!(own.waits);
                value["holds"] = json!(own.holds);
                value["notes"] = json!(own.notes);
                if let Some(text) = own.text() {
                    value["text"] = json!(text);
                }
            }
            if let Some(healing) = item.healing_text() {
                let text = match value.get("text").and_then(Value::as_str) {
                    Some(text) => format!("{text}  {healing}"),
                    None => healing,
                };
                value["text"] = json!(text);
            }
            if let Some(retry) = retry_rounds.and_then(|rounds| item.retry_text(zone, rounds)) {
                let text = match value.get("text").and_then(Value::as_str) {
                    Some(text) => format!("{text}  {retry}"),
                    None => retry.clone(),
                };
                value["text"] = json!(text);
                value["healing"]["retry_text"] = json!(retry);
            }
            Ok(value)
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(json!({
        "schema": QUEUE_ITEMS_SCHEMA,
        "project": project,
        "queue": queue,
        "state": state,
        "items": shown,
    }))
}

/// The states `queue list --state` takes.
const STATES: [ItemState; 5] = [
    ItemState::Open,
    ItemState::Claimed,
    ItemState::Done,
    ItemState::Exhausted,
    ItemState::Closed,
];

/// Refuses a `--state` that names no state.
pub fn check_state(state: Option<&str>) -> Result<()> {
    match state {
        Some(state) if !STATES.iter().any(|known| state_name(*known) == state) => {
            let known: Vec<&str> = STATES.iter().map(|state| state_name(*state)).collect();
            bail!("{state} is not an item state ({})", known.join(", "))
        }
        _ => Ok(()),
    }
}

/// Runs one command of the `queue` namespace over `queues`; `may_attest` says whether the sender
/// may speak for a person.
/// What a push answers.
fn pushed_reply(item: &Item) -> Result<Value> {
    let mut reply = message(format!("pushed item {}#{}", item.queue, item.seq));
    reply["item"] = item_json(item)?;
    Ok(reply)
}

/// What a link answers.
fn linked_reply(item: &Item) -> Result<Value> {
    let mut reply = message(format!("linked item {}#{}", item.queue, item.seq));
    reply["item"] = item_json(item)?;
    Ok(reply)
}

/// The item a `link` names: its reference or the run it is claimed by, never both or neither.
enum LinkTarget {
    Reference(String),
    Own(String),
}

fn link_target(reference: Option<String>, own: Option<String>) -> Result<LinkTarget> {
    match (reference, own) {
        (Some(reference), None) => Ok(LinkTarget::Reference(reference)),
        (None, Some(run)) => Ok(LinkTarget::Own(run)),
        (Some(_), Some(_)) => bail!("name the item or the run that holds it, not both"),
        (None, None) => bail!("name the item to link, or the run that holds it"),
    }
}

/// What `queue list` answers: the items of `plan_items` (a remote authority's record, read fresh)
/// or else those of this process's store. With links on and a task graph, the items carry their
/// reasons, planned over `plan_items` or else every item of the project.
pub(crate) fn list_reply(
    queues: &Queues,
    queue: Option<String>,
    state: Option<String>,
    plan_items: Option<&[Item]>,
) -> Result<Value> {
    check_state(state.as_deref())?;
    let retry_rounds = queues.retry_rounds();
    // Under a remote authority the items are the record's, read fresh; this process's own store
    // holds none of them.
    let items = match (plan_items, &queue) {
        (Some(record), queue) => record
            .iter()
            .filter(|item| queue.as_ref().is_none_or(|queue| &item.queue == queue))
            .cloned()
            .collect(),
        (None, Some(queue)) => queues.items(queue)?,
        (None, None) => queues.all_items()?,
    };
    let reasons = match queues.task_graph().filter(|_| queues.links_on()) {
        Some(graph) => Some(match plan_items {
            Some(plan_items) => item_reasons(&graph, plan_items),
            None => item_reasons(&graph, &queues.all_items()?),
        }),
        None => None,
    };
    let doc = queue_items_doc_with(
        queues.project(),
        &items,
        None,
        state.as_deref(),
        reasons.as_ref(),
        &chrono::Local,
        retry_rounds,
    )?;
    let mut reply = json!({ "message": format!("{} items", doc["items"].as_array().map_or(0, Vec::len)), "items": doc });
    if let Some(rounds) = retry_rounds {
        reply["retry_rounds"] = json!(rounds);
    }
    Ok(reply)
}

pub fn queue_reply(queues: &Queues, command: QueueCommand, may_attest: bool) -> Result<Value> {
    match command {
        QueueCommand::Push {
            queue,
            fields,
            unattended,
            before,
            after,
            areas,
            paths,
            person,
        } => {
            let by = by_of(person.as_deref(), may_attest);
            let item = queues
                .push(
                    &queue,
                    fields,
                    unattended,
                    Links {
                        scope: given_scope(&areas, &paths),
                        before,
                        after,
                        stopped: false,
                        areas,
                        paths,
                    },
                    &by,
                )
                .map_err(|refused| anyhow!("{refused}"))?;
            pushed_reply(&item)
        }
        QueueCommand::Link {
            reference,
            own,
            before,
            after,
            person,
        } => {
            let by = by_of(person.as_deref(), may_attest);
            let links = Links {
                before,
                after,
                stopped: false,
                ..Links::default()
            };
            let item = match link_target(reference, own)? {
                LinkTarget::Reference(reference) => queues.link(&reference, links, &by),
                LinkTarget::Own(run) => queues.link_own(&run, links, &by),
            }
            .map_err(|refused| anyhow!("{refused}"))?;
            linked_reply(&item)
        }
        QueueCommand::List { queue, state } => list_reply(queues, queue, state, None),
        QueueCommand::Requeue { item, person } => {
            let by = by_of(person.as_deref(), may_attest);
            let (queue, seq) = queues.find_item(&item)?;
            let item = queues.requeue(&queue, seq, &by)?;
            let mut reply = message(format!("item {queue}#{seq} is open again"));
            reply["item"] = item_json(&item)?;
            Ok(reply)
        }
        QueueCommand::Close {
            item,
            reason,
            person,
        } => {
            let by = by_of(person.as_deref(), may_attest);
            if reason.trim().is_empty() {
                bail!("say why the item is closed (--reason)");
            }
            let (queue, seq) = queues.find_item(&item)?;
            closed_reply(&queues.close(&queue, seq, &by, &reason)?)
        }
    }
}

fn closed_reply(item: &Item) -> Result<Value> {
    let mut reply = message(format!("item {}#{} is closed", item.queue, item.seq));
    reply["item"] = item_json(item)?;
    Ok(reply)
}

/// The `pools-status 1` document of a project's pools: each pool of the two tables with its holds
/// (each named `pool#ticket`, which `release` takes) and its waiters in line.
pub fn pools_doc(project: &str, project_table: &PoolTable, machine_table: &PoolTable) -> Value {
    let mut pools = Vec::new();
    for (scope, table) in [("project", project_table), ("machine", machine_table)] {
        for (name, pool) in &table.pools {
            let holds: Vec<Value> = pool
                .holds
                .iter()
                .map(|hold| {
                    json!({
                        "id": format!("{name}#{}", hold.ticket),
                        "holder": hold.holder.label.0,
                        "owner": hold.holder.path.owner.0,
                        "level": hold.holder.path.level,
                        "project": hold.holder.project,
                        "since": hold.since.0,
                        "need": hold.need,
                        "process": hold.holder.process.map(|process| process.pid),
                    })
                })
                .collect();
            let waiters: Vec<Value> = pool
                .waiters
                .iter()
                .enumerate()
                .map(|(index, waiter)| {
                    json!({
                        "position": index + 1,
                        "ticket": waiter.ticket,
                        "holder": waiter.holder.label.0,
                        "owner": waiter.holder.path.owner.0,
                        "project": waiter.holder.project,
                        "since": waiter.since.0,
                        "need": waiter.need,
                    })
                })
                .collect();
            pools.push(json!({
                "name": name,
                "scope": scope,
                "kind": pool.kind.word(),
                "size": pool.size,
                "guard": pool.guard,
                "holds": holds,
                "waiters": waiters,
            }));
        }
    }
    json!({ "schema": POOLS_SCHEMA, "project": project, "pools": pools })
}

/// Runs one command of the `pool` namespace over `broker`.
pub fn pool_reply(
    broker: &PoolBroker,
    command: PoolCommand,
    may_attest: bool,
) -> Result<Task<Result<Value>>> {
    match command {
        PoolCommand::Status => {
            let (project, machine) = broker.tables();
            let doc = pools_doc(&broker.project().id, &project, &machine);
            let count = doc["pools"].as_array().map_or(0, Vec::len);
            Ok(Task::ready(Ok(
                json!({ "message": format!("{count} pools"), "status": doc }),
            )))
        }
        PoolCommand::Release { hold, person } => {
            let by = by_of(person.as_deref(), may_attest);
            let releasing = broker.release_by_hand(&hold, &by)?;
            Ok(broker.foreground().spawn(async move {
                let holder = releasing.await?;
                Ok(message(format!(
                    "released {hold} (it was held by {holder})"
                )))
            }))
        }
    }
}

/// The `triggers 1` document of a project's triggers. `next` gives a timer trigger's next slot.
pub fn triggers_doc(
    project: &str,
    decls: &[TriggerDecl],
    records: &BTreeMap<String, TriggerRecord>,
    next: &dyn Fn(&TriggerDecl) -> Option<String>,
) -> Value {
    let triggers: Vec<Value> = decls
        .iter()
        .map(|decl| {
            let record = records.get(&decl.name).cloned().unwrap_or_default();
            let history: Vec<&crate::triggers::HistoryEntry> =
                record.history.iter().rev().take(5).rev().collect();
            json!({
                "name": decl.name,
                "title": decl.title,
                "on": on_json(&decl.on),
                "action": action_json(&decl.action),
                "unattended": decl.unattended,
                "next_slot": next(decl),
                "last_slot": record.last_slot,
                "last_fired": record.last_fired,
                "last_run": record.last_run,
                "last_result": record.last_result.as_ref().map(|result| result.text()),
                "firing": record.firing.is_some(),
                "history": history,
            })
        })
        .collect();
    json!({ "schema": TRIGGERS_SCHEMA, "project": project, "triggers": triggers })
}

fn on_json(on: &On) -> Value {
    match on {
        On::Timer(_) => json!({ "kind": "timer" }),
        On::Queue { queue, consume } => {
            json!({ "kind": "queue", "queue": queue, "consume": consume })
        }
        On::AllDone(_) => json!({ "kind": "all_done" }),
        On::TaskDone(task) => json!({ "kind": "task_done", "task": task }),
        On::RunEnded { workflow, result } => json!({
            "kind": "run_ended",
            "workflow": workflow,
            "result": format!("{result:?}").to_lowercase(),
        }),
        On::Push { repository, branch } => {
            json!({ "kind": "push", "repository": repository, "branch": branch })
        }
        On::Halt => json!({ "kind": "halt" }),
        On::Alert { watcher } => json!({ "kind": "alert", "watcher": watcher }),
    }
}

fn action_json(action: &Action) -> Value {
    match action {
        Action::Workflow { workflow, task, .. } => {
            json!({ "kind": "workflow", "workflow": workflow, "task": task })
        }
        Action::Push { queue, .. } => json!({ "kind": "push", "queue": queue }),
        Action::Dispatcher => json!({ "kind": "dispatcher" }),
    }
}

/// Runs one command of the `trigger` namespace over `triggers`.
pub fn trigger_reply(
    triggers: &Triggers,
    command: TriggersCommand,
    may_attest: bool,
    cx: &mut App,
) -> Result<Value> {
    match command {
        TriggersCommand::Fire {
            name,
            scheduled,
            person,
            inputs,
        } => {
            let decl = triggers
                .decl(&name)
                .ok_or_else(|| anyhow!("no trigger {name} is declared"))?;
            let firing = if scheduled {
                if !matches!(decl.on, On::Timer(_)) {
                    bail!("trigger {name} has no timer");
                }
                match triggers.scheduled_slot(&name) {
                    Some(slot) => Firing::Scheduled { slot },
                    None => {
                        triggers.note_outside_slot(&name)?;
                        return Ok(json!({
                            "message": format!("{name}: {}; nothing fired", crate::OUTSIDE_SLOT),
                            "outcome": "outside_slot",
                        }));
                    }
                }
            } else {
                Firing::Manual {
                    by: by_of(person.as_deref(), may_attest),
                }
            };
            // Stored inputs are checked before the claim, so a refused one records nothing.
            if let Some(inputs) = &inputs {
                crate::triggers::stored_overrides(&decl, inputs).map_err(anyhow::Error::msg)?;
            }
            let with = crate::triggers::FireWith {
                inputs,
                ..Default::default()
            };
            fired_reply(&name, triggers.fire_with(&name, firing, with, cx))
        }
        TriggersCommand::List => {
            let writer = triggers
                .writer()
                .context("this process no longer writes the project")?;
            let records: BTreeMap<String, TriggerRecord> = writer
                .read(crate::triggers::read_all_records)?
                .into_iter()
                .collect();
            let decls = triggers.decls();
            let doc = triggers_doc(triggers.project(), &decls, &records, &|decl| {
                triggers.next_slot(&decl.name).map(|slot| stamp(&slot))
            });
            Ok(json!({ "message": format!("{} triggers", decls.len()), "triggers": doc }))
        }
        TriggersCommand::RecordResult(record) => {
            let recorded = triggers.record_result(&record.name, &record.run, &record.result)?;
            Ok(json!({
                "message": if recorded { "recorded" } else { "no such firing" },
                "recorded": recorded,
            }))
        }
    }
}

/// What a firing answers: a refused or failed one is a refusal of the writer, the others say what
/// they did.
fn fired_reply(name: &str, outcome: FireOutcome) -> Result<Value> {
    Ok(match outcome {
        FireOutcome::Refused { why } | FireOutcome::Failed { why } => bail!("{name}: {why}"),
        FireOutcome::Claimed { run } => json!({
            "message": format!("{name}: firing, run {}", short_run(&run)),
            "outcome": "claimed",
            "run": run,
        }),
        FireOutcome::Duplicate => json!({
            "message": format!("{name}: that slot fired already"),
            "outcome": "duplicate",
        }),
        FireOutcome::Skipped { why } => json!({
            "message": format!("{name}: skipped: {why}"),
            "outcome": "skipped",
            "why": why,
        }),
        FireOutcome::NothingToTake => json!({
            "message": format!("{name}: nothing to take now"),
            "outcome": "nothing_to_take",
        }),
    })
}

fn pools_enabled(cx: &App) -> Result<()> {
    if PoolsSettings::try_get(cx).is_some_and(|settings| settings.enabled) {
        Ok(())
    } else {
        bail!(POOLS_OFF)
    }
}

fn parse<C: serde::de::DeserializeOwned>(payload: Value, what: &str) -> Result<C> {
    serde_json::from_value(payload).map_err(|error| anyhow!("reading the {what} command: {error}"))
}

/// The project the command being served is for: the one the host dispatches it for, else the only
/// project this process holds a writer of.
fn serving_project(cx: &App) -> Result<String> {
    if let Some(project) = HostCommands::dispatching_project(cx) {
        return Ok(project);
    }
    let mut writers = OpenProjectRepos::listed(cx)
        .into_iter()
        .map(|loaded| loaded.repo().clone())
        .filter(|repo| repo.state().and_then(|state| state.writer()).is_some());
    match (writers.next(), writers.next()) {
        (Some(repo), None) => Ok(repo.location().id.clone()),
        _ => bail!("open exactly one project repository to serve this command"),
    }
}

fn writer_of(project: &str, cx: &App) -> Result<Arc<StateWriter>> {
    OpenProjectRepos::listed(cx)
        .into_iter()
        .map(|loaded| loaded.repo().clone())
        .find(|repo| repo.location().id == project)
        .and_then(|repo| repo.state().and_then(|state| state.writer()).cloned())
        .ok_or_else(|| anyhow!("this process does not hold the writer of project {project}"))
}

/// The opened authority of `project`, when this process opened one.
fn opened_authority(project: &str, cx: &App) -> Option<Arc<dyn AuthoritySystem>> {
    OpenProjectRepos::listed(cx)
        .into_iter()
        .map(|loaded| loaded.repo().clone())
        .find(|repo| repo.location().id == project)
        .and_then(|repo| repo.opened_authority())
}

/// Waits for the first refresh of `system` and the adoption it started, as the `github` verbs do
/// before their first write: a host started for this command refuses a remote write until then.
pub(crate) async fn settle(system: Option<Arc<dyn AuthoritySystem>>) -> Result<()> {
    if let Some(system) = system {
        system
            .refresh()
            .await
            .context("refreshing the project's shared state")?;
        system.settled().await;
    }
    Ok(())
}

fn handle_pool(payload: Value, peer: &PeerIdentity, cx: &mut App) -> Result<Task<Result<Value>>> {
    pools_enabled(cx)?;
    let command: PoolCommand = parse(payload, "pool")?;
    let project = serving_project(cx)?;
    // The pools open a moment after the writer starts: a command that comes first is asked again.
    let broker = crate::pools_for_checks(cx)
        .and_then(|brokers| brokers.broker(&project))
        .ok_or_else(|| anyhow!(MOVING_REFUSAL))?;
    pool_reply(&broker, command, peer.may_attest_person())
}

/// The pick graph of `project` now, from the work store's snapshot; `None` when none is open.
fn task_graph(project: &str, cx: &App) -> Option<Arc<PickGraph>> {
    let tree = WorkStore::global(cx)?.read(cx).snapshot()?;
    from_work_tree(&tree, project, &bongos_lanes::live_facts(&tree, cx)).map(Arc::new)
}

/// The text of `project`'s `project.toml` in the definitions its pools run from (the verified
/// commit's pinned copy), read on each call, for the check declarations the scope facts read;
/// `None` while the project's pools are not open or have no definitions.
fn checks_source(project: &str, cx: &App) -> Option<ChecksSource> {
    let (definitions, pin) = crate::pools_for_checks(cx)?
        .broker(project)?
        .pinned_definitions()?;
    Some(project_file_source(definitions, pin))
}

/// A checks source reading `definitions/project.toml` on each call, holding `pin` (what keeps
/// that copy of the definitions on disk) as long as it lives. A file that cannot be read gives
/// `None`.
pub(crate) fn project_file_source(
    definitions: PathBuf,
    pin: Option<Arc<dyn std::any::Any + Send + Sync>>,
) -> ChecksSource {
    Arc::new(move || {
        let _kept = &pin;
        std::fs::read_to_string(definitions.join(PROJECT_FILE)).ok()
    })
}

/// The queues of `project` as this process writes them (its writer, its remote authority, the
/// links setting, the task graph now and the project's check declarations), for the fix-queue
/// sink; `None` while the pools are off or the queues are not read in yet.
pub(crate) fn queues_of(project: &str, cx: &App) -> Option<Queues> {
    let book = queue_book(cx)?;
    let writer = writer_of(project, cx).ok()?;
    if !book.is_set(project) {
        return None;
    }
    let secret_patterns = ProjectRepositorySettings::try_get(cx)
        .map(|settings| settings.secret_patterns.clone())
        .unwrap_or_default();
    let remote = cx
        .try_global::<RemoteQueues>()
        .and_then(|remotes| remotes.get(project));
    let links_on = QueuesSettings::try_get(cx).is_some_and(|settings| settings.links);
    let fix_scope_on = QueuesSettings::try_get(cx).is_some_and(|settings| settings.fix_scope);
    let tasks = task_graph(project, cx);
    Some(
        Queues::new(QueuesParts {
            project: project.to_string(),
            writer,
            book,
            secret_patterns,
            item_scrub: item_scrub(cx),
            now: system_clock(),
        })
        .with_remote(remote)
        .with_links(links_on)
        .with_fix_scope(fix_scope_on)
        .with_tasks(tasks.map(|graph| -> TasksSource { Arc::new(move || Some(graph.clone())) }))
        .with_checks(checks_source(project, cx)),
    )
}

/// Where the heal budget of `project` reads its queues from, made now from this process's writer,
/// the queue book, the secret patterns, the links setting and (when `tasks`) the task graph; on
/// every call it looks the project's remote authority up again (so an authority opened or closed
/// since is the one written to) and answers `None` while the queues are not read in yet. `None`
/// now while the pools are off or this process does not hold the writer.
pub(crate) fn queues_source(
    project: &str,
    tasks: bool,
    cx: &mut App,
) -> Option<crate::self_healing::QueuesSource> {
    let book = queue_book(cx)?;
    let writer = writer_of(project, cx).ok()?;
    let secret_patterns = ProjectRepositorySettings::try_get(cx)
        .map(|settings| settings.secret_patterns.clone())
        .unwrap_or_default();
    let remotes = cx.try_global::<RemoteQueues>().cloned();
    // The slot, not what it holds now: a source made before `install` scrubs from then on.
    let scrub_slot = item_scrub_slot(cx);
    let links_on = QueuesSettings::try_get(cx).is_some_and(|settings| settings.links);
    let fix_scope_on = QueuesSettings::try_get(cx).is_some_and(|settings| settings.fix_scope);
    let graph = tasks.then(|| task_graph(project, cx)).flatten();
    let checks = checks_source(project, cx);
    Some(source_over(SourceParts {
        project: project.to_string(),
        writer,
        book,
        secret_patterns,
        remotes,
        links_on,
        fix_scope_on,
        graph,
        checks,
        scrub_slot,
    }))
}

/// What [`source_over`] makes queues from.
pub(crate) struct SourceParts {
    pub(crate) project: String,
    pub(crate) writer: Arc<StateWriter>,
    pub(crate) book: QueueBook,
    pub(crate) secret_patterns: Vec<String>,
    pub(crate) remotes: Option<RemoteQueues>,
    pub(crate) links_on: bool,
    pub(crate) fix_scope_on: bool,
    pub(crate) graph: Option<Arc<PickGraph>>,
    /// The project's check declarations, as of when the source was made.
    pub(crate) checks: Option<ChecksSource>,
    /// The slot of the item scrub, read on each call: a source made before the scrub is set
    /// scrubs from then on.
    pub(crate) scrub_slot: ItemScrubSlot,
}

/// The queues source over `parts`: each call makes fresh queues (see [`queues_source`]).
pub(crate) fn source_over(parts: SourceParts) -> crate::self_healing::QueuesSource {
    let SourceParts {
        project,
        writer,
        book,
        secret_patterns,
        remotes,
        links_on,
        fix_scope_on,
        graph,
        checks,
        scrub_slot,
    } = parts;
    Arc::new(move || {
        if !book.is_set(&project) {
            return None;
        }
        let remote = remotes.as_ref().and_then(|remotes| remotes.get(&project));
        let tasks = graph
            .clone()
            .map(|graph| -> TasksSource { Arc::new(move || Some(graph.clone())) });
        Some(
            Queues::new(QueuesParts {
                project: project.clone(),
                writer: writer.clone(),
                book: book.clone(),
                secret_patterns: secret_patterns.clone(),
                // Read once for each queues this source makes.
                item_scrub: scrub_slot.get(),
                now: system_clock(),
            })
            .with_remote(remote)
            .with_links(links_on)
            .with_fix_scope(fix_scope_on)
            .with_tasks(tasks)
            .with_checks(checks.clone()),
        )
    })
}

fn handle_queue(payload: Value, peer: &PeerIdentity, cx: &mut App) -> Result<Task<Result<Value>>> {
    pools_enabled(cx)?;
    let command: QueueCommand = parse(payload, "queue")?;
    let project = serving_project(cx)?;
    let book = queue_book(cx).ok_or_else(|| anyhow!(POOLS_OFF))?;
    // The queues are read in a moment after the writer starts: a command that comes first is
    // asked again.
    let writer = writer_of(&project, cx).map_err(|_| anyhow!(MOVING_REFUSAL))?;
    if !book.is_set(&project) {
        bail!(MOVING_REFUSAL);
    }
    let secret_patterns = ProjectRepositorySettings::try_get(cx)
        .map(|settings| settings.secret_patterns.clone())
        .unwrap_or_default();
    // Under a remote authority a push goes to the remote queue, which takes a swap to wait for.
    let remote = cx
        .try_global::<RemoteQueues>()
        .and_then(|remotes| remotes.get(&project));
    // The task graph as of this command, for the links that name tasks; only read when the
    // command has links.
    let links_on = QueuesSettings::try_get(cx).is_some_and(|settings| settings.links);
    let fix_scope_on = QueuesSettings::try_get(cx).is_some_and(|settings| settings.fix_scope);
    let tasks = match &command {
        QueueCommand::Push { before, after, .. } | QueueCommand::Link { before, after, .. }
            if !before.is_empty() || !after.is_empty() =>
        {
            task_graph(&project, cx)
        }
        // A list shows what the links make items wait on, which needs the graph.
        QueueCommand::List { .. } if links_on => task_graph(&project, cx),
        _ => None,
    };
    let declared: Vec<String> = book
        .queues(&project)
        .iter()
        .map(|decl| decl.name.clone())
        .collect();
    // A write to the remote queue waits for the authority's first refresh and adoption.
    let authority = remote
        .is_some()
        .then(|| opened_authority(&project, cx))
        .flatten();
    let checks = checks_source(&project, cx);
    let queues = Queues::new(QueuesParts {
        project,
        writer,
        book,
        secret_patterns,
        item_scrub: item_scrub(cx),
        now: system_clock(),
    })
    .with_remote(remote.clone())
    .with_links(links_on)
    .with_fix_scope(fix_scope_on)
    .with_tasks(tasks.map(|graph| -> TasksSource { Arc::new(move || Some(graph.clone())) }))
    .with_checks(checks);
    let may_attest = peer.may_attest_person();
    match command {
        QueueCommand::Push {
            queue,
            fields,
            unattended,
            before,
            after,
            areas,
            paths,
            person,
        } if remote.is_some() => {
            let by = by_of(person.as_deref(), may_attest);
            Ok(cx.foreground_executor().spawn(async move {
                settle(authority).await?;
                let item = queues
                    .push_shared(
                        &queue,
                        fields,
                        unattended,
                        Links {
                            scope: given_scope(&areas, &paths),
                            before,
                            after,
                            stopped: false,
                            areas,
                            paths,
                        },
                        &by,
                    )
                    .await
                    .map_err(|refused| anyhow!("{refused}"))?;
                pushed_reply(&item)
            }))
        }
        QueueCommand::Link {
            reference,
            own,
            before,
            after,
            person,
        } if remote.is_some() => {
            let by = by_of(person.as_deref(), may_attest);
            let target = link_target(reference, own)?;
            Ok(cx.foreground_executor().spawn(async move {
                settle(authority).await?;
                let links = Links {
                    before,
                    after,
                    stopped: false,
                    ..Links::default()
                };
                let item = match target {
                    LinkTarget::Reference(reference) => {
                        queues.link_shared(&reference, links, &by).await
                    }
                    LinkTarget::Own(run) => queues.link_own_shared(&run, links, &by).await,
                }
                .map_err(|refused| anyhow!("{refused}"))?;
                linked_reply(&item)
            }))
        }
        // Under a remote authority the item is closed on the record, a swap to wait for.
        QueueCommand::Close {
            item,
            reason,
            person,
        } if remote.is_some() => {
            let by = by_of(person.as_deref(), may_attest);
            if reason.trim().is_empty() {
                bail!("say why the item is closed (--reason)");
            }
            Ok(cx.foreground_executor().spawn(async move {
                settle(authority).await?;
                let (queue, seq) = queues.find_item(&item)?;
                closed_reply(&queues.close_shared(&queue, seq, &by, &reason).await?)
            }))
        }
        // Under a remote authority the item is reopened on the record, a swap to wait for.
        QueueCommand::Requeue { item, person } if remote.is_some() => {
            let by = by_of(person.as_deref(), may_attest);
            Ok(cx.foreground_executor().spawn(async move {
                settle(authority).await?;
                let (queue, seq) = queues.find_item(&item)?;
                let item = queues.requeue_shared(&queue, seq, &by).await?;
                let mut reply = message(format!("item {queue}#{seq} is open again"));
                reply["item"] = item_json(&item)?;
                Ok(reply)
            }))
        }
        // Under a remote authority the list is the record's: one view per queue, and with a queue
        // that cannot be read, this store's items.
        QueueCommand::List { queue, state } if remote.is_some() => {
            Ok(cx.foreground_executor().spawn(async move {
                let mut record: Vec<Item> = Vec::new();
                let mut complete = true;
                if let Some(store) = &remote {
                    for name in &declared {
                        match store.view(name).await {
                            Ok(view) => record.extend(view.items.into_iter().map(|view| view.item)),
                            Err(error) => {
                                log::error!(
                                    "queues: reading queue {name} for its links: {error:#}"
                                );
                                complete = false;
                            }
                        }
                    }
                }
                list_reply(&queues, queue, state, complete.then_some(record.as_slice()))
            }))
        }
        command => Ok(ready(queue_reply(&queues, command, may_attest))),
    }
}

fn handle_trigger(payload: Value, peer: &PeerIdentity, cx: &mut App) -> Result<Value> {
    pools_enabled(cx)?;
    let command: TriggersCommand = parse(payload, "trigger")?;
    let project = serving_project(cx)?;
    let triggers = trigger_book(cx)
        .and_then(|book| book.get(&project))
        // The triggers start a moment after the writer: a command that comes first is asked again.
        .ok_or_else(|| anyhow!(MOVING_REFUSAL))?;
    trigger_reply(&triggers, command, peer.may_attest_person(), cx)
}

fn ready(answer: Result<Value>) -> Task<Result<Value>> {
    Task::ready(answer)
}

/// Serves the `pool`, `queue` and `trigger` commands in this process's writer.
pub fn register(cx: &mut App) {
    HostCommands::register(
        POOL_NAMESPACE,
        Rc::new(|payload, peer, cx| match handle_pool(payload, peer, cx) {
            Ok(task) => task,
            Err(error) => ready(Err(error)),
        }),
        cx,
    );
    HostCommands::register(
        QUEUE_NAMESPACE,
        Rc::new(|payload, peer, cx| match handle_queue(payload, peer, cx) {
            Ok(task) => task,
            Err(error) => ready(Err(error)),
        }),
        cx,
    );
    HostCommands::register(
        crate::TRIGGERS_COMMANDS,
        Rc::new(|payload, peer, cx| ready(handle_trigger(payload, peer, cx))),
        cx,
    );
}

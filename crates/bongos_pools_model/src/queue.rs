//! Queue items: the record each item keeps in the `queues` namespace of the project's state
//! store, the keys it is kept under (so a prefix scan returns push order), the check of a push's
//! fields against the queue's declaration, a lane kind's `pulls` entries, the inputs an item gives
//! its job, and the unattended choice of an item's run.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::decl::{FieldType, QueueDecl};
use crate::retry::{EnvironmentEnd, Retry};

/// The `kv` namespace the items are kept in.
pub const QUEUES_NAMESPACE: &str = "queues";

/// The refusal of a push whose fields match a secret pattern.
pub const NO_SECRET: &str = "item fields hold no secret";

/// The prefix of every item of `queue`: `item/<queue>/`.
pub fn item_prefix(queue: &str) -> String {
    format!("item/{queue}/")
}

/// The key of item `seq` of `queue`: `item/<queue>/<seq, 20 digits>`.
pub fn item_key(queue: &str, seq: u64) -> String {
    format!("item/{queue}/{seq:020}")
}

/// The key of the last sequence number given in `queue`: `seq/<queue>`.
pub fn seq_key(queue: &str) -> String {
    format!("seq/{queue}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemState {
    Open,
    Claimed,
    /// A successful job.
    Done,
    /// The attempts ran out.
    Exhausted,
    /// A person closed it.
    Closed,
}

/// Who holds an item's claim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimBy {
    /// The lane, by its id (`build-1`).
    Lane(String),
    /// A trigger that consumes the queue, by name.
    Trigger(String),
    /// A heal of the item's stop, by the engine that began it: the heal's own end settles the
    /// item or gives it back, so no lane, trigger or reconcile settles this claim.
    Heal(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub by: ClaimBy,
    /// The run id reserved for the item's job.
    pub run: String,
    pub since: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    pub attempt: u32,
    pub run: String,
    pub reason: String,
    pub at: String,
}

/// Who did something to an item, and when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    pub by: String,
    pub at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ended {
    pub by: String,
    pub at: String,
    pub why: String,
}

/// A start of the item's job that was refused; pulls skip the item until it is cleared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemRefusal {
    pub reason: String,
    pub at: String,
    /// The workflow whose start was refused: a run of it that ends clears the refusal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
}

/// One queue item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    /// A UUID v7.
    pub id: String,
    pub queue: String,
    pub seq: u64,
    /// The text of each field, by name.
    #[serde(default)]
    pub fields: BTreeMap<String, String>,
    pub state: ItemState,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<Claim>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<Failure>,
    pub pushed: Stamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<Ended>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unattended: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<ItemRefusal>,
    /// Links to tasks or items this one comes before: they may not start until it is done.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub before: Vec<Link>,
    /// Links to tasks or items this one comes after: they must be done before its job starts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<Link>,
    /// The latest notes about link changes, oldest first, at most `MAX_LINK_NOTES`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub link_notes: Vec<LinkNote>,
    /// Self-healing state: the stops the item's work met and who must look at it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub healing: Option<Healing>,
    /// Area tags the item's change touches; an in-flight group with one in common holds it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub areas: Vec<String>,
    /// Path globs or files the item's change touches.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// Where the item's scope note came from, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<crate::scope::ScopeSource>,
}

/// The self-healing record of an item.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Healing {
    /// The stops, newest last.
    #[serde(default)]
    pub stops: Vec<StopEntry>,
    #[serde(default)]
    pub count: u32,
    #[serde(default)]
    pub depth: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// Set when only a person may take the item: no pull or repair run takes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person: Option<String>,
    #[serde(default)]
    pub heals: u32,
    /// The attempts its environment ended, newest last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub environment: Vec<EnvironmentEnd>,
    /// How many attempts its environment ended; never trimmed.
    #[serde(default, skip_serializing_if = "crate::retry::is_zero")]
    pub environment_count: u32,
    /// The retry state once the item exhausted its attempts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<Retry>,
    /// The task branch a run left behind for the item's fix to continue on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<TaskBranch>,
    /// The base fix the item stands for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<BaseFix>,
    /// The task whose counted retry this item waits on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub awaits_retry: Option<String>,
}

/// The branch a task's run left on origin, and how the run ended.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TaskBranch {
    #[serde(default)]
    pub task: String,
    /// The task branch on origin.
    #[serde(default)]
    pub branch: String,
    /// The branch it was based on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// The tip of the branch when the run ended.
    #[serde(default)]
    pub tip: String,
    /// The commit the give-back snapshot wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<String>,
    /// The node whose failure ended the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    #[serde(default)]
    pub run: String,
    /// Why the last result was discarded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discarded: Option<String>,
}

/// A fix of a base branch that tasks met red.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BaseFix {
    #[serde(default)]
    pub base: String,
    #[serde(default)]
    pub check: String,
    #[serde(default)]
    pub test: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The tasks it met, newest last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<String>,
}

impl Healing {
    /// The text `queue list` and the queue view show for the record: the last stop's run and
    /// evidence with the stop count, `repair of <subject>` for a repair item, and `a person must
    /// act: <why>` for an item only a person may take. None for a record that says nothing.
    pub fn text(&self) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        if self.count > 0 || !self.stops.is_empty() {
            let count = self.count.max(self.stops.len() as u32);
            let stops = if count == 1 {
                "1 stop".to_string()
            } else {
                format!("{count} stops")
            };
            let mut head = String::new();
            if let Some(last) = self.stops.last() {
                head.push_str(&format!("run {}", last.run));
                if let Some(evidence) = last.evidence.as_deref().filter(|text| !text.is_empty()) {
                    head.push_str(&format!(
                        ", {}",
                        evidence.lines().next().unwrap_or_default()
                    ));
                }
                head.push_str(", ");
            }
            parts.push(format!("{head}{stops}"));
        }
        if self.depth >= 2
            && let Some(subject) = &self.subject
        {
            parts.push(format!("repair of {subject}"));
        }
        if let Some(why) = &self.person {
            parts.push(format!("a person must act: {why}"));
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join("; "))
        }
    }
}

/// One stop of an item's work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopEntry {
    pub run: String,
    pub task: String,
    pub at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

/// How many link notes an item keeps.
pub const MAX_LINK_NOTES: usize = 10;

/// What a link points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LinkKind {
    Task,
    Item,
}

/// A link from an item to a task or another item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    pub kind: LinkKind,
    /// A task id or an item id (a UUID v7).
    pub id: String,
    /// Display name only.
    pub name: String,
    /// A `before` task that had already started when it was linked.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub started: bool,
    /// Whether the linked work stopped.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stopped: bool,
    /// Who linked it and when.
    pub added: Stamp,
}

/// A note about a change to an item's links.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkNote {
    pub text: String,
    pub at: String,
}

impl Item {
    /// Appends a link note, keeping only the last `MAX_LINK_NOTES`.
    pub fn push_note(&mut self, text: impl Into<String>, at: impl Into<String>) {
        self.link_notes.push(LinkNote {
            text: text.into(),
            at: at.into(),
        });
        let extra = self.link_notes.len().saturating_sub(MAX_LINK_NOTES);
        self.link_notes.drain(..extra);
    }

    /// The key the item is kept under.
    pub fn key(&self) -> String {
        item_key(&self.queue, self.seq)
    }

    /// The task the item runs on: the text of the queue's `task_field`, when set and given.
    pub fn task<'a>(&'a self, queue: &QueueDecl) -> Option<&'a str> {
        let field = queue.task_field.as_deref()?;
        self.fields
            .get(field)
            .map(String::as_str)
            .filter(|task| !task.is_empty())
    }

    /// The text `queue list` and the queue view show for the item's self-healing record
    /// ([`Healing::text`]), led by the class and reason of its stop when its fields carry them
    /// (a filed stop's `class` and `reason`). `None` for an item with no record.
    pub fn healing_text(&self) -> Option<String> {
        let healing = self.healing.as_ref()?;
        let field = |name: &str| {
            self.fields
                .get(name)
                .map(String::as_str)
                .filter(|text| !text.is_empty())
        };
        let stop = match (field("class"), field("reason")) {
            (Some(class), Some(reason)) => Some(format!("{class}: {reason}")),
            (Some(only), None) | (None, Some(only)) => Some(only.to_string()),
            (None, None) => None,
        };
        match (stop, healing.text()) {
            (Some(stop), Some(text)) => Some(format!("{stop}; {text}")),
            (stop, text) => stop.or(text),
        }
    }

    /// The task of a healing item: its own task field, else the task of its branch record.
    pub fn heal_task(&self, queue: &QueueDecl) -> Option<String> {
        self.task(queue).map(str::to_string).or_else(|| {
            let branch = self.healing.as_ref()?.branch.as_ref()?;
            Some(branch.task.clone()).filter(|task| !task.is_empty())
        })
    }

    /// The words for the item's branch or base fix, or for its wait on a counted retry. The item
    /// does not carry its queue's `max_attempts`, so the caller gives it: the bound of a retry is
    /// the smaller of it and `branch_retries`. `None` when no branch, base or wait is set.
    pub fn branch_text(&self, branch_retries: u32, max_attempts: u32) -> Option<String> {
        let healing = self.healing.as_ref()?;
        let text = if let Some(branch) = &healing.branch
            && let Some(why) = &branch.discarded
        {
            let mut text = format!("fix result discarded: {why}");
            if let Some(snapshot) = branch.snapshot.as_deref().filter(|s| !s.is_empty()) {
                let short: String = snapshot.chars().take(7).collect();
                text.push_str(&format!(" ({short})"));
            }
            text
        } else if let Some(base) = &healing.base {
            let count = base.tasks.len();
            let tasks = if count == 1 {
                "1 task".to_string()
            } else {
                format!("{count} tasks")
            };
            format!("base fix of {} on {}, for {tasks}", base.test, base.base)
        } else if let Some(branch) = &healing.branch {
            let bound = max_attempts.min(branch_retries);
            let cause = match branch.node.as_deref().filter(|node| !node.is_empty()) {
                None => "a red gate".to_string(),
                Some(node) => {
                    let lower = node.to_lowercase();
                    if lower.starts_with("check") || lower.starts_with("test") {
                        "a red gate".to_string()
                    } else {
                        format!("a failed {node}")
                    }
                }
            };
            format!(
                "retry {} of {bound} on its branch after {cause}",
                self.attempts + 1
            )
        } else if healing.awaits_retry.is_some() {
            return Some("waits for the task's counted retry".to_string());
        } else {
            return None;
        };
        if healing.awaits_retry.is_some() {
            Some(format!("{text}; waits for the task's counted retry"))
        } else {
            Some(text)
        }
    }

    /// `waits for the base fix of <test>` for an item whose record is a base fix.
    pub fn base_wait_text(&self) -> Option<String> {
        let base = self.healing.as_ref()?.base.as_ref()?;
        Some(format!("waits for the base fix of {}", base.test))
    }

    /// The text `queue list` and the queue view show for the item's retry state
    /// ([`crate::retry::text`]), with the next round's time in `zone` and `retry_rounds` the
    /// scheduled rounds the settings allow. `None` for an item with no record or a record that
    /// says nothing of environment ends or retries.
    pub fn retry_text<Tz: chrono::TimeZone>(&self, zone: &Tz, retry_rounds: u32) -> Option<String>
    where
        Tz::Offset: std::fmt::Display,
    {
        crate::retry::text(self.healing.as_ref()?, self.state, zone, retry_rounds)
    }

    /// Whether a pull may take it: open, with no claim and no refused start.
    pub fn is_takeable(&self) -> bool {
        self.state == ItemState::Open
            && self.claim.is_none()
            && self.refused.is_none()
            && self
                .healing
                .as_ref()
                .is_none_or(|healing| healing.person.is_none())
    }

    /// Whether its claim is alive: claimed and holding a claim.
    pub fn is_claimed(&self) -> bool {
        self.state == ItemState::Claimed && self.claim.is_some()
    }
}

/// The oldest of `items` (given in push order) that a pull may take and that `eligible` accepts.
pub fn oldest_takeable<'a>(
    items: impl IntoIterator<Item = &'a Item>,
    mut eligible: impl FnMut(&Item) -> bool,
) -> Option<&'a Item> {
    items
        .into_iter()
        .find(|item| item.is_takeable() && eligible(item))
}

/// Checks the fields of a push against the declaration of its queue: every field is declared,
/// every field not optional is given, a number reads as a number, a bool as `true` or `false`,
/// and a task id names a task `task_exists` knows (one in master). The error says what is wrong.
pub fn check_fields(
    queue: &QueueDecl,
    fields: &BTreeMap<String, String>,
    task_exists: impl Fn(&str) -> bool,
) -> Result<(), String> {
    let name = &queue.name;
    for field in fields.keys() {
        if !queue.item.iter().any(|declared| &declared.name == field) {
            return Err(format!("queue `{name}` has no item field `{field}`"));
        }
    }
    for declared in &queue.item {
        let Some(text) = fields.get(&declared.name) else {
            if declared.optional {
                continue;
            }
            return Err(format!(
                "queue `{name}`: item field `{}` is required",
                declared.name
            ));
        };
        let field = &declared.name;
        match declared.ty {
            FieldType::Text => {}
            FieldType::Number => {
                if !text.trim().parse::<f64>().is_ok_and(f64::is_finite) {
                    return Err(format!(
                        "queue `{name}`: item field `{field}` is a number, not \"{text}\""
                    ));
                }
            }
            FieldType::Bool => {
                if text != "true" && text != "false" {
                    return Err(format!(
                        "queue `{name}`: item field `{field}` is true or false, not \"{text}\""
                    ));
                }
            }
            FieldType::Task => {
                if !task_exists(text) {
                    return Err(format!(
                        "queue `{name}`: item field `{field}` names task {text}, which is not in master"
                    ));
                }
            }
        }
    }
    Ok(())
}

/// The first field (by name) whose text `is_secret` matches.
pub fn secret_field(
    fields: &BTreeMap<String, String>,
    is_secret: impl Fn(&str) -> bool,
) -> Option<&str> {
    fields
        .iter()
        .find(|(_, text)| is_secret(text))
        .map(|(field, _)| field.as_str())
}

/// When a lane takes items of a `pulls` entry. An entry that names none takes them after the
/// picker, so the lane's own work comes first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    /// Before the picker: an item jumps ahead of the lane's normal work.
    BeforePicker,
    /// Only when the picker has nothing for the lane.
    AfterPicker,
}

/// One entry of a lane kind's `pulls`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullsEntry {
    pub line: usize,
    pub queue: String,
    pub priority: Priority,
    pub workflow: String,
    /// Workflow input name to its source, `item.<field>`.
    pub inputs: BTreeMap<String, String>,
    pub unattended: Option<bool>,
    pub repo: Option<String>,
    pub base: Option<String>,
    pub merge_into: Option<String>,
}

fn text_key(table: &toml::Table, key: &str) -> Result<Option<String>, String> {
    match table.get(key) {
        None => Ok(None),
        Some(toml::Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(format!("{key} of a pulls entry must be a string")),
    }
}

/// Reads one `pulls` entry, written at `line`.
pub fn parse_pulls_entry(value: &toml::Value, line: usize) -> Result<PullsEntry, String> {
    let Some(table) = value.as_table() else {
        return Err(
            "a pulls entry is a table like { queue = \"<queue>\", workflow = \"<workflow>\" }"
                .to_string(),
        );
    };
    let queue = text_key(table, "queue")?.ok_or("a pulls entry needs a queue")?;
    let workflow = text_key(table, "workflow")?.ok_or("a pulls entry needs a workflow")?;
    let priority = match text_key(table, "priority")?.as_deref() {
        Some("before_picker") => Priority::BeforePicker,
        Some("after_picker") => Priority::AfterPicker,
        Some(other) => {
            return Err(format!(
                "priority of a pulls entry is before_picker or after_picker, not \"{other}\""
            ));
        }
        None => Priority::AfterPicker,
    };
    let mut inputs = BTreeMap::new();
    match table.get("inputs") {
        None => {}
        Some(toml::Value::Table(given)) => {
            for (input, source) in given {
                let Some(source) = source.as_str() else {
                    return Err(format!("input {input} of a pulls entry must be a string"));
                };
                inputs.insert(input.clone(), source.to_string());
            }
        }
        Some(_) => return Err("inputs of a pulls entry must be a table".to_string()),
    }
    let unattended = match table.get("unattended") {
        None => None,
        Some(toml::Value::Boolean(value)) => Some(*value),
        Some(_) => return Err("unattended of a pulls entry must be true or false".to_string()),
    };
    Ok(PullsEntry {
        line,
        queue,
        priority,
        workflow,
        inputs,
        unattended,
        repo: text_key(table, "repo")?,
        base: text_key(table, "base")?,
        merge_into: text_key(table, "merge_into")?,
    })
}

/// The entries of a `pulls` value written at `line`: an array of entries, or one entry.
pub fn parse_pulls(value: &toml::Value, line: usize) -> Vec<Result<PullsEntry, String>> {
    match value {
        toml::Value::Array(entries) => entries
            .iter()
            .map(|entry| parse_pulls_entry(entry, line))
            .collect(),
        entry => vec![parse_pulls_entry(entry, line)],
    }
}

/// The inputs an item gives the job of `entry`, as the values the run starts with: each input
/// whose source is `item.<field>` takes the field's text (a missing optional field gives none).
/// An entry's inputs read item fields only (the `pool-references` check refuses any other
/// source), so any other source gives nothing.
pub fn item_inputs(entry: &PullsEntry, item: &Item) -> Vec<(String, String)> {
    entry
        .inputs
        .iter()
        .filter_map(|(input, source)| {
            let field = source.strip_prefix("item.")?;
            item.fields
                .get(field)
                .map(|text| (input.clone(), text.clone()))
        })
        .collect()
}

/// Where an unattended choice came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnattendedFrom {
    /// The override given to `lanes: start`.
    Start,
    /// The item, set at its push.
    Item,
    /// The lane kind's `pulls` entry.
    Pulls,
    /// The queue's declaration.
    Queue,
    /// The lane kind.
    Lane,
    /// The project's default.
    Project,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unattended {
    pub value: bool,
    pub from: UnattendedFrom,
}

/// What the queue side states, first that states it: the item, the `pulls` entry, the queue.
pub fn queue_unattended(
    item: Option<bool>,
    pulls: Option<bool>,
    queue: Option<bool>,
) -> Option<Unattended> {
    [
        (item, UnattendedFrom::Item),
        (pulls, UnattendedFrom::Pulls),
        (queue, UnattendedFrom::Queue),
    ]
    .into_iter()
    .find_map(|(value, from)| value.map(|value| Unattended { value, from }))
}

/// The unattended choice of an item's run, first that states it: the start's override, the
/// item, the `pulls` entry, the queue, the lane kind, then the project's default.
pub fn unattended_choice(
    start: Option<bool>,
    item: Option<bool>,
    pulls: Option<bool>,
    queue: Option<bool>,
    lane: Option<bool>,
    project: bool,
) -> Unattended {
    if let Some(value) = start {
        return Unattended {
            value,
            from: UnattendedFrom::Start,
        };
    }
    if let Some(stated) = queue_unattended(item, pulls, queue) {
        return stated;
    }
    match lane {
        Some(value) => Unattended {
            value,
            from: UnattendedFrom::Lane,
        },
        None => Unattended {
            value: project,
            from: UnattendedFrom::Project,
        },
    }
}

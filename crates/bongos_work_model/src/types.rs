use serde::{Deserialize, Serialize};

use crate::author::AuthorKind;

/// A TOML datetime (`2026-11-08T10:00:00Z`). It reads and writes as a native TOML datetime, not a
/// string, so the files stay as the design shows them.
pub type Timestamp = toml::value::Datetime;

/// The `id` of a task (`task.toml`).
pub type TaskId = String;

/// The only schema version this crate reads and writes.
pub const SCHEMA: u32 = 1;

/// Keys this crate does not know. Kept on read and written back, so a later feature's fields
/// survive this one's writes.
pub type Extra = toml::Table;

fn schema_one() -> u32 {
    SCHEMA
}

/// A new task id: a UUID v7, which sorts by creation time.
pub fn new_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

/// The current time as a [`Timestamp`], in UTC with second precision.
pub fn now() -> Timestamp {
    let text = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    // An RFC 3339 string with a `Z` offset is always a valid TOML datetime.
    text.parse().unwrap_or_else(|_| unreachable!("{text}"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    PrShip,
    PrMerge,
    Document,
    Spike,
    Babysit,
    Review,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    Open,
    Done,
    Cancelled,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Visibility {
    #[default]
    Shared,
    HumanOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TodoRole {
    ProducesBranch,
    Ships,
    /// The planning todo, whatever it is named.
    Plans,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TodoState {
    Open,
    Done,
    Skipped,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResultKind {
    Pr,
    Prs,
    Document,
    Link,
    Findings,
    Branch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResultState {
    Open,
    Approved,
    Merged,
    Closed,
}

/// How far a parent must get before a dependent task is unblocked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UnblockPoint {
    Review,
    Implemented,
    Merged,
}

/// An ordering edge, stored on the later sibling and naming the earlier one by slug.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Edge {
    pub task: String,
    pub unblock: UnblockPoint,
    #[serde(flatten)]
    pub extra: Extra,
}

fn unblock_merged() -> UnblockPoint {
    UnblockPoint::Merged
}

/// A dependency edge to a task anywhere in the project, stored on the dependent task and naming
/// the other task by id. In TOML: a `depends_on` list of tables, each with an `id` and an
/// `unblock` of `merged`, `review` or `implemented` (inline or as `[[depends_on]]` sections; both
/// read the same). An absent `unblock` reads as `merged`; keys this crate does not know are kept in `extra`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CrossEdge {
    pub id: String,
    #[serde(default = "unblock_merged")]
    pub unblock: UnblockPoint,
    #[serde(flatten)]
    pub extra: Extra,
}

/// Which targets an edge command may name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EdgeScope {
    /// Only tasks that share the parent of the task the edge is on.
    #[default]
    Siblings,
    /// Any task in the project.
    Project,
}

/// Key of the cross-task edge list in a task file's `extra`.
const DEPENDS_ON_KEY: &str = "depends_on";
/// Key of the list of task ids a task or todo says it is not a dependency of.
const NOT_A_DEPENDENCY_KEY: &str = "not_a_dependency";

/// Reads the `depends_on` list from `extra`. Entries that cannot be read as an edge (wrong types,
/// a missing `id`) are skipped, and a value that is not a list reads as empty; the raw key is not
/// touched.
pub fn read_depends_on(extra: &Extra) -> Vec<CrossEdge> {
    let Some(toml::Value::Array(items)) = extra.get(DEPENDS_ON_KEY) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| item.clone().try_into::<CrossEdge>().ok())
        .collect()
}

/// The ids named by the raw `depends_on` list, including entries that do not parse as an edge
/// (an unknown `unblock`, say) as long as they are tables with a string `id`.
pub fn read_depends_on_ids(extra: &Extra) -> Vec<String> {
    let Some(toml::Value::Array(items)) = extra.get(DEPENDS_ON_KEY) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| item.get("id")?.as_str().map(str::to_string))
        .collect()
}

/// Replaces the whole `depends_on` key in `extra` with `edges`; an empty list removes the key.
/// This is a replacement, not a merge: entries the getter skipped as unreadable are lost, so
/// call it only when the caller means to rewrite the list.
pub fn write_depends_on(extra: &mut Extra, edges: &[CrossEdge]) {
    if edges.is_empty() {
        extra.remove(DEPENDS_ON_KEY);
        return;
    }
    let items = edges
        .iter()
        .filter_map(|edge| toml::Value::try_from(edge).ok())
        .collect();
    extra.insert(DEPENDS_ON_KEY.to_string(), toml::Value::Array(items));
}

/// Reads the `not_a_dependency` list of task ids from `extra`, skipping entries that are not
/// strings; the raw key is not touched.
pub fn read_not_a_dependency(extra: &Extra) -> Vec<String> {
    let Some(toml::Value::Array(items)) = extra.get(NOT_A_DEPENDENCY_KEY) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| item.as_str().map(str::to_string))
        .collect()
}

/// Replaces the whole `not_a_dependency` key in `extra` with `ids`; an empty list removes the
/// key. Like [`write_depends_on`], unreadable entries in the old value are lost.
pub fn write_not_a_dependency(extra: &mut Extra, ids: &[String]) {
    if ids.is_empty() {
        extra.remove(NOT_A_DEPENDENCY_KEY);
        return;
    }
    let items = ids.iter().cloned().map(toml::Value::String).collect();
    extra.insert(NOT_A_DEPENDENCY_KEY.to_string(), toml::Value::Array(items));
}

impl TaskFile {
    /// The task's cross-task dependency edges; unreadable entries are skipped.
    pub fn depends_on(&self) -> Vec<CrossEdge> {
        read_depends_on(&self.extra)
    }

    /// The ids of the raw `depends_on` entries, readable or not.
    pub fn depends_on_ids(&self) -> Vec<String> {
        read_depends_on_ids(&self.extra)
    }

    /// Replaces the whole `depends_on` key; an empty list removes it. Unreadable entries in the
    /// old value are dropped.
    pub fn set_depends_on(&mut self, edges: &[CrossEdge]) {
        write_depends_on(&mut self.extra, edges);
    }

    /// Ids of tasks this task is marked as not depending on; non-string entries are skipped.
    pub fn not_a_dependency(&self) -> Vec<String> {
        read_not_a_dependency(&self.extra)
    }

    /// Replaces the whole `not_a_dependency` key; an empty list removes it.
    pub fn set_not_a_dependency(&mut self, ids: &[String]) {
        write_not_a_dependency(&mut self.extra, ids);
    }
}

impl Todo {
    /// Ids of tasks this todo is marked as not depending on; non-string entries are skipped.
    pub fn not_a_dependency(&self) -> Vec<String> {
        read_not_a_dependency(&self.extra)
    }

    /// Replaces the whole `not_a_dependency` key; an empty list removes it.
    pub fn set_not_a_dependency(&mut self, ids: &[String]) {
        write_not_a_dependency(&mut self.extra, ids);
    }
}

/// The sibling this task's branch is stacked on, by slug.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StackedOn {
    pub task: String,
    pub unblock: UnblockPoint,
    #[serde(flatten)]
    pub extra: Extra,
}

/// How a branch-owning group lands its branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LandingMode {
    Direct,
    PullRequest,
}

/// The `[group_branch]` table: a task that owns one branch for all of its children.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GroupBranch {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landing: Option<LandingMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landing_retries: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_when_behind: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub design_workflow: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_workflow: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

const LANDED_KEY: &str = "landed";

/// Where a leaf's work landed on a group branch: the branch, the commit and the time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Landed {
    pub into: String,
    pub commit: String,
    pub at: Timestamp,
}

impl TaskResult {
    /// The `landed` record kept in `extra`; `None` when absent or unreadable.
    pub fn landed(&self) -> Option<Landed> {
        let table = self.extra.get(LANDED_KEY)?.as_table()?;
        Some(Landed {
            into: table.get("into")?.as_str()?.to_string(),
            commit: table.get("commit")?.as_str()?.to_string(),
            at: table.get("at")?.as_datetime().copied()?,
        })
    }

    /// Sets or clears the `landed` record.
    pub fn set_landed(&mut self, landed: Option<Landed>) {
        let Some(landed) = landed else {
            self.extra.remove(LANDED_KEY);
            return;
        };
        let mut table = toml::Table::new();
        table.insert("into".to_string(), toml::Value::String(landed.into));
        table.insert("commit".to_string(), toml::Value::String(landed.commit));
        table.insert("at".to_string(), toml::Value::Datetime(landed.at));
        self.extra
            .insert(LANDED_KEY.to_string(), toml::Value::Table(table));
    }
}

/// The marker left when the owner ships a task while its parent is not yet in the state the
/// edge asks for.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ShipOverridden {
    pub at: Timestamp,
    pub parent_state: String,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Todo {
    /// A UUID v7. `None` only while reading a file written before todos had ids.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<TodoRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
    pub state: TodoState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<Timestamp>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TaskResult {
    pub kind: ResultKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<ResultState>,
    /// The PRs of a `prs` result: the set a `babysit` task watches.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub urls: Vec<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub at: Timestamp,
    /// `kyle`, `workflow:<name>`, `agent` or `tree-run`.
    pub by: String,
    pub event: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// How a proposal file was settled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProposalState {
    Applied,
    Rejected,
}

/// One `[[proposals]]` record of a task: a proposal file that was applied or rejected, with the
/// SHA-256 of its bytes (lowercase hex) at that moment.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProposalRecord {
    pub number: u32,
    pub state: ProposalState,
    pub at: Timestamp,
    /// The author's name.
    pub by: String,
    /// What kind of author wrote it. Absent in a record written before kinds were stored; read
    /// those through [`ProposalRecord::by_person`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by_kind: Option<ByKind>,
    pub hash: String,
    #[serde(flatten)]
    pub extra: Extra,
}

impl ProposalRecord {
    /// Whether a person applied it: its stored kind says so, or, for a record with no stored
    /// kind, its `by` is the name old records gave a person (`kyle`).
    pub fn by_person(&self) -> bool {
        match self.by_kind {
            Some(kind) => kind == ByKind::Person,
            None => self.by == "kyle",
        }
    }
}

/// The kind of an author as a record stores it. A person that was read back is still `person`: the
/// record only says what to show, it never proves who acted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ByKind {
    Person,
    Agent,
    Workflow,
    Healer,
    Unattributed,
}

impl From<AuthorKind> for ByKind {
    fn from(kind: AuthorKind) -> Self {
        match kind {
            AuthorKind::Person | AuthorKind::PersonClaimed => Self::Person,
            AuthorKind::Agent => Self::Agent,
            AuthorKind::Workflow => Self::Workflow,
            AuthorKind::Healer => Self::Healer,
            AuthorKind::Unattributed => Self::Unattributed,
        }
    }
}

/// How a linked task ended on the Linear side.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LinearCancel {
    Cancelled,
    Declined,
}

/// One `[[linear_state.offered]]` record: an applied proposal whose leaves were already offered
/// as tickets, with the SHA-256 (lowercase hex) of its file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LinearOffered {
    pub root: String,
    pub number: u32,
    pub hash: String,
    #[serde(flatten)]
    pub extra: Extra,
}

/// The `[linear_state]` table of a task: the record behind its `linear` identifier. Written only
/// on a task the Linear sync links; a task without it is not synced. A task with `linear` and
/// this table set is a synced link; a leaf with `pending_create` and no `linear` has a create in
/// flight and is not linked yet.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LinearState {
    /// Linear's issue UUID.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub issue_id: String,
    /// The issue's team.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub team_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// The last description read from Linear.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// When the started write to Linear was decided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_sent: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel: Option<LinearCancel>,
    /// A create in flight: its idempotency key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_create: Option<String>,
    /// Groups: dismissed suggestions, by identifier.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dismissed: Vec<String>,
    /// Groups: leaves declined for tickets, by task id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub declined: Vec<String>,
    /// Groups: applied proposals already offered.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub offered: Vec<LinearOffered>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// `task.toml`. A group task has no `todos`, `result`, `branch` or `worktree`; those stay empty
/// and are not written.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TaskFile {
    #[serde(default = "schema_one")]
    pub schema: u32,
    pub id: String,
    pub goal: String,
    pub kind: Kind,
    pub status: Status,
    pub created: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// Free text naming the kind of work the task is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_kind: Option<String>,
    /// Area tags of the task.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub areas: Vec<String>,
    /// The task's size in jobs; unset counts as 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u32>,
    /// The task's code repositories.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_is_ship: Option<bool>,
    #[serde(default)]
    pub default_visibility: Visibility,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linear: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rebase_ack_sha: Option<String>,
    /// The parent task this leaf is worked ahead of, while it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_ahead_parent: Option<TaskId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ship_overridden: Option<ShipOverridden>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<Edge>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stacked_on: Option<StackedOn>,
    /// Set on a group that owns one branch for its children.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_branch: Option<Box<GroupBranch>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub todos: Vec<Todo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<TaskResult>,
    /// The result a leaf is planned to produce, in words; separate from `result`, the actual PR
    /// or document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planned_result: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub proposals: Vec<ProposalRecord>,
    /// Kept after `proposals` and before `history`: field order is the order in the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linear_state: Option<LinearState>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<HistoryEntry>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl TaskFile {
    /// An open task with a new id, created now, and nothing else set.
    pub fn new(goal: impl Into<String>, kind: Kind) -> Self {
        Self {
            schema: SCHEMA,
            id: new_id(),
            goal: goal.into(),
            kind,
            status: Status::Open,
            created: now(),
            closed: None,
            repository: None,
            work_kind: None,
            areas: Vec::new(),
            size: None,
            repositories: Vec::new(),
            merge_is_ship: None,
            default_visibility: Visibility::Shared,
            activity: None,
            linear: None,
            branch: None,
            base: None,
            base_sha: None,
            rebase_ack_sha: None,
            work_ahead_parent: None,
            worktree: None,
            ship_overridden: None,
            after: Vec::new(),
            stacked_on: None,
            group_branch: None,
            todos: Vec::new(),
            result: None,
            planned_result: None,
            proposals: Vec::new(),
            linear_state: None,
            history: Vec::new(),
            extra: Extra::new(),
        }
    }
}

/// `task.toml` keeps at most this many history entries; the oldest move to `history.old.toml`.
pub const HISTORY_LIMIT: usize = 200;

/// `history.old.toml`: the oldest history entries of a task, oldest first.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HistoryFile {
    #[serde(default = "schema_one")]
    pub schema: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<HistoryEntry>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Default for HistoryFile {
    fn default() -> Self {
        Self {
            schema: SCHEMA,
            history: Vec::new(),
            extra: Extra::new(),
        }
    }
}

/// Where a project's documents live.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum DocsHome {
    Git {
        path: String,
        #[serde(flatten)]
        extra: Extra,
    },
    Notion {
        page: String,
        #[serde(flatten)]
        extra: Extra,
    },
}

/// `project.toml`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectFile {
    #[serde(default = "schema_one")]
    pub schema: u32,
    /// A UUID v7. `None` only while reading a file written before projects had ids.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub title: String,
    #[serde(default)]
    pub repositories: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docs_home: Option<DocsHome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linear: Option<String>,
    #[serde(default)]
    pub archived: bool,
    /// Whether proposals apply without a preview; unset follows the setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_apply_proposals: Option<bool>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl ProjectFile {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            schema: SCHEMA,
            id: None,
            title: title.into(),
            repositories: Vec::new(),
            docs_home: None,
            linear: None,
            archived: false,
            auto_apply_proposals: None,
            extra: Extra::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Artifact {
    pub path: String,
    #[serde(default)]
    pub description: String,
    /// Unset follows the task's `default_visibility`. Every entry of a merged list
    /// ([`crate::artifacts::merge`]) has it set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<Visibility>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// `artifacts.toml`: the descriptions and visibility of files in a task directory.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ArtifactsFile {
    #[serde(default = "schema_one")]
    pub schema: u32,
    #[serde(default, rename = "artifact", skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<Artifact>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Default for ArtifactsFile {
    fn default() -> Self {
        Self {
            schema: SCHEMA,
            artifacts: Vec::new(),
            extra: Extra::new(),
        }
    }
}

/// `<name>.link.toml`: a link to a document that lives elsewhere, such as a Notion page.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LinkFile {
    #[serde(default = "schema_one")]
    pub schema: u32,
    pub url: String,
    pub title: String,
    #[serde(flatten)]
    pub extra: Extra,
}

impl LinkFile {
    pub fn new(url: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            schema: SCHEMA,
            url: url.into(),
            title: title.into(),
            extra: Extra::new(),
        }
    }
}

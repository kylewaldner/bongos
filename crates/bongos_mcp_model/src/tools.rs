use schemars::JsonSchema;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

/// Which sessions may call a tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Callers {
    /// Any session.
    Any,
    /// Only a workflow step.
    Step,
    /// Only a workflow step whose workflow declares graph edits of scope `own-subtree`.
    GroupStep,
    /// Only a workflow step, and only while `workflows.project_writes` is on (the dispatcher
    /// checks the setting; see `DispatchFlags::project_writes`).
    ProjectStep,
    /// Only a workflow step, and only while `workflows.records` is on (see
    /// `DispatchFlags::records`).
    RecordsStep,
}

impl Callers {
    /// Whether a session of `identity` is offered, and may call, a tool with these callers.
    pub fn allows(self, identity: &crate::SessionIdentity) -> bool {
        match (self, &identity.kind) {
            (Callers::Any, _) => true,
            (
                Callers::Step | Callers::ProjectStep | Callers::RecordsStep,
                crate::SessionKind::Step { .. },
            ) => true,
            (
                Callers::GroupStep,
                crate::SessionKind::Step {
                    own_subtree_edits, ..
                },
            ) => *own_subtree_edits,
            _ => false,
        }
    }
}

/// One tool of the catalog.
#[derive(Clone, Copy, Debug)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub callers: Callers,
    /// Whether the tool changes anything.
    pub write: bool,
    schema: fn() -> Value,
    validate: fn(Value) -> Result<(), String>,
}

impl ToolSpec {
    /// The JSON schema of the tool's input.
    pub fn input_schema(&self) -> Value {
        (self.schema)()
    }

    /// Checks `arguments` against the tool's input; the error names the offending field.
    pub fn validate_input(&self, arguments: Value) -> Result<(), String> {
        (self.validate)(arguments)
    }
}

/// Parses tool arguments; the error text starts with the path of the offending field.
pub fn parse_input<T: DeserializeOwned>(arguments: Value) -> Result<T, String> {
    serde_path_to_error::deserialize(arguments).map_err(|error| error.to_string())
}

fn schema_of<T: JsonSchema>() -> Value {
    serde_json::to_value(schemars::schema_for!(T)).unwrap_or(Value::Null)
}

fn validate_as<T: DeserializeOwned>(arguments: Value) -> Result<(), String> {
    parse_input::<T>(arguments).map(|_| ())
}

/// The spec of a tool whose input is `T`: its schema is `T`'s and its arguments must parse as a
/// `T`. Any crate builds its [`crate::Catalog`] from these.
pub const fn tool<T: JsonSchema + DeserializeOwned>(
    name: &'static str,
    description: &'static str,
    callers: Callers,
    write: bool,
) -> ToolSpec {
    ToolSpec {
        name,
        description,
        callers,
        write,
        schema: schema_of::<T>,
        validate: validate_as::<T>,
    }
}

/// The tool catalog, in listing order.
pub static TOOLS: [ToolSpec; 16] = [
    tool::<GetContextInput>(
        "get_context",
        "Describe the project, task, notes and pull requests this session belongs to.",
        Callers::Any,
        false,
    ),
    tool::<ListTasksInput>(
        "list_tasks",
        "List tasks, optionally filtered by project, stage or blocked state.",
        Callers::Any,
        false,
    ),
    tool::<CreateTaskInput>(
        "create_task",
        "Create a task, optionally under a parent, with dependencies, and optionally start it.",
        Callers::Any,
        true,
    ),
    tool::<UpdateTaskStageInput>(
        "update_task_stage",
        "Move a task to another stage.",
        Callers::Any,
        true,
    ),
    tool::<AddNoteInput>(
        "add_note",
        "Add a note to a task or project.",
        Callers::Any,
        true,
    ),
    tool::<ListNotesInput>(
        "list_notes",
        "List the notes of a task or project, or read one note.",
        Callers::Any,
        false,
    ),
    tool::<ListChatsInput>(
        "list_chats",
        "List the chats of a task or project.",
        Callers::Any,
        false,
    ),
    tool::<ReadDiagramInput>(
        "read_diagram",
        "List diagrams, or read one diagram with its nodes and annotations.",
        Callers::Any,
        false,
    ),
    tool::<AnnotateDiagramNodeInput>(
        "annotate_diagram_node",
        "Attach a text annotation to a node of a diagram.",
        Callers::Any,
        true,
    ),
    tool::<ReportOutcomeInput>(
        "report_outcome",
        "Report what a workflow step produced: a pull request, a document, tasks or nothing.",
        Callers::Step,
        true,
    ),
    crate::propose::PROPOSE_TASKS,
    crate::children::CREATE_CHILDREN,
    crate::project_writes::DOCUMENT_WRITE,
    crate::project_writes::QUEUE_PUSH,
    crate::records::RECORD_APPEND,
    crate::records::RECORD_READ,
];

/// A task stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Plan,
    Implement,
    Review,
    Done,
}

/// What a step reports having produced.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeKind {
    PullRequest,
    Document,
    Tasks,
    None,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectRef {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NoteRef {
    pub id: String,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TaskContext {
    pub id: String,
    pub title: String,
    pub stage: Stage,
    pub dependencies: Vec<String>,
    pub branch: Option<String>,
    pub worktree: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TaskSummary {
    pub id: String,
    pub title: String,
    pub stage: Stage,
    pub project: String,
    pub blocked: bool,
    pub archived: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TaskRecord {
    pub id: String,
    pub title: String,
    pub stage: Stage,
    pub project: String,
    pub parent: Option<String>,
    pub dependencies: Vec<String>,
    pub branch: Option<String>,
    pub worktree: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NoteRecord {
    pub id: String,
    pub title: String,
    pub body: String,
    pub task: Option<String>,
    pub project: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ChatSummary {
    pub id: String,
    pub name: String,
    pub agent: String,
    pub state: String,
    /// Unix milliseconds.
    pub last_active: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DiagramSummary {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DiagramNode {
    pub id: String,
    pub label: String,
    pub annotations: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AnnotationRecord {
    pub diagram: String,
    pub node: String,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetContextInput {}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GetContextOutput {
    pub project: ProjectRef,
    pub task: Option<TaskContext>,
    pub notes: Vec<NoteRef>,
    pub pull_requests: Vec<String>,
    pub session_type: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListTasksInput {
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub stage: Option<Stage>,
    #[serde(default)]
    pub blocked: Option<bool>,
    #[serde(default)]
    pub include_archived: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ListTasksOutput {
    pub tasks: Vec<TaskSummary>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateTaskInput {
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub depends_on: Option<Vec<String>>,
    #[serde(default)]
    pub plan_ref: Option<String>,
    #[serde(default)]
    pub start: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CreateTaskOutput {
    pub task: TaskRecord,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateTaskStageInput {
    #[serde(default)]
    pub task: Option<String>,
    pub stage: Stage,
    #[serde(default)]
    pub override_dependencies: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UpdateTaskStageOutput {
    pub task: TaskRecord,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddNoteInput {
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub task: Option<String>,
    /// Attach the note to the project instead of a task.
    #[serde(default)]
    pub project: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AddNoteOutput {
    pub note: NoteRecord,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListNotesInput {
    #[serde(default)]
    pub task: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
    /// The id of one note to read in full.
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ListNotesOutput {
    pub notes: Vec<NoteRef>,
    /// The text of the note asked for with `note`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListChatsInput {
    #[serde(default)]
    pub task: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub include_archived: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ListChatsOutput {
    pub chats: Vec<ChatSummary>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadDiagramInput {
    #[serde(default)]
    pub diagram: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReadDiagramOutput {
    pub diagrams: Vec<DiagramSummary>,
    /// The nodes of the diagram asked for with `diagram`.
    pub nodes: Vec<DiagramNode>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AnnotateDiagramNodeInput {
    pub diagram: String,
    pub node: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AnnotateDiagramNodeOutput {
    pub annotation: AnnotationRecord,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReportOutcomeInput {
    pub kind: OutcomeKind,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub task_ids: Option<Vec<String>>,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReportOutcomeOutput {
    pub acknowledged: bool,
    pub kind: OutcomeKind,
}

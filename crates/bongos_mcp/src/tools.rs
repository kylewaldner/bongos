//! The tool handlers of the IDE MCP server. A read handler is a pure function over a snapshot of
//! the work store and the calling session; a write handler queues its change on the store and
//! resolves once the snapshot shows it. [`ToolHost::call`] runs either on the foreground and
//! answers with the reply line and the call's log entry. Each tool step appends its handlers to
//! [`all`] or [`writes`].

mod chats;
mod children;
mod diagrams;
mod notes;
mod outcome;
mod project_writes;
mod proposals;
mod records;
mod tasks_read;
mod tasks_write;

use std::sync::Arc;

use bongos_mcp_model::{
    Clock, LogEntry, LogFlags, LogSession, ScopeTarget, SessionIdentity, SessionKind, ToolSpec,
    scope, tool_error_reply, tool_result_reply,
};
use bongos_work::{WorkStore, WriteError};
use bongos_work_model::store::WorkTree;
use bongos_work_model::{Author, Timestamp, commands};
use gpui::{AppContext as _, Entity, Task};
use serde_json::Value;

pub use chats::ChatLiveness;
pub use children::{ChildrenRun, ChildrenRunSource};
pub use diagrams::{DiagramSource, DiagramSourceGlobal, NO_DIAGRAMS_TEXT};
pub use outcome::OutcomeReporter;
pub use project_writes::ProjectWriter;
pub use proposals::{ProposalSink, ProposalSinkGlobal};
pub use records::RecordKeeper;
pub use tasks_write::BatchHook;

/// What a handler may read: the work store snapshot and the session that called.
pub struct ToolContext<'a> {
    pub tree: &'a WorkTree,
    pub identity: &'a SessionIdentity,
}

impl ToolContext<'_> {
    /// Refuses with the scope's message when the session may not act on `target`.
    pub fn check(&self, target: &ScopeTarget) -> Result<(), String> {
        scope::check(self.identity, target)
    }
}

/// A tool handler: the validated input in, the output value or a tool error message out.
pub type Handler = fn(&ToolContext, &Value) -> Result<Value, String>;

/// One registered tool.
#[derive(Clone, Copy)]
pub struct ToolHandler {
    /// The tool's name in the catalog.
    pub name: &'static str,
    pub run: Handler,
}

/// Every read handler, keyed by tool name. Later tool steps append theirs.
pub fn all() -> Vec<ToolHandler> {
    vec![
        ToolHandler {
            name: "get_context",
            run: tasks_read::get_context,
        },
        ToolHandler {
            name: "list_tasks",
            run: tasks_read::list_tasks,
        },
        ToolHandler {
            name: "list_notes",
            run: notes::list_notes,
        },
    ]
}

/// A write call: the session that called and its validated input.
pub struct WriteCall {
    pub identity: SessionIdentity,
    pub input: Value,
}

/// What a call produced, with the marks its log entry carries.
#[derive(Clone, Debug, PartialEq)]
pub struct CallOutcome {
    pub result: Result<Value, String>,
    /// The call passed `override_dependencies` and was accepted.
    pub override_: bool,
}

impl CallOutcome {
    pub fn plain(result: Result<Value, String>) -> Self {
        Self {
            result,
            override_: false,
        }
    }
}

/// A write handler: queues its change on the host's store and resolves with the outcome.
pub type WriteHandler =
    fn(&mut ToolHost, WriteCall, &mut gpui::Context<ToolHost>) -> Task<CallOutcome>;

/// One registered write tool.
#[derive(Clone, Copy)]
pub struct WriteToolHandler {
    pub name: &'static str,
    pub run: WriteHandler,
}

/// Every write handler, keyed by tool name. Later tool steps append theirs.
pub fn writes() -> Vec<WriteToolHandler> {
    vec![
        WriteToolHandler {
            name: "create_task",
            run: tasks_write::create_task,
        },
        WriteToolHandler {
            name: "update_task_stage",
            run: tasks_write::update_task_stage,
        },
        WriteToolHandler {
            name: "add_note",
            run: notes::add_note,
        },
        WriteToolHandler {
            name: "list_chats",
            run: chats::list_chats,
        },
        WriteToolHandler {
            name: "read_diagram",
            run: diagrams::read_diagram,
        },
        WriteToolHandler {
            name: "annotate_diagram_node",
            run: diagrams::annotate_diagram_node,
        },
        WriteToolHandler {
            name: "report_outcome",
            run: outcome::report_outcome,
        },
        WriteToolHandler {
            name: "propose_tasks",
            run: proposals::propose_tasks,
        },
        WriteToolHandler {
            name: "create_children",
            run: children::create_children,
        },
        WriteToolHandler {
            name: "document_write",
            run: project_writes::document_write,
        },
        WriteToolHandler {
            name: "queue_push",
            run: project_writes::queue_push,
        },
        WriteToolHandler {
            name: "record_append",
            run: records::record_append,
        },
        WriteToolHandler {
            name: "record_read",
            run: records::record_read,
        },
    ]
}

/// Runs the handler of `tool` and builds the reply line for request `id`.
pub fn reply(
    handlers: &[ToolHandler],
    context: &ToolContext,
    id: &Value,
    tool: &ToolSpec,
    input: &Value,
) -> String {
    match run_read(handlers, context, tool, input) {
        Ok(output) => tool_result_reply(id, &output),
        Err(message) => tool_error_reply(id, &message),
    }
}

fn run_read(
    handlers: &[ToolHandler],
    context: &ToolContext,
    tool: &ToolSpec,
    input: &Value,
) -> Result<Value, String> {
    let Some(handler) = handlers.iter().find(|handler| handler.name == tool.name) else {
        return Err(format!("{} is not available yet", tool.name));
    };
    (handler.run)(context, input)
}

/// The answer to one tool call: the JSON-RPC reply line and the entry for the call log.
#[derive(Clone, Debug)]
pub struct CallReply {
    pub line: String,
    pub entry: LogEntry,
}

/// Runs tool calls on the foreground against the Work store. Writes go through the store's serial
/// writer, so calls from concurrent connections never interleave inside one change.
pub struct ToolHost {
    store: Entity<WorkStore>,
    clock: Arc<dyn Clock + Send + Sync>,
    batch_hook: Option<BatchHook>,
    /// Tells `list_chats` which chats have a live process; none until the chat runtime sets one.
    liveness: Option<Arc<dyn ChatLiveness>>,
    /// Where `report_outcome` records a report; the app's workflow engine when unset.
    reporter: Option<std::rc::Rc<dyn OutcomeReporter>>,
    /// Where `create_children` reads the facts of a run; the workflow engine's live runs when unset.
    children_runs: Option<std::rc::Rc<dyn ChildrenRunSource>>,
    /// Where `document_write` and `queue_push` go; the app's workflow engine when unset.
    project_writer: Option<std::rc::Rc<dyn ProjectWriter>>,
    /// Where `record_append` and `record_read` go; the app's workflow engine when unset.
    record_keeper: Option<std::rc::Rc<dyn RecordKeeper>>,
    /// The last `create_children` call of each step, which the step's next call waits for.
    children_calls: children::ChildrenCalls,
}

impl ToolHost {
    /// A host over `store`, stamping changes and log durations with `clock`.
    pub fn new(store: Entity<WorkStore>, clock: Arc<dyn Clock + Send + Sync>) -> Self {
        Self {
            store,
            clock,
            batch_hook: None,
            liveness: None,
            reporter: None,
            children_runs: None,
            project_writer: None,
            record_keeper: None,
            children_calls: Default::default(),
        }
    }

    /// Sets where `list_chats` learns that a chat is running.
    pub fn set_chat_liveness(&mut self, liveness: Option<Arc<dyn ChatLiveness>>) {
        self.liveness = liveness;
    }

    /// Sets where `report_outcome` records reports, instead of the app's workflow engine.
    pub fn set_outcome_reporter(&mut self, reporter: Option<std::rc::Rc<dyn OutcomeReporter>>) {
        self.reporter = reporter;
    }

    /// Sets where `document_write` and `queue_push` go, instead of the workflow engine.
    pub fn set_project_writer(&mut self, writer: Option<std::rc::Rc<dyn ProjectWriter>>) {
        self.project_writer = writer;
    }

    pub(crate) fn project_writer(&self) -> Option<std::rc::Rc<dyn ProjectWriter>> {
        self.project_writer.clone()
    }

    /// Sets where `record_append` and `record_read` go, instead of the workflow engine.
    pub fn set_record_keeper(&mut self, keeper: Option<std::rc::Rc<dyn RecordKeeper>>) {
        self.record_keeper = keeper;
    }

    pub(crate) fn record_keeper(&self) -> Option<std::rc::Rc<dyn RecordKeeper>> {
        self.record_keeper.clone()
    }

    /// Sets where `create_children` reads the facts of a run, instead of the workflow engine.
    pub fn set_children_run_source(&mut self, source: Option<std::rc::Rc<dyn ChildrenRunSource>>) {
        self.children_runs = source;
    }

    pub(crate) fn children_run_source(&self) -> Option<std::rc::Rc<dyn ChildrenRunSource>> {
        self.children_runs.clone()
    }

    pub(crate) fn children_calls(&self) -> children::ChildrenCalls {
        self.children_calls.clone()
    }

    pub(crate) fn outcome_reporter(&self) -> Option<std::rc::Rc<dyn OutcomeReporter>> {
        self.reporter.clone()
    }

    /// Sets a hook the `update_task_stage` batch calls before each todo completion, so tests can
    /// make the batch fail part way or edit files in the middle of it.
    #[cfg(test)]
    pub(crate) fn set_batch_hook(&mut self, hook: Option<BatchHook>) {
        self.batch_hook = hook;
    }

    pub(crate) fn store(&self) -> &Entity<WorkStore> {
        &self.store
    }

    pub(crate) fn batch_hook(&self) -> Option<BatchHook> {
        self.batch_hook.clone()
    }

    /// The current snapshot, or why there is none.
    pub(crate) fn snapshot(&self, cx: &gpui::App) -> Result<Arc<WorkTree>, String> {
        let store = self.store.read(cx);
        if !store.is_enabled() {
            return Err(WriteError::Off.to_string());
        }
        store
            .snapshot()
            .ok_or_else(|| "The Work tree is still loading; try again in a moment".to_string())
    }

    /// The context a write of `identity` runs with: the session as its author, now.
    pub(crate) fn write_context(&self, identity: &SessionIdentity) -> commands::Context {
        let author = match &identity.kind {
            // A chat session's label is the chat's name.
            SessionKind::Chat { chat_id } => {
                Author::agent(identity.label.clone()).with_chat(chat_id.clone())
            }
            SessionKind::Step {
                run,
                node,
                workflow,
                ..
            } => {
                let mut author = Author::workflow(workflow.clone());
                author.run = Some(run.clone());
                author.step = Some(node.clone());
                author
            }
            SessionKind::Manual => Author::agent("manual"),
        };
        commands::Context::new(author.name.clone(), timestamp(self.clock.now_millis()))
            .with_author(author)
    }

    /// Runs `tool` (from a `Dispatch::Call`) for `identity` and builds its reply and log entry.
    pub fn call(
        &mut self,
        identity: SessionIdentity,
        id: Value,
        tool: &'static ToolSpec,
        input: Value,
        cx: &mut gpui::Context<Self>,
    ) -> Task<CallReply> {
        let started = self.clock.now_millis();
        let clock = self.clock.clone();
        let session = log_session(&identity);
        let arguments = input.clone();
        let outcome = match writes()
            .into_iter()
            .find(|handler| handler.name == tool.name)
        {
            Some(handler) => (handler.run)(self, WriteCall { identity, input }, cx),
            None => {
                let result = self.snapshot(cx).and_then(|tree| {
                    let context = ToolContext {
                        tree: &tree,
                        identity: &identity,
                    };
                    run_read(&all(), &context, tool, &input)
                });
                Task::ready(CallOutcome::plain(result))
            }
        };
        cx.background_spawn(async move {
            let outcome = outcome.await;
            let line = match &outcome.result {
                Ok(output) => tool_result_reply(&id, output),
                Err(message) => tool_error_reply(&id, message),
            };
            let entry = LogEntry {
                seq: 0,
                at: 0,
                session,
                tool: Some(tool.name.to_string()),
                arguments,
                result: outcome.result.as_ref().ok().cloned(),
                error: outcome.result.as_ref().err().cloned(),
                duration_ms: u64::try_from(clock.now_millis() - started).unwrap_or(0),
                flags: LogFlags {
                    override_: outcome.override_,
                    refused: false,
                },
            };
            CallReply { line, entry }
        })
    }
}

/// The call log's description of `identity`.
pub fn log_session(identity: &SessionIdentity) -> LogSession {
    LogSession {
        id: identity.id.clone(),
        label: identity.label.clone(),
        kind: tasks_read::session_kind(identity).to_string(),
    }
}

/// `millis` since the Unix epoch as a whole-second UTC timestamp.
fn timestamp(millis: i64) -> Timestamp {
    let time = chrono::DateTime::from_timestamp_millis(millis).unwrap_or_default();
    time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        .parse()
        .unwrap_or_else(|_| bongos_work_model::now())
}

#[cfg(all(test, unix))]
mod children_tests;
#[cfg(all(test, unix))]
mod notes_tests;
#[cfg(all(test, unix))]
mod outcome_tests;
#[cfg(all(test, unix))]
mod project_writes_tests;
#[cfg(all(test, unix))]
mod proposals_tests;
#[cfg(test)]
mod records_tests;
#[cfg(test)]
mod tasks_read_tests;
#[cfg(all(test, unix))]
mod tasks_write_tests;

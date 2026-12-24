//! `document_write` and `queue_push`: a workflow step writes to the project through the engine,
//! the way its `document-write` and `queue-push` built-ins do.
//!
//! Both go through the engine's own methods, so the validation, the base of a document and the
//! receipts are the built-ins'. The dispatcher offers the tools only to a step while
//! `workflows.project_writes` is on and refuses every other call before a handler runs; a
//! handler still refuses a session that is not a step. The engine is reached through a
//! [`ProjectWriter`]: the app's [`WorkflowEngine`] global unless the host was given another.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;

use bongos_mcp_model::{
    DocumentFolderInput, DocumentWriteInput, QueuePushInput, SessionKind, parse_input,
};
use bongos_project_repo_model::documents::DocumentFolder;
use bongos_workflow::WorkflowEngine;
use bongos_workflow::builtin_document_write::read_from;
use bongos_workflow::builtin_queue_push::PushOutcome;
use bongos_workflow::project_writes::DocumentReceipt;
use bongos_workflow::worktrees::branch_worktree_path;
use bongos_workflow_model::{Failure, NodeKey};
use gpui::{App, AppContext as _};
use serde_json::{Value, json};

use super::{CallOutcome, ToolHost, WriteCall};

/// Where a step's project writes go.
pub trait ProjectWriter {
    /// The worktree `node` of `run` runs in, where a `file` of `document_write` is read from: the
    /// run's tree, or for a node inside a fan-out its branch worktree, which must exist.
    fn worktree(&self, run: &str, node: &NodeKey) -> Result<PathBuf, String>;

    fn write_document(
        &self,
        run: &str,
        node: &NodeKey,
        path: &str,
        folder: DocumentFolder,
        content: Vec<u8>,
        cx: &mut App,
    ) -> gpui::Task<Result<DocumentReceipt, Failure>>;

    #[allow(clippy::too_many_arguments)]
    fn push_queue_item(
        &self,
        run: &str,
        node: &NodeKey,
        queue: String,
        fields: BTreeMap<String, String>,
        before: Vec<String>,
        after: Vec<String>,
        cx: &mut App,
    ) -> gpui::Task<Result<PushOutcome, Failure>>;
}

impl ProjectWriter for WorkflowEngine {
    fn worktree(&self, run: &str, node: &NodeKey) -> Result<PathBuf, String> {
        let binding = self
            .lifecycle()
            .binding(run)
            .ok_or_else(|| format!("{run} is not a loaded run"))?;
        let Some((fan, index)) = node.branch.last().filter(|_| !binding.setup.branchless()) else {
            return Ok(binding.worktree.path);
        };
        let path = branch_worktree_path(&binding.worktree.run_dir, fan, *index);
        if path.is_dir() {
            Ok(path)
        } else {
            Err(format!(
                "{}: the branch worktree of {node} is missing",
                path.display()
            ))
        }
    }

    fn write_document(
        &self,
        run: &str,
        node: &NodeKey,
        path: &str,
        folder: DocumentFolder,
        content: Vec<u8>,
        cx: &mut App,
    ) -> gpui::Task<Result<DocumentReceipt, Failure>> {
        WorkflowEngine::write_document(self, run, node, path, folder, content, cx)
    }

    fn push_queue_item(
        &self,
        run: &str,
        node: &NodeKey,
        queue: String,
        fields: BTreeMap<String, String>,
        before: Vec<String>,
        after: Vec<String>,
        cx: &mut App,
    ) -> gpui::Task<Result<PushOutcome, Failure>> {
        WorkflowEngine::push_queue_item(self, run, node, queue, fields, before, after, cx)
    }
}

/// The step the call comes from, and the writer it goes through.
fn step_and_writer(
    host: &ToolHost,
    call: &WriteCall,
    tool: &str,
    cx: &mut gpui::Context<ToolHost>,
) -> Result<(String, NodeKey, Rc<dyn ProjectWriter>), String> {
    let SessionKind::Step { run, node, .. } = &call.identity.kind else {
        return Err(format!("{tool} is for workflow steps"));
    };
    let key: NodeKey = node.parse().map_err(|error| format!("{error}"))?;
    let writer: Rc<dyn ProjectWriter> = match host.project_writer() {
        Some(writer) => writer,
        None => Rc::new(
            cx.try_global::<WorkflowEngine>()
                .cloned()
                .ok_or_else(|| "workflows are not running".to_string())?,
        ),
    };
    Ok((run.clone(), key, writer))
}

fn finish<T: Send + 'static>(
    task: gpui::Task<Result<T, Failure>>,
    reply: fn(T) -> Value,
    cx: &mut gpui::Context<ToolHost>,
) -> gpui::Task<CallOutcome> {
    cx.background_spawn(async move {
        CallOutcome::plain(task.await.map(reply).map_err(|failure| failure.detail))
    })
}

fn refuse(message: String) -> gpui::Task<CallOutcome> {
    gpui::Task::ready(CallOutcome::plain(Err(message)))
}

/// `document_write`: lands a document in the task's or its group's documents folder.
pub fn document_write(
    host: &mut ToolHost,
    call: WriteCall,
    cx: &mut gpui::Context<ToolHost>,
) -> gpui::Task<CallOutcome> {
    let prepared = (|| -> Result<_, String> {
        let input: DocumentWriteInput = parse_input(call.input.clone())?;
        let (run, key, writer) = step_and_writer(host, &call, "document_write", cx)?;
        let content = match (input.text, input.file) {
            (Some(text), None) => text.into_bytes(),
            (None, Some(file)) => {
                let worktree = writer
                    .worktree(&run, &key)
                    .map_err(|error| format!("{file}: {error}"))?;
                read_from(&worktree, file.trim())?
            }
            _ => return Err("document_write takes exactly one of `text` and `file`".to_string()),
        };
        let folder = match input.folder {
            DocumentFolderInput::Task => DocumentFolder::Task,
            DocumentFolderInput::Group => DocumentFolder::Group,
        };
        Ok((run, key, writer, input.path, folder, content))
    })();
    let (run, key, writer, path, folder, content) = match prepared {
        Ok(prepared) => prepared,
        Err(message) => return refuse(message),
    };
    let writing = writer.write_document(&run, &key, &path, folder, content, cx);
    finish(
        writing,
        |receipt| {
            json!({
                "document": {
                    "path": receipt.path,
                    "commit": receipt.commit,
                    "replaced": receipt.replaced,
                }
            })
        },
        cx,
    )
}

/// `queue_push`: pushes an item onto a queue; a push that folds into a queued item says so.
pub fn queue_push(
    host: &mut ToolHost,
    call: WriteCall,
    cx: &mut gpui::Context<ToolHost>,
) -> gpui::Task<CallOutcome> {
    let prepared = (|| -> Result<_, String> {
        let input: QueuePushInput = parse_input(call.input.clone())?;
        let (run, key, writer) = step_and_writer(host, &call, "queue_push", cx)?;
        Ok((run, key, writer, input))
    })();
    let (run, key, writer, input) = match prepared {
        Ok(prepared) => prepared,
        Err(message) => return refuse(message),
    };
    let pushing = writer.push_queue_item(
        &run,
        &key,
        input.queue,
        input.fields,
        input.before,
        input.after,
        cx,
    );
    finish(
        pushing,
        |outcome| {
            json!({
                "item": outcome.item,
                "added": !outcome.duplicate,
                "duplicate": outcome.duplicate,
            })
        },
        cx,
    )
}

//! The shipped `document-write` program node: lands one document in the project repository, in
//! the run's task folder or its group folder, through the document sink
//! ([`crate::project_writes`]).
//!
//! `with` keys, all expanded (`{{inputs.x}}`, `{{nodes.n.f}}`, `{{documents.task}}`) first: `path`
//! (relative to the folder's `documents/`, confined by [`DocumentPath::parse`]), `folder` (`task`,
//! the default, or `group`) and exactly one of `text` (the content) or `from` (a file of the run's
//! tree, which must stay inside it: no `..`, no symlink out).
//!
//! The document is never written into the run's tree or a code worktree: it lands through the
//! sink and the run's documents view is brought up to the receipt. The result carries
//! `document.path`, `document.commit` and `document.replaced`. A refusal fails the try with
//! `DocumentRefused` and a document that changed since the run read it with `DocumentConflict`;
//! the path and the reason are in the detail. With no sink set (`workflows.project_writes` off)
//! the try fails "project writes are off".
//!
//! The landing has a change id derived from the run, the node and the attempt ([`change_id`]),
//! which the sink uses to land a document once. After a crash [`BuiltinNode::recover`] asks the
//! sink where that change stands; the next try then finishes a landed or open change through the
//! same write, or fails when the change was abandoned.
//!
//! On a hosted job (a write filter is set, [`crate::project_writes::write_filter`]) the content is
//! scrubbed of its secrets before it lands, and every failure detail and the result's
//! `document.path` name the document as `<document N>` (N counts the run's documents in the order
//! first written, the next one for a new document) and its folders as `<task>` and `<group>`; the
//! detail is then scrubbed through the filter's `text`. A landing that failed for a passing
//! reason is a refusal like any other, scrubbed the same. A `with` the try cannot plan (no
//! `path`, an unknown `folder`, a `from` outside the run's tree) fails through the app's thread
//! too ([`LandJob::Refuse`]), where `from` reads `<from>`, the folder asked for `<folder>` and the
//! run's directories `<run>` and `<tree>`.

use std::path::{Component, Path};
use std::sync::{Arc, Mutex, PoisonError};

use bongos_project_repo_model::documents::{DocumentFolder, DocumentPath};
use bongos_workflow_model::{Failure, FailureReason, NodeKey};
use futures::StreamExt as _;
use futures::channel::oneshot;
use gpui::{App, Task};
use serde_json::{Value, json};

use crate::builtin_nodes::{BuiltinNode, BuiltinNodes, BuiltinStart};
use crate::builtin_run::{Tries, binding, failure, invalid, node_with};
use crate::dispatch_program::expand_with;
use crate::present::documents_view::MaterializedView;
use crate::project_writes::{
    DocumentReceipt, DocumentRefusal, DocumentWrite, DocumentWriteState, HostedWriteFilter,
    change_id, document_sink, replace_names, write_document, write_filter,
};
use crate::runtime::Finish;

/// The `use` name of the node.
pub const DOCUMENT_WRITE_USE: &str = bongos_workflow_model::validate::DOCUMENT_WRITE;

/// Why a run with no documents view cannot write.
pub const NO_VIEW: &str = "this run has no documents view: project writes were off when it \
     started, or its view could not be read";

/// Why a run not in a group cannot write to its group folder.
pub const NOT_IN_GROUP: &str = "this run's task is not in a group";

/// One document a try asks to land.
pub struct Landing {
    pub run: String,
    pub key: NodeKey,
    pub attempt: u32,
    pub run_dir: std::path::PathBuf,
    pub path: String,
    pub folder: DocumentFolder,
    pub content: Vec<u8>,
    pub reply: oneshot::Sender<Result<DocumentReceipt, Failure>>,
}

/// What the built-in asks the app to do, in order.
pub enum LandJob {
    Land(Landing),
    /// Show the refusal of a `with` the try could not plan.
    Refuse(PlanRefusal),
    /// Ask the sink where the change of `key` stands after a relaunch. The `attempt` is filled in
    /// by whoever knows the run's records.
    Recover {
        run: String,
        key: NodeKey,
        attempt: Option<u32>,
    },
}

/// Hands a job to whoever runs it on the app's thread.
pub type Submit = Arc<dyn Fn(LandJob) + Send + Sync>;

/// Where the changes interrupted by a crash stood, by `(run, key)`, until their next try.
#[derive(Clone, Default)]
pub struct Recovered(
    Arc<Mutex<Vec<(String, NodeKey, Result<DocumentWriteState, String>)>>>,
    Arc<Mutex<Vec<String>>>,
);

impl Recovered {
    fn put(&self, run: &str, key: &NodeKey, state: Result<DocumentWriteState, String>) {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|(r, k, _)| !(r == run && k == key));
        all.push((run.to_string(), key.clone(), state));
    }

    /// Remembers that the change `id` was abandoned, so every later try of it is refused.
    fn abandon(&self, id: String) {
        self.1
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(id);
    }

    fn is_abandoned(&self, id: &str) -> bool {
        self.1
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|abandoned| abandoned == id)
    }

    fn take(&self, run: &str, key: &NodeKey) -> Option<Result<DocumentWriteState, String>> {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let at = all.iter().position(|(r, k, _)| r == run && k == key)?;
        Some(all.remove(at).2)
    }
}

/// Registers the `document-write` built-in. Its jobs run on the app's thread, in order, one at a
/// time; the engine reads the run's records for a recovery.
pub fn register(cx: &mut App) {
    let (sender, mut receiver) = futures::channel::mpsc::unbounded::<LandJob>();
    let submit: Submit = Arc::new(move |job| {
        sender.unbounded_send(job).ok();
    });
    let recovered = Recovered::default();
    let node = DocumentWriteNode::new(submit);
    BuiltinNodes::register(DOCUMENT_WRITE_USE, Arc::new(node), cx);
    cx.spawn(async move |cx| {
        while let Some(mut job) = receiver.next().await {
            let task = cx.update(|cx| {
                fill_attempt(&mut job, |run| {
                    crate::engine::WorkflowEngine::ensure(cx)
                        .and_then(|engine| engine.attempt_of(run))
                });
                handle(job, &recovered, cx)
            });
            task.await;
        }
    })
    .detach();
}

/// Fills in the attempt of a recovery job from the run's records; a run the records do not know
/// leaves it unknown, which [`handle`] refuses.
pub(crate) fn fill_attempt(job: &mut LandJob, attempt_of: impl FnOnce(&str) -> Option<u32>) {
    if let LandJob::Recover { run, attempt, .. } = job {
        *attempt = attempt_of(run);
    }
}

/// Runs one job: a landing writes the document and replies; a recovery records where the change
/// stands.
pub fn handle(job: LandJob, recovered: &Recovered, cx: &mut App) -> Task<()> {
    match job {
        LandJob::Refuse(refusal) => {
            refuse_plan(refusal, cx);
            Task::ready(())
        }
        LandJob::Recover { run, key, attempt } => {
            // Fail closed: a change whose attempt or sink is unknown might have landed, so the
            // node's next try is refused rather than written again.
            let (Some(attempt), Some(sink)) = (attempt, document_sink(cx)) else {
                recovered.put(
                    &run,
                    &key,
                    Err(
                        "where the earlier landing of this document stands cannot be told: \
                         the run's attempt or the document sink is unknown"
                            .to_string(),
                    ),
                );
                return Task::ready(());
            };
            let state = sink.state(&change_id(&run, &key, attempt), cx);
            let recovered = recovered.clone();
            cx.spawn(async move |_| {
                let state = state.await;
                recovered.put(&run, &key, Ok(state));
            })
        }
        LandJob::Land(landing) => {
            let Landing {
                run,
                key,
                attempt,
                run_dir,
                path,
                folder,
                content,
                reply,
            } = landing;
            let verdict = match recovered.take(&run, &key) {
                Some(Ok(DocumentWriteState::Abandoned)) => {
                    recovered.abandon(change_id(&run, &key, attempt));
                    Some(Ok(DocumentWriteState::Abandoned))
                }
                other => other,
            };
            let abandoned = recovered.is_abandoned(&change_id(&run, &key, attempt));
            let shown = Shown::of(write_filter(cx), &run_dir, &path, folder);
            match verdict {
                Some(Err(reason)) => {
                    reply
                        .send(Err(
                            shown.failure(refused(&key, format!("{path}: {reason}")))
                        ))
                        .ok();
                    return Task::ready(());
                }
                _ if abandoned => {
                    reply
                        .send(Err(shown.failure(failure(
                            FailureReason::DocumentConflict,
                            &key,
                            format!(
                                "{path}: the earlier landing of this document was abandoned; \
                             the change {} is not retried",
                                change_id(&run, &key, attempt)
                            ),
                        ))))
                        .ok();
                    return Task::ready(());
                }
                Some(Ok(_)) | None => {}
            }
            let write = write_in_view(
                ViewWrite {
                    run_dir,
                    run,
                    key,
                    attempt,
                    path,
                    folder,
                    content,
                },
                cx,
            );
            cx.spawn(async move |_| {
                reply.send(write.await).ok();
            })
        }
    }
}

/// A document written into a run's view.
pub struct ViewWrite {
    pub run_dir: std::path::PathBuf,
    pub run: String,
    pub key: NodeKey,
    pub attempt: u32,
    pub path: String,
    pub folder: DocumentFolder,
    /// The document's bytes: text, or an image.
    pub content: Vec<u8>,
}

fn refused(key: &NodeKey, detail: impl Into<String>) -> Failure {
    failure(FailureReason::DocumentRefused, key, detail)
}

/// What a person reads of one write: with a write filter set (a hosted job), the document's
/// label in place of its path and the folders' labels in place of their names, scrubbed; with
/// none, the text as it is.
pub(crate) struct Shown {
    filter: Option<Arc<dyn HostedWriteFilter>>,
    label: String,
    names: Vec<(String, String)>,
}

impl Shown {
    /// The labels of the write of `path` into `folder` of the run whose view is in `run_dir`:
    /// the document is the N-th the run wrote, or the next one when it wrote it not yet.
    pub(crate) fn of(
        filter: Option<Arc<dyn HostedWriteFilter>>,
        run_dir: &Path,
        path: &str,
        folder: DocumentFolder,
    ) -> Self {
        let Some(filter) = filter else {
            return Self {
                filter: None,
                label: String::new(),
                names: Vec::new(),
            };
        };
        let view = MaterializedView::load(run_dir);
        let written = view
            .as_ref()
            .map(|view| view.written().to_vec())
            .unwrap_or_default();
        let task_folder = view.as_ref().and_then(MaterializedView::task_folder);
        let group_folder = view.as_ref().and_then(MaterializedView::group_folder);
        let target = match folder {
            DocumentFolder::Task => task_folder.clone(),
            DocumentFolder::Group => group_folder.clone(),
        };
        let document = target
            .as_ref()
            .and_then(|target| DocumentPath::parse(target, path).ok());
        let index = document
            .as_ref()
            .and_then(|document| {
                let repo_path = document.repo_path();
                written.iter().position(|written| *written == repo_path)
            })
            .unwrap_or(written.len())
            + 1;
        let label = filter.document_label(index);
        let mut names = vec![(path.trim().to_string(), label.clone())];
        if let Some(document) = &document {
            names.push((document.repo_path(), label.clone()));
            names.push((document.rel().to_string(), label.clone()));
            names.push((document.as_str().to_string(), label.clone()));
        }
        for (folder, folder_label) in [(task_folder, "<task>"), (group_folder, "<group>")] {
            if let Some(folder) = folder {
                let name = folder.to_string();
                names.push((
                    format!(
                        "{}/{name}/{}",
                        bongos_project_repo_model::layout::DEFINITIONS_DIR,
                        bongos_project_repo_model::layout::DOCUMENTS_DIR
                    ),
                    format!("{folder_label} documents"),
                ));
                // The task's own name, the last part of its folder, when it is long enough not
                // to read as a plain word of the text.
                if let Some(last) = name.rsplit('/').next().filter(|last| last.len() >= 3) {
                    names.push((last.to_string(), folder_label.to_string()));
                }
                names.push((name, folder_label.to_string()));
            }
        }
        Self {
            filter: Some(filter),
            label,
            names,
        }
    }

    /// `detail` as a person may read it.
    pub(crate) fn text(&self, detail: &str) -> String {
        match &self.filter {
            Some(filter) => filter.text(&replace_names(detail, &self.names)),
            None => detail.to_string(),
        }
    }

    pub(crate) fn failure(&self, mut failure: Failure) -> Failure {
        if self.filter.is_some() {
            failure.detail = self.text(&failure.detail);
        }
        failure
    }

    /// The receipt the run records: its path is the document's label on a hosted job.
    pub(crate) fn receipt(&self, mut receipt: DocumentReceipt) -> DocumentReceipt {
        if self.filter.is_some() {
            receipt.path = self.label.clone();
        }
        receipt
    }
}

/// Validates the write against the run's documents view, lands it through the sink with the
/// view's commit as its base and brings the view up to the receipt.
pub fn write_in_view(write: ViewWrite, cx: &mut App) -> Task<Result<DocumentReceipt, Failure>> {
    let ViewWrite {
        run_dir,
        run,
        key,
        attempt,
        path,
        folder,
        content,
    } = write;
    let shown = Shown::of(write_filter(cx), &run_dir, &path, folder);
    let prepared = (|| {
        let view = MaterializedView::load(&run_dir).ok_or_else(|| refused(&key, NO_VIEW))?;
        let task_folder = view.task_folder().ok_or_else(|| refused(&key, NO_VIEW))?;
        let target = match folder {
            DocumentFolder::Task => task_folder.clone(),
            DocumentFolder::Group => view
                .group_folder()
                .ok_or_else(|| refused(&key, format!("{path}: {NOT_IN_GROUP}")))?,
        };
        let document = DocumentPath::parse(&target, &path)
            .map_err(|error| refused(&key, error.to_string()))?;
        // Text loses its secrets; an image's bytes, which are not text, land as they are.
        let content = match (write_filter(cx), String::from_utf8(content)) {
            (Some(filter), Ok(text)) => filter.document_content(text).into_bytes(),
            (None, Ok(text)) => text.into_bytes(),
            (_, Err(bytes)) => bytes.into_bytes(),
        };
        Ok::<_, Failure>((view, task_folder, document, content))
    })();
    let (view, task_folder, document, content) = match prepared {
        Ok(prepared) => prepared,
        Err(failure) => return Task::ready(Err(shown.failure(failure))),
    };
    let request = DocumentWrite {
        run,
        node: key.clone(),
        attempt,
        path: document.clone(),
        folder,
        task_folder,
        content: content.clone(),
        base_commit: Some(view.view().commit.clone()),
    };
    let landing = write_document(request, cx);
    cx.spawn(async move |_| {
        let landed = async {
        let receipt = landing.await.map_err(|refusal| match refusal {
            DocumentRefusal::Off => refused(&key, refusal.to_string()),
            DocumentRefusal::Conflict { .. } => {
                failure(FailureReason::DocumentConflict, &key, refusal.to_string())
            }
            other => refused(&key, format!("{}: {other}", document.rel())),
        })?;
        let applied = MaterializedView::load(&run_dir)
            .ok_or_else(|| NO_VIEW.to_string())
            .and_then(|mut view| view.apply_write(folder, &document, &receipt, &content));
        if let Err(error) = applied {
            // The document landed, but the run's copy is behind: fail the try so the run does not
            // go on with a stale view. The next try lands the same change id, which the sink
            // answers with this receipt, and brings the view up again.
            return Err(refused(
                &key,
                format!(
                    "{}: the document landed at {} but the run's documents view could not follow \
                     it: {error}",
                    document.rel(),
                    receipt.commit
                ),
            ));
        }
        Ok(receipt)
        };
        landed
            .await
            .map(|receipt| shown.receipt(receipt))
            .map_err(|failure| shown.failure(failure))
    })
}

/// The bytes of the file `from` of `tree`, which must be a file inside it: no `..`, no symlink
/// out. Text and images alike.
pub fn read_from(tree: &Path, from: &str) -> Result<Vec<u8>, String> {
    let relative = Path::new(from);
    if from.is_empty()
        || relative.is_absolute()
        || relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(format!(
            "{from}: `from` must be a path inside the run's tree, with no `..`"
        ));
    }
    let root = tree
        .canonicalize()
        .map_err(|error| format!("{from}: the run's tree cannot be read: {error}"))?;
    let file = root
        .join(relative)
        .canonicalize()
        .map_err(|error| format!("{from}: cannot be read: {error}"))?;
    if !file.starts_with(&root) {
        return Err(format!("{from}: is outside the run's tree"));
    }
    if !file.is_file() {
        return Err(format!("{from}: is not a file"));
    }
    std::fs::read(&file).map_err(|error| format!("{from}: cannot be read: {error}"))
}

/// The attempt a run's attempt directory (`attempts/<n>`) is.
pub fn attempt_of_dir(attempt_dir: &Path) -> u32 {
    attempt_dir
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.parse().ok())
        .unwrap_or(1)
}

/// The `document-write` built-in.
pub struct DocumentWriteNode {
    submit: Submit,
    tries: Tries,
}

impl DocumentWriteNode {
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
}

struct Plan {
    path: String,
    folder: DocumentFolder,
    content: Vec<u8>,
}

/// A try whose `with` was refused before it could land: the failure goes through the app's
/// thread, where a hosted job's filter names the document, its folders, `from`, the folder asked
/// for and the run's directories by label ([`refuse_plan`]).
pub struct PlanRefusal {
    pub run_dir: std::path::PathBuf,
    pub tree: std::path::PathBuf,
    /// The `with.path`, `with.folder` and `with.from` the node asked for, as expanded.
    pub path: Option<String>,
    pub folder: Option<String>,
    pub from: Option<String>,
    pub failure: Failure,
    pub reply: oneshot::Sender<Result<DocumentReceipt, Failure>>,
}

/// The failure of a refused `with` as a person may read it: on a hosted job every name the
/// `with` gave, and the run's directories, read by label.
fn refuse_plan(refusal: PlanRefusal, cx: &App) {
    let PlanRefusal {
        run_dir,
        tree,
        path,
        folder,
        from,
        failure,
        reply,
    } = refusal;
    let filter = write_filter(cx);
    if filter.is_none() {
        reply.send(Err(failure)).ok();
        return;
    }
    let target = match folder.as_deref().map(str::trim) {
        Some("group") => DocumentFolder::Group,
        _ => DocumentFolder::Task,
    };
    let mut shown = Shown::of(filter, &run_dir, path.as_deref().unwrap_or(""), target);
    for (name, label) in [(from, "<from>"), (folder, "<folder>")] {
        if let Some(name) = name {
            let trimmed = name.trim();
            // As written, trimmed, and quoted as the refusal of an unknown folder echoes it.
            shown
                .names
                .push((format!("{trimmed:?}"), format!("\"{label}\"")));
            shown.names.push((trimmed.to_string(), label.to_string()));
            shown.names.push((name, label.to_string()));
        }
    }
    for (dir, label) in [(tree, "<tree>"), (run_dir, "<run>")] {
        if let Ok(real) = dir.canonicalize() {
            shown
                .names
                .push((real.display().to_string(), label.to_string()));
        }
        shown
            .names
            .push((dir.display().to_string(), label.to_string()));
    }
    reply.send(Err(shown.failure(failure))).ok();
}

/// What a refused `with` asked for.
#[derive(Default)]
struct Asked {
    path: Option<String>,
    folder: Option<String>,
    from: Option<String>,
}

impl DocumentWriteNode {
    fn plan(start: &BuiltinStart<'_>) -> Result<Plan, Box<(Failure, Asked)>> {
        let key = start.key;
        let binding = binding(start).map_err(|failure| Box::new((failure, Asked::default())))?;
        let mut scope = crate::task_link::prompt_scope(&binding.inputs);
        crate::dispatch_agent::add_results(
            &mut scope,
            start.state,
            start.binding.map(|binding| binding.attempt_dir.as_path()),
        );
        crate::present::documents_view::add_run_view_to_scope(&mut scope, &binding.run_dir);
        let with = node_with(start)
            .and_then(|with| {
                expand_with(with, &scope, true)
                    .map_err(|error| invalid(key, format!("`with` cannot be expanded: {error}")))
            })
            .map_err(|failure| Box::new((failure, Asked::default())))?;
        let field = |name: &str| {
            with.get(name)
                .and_then(|value| value.as_str())
                .map(str::to_string)
        };
        let asked = || Asked {
            path: field("path"),
            folder: field("folder"),
            from: field("from"),
        };
        Self::plan_with(key, binding, &with).map_err(|failure| Box::new((failure, asked())))
    }

    fn plan_with(
        key: &NodeKey,
        binding: &crate::runtime::RunBinding,
        with: &toml::Table,
    ) -> Result<Plan, Failure> {
        let text = |name: &str| -> Result<Option<String>, Failure> {
            match with.get(name) {
                None => Ok(None),
                Some(value) => value
                    .as_str()
                    .map(|text| Some(text.to_string()))
                    .ok_or_else(|| invalid(key, format!("`with.{name}` must be text"))),
            }
        };
        let path = text("path")?
            .filter(|path| !path.trim().is_empty())
            .ok_or_else(|| invalid(key, "`with.path` is required"))?;
        let folder = match text("folder")?.as_deref().map(str::trim) {
            None | Some("task") => DocumentFolder::Task,
            Some("group") => DocumentFolder::Group,
            Some(other) => {
                return Err(invalid(
                    key,
                    format!("`with.folder` must be `task` or `group`, not {other:?}"),
                ));
            }
        };
        let content = match (text("text")?, text("from")?) {
            (Some(text), None) => text.into_bytes(),
            (None, Some(from)) => read_from(&binding.worktree.path, from.trim())
                .map_err(|detail| refused(key, detail))?,
            _ => {
                return Err(invalid(
                    key,
                    "a document-write node takes exactly one of `with.text` and `with.from`",
                ));
            }
        };
        Ok(Plan {
            path,
            folder,
            content,
        })
    }
}

impl BuiltinNode for DocumentWriteNode {
    fn start(&self, start: BuiltinStart<'_>) -> Result<(), Failure> {
        let binding = binding(&start)?;
        let (run, key) = (start.run.to_string(), start.key.clone());
        let attempt = attempt_of_dir(&binding.attempt_dir);
        let run_dir = binding.run_dir.clone();
        let submit = self.submit.clone();
        let id = (run.clone(), key.clone(), start.try_number);
        let plan = match Self::plan(&start) {
            Ok(plan) => plan,
            Err(refused_with) => {
                let (refusal, asked) = *refused_with;
                // The try fails with the refusal as the app's thread shows it.
                let tree = binding.worktree.path.clone();
                return self.tries.spawn(id, move |_, _| {
                    let (reply, answer) = oneshot::channel();
                    submit(LandJob::Refuse(PlanRefusal {
                        run_dir,
                        tree,
                        path: asked.path,
                        folder: asked.folder,
                        from: asked.from,
                        failure: refusal,
                        reply,
                    }));
                    let _receipt = futures::executor::block_on(answer).map_err(|_| {
                        failure(
                            FailureReason::ServiceUnavailable,
                            &key,
                            "the document could not be handed to the app",
                        )
                    })??;
                    Ok::<Value, Failure>(Value::Null)
                });
            }
        };
        self.tries.spawn(id, move |_, _| {
            let (reply, answer) = oneshot::channel();
            submit(LandJob::Land(Landing {
                run,
                key: key.clone(),
                attempt,
                run_dir,
                path: plan.path,
                folder: plan.folder,
                content: plan.content,
                reply,
            }));
            let receipt = futures::executor::block_on(answer).map_err(|_| {
                failure(
                    FailureReason::ServiceUnavailable,
                    &key,
                    "the document could not be handed to the app",
                )
            })??;
            Ok::<Value, Failure>(json!({
                "document": {
                    "path": receipt.path,
                    "commit": receipt.commit,
                    "replaced": receipt.replaced,
                }
            }))
        })
    }

    fn poll(&self) -> Vec<Finish> {
        self.tries.poll()
    }

    fn stop(&self, tries: &[(String, NodeKey)]) {
        self.tries.stop(tries);
    }

    fn recover(&self, run: &str, keys: &[NodeKey]) {
        for key in keys {
            (self.submit)(LandJob::Recover {
                run: run.to_string(),
                key: key.clone(),
                attempt: None,
            });
        }
    }
}

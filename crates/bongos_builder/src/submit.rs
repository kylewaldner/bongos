//! `propose_tasks` in the builder: the [`ProposalSink`] registered at init.
//!
//! A call is refused while `task_builder.enabled` is false. Its root is the call's `task`, else
//! the calling session's own task (a manual session must pass `task`). The input is rendered as
//! proposal text and analyzed as the proposal view does; a proposal with an error is refused with
//! what is wrong in the tool's field terms, and nothing is written.
//!
//! A valid proposal takes the next number under the root's `proposals/` directory (created on
//! first use): `<n>.proposal.txt` is claimed with `create_new`, so nothing is ever overwritten,
//! and a number taken meanwhile moves on to the next one. The claimed path is attested (who asked
//! and the hash of the text) and marked as judged before any content lands, so the watcher never
//! queues it on its own: the submit path owns the file. The text is written to a hidden
//! `.<uuid>.proposal.partial` beside it, which no proposal scan reads, and renamed over the claim.
//! When the write or the rename fails, the claim is left empty (an empty file is untouched to the
//! watcher), the attestation is dropped and the call answers an error. A crash after the claim
//! leaves the same empty file; the next call takes the next number.
//!
//! Whether the proposal may apply on its own is decided with the attested caller, never with what
//! the text claims (D10, D13). When something makes it wait, the answer is `pending` with the
//! reason, which the "needs you" source shows too. Otherwise the call reserves its root before it
//! claims a number and, once the content landed, queues the proposal on the builder's auto-apply
//! queue (one at a time, in number order per root), where the writer decides again on the tree it
//! holds. The call waits for that apply and answers `applied`, or `pending` with the reason the
//! writer refused it; a refused apply is not retried. A call cancelled before its proposal is
//! queued drops its reservation, attestation and judgment.

use std::path::{Path, PathBuf};
use std::rc::Weak;
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use bongos_builder_model::apply::file_hash;
use bongos_builder_model::tool::{self, Explained, Rendered};
use bongos_builder_model::{LiveSet, Severity, diff, next_number, preview};
use bongos_mcp::ProposalSink;
use bongos_mcp_model::{
    ProposalStatus, ProposeTasksInput, ProposeTasksOutput, SessionIdentity, SessionKind,
};
use bongos_work::WorkStore;
use bongos_work::model::layout::{PROPOSALS_DIR, proposal_file};
use bongos_work::model::store::WorkTree;
use fs::{CreateOptions, Fs, RemoveOptions, RenameOptions};
use gpui::{App, AsyncApp, Task};

use crate::actions::OFF_MESSAGE;
use crate::later::{self, Attestation, Caller, Chats, Later, Switch, chats, errors, wait_reason};
use crate::live::{self, KnownNames};
use crate::view;

/// How many numbers after the first free one a call tries before it gives up.
const MAX_TRIES: u32 = 100;

/// The suffix of the hidden file a proposal's text is written to before it is renamed in place.
pub(crate) const PARTIAL_SUFFIX: &str = ".proposal.partial";

/// What `propose_tasks` says when the work tree is not loaded.
pub(crate) const NO_TREE_TEXT: &str = "the work tree is not loaded";

/// The file operations a submit needs, so tests can make one of them fail.
pub(crate) trait ProposalFs {
    async fn create_dir(&self, path: &Path) -> Result<()>;
    /// Creates an empty file at `path`, failing when anything is there.
    async fn create_new(&self, path: &Path) -> Result<()>;
    async fn exists(&self, path: &Path) -> bool;
    async fn canonicalize(&self, path: &Path) -> Result<PathBuf>;
    async fn write(&self, path: &Path, bytes: &[u8]) -> Result<()>;
    /// Renames `from` over `to`, which exists.
    async fn rename_over(&self, from: &Path, to: &Path) -> Result<()>;
    async fn remove(&self, path: &Path) -> Result<()>;
}

/// The work store's file system.
pub(crate) struct StoreFs(pub Arc<dyn Fs>);

impl ProposalFs for StoreFs {
    async fn create_dir(&self, path: &Path) -> Result<()> {
        self.0.create_dir(path).await
    }

    async fn create_new(&self, path: &Path) -> Result<()> {
        self.0
            .create_file(
                path,
                CreateOptions {
                    overwrite: false,
                    ignore_if_exists: false,
                },
            )
            .await
    }

    async fn exists(&self, path: &Path) -> bool {
        self.0.metadata(path).await.ok().flatten().is_some()
    }

    async fn canonicalize(&self, path: &Path) -> Result<PathBuf> {
        self.0.canonicalize(path).await
    }

    async fn write(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        self.0.write(path, bytes).await
    }

    async fn rename_over(&self, from: &Path, to: &Path) -> Result<()> {
        self.0
            .rename(
                from,
                to,
                RenameOptions {
                    overwrite: true,
                    ..RenameOptions::default()
                },
            )
            .await
    }

    async fn remove(&self, path: &Path) -> Result<()> {
        self.0
            .remove_file(
                path,
                RemoveOptions {
                    ignore_if_not_exists: true,
                    ..RemoveOptions::default()
                },
            )
            .await
    }
}

/// The builder's [`ProposalSink`].
pub(crate) struct BuilderSink;

impl ProposalSink for BuilderSink {
    fn submit(
        &self,
        identity: SessionIdentity,
        input: ProposeTasksInput,
        cx: &mut App,
    ) -> Task<Result<ProposeTasksOutput, String>> {
        if !Switch::read(cx).enabled {
            return Task::ready(Err(OFF_MESSAGE.to_string()));
        }
        let Some(store) = WorkStore::global(cx) else {
            return Task::ready(Err(NO_TREE_TEXT.to_string()));
        };
        let Some(tree) = store.read(cx).snapshot() else {
            return Task::ready(Err(NO_TREE_TEXT.to_string()));
        };
        let fs = StoreFs(store.read(cx).fs());
        submit_on(fs, &tree, identity, input, cx)
    }
}

/// Registers [`BuilderSink`] as the `propose_tasks` sink.
pub(crate) fn install(cx: &mut App) {
    cx.set_global(bongos_mcp::ProposalSinkGlobal(Arc::new(BuilderSink)));
}

/// A checked proposal, ready to be saved.
pub(crate) struct Prepared {
    root: String,
    task_dir: PathBuf,
    first: u32,
    input: ProposeTasksInput,
    comment: tool::Caller,
    caller: Caller,
    summary: String,
    warnings: Vec<String>,
    /// Why it waits, decided with the attested caller; `None` when it may apply on its own.
    wait: Option<String>,
}

/// What a `propose_tasks` call owns until its proposal is queued or answered: its reservation of
/// the root and the attestation and judgment of its file. Dropped while it still owns them (the
/// call was cancelled), it gives them back.
pub(crate) struct Owned {
    ticket: Option<u64>,
    path: Option<PathBuf>,
    /// Gone once the builder's state is.
    alive: Weak<()>,
    cx: AsyncApp,
}

impl Owned {
    /// Gives everything back now.
    fn release(&mut self, cx: &mut AsyncApp) {
        let (ticket, path) = (self.ticket.take(), self.path.take());
        cx.update(|cx| later::release(ticket, path.as_deref(), cx));
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        let (ticket, path) = (self.ticket.take(), self.path.take());
        if (ticket.is_none() && path.is_none()) || self.alive.strong_count() == 0 {
            return;
        }
        let alive = self.alive.clone();
        let cx = self.cx.clone();
        // Never inside the update that dropped the call.
        self.cx
            .foreground_executor()
            .spawn(async move {
                if alive.strong_count() > 0 {
                    cx.update(|cx| later::release(ticket, path.as_deref(), cx));
                }
            })
            .detach();
    }
}

/// `propose_tasks` for `identity` on `tree` with the file system `fs`: refused while the builder
/// is off, checked, then saved as the next proposal of its root.
pub(crate) fn submit_on<F: ProposalFs + 'static>(
    fs: F,
    tree: &WorkTree,
    identity: SessionIdentity,
    input: ProposeTasksInput,
    cx: &mut App,
) -> Task<Result<ProposeTasksOutput, String>> {
    let switch = Switch::read(cx);
    if !switch.enabled {
        return Task::ready(Err(OFF_MESSAGE.to_string()));
    }
    let live = live::collect(tree, cx);
    let names = live::known_names(cx);
    let chats = chats(cx);
    let prepared = match prepare(&identity, input, tree, &live, names, &chats, switch) {
        Ok(prepared) => prepared,
        Err(message) => return Task::ready(Err(message)),
    };
    let reservation = if prepared.wait.is_none() {
        later::reserve(prepared.root.clone(), cx)
    } else {
        None
    };
    let owned = Owned {
        ticket: reservation,
        path: None,
        alive: cx
            .try_global::<Later>()
            .map_or_else(Weak::new, Later::alive),
        cx: cx.to_async(),
    };
    cx.spawn(async move |cx| save(&fs, prepared, owned, cx).await)
}

/// Who `identity` is, for the comment line of the file and for its attestation.
fn callers(identity: &SessionIdentity, chats: &Chats) -> (tool::Caller, Caller) {
    match &identity.kind {
        SessionKind::Chat { chat_id } => {
            let name = chats
                .get(chat_id)
                .map_or_else(|| identity.label.clone(), |owner| owner.name.clone());
            (
                tool::Caller::Chat {
                    name: name.clone(),
                    id: chat_id.clone(),
                },
                Caller::Chat {
                    id: chat_id.clone(),
                    name,
                },
            )
        }
        SessionKind::Step {
            run,
            node,
            workflow,
            ..
        } => (
            tool::Caller::Workflow(workflow.clone()),
            Caller::Step {
                workflow: workflow.clone(),
                run: run.clone(),
                node: node.clone(),
            },
        ),
        SessionKind::Manual => (tool::Caller::ManualSession, Caller::Manual),
    }
}

/// The refusal of a proposal with the errors `errors`.
fn rejection(errors: Vec<String>) -> String {
    Explained {
        errors,
        warnings: Vec::new(),
    }
    .rejection()
    .unwrap_or_default()
}

/// Resolves the root, renders the input as the root's next proposal and checks it as the
/// proposal view does. An error is the refusal for the caller; nothing is written.
fn prepare(
    identity: &SessionIdentity,
    input: ProposeTasksInput,
    tree: &WorkTree,
    live: &LiveSet,
    names: KnownNames,
    chats: &Chats,
    switch: Switch,
) -> Result<Prepared, String> {
    let root = match identity.kind {
        SessionKind::Manual => input.task.clone(),
        _ => input.task.clone().or_else(|| identity.task.clone()),
    }
    .ok_or_else(|| "this session has no task; pass `task`, an id from list_tasks".to_string())?;
    let task = tree
        .task_by_id(&root)
        .ok_or_else(|| format!("no task has the id {root}; pass an id from list_tasks"))?;
    let (comment, caller) = callers(identity, chats);
    let first = next_number(task);
    let rendered = tool::render(&input, first, &root, &comment)
        .map_err(|error| rejection(vec![format!("{error}.")]))?;
    let analysis = view::analyze(
        &rendered.text,
        first,
        &root,
        tree,
        live,
        switch.todo_warning,
        switch.chat_text,
        names.clone(),
    );
    let checks = view::checks(first, &root, switch.todo_warning, &names);
    let explained = tool::explain(&rendered, tree, &checks);
    if errors(&analysis.problems) > 0 {
        return Err(explained.rejection().unwrap_or_else(|| {
            rejection(
                analysis
                    .problems
                    .iter()
                    .filter(|problem| problem.severity == Severity::Error)
                    .map(|problem| format!("{}.", problem.message.trim_end_matches('.')))
                    .collect(),
            )
        }));
    }
    let diff = diff(&analysis.parsed, tree, live, &names.choices());
    let summary = preview::summary(&diff);
    let wait = wait_reason(
        &analysis.parsed,
        &diff,
        first,
        tree,
        chats,
        switch,
        Some(&caller),
    );
    Ok(Prepared {
        root,
        task_dir: task.dir.clone(),
        first,
        input,
        comment,
        caller,
        summary,
        warnings: explained.warnings,
        wait,
    })
}

/// The text of `prepared` as proposal `number`.
fn text_for(prepared: &Prepared, number: u32) -> Result<Rendered, String> {
    tool::render(&prepared.input, number, &prepared.root, &prepared.comment)
        .map_err(|error| rejection(vec![format!("{error}.")]))
}

/// Records that `path` is being saved with content of `hash`: attested and judged, so the
/// watcher never queues it on its own.
fn own(path: &Path, attestation: Attestation, cx: &mut AsyncApp) {
    cx.update(|cx| {
        if cx.has_global::<Later>() {
            let later = cx.global_mut::<Later>();
            later
                .judged
                .insert(path.to_path_buf(), attestation.hash.clone());
            later.attest(path.to_path_buf(), attestation);
        }
    });
}

/// Claims the first free number from `first` under `dir` with `create_new`.
async fn claim<F: ProposalFs>(fs: &F, task_dir: &Path, first: u32) -> Result<(u32, PathBuf)> {
    let dir = task_dir.join(PROPOSALS_DIR);
    fs.create_dir(&dir)
        .await
        .with_context(|| format!("could not create {}", dir.display()))?;
    for number in first..first.saturating_add(MAX_TRIES) {
        let path = proposal_file(task_dir, number);
        match fs.create_new(&path).await {
            Ok(()) => return Ok((number, path)),
            // Taken since the number was chosen: try the next one.
            Err(_) if fs.exists(&path).await => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("could not create {}", path.display()));
            }
        }
    }
    bail!(
        "no free proposal number from {first} to {}",
        first.saturating_add(MAX_TRIES) - 1
    )
}

/// Saves `prepared` as the next proposal of its root, then answers `pending` with why it waits,
/// or queues its auto-apply and answers how that went.
async fn save<F: ProposalFs>(
    fs: &F,
    prepared: Prepared,
    mut owned: Owned,
    cx: &mut AsyncApp,
) -> Result<ProposeTasksOutput, String> {
    let (number, claimed) = match claim(fs, &prepared.task_dir, prepared.first).await {
        Ok(claimed) => claimed,
        Err(error) => {
            owned.release(cx);
            return Err(format!("could not save the proposal: {error:#}"));
        }
    };
    if let Some(ticket) = owned.ticket {
        cx.update(|cx| later::reserved_number(ticket, number, cx));
    }
    // From here on the claim stays, empty when the content never lands.
    let path = match fs.canonicalize(&claimed).await {
        Ok(path) => path,
        Err(error) => {
            owned.release(cx);
            return Err(format!("could not save proposal {number}: {error:#}"));
        }
    };
    let text = match text_for(&prepared, number) {
        Ok(rendered) => rendered.text,
        Err(error) => {
            owned.release(cx);
            return Err(error);
        }
    };
    let attestation = Attestation {
        hash: file_hash(text.as_bytes()),
        caller: prepared.caller.clone(),
        reason: prepared.input.why.clone().unwrap_or_default(),
    };
    own(&path, attestation, cx);
    owned.path = Some(path.clone());
    let partial = path.with_file_name(format!(".{}{PARTIAL_SUFFIX}", uuid::Uuid::new_v4()));
    let written = match fs.write(&partial, text.as_bytes()).await {
        Ok(()) => fs.rename_over(&partial, &path).await,
        Err(error) => Err(error),
    };
    if let Err(error) = written {
        owned.release(cx);
        fs.remove(&partial).await.ok();
        return Err(format!("could not save proposal {number}: {error:#}"));
    }
    // The content landed: the attestation and the judgment stay with the file.
    owned.path = None;
    let bytes: Arc<[u8]> = Arc::from(text.into_bytes());
    let root = prepared.root.clone();
    let answer = |status, reason| ProposeTasksOutput {
        proposal: number,
        path: path.to_string_lossy().into_owned(),
        status,
        reason,
        summary: prepared.summary.clone(),
        warnings: prepared.warnings.clone(),
    };
    if let Some(reason) = prepared.wait.clone() {
        let held = (path.clone(), root, bytes, reason.clone());
        cx.update(|cx| {
            let (path, root, bytes, reason) = held;
            later::hold_submitted(path, root, number, bytes, reason, cx)
        });
        return Ok(answer(ProposalStatus::Pending, Some(reason)));
    }
    let ticket = owned.ticket.take();
    let queued = path.clone();
    let Some(applied) = cx.update(|cx| later::enqueue(queued, ticket, root, number, bytes, cx))
    else {
        return Ok(answer(
            ProposalStatus::Pending,
            Some(NO_TREE_TEXT.to_string()),
        ));
    };
    Ok(match applied.await {
        Ok(Ok(_)) => answer(ProposalStatus::Applied, None),
        Ok(Err(reason)) => answer(ProposalStatus::Pending, Some(reason)),
        Err(_) => answer(
            ProposalStatus::Pending,
            Some("it waits to be applied".to_string()),
        ),
    })
}

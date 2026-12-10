//! Proposals written later, and the automatic apply inside the writer's subtree (D13).
//!
//! A proposal file that appears or changes reaches the builder through the work store's watcher,
//! as a `Changed` event with a new mtime in `Task::files`. Each scan reads the new or changed
//! `proposals/<n>.proposal.txt` files on the background executor (the others come from the last
//! scan) and classifies every proposal against the new tree: applied or rejected as it is,
//! untouched (its diff is empty), with errors, waiting for Kyle, or one that may apply on its own.
//!
//! A proposal may apply on its own when `task_builder.enabled` is true, the effective switch of
//! its root's project is on (D15), an [`Attestation`] for its path carries the hash of the file's
//! current content and names a chat indexed under a task T, its root is T or under T, the root
//! has no open `plans` todo, no record of its number exists, it has no error, and its diff changes
//! something without a drop, a move, a removed edge to another level, a kept line, a rename or
//! kind change of the root, or a split whose keeper is not marked. Everything else
//! waits, and the "needs you" source (see [`crate::needs_you`]) reports it on its root.
//!
//! Who made a proposal comes only from its attestation, which the `propose_tasks` tool hands over
//! through [`Later::attest`] before the file content lands; it is kept in memory only. The `by`
//! line of a file is never read for identity: a `by chat <id>` file without a matching attestation
//! is text a chat wrote and waits, and a hand edit changes the hash, so the proposal waits too. An
//! empty file (a number claimed whose content never came) is left alone.
//!
//! The auto-apply goes through the same writer command as `task: apply proposal`
//! ([`apply_command`]), by `agent`, and the decision is made again inside the writer, on the tree
//! it holds, the file read and the running work collected just before the write is queued:
//! never on the scanned snapshot. One proposal is applied at a time, in number order per root.
//!
//! Each file content (by hash) is judged for an auto-apply once: when it first shows up after the
//! first scan. So the builder's own writes (`task.toml`, which the watcher reports too) never
//! trigger an apply, a failed auto-apply is not retried until the file changes, and a proposal
//! that waited never applies on its own later. Files present at the first scan (at start, or when
//! the builder or the store is turned on) are only classified, never applied on their own. A file
//! `propose_tasks` saves is judged by the submit path (see [`crate::submit`]) before its content
//! lands, so the watcher never queues it: the submit queues it itself through [`enqueue`] when
//! nothing makes it wait, and waits for the answer of its apply.
//!
//! A call that may apply reserves its root through [`reserve`] before it claims a number, so a
//! queued proposal of the same root never runs before a smaller number a call is still saving.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::SystemTime;

use futures::channel::oneshot;

use bongos_builder_model::apply::{APPLIED_EVENT, Request, file_hash};
use bongos_builder_model::{
    By, Diff, KeeperSource, LiveSet, Op, Parsed, Severity, applied_summary, diff, fingerprint,
};
use bongos_chat::ChatStore;
use bongos_work::model::commands::{Change, Context as WorkContext, Outcome, Write};
use bongos_work::model::store::{Task, WorkTree};
use bongos_work::model::{Author, TodoRole, TodoState, now};
use bongos_work::{LandingVerdict, NeedsYouRegistry, WorkStore, WorkStoreEvent, WriteOutcome};
use gpui::{App, AppContext as _, Global};
use settings::{ChatTextProposals, Settings as _, SettingsStore};
use workspace::{MultiWorkspace, Workspace};

use crate::actions::show_toast;
use crate::apply::apply_command;
use crate::auto_apply::switch_on;
use crate::choose::proposal_number;
use crate::live::KnownNames;
use crate::{TaskBuilderSettings, live, view};

/// Who runs an auto-apply, in the history and the writer's context.
pub(crate) const AGENT: &str = "agent";

/// Who made a proposal, as the tool that wrote it says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Caller {
    /// A chat, by its id and name.
    Chat { id: String, name: String },
    /// A node of a workflow run.
    Step {
        workflow: String,
        run: String,
        node: String,
    },
    /// A person, by hand.
    Manual,
}

/// What the tool that wrote a proposal file says about it: the hash of the content it wrote, who
/// asked for it and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attestation {
    /// [`file_hash`] of the content written.
    pub hash: String,
    pub caller: Caller,
    pub reason: String,
}

/// The chat an attestation names: the task it is indexed under and its name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChatOwner {
    pub task_id: String,
    pub name: String,
}

/// Every chat indexed under a task, by id.
pub(crate) type Chats = HashMap<String, ChatOwner>;

/// The chats the tests say exist, instead of the chat store's index.
#[cfg(test)]
pub(crate) struct TestChats(pub Chats);

#[cfg(test)]
impl Global for TestChats {}

/// When set, every auto-apply fails inside the writer with this reason (tests only).
#[cfg(test)]
pub(crate) struct FailAutoApply(pub Option<String>);

#[cfg(test)]
impl Global for FailAutoApply {}

/// The settings an auto-apply reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Switch {
    /// `task_builder.enabled`.
    pub enabled: bool,
    /// `task_builder.auto_apply`, which a project's `auto_apply_proposals` overrides.
    pub global: bool,
    /// `task_builder.todo_warning`.
    pub todo_warning: u32,
    /// `task_builder.chat_text_proposals`.
    pub chat_text: ChatTextProposals,
}

impl Switch {
    pub(crate) fn read(cx: &App) -> Self {
        let settings = TaskBuilderSettings::get_global(cx);
        Self {
            enabled: settings.enabled,
            global: settings.auto_apply,
            todo_warning: settings.todo_warning,
            chat_text: settings.chat_text_proposals,
        }
    }
}

/// What a proposal file is waiting for, as the last scan or auto-apply saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    /// Applied or rejected as it is now.
    Settled,
    /// Its diff is empty, as an untouched file of `task: propose` is.
    Untouched,
    /// It has this many errors.
    Problems(usize),
    /// It waits for Kyle.
    Pending,
    /// Its auto-apply is queued or running.
    Applying,
    /// Its auto-apply failed, or the `propose_tasks` call that saved it waits, for this reason;
    /// it waits for Kyle.
    Failed(String),
}

/// One proposal file of the last scan.
#[derive(Clone, Debug)]
pub(crate) struct Entry {
    /// The task whose directory holds the file, which is the proposal's root.
    pub task_id: String,
    pub number: u32,
    pub mtime: SystemTime,
    pub bytes: Arc<[u8]>,
    pub hash: String,
    pub status: Status,
    /// The scan found it may apply on its own.
    auto: bool,
}

/// The builder's view of the proposal files of the tree.
#[derive(Default)]
pub(crate) struct Later {
    /// By absolute path.
    pub entries: BTreeMap<PathBuf, Entry>,
    /// The hash of each file when it was last judged for an auto-apply.
    pub judged: HashMap<PathBuf, String>,
    /// The first scan since start (or since the builder or the store was turned on) is done.
    baseline_done: bool,
    scanning: bool,
    /// A `Changed` event came during the scan.
    dirty: bool,
    /// The proposals waiting for their auto-apply, in order.
    queue: VecDeque<PathBuf>,
    applying: bool,
    /// The `task_builder.enabled` the last settings change saw.
    enabled: bool,
    /// Auto-applies queued on the writer, for tests.
    pub attempts: usize,
    /// What the tool that wrote each file says about it, by absolute path; in memory only.
    pub attested: HashMap<PathBuf, Attestation>,
    /// The `propose_tasks` calls waiting for the auto-apply of the file at each path.
    waiters: HashMap<PathBuf, Vec<oneshot::Sender<Answer>>>,
    /// The `propose_tasks` calls that may apply on their own and are not queued yet, by ticket:
    /// their root and, once claimed, their number.
    reserved: HashMap<u64, (String, Option<u32>)>,
    next_ticket: u64,
    /// Lives as long as this global, so a call dropped after the app knows it is gone.
    alive: Rc<()>,
}

/// What a `propose_tasks` call waiting for its auto-apply hears: the history line of the apply,
/// or why it was not applied.
pub(crate) type Answer = Result<String, String>;

impl Global for Later {}

impl Later {
    /// Records `attestation` for the proposal file at `path`, before its content lands. It counts
    /// only while the file's content hashes to its hash, and is dropped once the proposal applies.
    pub fn attest(&mut self, path: PathBuf, attestation: Attestation) {
        self.attested.insert(path, attestation);
    }

    /// A handle that is gone once this global is.
    pub(crate) fn alive(&self) -> Weak<()> {
        Rc::downgrade(&self.alive)
    }

    /// No scan or auto-apply is running or waiting.
    #[cfg(test)]
    pub(crate) fn is_idle(&self) -> bool {
        !self.scanning && !self.dirty && !self.applying && self.queue.is_empty()
    }
}

/// [`Later::attest`] for callers outside the builder; does nothing before the builder is set up.
pub fn attest(path: PathBuf, attestation: Attestation, cx: &mut App) {
    if cx.has_global::<Later>() {
        cx.global_mut::<Later>().attest(path, attestation);
    }
}

/// Reserves the place of a `propose_tasks` call on the root `root` that may apply on its own:
/// until it is queued or released, no queued proposal of `root` with a larger number (or any,
/// before its number is claimed) starts. Answers the ticket; `None` before the builder is set up.
pub(crate) fn reserve(root: String, cx: &mut App) -> Option<u64> {
    if !cx.has_global::<Later>() {
        return None;
    }
    let later = cx.global_mut::<Later>();
    let ticket = later.next_ticket;
    later.next_ticket += 1;
    later.reserved.insert(ticket, (root, None));
    Some(ticket)
}

/// The call of `ticket` claimed `number`.
pub(crate) fn reserved_number(ticket: u64, number: u32, cx: &mut App) {
    if cx.has_global::<Later>()
        && let Some((_, reserved)) = cx.global_mut::<Later>().reserved.get_mut(&ticket)
    {
        *reserved = Some(number);
    }
}

/// A `propose_tasks` call ended before its proposal was queued: drops its reservation and,
/// when its content never landed or the call was cancelled, the attestation and judgment of
/// `path`, then starts what its reservation held back.
pub(crate) fn release(ticket: Option<u64>, path: Option<&Path>, cx: &mut App) {
    if !cx.has_global::<Later>() {
        return;
    }
    let later = cx.global_mut::<Later>();
    if let Some(ticket) = ticket {
        later.reserved.remove(&ticket);
    }
    if let Some(path) = path {
        later.attested.remove(path);
        later.judged.remove(path);
    }
    run_queue(cx);
}

/// The entry of a proposal `propose_tasks` saved at `path` before a scan lists it.
fn submitted_entry(root: String, number: u32, bytes: Arc<[u8]>) -> Entry {
    Entry {
        task_id: root,
        number,
        // Never the file's: the next scan reads it again.
        mtime: SystemTime::UNIX_EPOCH,
        hash: file_hash(&bytes),
        bytes,
        status: Status::Pending,
        auto: false,
    }
}

/// The proposal `number` of `root` that `propose_tasks` saved at `path` with `bytes` waits for
/// `reason`, which the "needs you" source shows.
pub(crate) fn hold_submitted(
    path: PathBuf,
    root: String,
    number: u32,
    bytes: Arc<[u8]>,
    reason: String,
    cx: &mut App,
) {
    if !cx.has_global::<Later>() {
        return;
    }
    // Always the submitted content: a scan may have listed the claim while it was still empty,
    // and the next scan keeps the wait only when the hash is the content's.
    let mut entry = submitted_entry(root, number, bytes);
    entry.status = Status::Failed(reason);
    cx.global_mut::<Later>().entries.insert(path, entry);
    NeedsYouRegistry::changed(cx);
}

/// Queues the auto-apply of the proposal `number` of `root` that `propose_tasks` saved at
/// `path` with `bytes`, in place of the reservation `ticket`. Answers what the call hears once the
/// apply ran; `None` (with the reservation dropped) when there is no work store to apply it on.
pub(crate) fn enqueue(
    path: PathBuf,
    ticket: Option<u64>,
    root: String,
    number: u32,
    bytes: Arc<[u8]>,
    cx: &mut App,
) -> Option<oneshot::Receiver<Answer>> {
    if !cx.has_global::<Later>() {
        return None;
    }
    let has_store = WorkStore::global(cx).is_some();
    let later = cx.global_mut::<Later>();
    if let Some(ticket) = ticket {
        later.reserved.remove(&ticket);
    }
    if !has_store {
        run_queue(cx);
        return None;
    }
    // Always the submitted content, as in [`hold_submitted`].
    let mut entry = submitted_entry(root, number, bytes);
    entry.status = Status::Applying;
    later.entries.insert(path.clone(), entry);
    let (sender, receiver) = oneshot::channel();
    later.waiters.entry(path.clone()).or_default().push(sender);
    // A scan never queues a file the submit judged, but a path is never queued twice.
    if !later.queue.contains(&path) {
        later.queue.push_back(path);
    }
    NeedsYouRegistry::changed(cx);
    run_queue(cx);
    Some(receiver)
}

/// Tells the calls waiting for the auto-apply of `path` how it went.
fn answer(later: &mut Later, path: &Path, result: &Answer) {
    for sender in later.waiters.remove(path).unwrap_or_default() {
        sender.send(result.clone()).ok();
    }
}

/// Starts watching: the store's `Changed` events and the builder's `enabled` setting.
pub(crate) fn install(cx: &mut App) {
    let enabled = TaskBuilderSettings::get_global(cx).enabled;
    cx.set_global(Later {
        enabled,
        ..Later::default()
    });
    if let Some(store) = WorkStore::global(cx) {
        cx.subscribe(&store, |_, event, cx| {
            if *event == WorkStoreEvent::Changed {
                changed(cx);
            }
        })
        .detach();
    }
    cx.observe_global::<SettingsStore>(|cx| {
        let enabled = TaskBuilderSettings::get_global(cx).enabled;
        if cx.global::<Later>().enabled != enabled {
            cx.global_mut::<Later>().enabled = enabled;
            changed(cx);
        }
    })
    .detach();
    changed(cx);
}

/// Something may have changed: scan, or scan again after the running scan.
fn changed(cx: &mut App) {
    let later = cx.global_mut::<Later>();
    if later.scanning {
        later.dirty = true;
        return;
    }
    scan(cx);
}

/// The chats indexed under a task, by id.
pub(crate) fn chats(cx: &App) -> Chats {
    #[cfg(test)]
    if let Some(chats) = cx.try_global::<TestChats>() {
        return chats.0.clone();
    }
    let Some(store) = ChatStore::global(cx) else {
        return Chats::default();
    };
    store
        .read(cx)
        .index()
        .values()
        .filter_map(|indexed| {
            let record = indexed.entry.record()?;
            Some((
                record.id.clone(),
                ChatOwner {
                    task_id: indexed.task_id.clone()?,
                    name: record.name.clone(),
                },
            ))
        })
        .collect()
}

/// Forgets every file, so the next scan is a first one again; a call waiting for a queued
/// auto-apply hears `reason`.
fn reset(later: &mut Later, reason: &str) {
    for path in std::mem::take(&mut later.queue) {
        answer(later, &path, &Err(reason.to_string()));
    }
    later.entries.clear();
    later.judged.clear();
    later.baseline_done = false;
}

fn scan(cx: &mut App) {
    let switch = Switch::read(cx);
    let tree = WorkStore::global(cx).and_then(|store| store.read(cx).snapshot());
    let (Some(tree), true) = (tree, switch.enabled) else {
        // The store or the builder is off: nothing is classified.
        let reason = if switch.enabled {
            "the work tree is not loaded"
        } else {
            "the task builder is off"
        };
        let later = cx.global_mut::<Later>();
        let had = !later.entries.is_empty();
        reset(later, reason);
        if had {
            NeedsYouRegistry::changed(cx);
        }
        return;
    };
    let Some(store) = WorkStore::global(cx) else {
        return;
    };
    let fs = store.read(cx).fs();
    let live = live::collect(&tree, cx);
    let workflow_names = live::known_names(cx);
    let chats = chats(cx);
    let later = cx.global_mut::<Later>();
    later.scanning = true;
    let attested = later.attested.clone();
    later.dirty = false;
    let previous: HashMap<PathBuf, (SystemTime, Arc<[u8]>)> = later
        .entries
        .iter()
        .map(|(path, entry)| (path.clone(), (entry.mtime, entry.bytes.clone())))
        .collect();
    let read = cx.background_spawn(async move {
        let mut scanned = Vec::new();
        for task in tree.tasks() {
            let Some(task_id) = task.id() else {
                continue;
            };
            for (relative, mtime) in &task.files {
                let Some(number) = proposal_number(relative) else {
                    continue;
                };
                let path = task.dir.join(relative);
                let bytes = match previous.get(&path) {
                    Some((seen, bytes)) if seen == mtime => bytes.clone(),
                    _ => match fs.load_bytes(&path).await {
                        Ok(bytes) => Arc::from(bytes),
                        // Gone or unreadable since the store listed it: the next event says.
                        Err(_) => continue,
                    },
                };
                let hash = file_hash(&bytes);
                let caller = attested
                    .get(&path)
                    .filter(|attestation| attestation.hash == hash)
                    .map(|attestation| &attestation.caller);
                let (status, auto) = classify(
                    &bytes,
                    number,
                    task,
                    &hash,
                    &tree,
                    &live,
                    workflow_names.clone(),
                    &chats,
                    switch,
                    caller,
                );
                scanned.push((
                    path,
                    Entry {
                        task_id: task_id.to_string(),
                        number,
                        mtime: *mtime,
                        bytes,
                        hash,
                        status,
                        auto,
                    },
                ));
            }
        }
        scanned
    });
    cx.spawn(async move |cx| {
        let scanned = read.await;
        cx.update(|cx| finish_scan(scanned, cx));
    })
    .detach();
}

/// The status of proposal `number` of `task` with the file `bytes` (of hash `hash`) on `tree`,
/// and whether it may apply on its own.
#[allow(clippy::too_many_arguments)]
fn classify(
    bytes: &[u8],
    number: u32,
    task: &Task,
    hash: &str,
    tree: &WorkTree,
    live: &LiveSet,
    workflow_names: KnownNames,
    chats: &Chats,
    switch: Switch,
    caller: Option<&Caller>,
) -> (Status, bool) {
    // A number claimed whose content never came: nothing to say about it.
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return (Status::Untouched, false);
    }
    let settled = task.file.as_ref().is_some_and(|file| {
        file.proposals
            .iter()
            .rev()
            .find(|record| record.number == number)
            .is_some_and(|record| record.hash == hash)
    });
    if settled {
        return (Status::Settled, false);
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return (Status::Problems(1), false);
    };
    let Some(task_id) = task.id() else {
        return (Status::Pending, false);
    };
    let choices = workflow_names.choices();
    let analysis = view::analyze(
        text,
        number,
        task_id,
        tree,
        live,
        switch.todo_warning,
        switch.chat_text,
        workflow_names,
    );
    let errors = errors(&analysis.problems);
    if errors > 0 {
        return (Status::Problems(errors), false);
    }
    let diff = diff(&analysis.parsed, tree, live, &choices);
    if diff.is_empty() {
        return (Status::Untouched, false);
    }
    let auto = wait_reason(&analysis.parsed, &diff, number, tree, chats, switch, caller).is_none();
    (Status::Pending, auto)
}

pub(crate) fn errors(problems: &[bongos_builder_model::Problem]) -> usize {
    problems
        .iter()
        .filter(|problem| problem.severity == Severity::Error)
        .count()
}

/// The wait reason of a `by chat` file no attestation matches.
pub(crate) const TEXT_REASON: &str =
    "written as text: only proposals made with propose_tasks apply on their own";

/// Why the proposal `parsed` (number `number`, with the diff `diff` against `tree`) waits for
/// Kyle, or `None` when it may apply on its own (D13). The proposal has no error. `caller` is
/// who an attestation matching the file's current content names; the `by` line only picks the
/// reason of a file without one.
pub(crate) fn wait_reason(
    parsed: &Parsed,
    diff: &Diff,
    number: u32,
    tree: &WorkTree,
    chats: &Chats,
    switch: Switch,
    caller: Option<&Caller>,
) -> Option<String> {
    if !switch.enabled {
        return Some("the task builder is off".to_string());
    }
    let (chat_id, chat_name) = match caller {
        Some(Caller::Chat { id, name }) => (id, name),
        Some(Caller::Step { workflow, .. }) => {
            return Some(format!("proposed by a step of the workflow {workflow}"));
        }
        Some(Caller::Manual) => return Some("proposed by hand".to_string()),
        None => {
            return Some(match parsed.header.by.as_ref().map(|by| &by.value) {
                Some(By::Chat(_)) => TEXT_REASON.to_string(),
                Some(By::Kyle) | None => "written by Kyle".to_string(),
                Some(By::Workflow(name)) => format!("written by the workflow {name}"),
            });
        }
    };
    let Some(owner) = chats.get(chat_id) else {
        return Some(format!("chat {chat_id} is not on a task"));
    };
    let Some(root) = tree.task_by_id(&diff.root) else {
        return Some("its root is not in the tree".to_string());
    };
    let inside = tree
        .task_by_id(&owner.task_id)
        .and_then(|owner| owner.id())
        .is_some_and(|owner_id| tree.is_ancestor(owner_id, &diff.root));
    if !inside {
        return Some(format!(
            "{} is outside the subtree of chat {}",
            root.slug, chat_name
        ));
    }
    if !switch_on(tree, &diff.root, switch.global) {
        return Some("auto apply is off".to_string());
    }
    let Some(file) = root.file.as_ref() else {
        return Some(format!("the task file of {} does not read", root.slug));
    };
    let planning = file
        .todos
        .iter()
        .any(|todo| todo.role == Some(TodoRole::Plans) && todo.state == TodoState::Open);
    if planning {
        return Some("it plans its root".to_string());
    }
    if file.proposals.iter().any(|record| record.number == number) {
        return Some(format!("proposal {number} was applied or rejected before"));
    }
    if let Some(refusal) = &diff.refusal {
        return Some(refusal.clone());
    }
    if diff.is_empty() {
        return Some("it changes nothing".to_string());
    }
    diff.ops.iter().find_map(|op| match op {
        Op::Cancel { .. } => Some("it drops a task".to_string()),
        Op::Move { .. } => Some("it moves a task".to_string()),
        Op::RemoveDependency { .. } => Some("it removes an edge to another level".to_string()),
        Op::Kept { .. } => Some("it has a kept line".to_string()),
        Op::Rename { id, .. } if *id == diff.root => Some("it renames its root".to_string()),
        Op::SetKind { id, .. } if *id == diff.root => {
            Some("it changes its root's kind".to_string())
        }
        Op::Split {
            keeper: Some(keeper),
            ..
        } if keeper.source != KeeperSource::Marked => {
            Some("it splits a leaf without marking the keeper".to_string())
        }
        _ => None,
    })
}

/// The context of an auto-apply of a proposal attested by `caller`: the agent, in the caller's
/// chat when it is one.
pub(crate) fn agent_context(caller: &Caller) -> WorkContext {
    let mut author = Author::agent(AGENT);
    if let Caller::Chat { id, .. } = caller {
        author = author.with_chat(id.clone());
    }
    WorkContext::new(AGENT, now()).with_author(author)
}

/// The history line and toast of an auto-apply: `agent applied proposal 2: added 1 task (chat
/// <name>): <why>`.
pub(crate) fn agent_line(number: u32, summary: &str, chat: &str, why: Option<&str>) -> String {
    let prefix = format!("proposal {number} applied: ");
    let what = summary.strip_prefix(&prefix).unwrap_or(summary);
    let mut line = format!("{AGENT} applied proposal {number}: {what} (chat {chat})");
    if let Some(why) = why.map(str::trim).filter(|why| !why.is_empty()) {
        line.push_str(": ");
        line.push_str(why);
    }
    line
}

/// The writer's command of an auto-apply of proposal `number` held by the task `holder`: the
/// decision of [`wait_reason`] taken again on the writer's `tree`, with the file's `bytes`, its
/// `attestation` and the running work `live` collected just before the write was queued (the
/// attestation counts only when its hash is the hash of `bytes`), then [`apply_command`], the
/// command of `task: apply proposal`, on the diff it computes here. The root's history says
/// [`agent_line`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn auto_apply_command(
    bytes: &[u8],
    holder: &str,
    number: u32,
    chats: &Chats,
    switch: Switch,
    tree: &WorkTree,
    ctx: &WorkContext,
    live: &LiveSet,
    workflow_names: KnownNames,
    attestation: Option<&Attestation>,
) -> Outcome {
    let text =
        std::str::from_utf8(bytes).map_err(|_| format!("proposal {number} is not UTF-8 text"))?;
    let hash = file_hash(bytes);
    let caller = attestation
        .filter(|attestation| attestation.hash == hash)
        .map(|attestation| &attestation.caller);
    let choices = workflow_names.choices();
    let analysis = view::analyze(
        text,
        number,
        holder,
        tree,
        live,
        switch.todo_warning,
        switch.chat_text,
        workflow_names,
    );
    let errors = errors(&analysis.problems);
    if errors > 0 {
        return Err(format!("proposal {number} has errors"));
    }
    let parsed = analysis.parsed;
    let diff = diff(&parsed, tree, live, &choices);
    if let Some(reason) = wait_reason(&parsed, &diff, number, tree, chats, switch, caller) {
        return Err(format!("not applied on its own: {reason}"));
    }
    let chat = match caller {
        Some(Caller::Chat { name, .. }) => name.as_str(),
        _ => "",
    };
    let summary = applied_summary(number, &diff);
    let line = agent_line(
        number,
        &summary,
        chat,
        parsed.header.why.as_ref().map(|why| why.value.as_str()),
    );
    let request = Request {
        fingerprint: fingerprint(&diff, &choices, &hash),
        parsed,
        choices,
    };
    let mut change = apply_command(&request, holder, number, tree, ctx, live, bytes)?;
    relabel(&mut change, holder, &summary, &line);
    Ok(change)
}

/// Puts `line` in place of `summary` at the start of the root's `proposal applied` entry.
fn relabel(change: &mut Change, root: &str, summary: &str, line: &str) {
    let swap = |detail: &mut Option<String>| {
        if let Some(text) = detail
            && let Some(rest) = text.strip_prefix(summary)
        {
            *text = format!("{line}{rest}");
        }
    };
    swap(&mut change.entry.detail);
    for write in &mut change.writes {
        if let Write::Task { file, .. } = write
            && file.id == root
            && let Some(entry) = file.history.last_mut()
            && entry.event == APPLIED_EVENT
        {
            swap(&mut entry.detail);
        }
    }
}

/// Marks the proposal `number` of the task `root` as pending with `reason` (a failed check, a
/// wait for a person), so the needs-you source reports it.
pub(crate) fn hold(root: &str, number: u32, reason: String, cx: &mut App) {
    if cx.has_global::<Later>() {
        for entry in cx.global_mut::<Later>().entries.values_mut() {
            if entry.task_id == root && entry.number == number {
                entry.status = Status::Failed(reason.clone());
            }
        }
    }
    NeedsYouRegistry::changed(cx);
}

/// Takes the scan in: keeps the state of auto-applies running or failed on unchanged files,
/// judges every new file content once, queues the ones that may apply on their own and tells
/// the registry.
pub(crate) fn finish_scan(scanned: Vec<(PathBuf, Entry)>, cx: &mut App) {
    let later = cx.global_mut::<Later>();
    later.scanning = false;
    let baseline = !later.baseline_done;
    later.baseline_done = true;
    let mut entries = BTreeMap::new();
    let mut queued = Vec::new();
    for (path, mut entry) in scanned {
        if let Some(old) = later.entries.get(&path)
            && old.hash == entry.hash
            && entry.status == Status::Pending
            && matches!(old.status, Status::Applying | Status::Failed(_))
        {
            entry.status = old.status.clone();
        }
        // A scan whose read began while the claim was empty and ended after `propose_tasks`
        // queued or held its content: the attested content's entry stays, or the wait reason
        // would be lost until the next scan.
        if let Some(old) = later.entries.get(&path)
            && matches!(old.status, Status::Applying | Status::Failed(_))
            && later
                .attested
                .get(&path)
                .is_some_and(|attestation| attestation.hash == old.hash)
            && entry.bytes.is_empty()
        {
            entries.insert(path, old.clone());
            continue;
        }
        // An empty file (a claimed number whose content has not landed) is not judged, so a
        // judgment made before the content lands stays.
        let empty = entry.bytes.iter().all(u8::is_ascii_whitespace);
        if !empty && later.judged.get(&path) != Some(&entry.hash) {
            later.judged.insert(path.clone(), entry.hash.clone());
            if !baseline && entry.auto {
                entry.status = Status::Applying;
                queued.push((entry.task_id.clone(), entry.number, path.clone()));
            }
        }
        entries.insert(path, entry);
    }
    // A file `propose_tasks` saved may not be listed yet; its judgment, and the entry of its
    // apply or its wait, stay.
    let attested = &later.attested;
    for (path, old) in &later.entries {
        if !entries.contains_key(path)
            && attested.contains_key(path)
            && matches!(old.status, Status::Applying | Status::Failed(_))
        {
            entries.insert(path.clone(), old.clone());
        }
    }
    later
        .judged
        .retain(|path, _| entries.contains_key(path) || attested.contains_key(path));
    later.queue.retain(|path| entries.contains_key(path));
    later.entries = entries;
    queued.sort();
    later
        .queue
        .extend(queued.into_iter().map(|(_, _, path)| path));
    let again = later.dirty;
    NeedsYouRegistry::changed(cx);
    if again {
        changed(cx);
    }
    run_queue(cx);
}

/// Whether the queued proposal at `path` waits for a smaller number of its root: queued, or
/// reserved by a `propose_tasks` call (one with no number yet holds back every number).
fn held_back(later: &Later, path: &Path) -> bool {
    let Some(entry) = later.entries.get(path) else {
        return false;
    };
    let before = |root: &str, number: Option<u32>| {
        root == entry.task_id && number.is_none_or(|number| number < entry.number)
    };
    later
        .reserved
        .values()
        .any(|(root, number)| before(root, *number))
        || later.queue.iter().any(|other| {
            other != path
                && later
                    .entries
                    .get(other)
                    .is_some_and(|other| before(&other.task_id, Some(other.number)))
        })
}

/// Starts the next queued auto-apply unless one is running: the first in the queue that no
/// smaller number of its root holds back.
fn run_queue(cx: &mut App) {
    let Some(store) = WorkStore::global(cx) else {
        return;
    };
    let later = cx.global_mut::<Later>();
    if later.applying {
        return;
    }
    // A queued file the last scan no longer lists is dropped.
    let mut gone: Vec<PathBuf> = Vec::new();
    let mut kept: VecDeque<PathBuf> = VecDeque::new();
    for path in std::mem::take(&mut later.queue) {
        if later.entries.contains_key(&path) {
            kept.push_back(path);
        } else {
            gone.push(path);
        }
    }
    later.queue = kept;
    for path in gone {
        answer(
            later,
            &path,
            &Err("the proposal file is no longer in the tree".to_string()),
        );
    }
    let Some(index) = later.queue.iter().position(|path| !held_back(later, path)) else {
        return;
    };
    let Some(path) = later.queue.remove(index) else {
        return;
    };
    let Some(entry) = later.entries.get(&path).cloned() else {
        return;
    };
    later.applying = true;
    later.attempts += 1;
    let fs = store.read(cx).fs();
    #[cfg(test)]
    let injected = cx
        .try_global::<FailAutoApply>()
        .and_then(|fail| fail.0.clone());
    cx.spawn(async move |cx| {
        let number = entry.number;
        // The file as it is now, never the scanned bytes.
        let result = match fs.load_bytes(&path).await {
            Err(error) => Err(format!("could not read proposal {number}: {error}")),
            Ok(bytes) => {
                let write = cx.update(|cx| {
                    let hash = file_hash(&bytes);
                    cx.global_mut::<Later>()
                        .judged
                        .insert(path.clone(), hash.clone());
                    // The running work, the chats and the settings now, right before the write
                    // is queued.
                    let live = store
                        .read(cx)
                        .snapshot()
                        .map(|now| live::collect(&now, cx))
                        .unwrap_or_default();
                    let workflow_names = live::known_names(cx);
                    let chats = chats(cx);
                    let switch = Switch::read(cx);
                    let holder = entry.task_id.clone();
                    let attestation = cx.global::<Later>().attested.get(&path).cloned();
                    let mut ctx = match attestation
                        .as_ref()
                        .filter(|attestation| attestation.hash == hash)
                    {
                        Some(attestation) => agent_context(&attestation.caller),
                        None => agent_context(&Caller::Manual),
                    };
                    ctx.author.proposal = Some((holder.clone(), number));
                    let watch = bongos_work::watch_landings(cx);
                    let write = store.update(cx, |store, cx| {
                        store.write_outcome(
                            ctx,
                            move |tree, ctx| {
                                #[cfg(test)]
                                if let Some(reason) = &injected {
                                    return Err(reason.clone());
                                }
                                auto_apply_command(
                                    &bytes,
                                    &holder,
                                    number,
                                    &chats,
                                    switch,
                                    tree,
                                    ctx,
                                    &live,
                                    workflow_names.clone(),
                                    attestation.as_ref(),
                                )
                            },
                            cx,
                        )
                    });
                    (watch, write)
                });
                let (watch, write) = write;
                match write.await {
                    Ok(WriteOutcome::Applied(change)) => {
                        Ok(change.entry.detail.unwrap_or_default())
                    }
                    // A working copy waits to land: the approval hooks judge it. Inside the
                    // chat's subtree it lands; otherwise it waits for a person, and a failed
                    // check holds it, both reported as pending with the reason.
                    Ok(WriteOutcome::Landing { change, change_id }) => {
                        match watch.verdict(&change_id).await {
                            LandingVerdict::Landed => Ok(change.entry.detail.unwrap_or_default()),
                            LandingVerdict::Held(reason) | LandingVerdict::Ended(reason) => {
                                Err(reason)
                            }
                        }
                    }
                    Err(error) => Err(error.to_string()),
                }
            }
        };
        cx.update(|cx| finish_apply(path, result, cx));
    })
    .detach();
}

/// Whether the tree records the content the last run read from `path` as the latest record of
/// its proposal.
fn recorded_as_applied(path: &Path, cx: &App) -> bool {
    let later = cx.global::<Later>();
    let (Some(entry), Some(hash)) = (later.entries.get(path), later.judged.get(path)) else {
        return false;
    };
    let Some(tree) = WorkStore::global(cx).and_then(|store| store.read(cx).snapshot()) else {
        return false;
    };
    tree.tasks()
        .into_iter()
        .find(|task| task.id() == Some(entry.task_id.as_str()))
        .and_then(|task| task.file.as_ref())
        .is_some_and(|file| {
            file.proposals
                .iter()
                .rev()
                .find(|record| record.number == entry.number)
                .is_some_and(|record| &record.hash == hash)
        })
}

/// Records how the auto-apply went, toasts a success and starts the next one.
pub(crate) fn finish_apply(path: PathBuf, result: Result<String, String>, cx: &mut App) {
    // A path queued twice for edited content runs twice on the same file; the second run is
    // refused because the first one applied it. The tree says so, so that is not a failure.
    let recorded = result.is_err() && recorded_as_applied(&path, cx);
    let later = cx.global_mut::<Later>();
    later.applying = false;
    let status = match &result {
        Ok(_) => Status::Settled,
        Err(_) if recorded => Status::Settled,
        Err(error) => Status::Failed(error.clone()),
    };
    if status == Status::Settled {
        later.attested.remove(&path);
    }
    if let Some(entry) = later.entries.get_mut(&path) {
        entry.status = status;
    }
    // A failure is not retried: the file stays judged, so only an edit queues it again.
    answer(later, &path, &result);
    if let Ok(line) = result {
        toast(line, cx);
    }
    NeedsYouRegistry::changed(cx);
    run_queue(cx);
}

/// Shows `message` in the active window's workspace, else in any.
fn toast(message: String, cx: &mut App) {
    let active = cx
        .active_window()
        .and_then(|window| window.downcast::<MultiWorkspace>());
    let others = cx
        .windows()
        .into_iter()
        .filter_map(|window| window.downcast::<MultiWorkspace>());
    let workspace: Option<gpui::Entity<Workspace>> = active
        .into_iter()
        .chain(others)
        .find_map(|window| Some(window.read(cx).ok()?.workspace().clone()));
    match workspace {
        Some(workspace) => workspace.update(cx, |workspace, cx| show_toast(workspace, message, cx)),
        None => log::info!("{message}"),
    }
}

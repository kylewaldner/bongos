//! Fakes of the seams the checks engine reads: the task source, the workflow runs, the fix queue
//! of flaky tests and the repository of the flaky registry.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use bongos_checks_model::flaky::{self, FlakeId, Platform, Registry};
use bongos_project_repo::{ProjectRepo, StateWriter};
use bongos_project_repo_model::{Author, ChangeMeta};
use bongos_workflow::RunId;
use futures::channel::oneshot;
use gpui::{App, Task};

use crate::ChecksError;
use crate::flaky_guard::{diff, proven, read_facts};
use crate::flaky_seams::{FlakyItemState, FlakyQueue, ItemRef, Sighting};

/// A fake's failure text as the error of a seam.
fn fail(text: impl Into<String>) -> ChecksError {
    ChecksError::Failed(anyhow::anyhow!(text.into()))
}
use crate::flaky_state::{ChangeKind, get_proof};
use crate::flaky_writer::{LandOutcome, RegistryRepo, WRITER};
use crate::task_source::{TaskChecks, TaskSource};
use crate::task_tree::{ProjectRunTree, RunWorktrees};

/// A [`TaskSource`] whose answers the test sets; everything it holds is behind a cell, so a test
/// changes it while the engine holds the source.
#[derive(Default)]
pub struct FakeTaskSource {
    /// The tasks by id.
    pub tasks: RefCell<BTreeMap<String, TaskChecks>>,
    /// The ids of the tasks that are done or cancelled.
    pub done: RefCell<HashSet<String>>,
    /// The primary checkout of each code repository by name.
    pub repositories: RefCell<BTreeMap<String, PathBuf>>,
    /// The open project repositories. When none is set, the project of the first task is the
    /// only one.
    pub projects: RefCell<Vec<ProjectRepo>>,
    /// The open project repository of each project task.
    pub project_tasks: RefCell<BTreeMap<String, ProjectRepo>>,
    /// Whether a project is found by its id; off, none is.
    pub open: Cell<bool>,
}

impl FakeTaskSource {
    /// A source that knows `task` under its id.
    pub fn with_task(self, task: TaskChecks) -> Self {
        self.tasks.borrow_mut().insert(task.task_id.clone(), task);
        self
    }

    /// A source in which the tasks `ids` are done.
    pub fn with_done(self, ids: &[&str]) -> Self {
        self.done
            .borrow_mut()
            .extend(ids.iter().map(|id| id.to_string()));
        self
    }

    /// A source that has the code repository `name` checked out at `path`.
    pub fn with_repository(self, name: &str, path: PathBuf) -> Self {
        self.repositories
            .borrow_mut()
            .insert(name.to_string(), path);
        self
    }

    /// A source with `repo` open, found by its id.
    pub fn with_project(self, repo: ProjectRepo) -> Self {
        self.projects.borrow_mut().push(repo);
        self.open.set(true);
        self
    }

    /// A source in which `repo` is the open repository of the project task `task_id`.
    pub fn with_project_of_task(self, task_id: &str, repo: ProjectRepo) -> Self {
        self.project_tasks
            .borrow_mut()
            .insert(task_id.to_string(), repo);
        self
    }
}

impl TaskSource for FakeTaskSource {
    fn task(&self, task_id: &str, _: &App) -> Option<TaskChecks> {
        self.tasks.borrow().get(task_id).cloned()
    }

    fn done_tasks(&self, _: &App) -> HashSet<String> {
        self.done.borrow().clone()
    }

    fn code_repository(&self, name: &str, _: &App) -> Option<PathBuf> {
        self.repositories.borrow().get(name).cloned()
    }

    fn project(&self, project_id: &str, cx: &App) -> Option<ProjectRepo> {
        if !self.open.get() {
            return None;
        }
        self.projects(cx)
            .into_iter()
            .find(|repo| repo.location().id == project_id)
    }

    fn projects(&self, _: &App) -> Vec<ProjectRepo> {
        let projects = self.projects.borrow();
        if !projects.is_empty() {
            return projects.clone();
        }
        self.tasks
            .borrow()
            .values()
            .map(|task| task.project.clone())
            .take(1)
            .collect()
    }

    fn project_of_task(&self, task_id: &str, _: &App) -> Option<ProjectRepo> {
        self.project_tasks.borrow().get(task_id).cloned()
    }
}

/// A workflow engine with no run at all.
pub struct NoRuns;

impl RunWorktrees for NoRuns {
    fn active(&self, _: &str, _: &App) -> Option<(RunId, PathBuf)> {
        None
    }

    fn last_ended(&self, _: &str, _: &App) -> Option<(RunId, PathBuf)> {
        None
    }
}

/// The workflow engine's answers, set by the test; it is only ever asked.
#[derive(Default)]
pub struct FakeRuns {
    /// The active run of every task and its worktree.
    pub active: RefCell<Option<(RunId, PathBuf)>>,
    /// The run of every task that ended last and its worktree.
    pub ended: RefCell<Option<(RunId, PathBuf)>>,
    /// How often [`RunWorktrees::active`] was asked.
    pub asked: Cell<u32>,
    /// The worktree of every fan-out branch.
    pub branch: RefCell<Option<PathBuf>>,
    /// What every project run works on.
    pub project_run: RefCell<Option<ProjectRunTree>>,
    /// The project repository the engine placed every run in.
    pub placed: RefCell<Option<ProjectRepo>>,
    /// The task every run works on: `Some(None)` is no task, and unset is no task too.
    pub task: RefCell<Option<Option<String>>>,
    /// The workflow every run runs, when set.
    pub workflow: RefCell<Option<String>>,
}

impl RunWorktrees for FakeRuns {
    fn active(&self, _: &str, _: &App) -> Option<(RunId, PathBuf)> {
        self.asked.set(self.asked.get() + 1);
        self.active.borrow().clone()
    }

    fn last_ended(&self, _: &str, _: &App) -> Option<(RunId, PathBuf)> {
        self.ended.borrow().clone()
    }

    fn task_of(&self, _: &str, _: &App) -> Option<String> {
        self.task.borrow().clone().flatten()
    }

    fn branch_worktree(&self, _: &str, _: &str, _: u32, _: &App) -> Option<PathBuf> {
        self.branch.borrow().clone()
    }

    fn project_run(&self, _: &str, _: &App) -> Option<ProjectRunTree> {
        self.project_run.borrow().clone()
    }

    fn project_of_run(&self, _: &str, _: &App) -> Option<ProjectRepo> {
        self.placed.borrow().clone()
    }

    fn workflow_of(&self, _: &str, _: &App) -> Option<String> {
        self.workflow.borrow().clone()
    }
}

/// The fix queue every [`FakeQueue`] holds its items in.
pub const FAKE_QUEUE: &str = "fixes";

/// A call of [`FlakyQueue`], named by [`FakeQueue::forbid`] and [`FakeQueue::refuse`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum QueueCall {
    File,
    Item,
    ReopenCounted,
    Close,
    Note,
    DoneItems,
}

/// How a [`FakeQueue`] files a sighting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FileStyle {
    /// Folds the sighting into the live item of its signature, reopens the latest done one first
    /// (counting an attempt), and otherwise opens a new item.
    #[default]
    Fold,
    /// Finds the item of the signature, whatever its state (there must be one), and reopens it
    /// with an attempt when it is done; the sighting itself is not kept.
    Reopen,
}

/// An item of a [`FakeQueue`].
#[derive(Clone, Debug)]
pub struct FakeItem {
    pub id: String,
    pub signature: String,
    pub state: FlakyItemState,
    pub attempts: u32,
    pub sightings: Vec<Sighting>,
}

#[derive(Default)]
struct QueueState {
    items: Vec<FakeItem>,
    style: FileStyle,
    /// While set, every call fails with [`ChecksError::NoQueue`].
    down: bool,
    /// While set, only `item` fails.
    item_down: bool,
    /// An unknown id is an error rather than a `Missing` item.
    strict_items: bool,
    /// While set, every call but `done_items` answers this item, and `done_items` none.
    answer_all: Option<ItemRef>,
    /// The calls that panic, each with its message.
    forbidden: BTreeMap<QueueCall, String>,
    /// The calls that fail, each with its error.
    refused: BTreeMap<QueueCall, String>,
    /// Released at the next filing, so every later write to it fails.
    release_at_file: Option<Arc<StateWriter>>,
    /// The filings that reached the queue while it was up.
    files: u32,
    /// The key of every sighting filed, up or down, in order.
    filed: Vec<String>,
    /// The closes that took, each with its reason.
    closes: Vec<(String, String)>,
    /// The counted reopens that took, each with its reason.
    reopens: Vec<(String, String)>,
    /// The notes written, each with its item.
    notes: Vec<(String, String)>,
    /// How many of the next closes fail.
    close_failures: u32,
    /// How many of the next notes fail.
    note_failures: u32,
}

/// A fix queue held in memory, with the knobs the tests of the flaky registry turn. Its items
/// are `fixes#1`, `fixes#2`... in the order they were added or opened.
#[derive(Clone, Default)]
pub struct FakeQueue {
    state: Rc<RefCell<QueueState>>,
    /// How many callbacks were given to [`FlakyQueue::changed`].
    pub watchers: Rc<Cell<u32>>,
}

impl FakeQueue {
    /// A queue that refuses every call with [`ChecksError::NoQueue`], while it records the key of every
    /// sighting filed and counts its watchers.
    pub fn no_queue() -> Self {
        let queue = FakeQueue::default();
        queue.down(true);
        queue
    }

    /// The queue with an item of `signature` in `state`, named after the items before it.
    pub fn with_item(self, signature: &str, state: FlakyItemState) -> Self {
        let id = format!("{FAKE_QUEUE}#{}", self.state.borrow().items.len() + 1);
        self.with_item_id(&id, signature, state)
    }

    /// The queue with the item `id` of `signature` in `state`.
    pub fn with_item_id(self, id: &str, signature: &str, state: FlakyItemState) -> Self {
        self.state.borrow_mut().items.push(FakeItem {
            id: id.to_string(),
            signature: signature.to_string(),
            state,
            attempts: 0,
            sightings: Vec::new(),
        });
        self
    }

    pub fn file_style(self, style: FileStyle) -> Self {
        self.state.borrow_mut().style = style;
        self
    }

    /// The queue answering an unknown id with an error instead of a `Missing` item.
    pub fn strict_items(self) -> Self {
        self.state.borrow_mut().strict_items = true;
        self
    }

    /// The queue answering `item` to every call, and no done item.
    pub fn answer_all(self, item: ItemRef) -> Self {
        self.state.borrow_mut().answer_all = Some(item);
        self
    }

    /// The queue panicking with `why` when `call` is made.
    pub fn forbid(self, call: QueueCall, why: &str) -> Self {
        self.state
            .borrow_mut()
            .forbidden
            .insert(call, why.to_string());
        self
    }

    /// The queue failing `call` with `error`.
    pub fn refuse(self, call: QueueCall, error: &str) -> Self {
        self.state
            .borrow_mut()
            .refused
            .insert(call, error.to_string());
        self
    }

    pub fn down(&self, down: bool) {
        self.state.borrow_mut().down = down;
    }

    pub fn item_down(&self, down: bool) {
        self.state.borrow_mut().item_down = down;
    }

    pub fn release_at_file(&self, state: &Arc<StateWriter>) {
        self.state.borrow_mut().release_at_file = Some(state.clone());
    }

    /// Fails the next `count` closes.
    pub fn close_failures(&self, count: u32) {
        self.state.borrow_mut().close_failures = count;
    }

    /// Fails the next `count` notes.
    pub fn note_failures(&self, count: u32) {
        self.state.borrow_mut().note_failures = count;
    }

    /// Moves the item `id` to `to`.
    pub fn set_item_state(&self, id: &str, to: FlakyItemState) {
        let mut state = self.state.borrow_mut();
        let item = state.items.iter_mut().find(|item| item.id == id).unwrap();
        item.state = to;
    }

    pub fn files(&self) -> u32 {
        self.state.borrow().files
    }

    pub fn filed(&self) -> Vec<String> {
        self.state.borrow().filed.clone()
    }

    /// Each item: id, state, sightings.
    pub fn items(&self) -> Vec<(String, FlakyItemState, usize)> {
        self.state
            .borrow()
            .items
            .iter()
            .map(|item| (item.id.clone(), item.state, item.sightings.len()))
            .collect()
    }

    pub fn sightings(&self, id: &str) -> Vec<Sighting> {
        self.state
            .borrow()
            .items
            .iter()
            .find(|item| item.id == id)
            .map(|item| item.sightings.clone())
            .unwrap_or_default()
    }

    /// The state and attempts of the item `id`.
    pub fn item_state(&self, id: &str) -> (FlakyItemState, u32) {
        let state = self.state.borrow();
        let item = state.items.iter().find(|item| item.id == id).unwrap();
        (item.state, item.attempts)
    }

    pub fn closes(&self) -> Vec<(String, String)> {
        self.state.borrow().closes.clone()
    }

    pub fn reopens(&self) -> Vec<(String, String)> {
        self.state.borrow().reopens.clone()
    }

    pub fn notes(&self) -> Vec<(String, String)> {
        self.state.borrow().notes.clone()
    }

    fn reference(item: &FakeItem) -> ItemRef {
        ItemRef {
            queue: FAKE_QUEUE.to_string(),
            id: item.id.clone(),
            state: item.state,
            attempts: item.attempts,
            sightings: item.sightings.len() as u32,
        }
    }

    /// What every call answers before it looks at the items: a panic when `call` is forbidden,
    /// its error when refused, the fixed item, or [`ChecksError::NoQueue`] while down.
    fn preempt(&self, call: QueueCall) -> Option<Result<ItemRef, ChecksError>> {
        let state = self.state.borrow();
        if let Some(why) = state.forbidden.get(&call) {
            unreachable!("{why}");
        }
        if let Some(error) = state.refused.get(&call) {
            return Some(Err(fail(error.clone())));
        }
        if let Some(item) = &state.answer_all {
            return Some(Ok(item.clone()));
        }
        if state.down {
            return Some(Err(ChecksError::NoQueue));
        }
        None
    }
}

impl FlakyQueue for FakeQueue {
    fn file(&self, queue: &str, sighting: &Sighting) -> Task<Result<ItemRef, ChecksError>> {
        self.state.borrow_mut().filed.push(sighting.key.clone());
        let fold = self.state.borrow().style == FileStyle::Fold;
        if fold && self.state.borrow().answer_all.is_none() {
            assert_eq!(queue, FAKE_QUEUE);
        }
        if let Some(answer) = self.preempt(QueueCall::File) {
            return Task::ready(answer);
        }
        let mut state = self.state.borrow_mut();
        state.files += 1;
        if let Some(store) = state.release_at_file.take() {
            store.release();
        }
        if !fold {
            let item = state
                .items
                .iter_mut()
                .find(|item| item.signature == sighting.signature)
                .expect("the item of the sighting");
            if item.state == FlakyItemState::Done {
                item.state = FlakyItemState::Open;
                item.attempts += 1;
            }
            return Task::ready(Ok(FakeQueue::reference(item)));
        }
        let live = |item: &FakeItem| {
            item.signature == sighting.signature
                && matches!(item.state, FlakyItemState::Open | FlakyItemState::Claimed)
        };
        if !state.items.iter().any(live)
            && let Some(done) = state.items.iter_mut().rev().find(|item| {
                item.signature == sighting.signature && item.state == FlakyItemState::Done
            })
        {
            done.state = FlakyItemState::Open;
            done.attempts += 1;
        }
        if let Some(item) = state.items.iter_mut().find(|item| live(item)) {
            item.sightings.push(sighting.clone());
            return Task::ready(Ok(FakeQueue::reference(item)));
        }
        let id = format!("{FAKE_QUEUE}#{}", state.items.len() + 1);
        state.items.push(FakeItem {
            id,
            signature: sighting.signature.clone(),
            state: FlakyItemState::Open,
            attempts: 0,
            sightings: vec![sighting.clone()],
        });
        let item = state.items.last().expect("just pushed");
        Task::ready(Ok(FakeQueue::reference(item)))
    }

    fn item(&self, _queue: &str, id: &str) -> Task<Result<ItemRef, ChecksError>> {
        if let Some(answer) = self.preempt(QueueCall::Item) {
            return Task::ready(answer);
        }
        let state = self.state.borrow();
        if state.item_down {
            return Task::ready(Err(ChecksError::NoQueue));
        }
        Task::ready(match state.items.iter().find(|item| item.id == id) {
            Some(item) => Ok(FakeQueue::reference(item)),
            None if state.strict_items => Err(fail("no such item")),
            None => Ok(ItemRef {
                queue: FAKE_QUEUE.to_string(),
                id: id.to_string(),
                state: FlakyItemState::Missing,
                attempts: 0,
                sightings: 0,
            }),
        })
    }

    fn reopen_counted(
        &self,
        _queue: &str,
        id: &str,
        why: &str,
    ) -> Task<Result<ItemRef, ChecksError>> {
        if let Some(answer) = self.preempt(QueueCall::ReopenCounted) {
            return Task::ready(answer);
        }
        let mut state = self.state.borrow_mut();
        let item = state.items.iter_mut().find(|item| item.id == id).unwrap();
        if item.state != FlakyItemState::Done {
            return Task::ready(Err(fail(format!("{id} is not done"))));
        }
        item.state = FlakyItemState::Open;
        item.attempts += 1;
        let reference = FakeQueue::reference(item);
        state.reopens.push((id.to_string(), why.to_string()));
        Task::ready(Ok(reference))
    }

    fn close(&self, _queue: &str, id: &str, why: &str) -> Task<Result<ItemRef, ChecksError>> {
        if let Some(answer) = self.preempt(QueueCall::Close) {
            return Task::ready(answer);
        }
        let mut state = self.state.borrow_mut();
        if state.close_failures > 0 {
            state.close_failures -= 1;
            return Task::ready(Err(fail("the queue is busy")));
        }
        let item = state.items.iter_mut().find(|item| item.id == id).unwrap();
        item.state = FlakyItemState::Closed;
        let reference = FakeQueue::reference(item);
        state.closes.push((id.to_string(), why.to_string()));
        Task::ready(Ok(reference))
    }

    fn note(&self, _queue: &str, id: &str, note: &str) -> Task<Result<ItemRef, ChecksError>> {
        if let Some(answer) = self.preempt(QueueCall::Note) {
            return Task::ready(answer);
        }
        let mut state = self.state.borrow_mut();
        if state.note_failures > 0 {
            state.note_failures -= 1;
            return Task::ready(Err(fail("the queue is busy")));
        }
        let item = state.items.iter().find(|item| item.id == id).unwrap();
        let reference = FakeQueue::reference(item);
        state.notes.push((id.to_string(), note.to_string()));
        Task::ready(Ok(reference))
    }

    fn done_items(&self, queue: &str) -> Task<Result<Vec<(ItemRef, String)>, ChecksError>> {
        match self.preempt(QueueCall::DoneItems) {
            Some(Err(error)) => return Task::ready(Err(error)),
            Some(Ok(_)) => return Task::ready(Ok(Vec::new())),
            None => {}
        }
        assert_eq!(queue, FAKE_QUEUE);
        let state = self.state.borrow();
        Task::ready(Ok(state
            .items
            .iter()
            .filter(|item| item.state == FlakyItemState::Done)
            .map(|item| (FakeQueue::reference(item), item.signature.clone()))
            .collect()))
    }

    fn changed(&self, _callback: Box<dyn Fn(&mut App)>) {
        self.watchers.set(self.watchers.get() + 1);
    }
}

/// What the next landing of a [`FakeRegistryRepo`] does, set by [`FakeRegistryRepo::script`];
/// a landing with no script is judged by the repository's preset.
pub enum Script {
    /// Another change lands on master first (its text gets `# moved\n`), then the copy is judged.
    MoveMaster,
    Refuse(String),
    Fail(String),
    /// Waits for the sender (or its drop) before it is judged.
    Gate(oneshot::Receiver<()>),
    /// Sent as a pull request: the change waits until [`FakeRegistryRepo::merge`] or
    /// [`FakeRegistryRepo::abandon`].
    Send,
}

/// How a [`FakeRegistryRepo`] judges a landing no script decides.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Judge {
    /// A copy made before master moved is refused as `MasterMoved`; otherwise it lands and
    /// master's revision counts up.
    #[default]
    ByRevision,
    /// The refusals, then the landing guard's proof check, then a sending, else the copy lands.
    IntoMaster,
}

struct RegistryCopy {
    /// Master's revision when the copy was made.
    base: u32,
    author: Author,
    text: Option<String>,
    /// Whether the copy is in a landing now.
    landing: bool,
}

#[derive(Default)]
struct RegistryState {
    judge: Judge,
    /// Whether `open_copies` answers the copies of the author that are not landing.
    lists_copies: bool,
    master: Option<String>,
    revision: u32,
    copies: BTreeMap<String, RegistryCopy>,
    next_id: u32,
    script: VecDeque<Script>,
    /// Every landing with no script moves master first.
    always_move: bool,
    /// How many of the next landings are refused.
    refusals: u32,
    /// Whether the next landing is sent as a pull request.
    send_next: bool,
    /// How many of the next discards fail.
    failing_discards: u32,
    /// While set, reading master fails.
    master_down: bool,
    /// The next read of master waits for this gate.
    master_gate: Option<oneshot::Receiver<()>>,
    /// Runs once right after the next landing.
    after_land: Option<Box<dyn FnOnce()>>,
    /// The state stores whose proofs each landing looks at.
    proofs: Vec<Arc<StateWriter>>,
    /// At each landing judged by revision while a store is watched: the record ids of the proof
    /// row of the change in some watched store, if any.
    proofs_seen: Vec<Option<Vec<String>>>,
    /// At each landing judged by revision while a store is watched: whether the landing guard's
    /// own proof check passed every difference in some watched store.
    guarded: Vec<bool>,
    /// The changes sent as a pull request that wait for it, each with its text.
    waiting: BTreeMap<String, Option<String>>,
    /// What was called, in order.
    calls: Vec<String>,
    /// The changes that landed, in order.
    landed: Vec<String>,
}

/// The repository of the flaky registry held in memory, with the knobs the tests of the registry
/// writer, the filer and the closer turn. Its working copies are `c1`, `c2`... in the order they
/// were made; every landing must come from [`WRITER`].
#[derive(Clone, Default)]
pub struct FakeRegistryRepo {
    state: Rc<RefCell<RegistryState>>,
}

impl FakeRegistryRepo {
    /// A repository with `master` as master's registry, whose copies carry master's revision: a
    /// landing lands at `r<revision>` unless master moved since its copy was made. Each landing
    /// records what it saw of the watched stores' proofs, and none is refused for lack of one.
    /// `open_copies` answers the writer's copies that are not landing.
    pub fn judge_by_revision(master: Option<&str>) -> Self {
        let repo = FakeRegistryRepo::default();
        {
            let mut state = repo.state.borrow_mut();
            state.judge = Judge::ByRevision;
            state.lists_copies = true;
            state.master = master.map(str::to_string);
        }
        repo
    }

    /// A repository with `master` as master's registry where each landing takes its copy's text:
    /// it is refused while [`Self::refusals`] last or when the landing guard's proof check does
    /// not pass against some watched store, sent when [`Self::send_next`] is set, and otherwise
    /// becomes master at `r<landed>`. `open_copies` answers none.
    pub fn land_into_master(master: &str) -> Self {
        let repo = FakeRegistryRepo::default();
        {
            let mut state = repo.state.borrow_mut();
            state.judge = Judge::IntoMaster;
            state.master = Some(master.to_string());
        }
        repo
    }

    /// The repository answering no open copy, whatever copies it holds.
    pub fn lists_no_copies(self) -> Self {
        self.state.borrow_mut().lists_copies = false;
        self
    }

    /// Master's registry, parsed; there must be one, and it must parse without a finding.
    pub fn master(&self) -> Registry {
        parse(
            self.state
                .borrow()
                .master
                .as_deref()
                .expect("master has a registry"),
        )
    }

    /// The text of master's registry, if there is one.
    pub fn master_text(&self) -> Option<String> {
        self.state.borrow().master.clone()
    }

    /// Someone else changes master's registry to `text`, without a landing.
    pub fn set_master(&self, text: Option<&str>) {
        self.state.borrow_mut().master = text.map(str::to_string);
    }

    /// Every call so far, in order: `read <project>`, `create <id>`, `write <id>`, `land <id>`,
    /// `discard <id>` (or `discard <id> failed`) and `waits <id>`.
    pub fn calls(&self) -> Vec<String> {
        self.state.borrow().calls.clone()
    }

    pub fn clear_calls(&self) {
        self.state.borrow_mut().calls.clear();
    }

    /// Queues what a later landing does; each landing takes the first one queued.
    pub fn script(&self, script: Script) {
        self.state.borrow_mut().script.push_back(script);
    }

    /// Every landing with no script moves master first.
    pub fn always_move(&self) {
        self.state.borrow_mut().always_move = true;
    }

    /// Refuses the next `count` landings judged into master with "the landing queue is down".
    pub fn refusals(&self, count: u32) {
        self.state.borrow_mut().refusals = count;
    }

    /// Sends the next landing judged into master as a pull request.
    pub fn send_next(&self) {
        self.state.borrow_mut().send_next = true;
    }

    /// Runs `run` once, right after the next landing.
    pub fn after_land(&self, run: impl FnOnce() + 'static) {
        self.state.borrow_mut().after_land = Some(Box::new(run));
    }

    /// The next read of master waits until the returned sender is used or dropped.
    pub fn gate_master(&self) -> oneshot::Sender<()> {
        let (open, gate) = oneshot::channel();
        self.state.borrow_mut().master_gate = Some(gate);
        open
    }

    /// While `down`, reading master fails with "the repository is busy".
    pub fn master_down(&self, down: bool) {
        self.state.borrow_mut().master_down = down;
    }

    /// Fails the next `count` discards with "the worktree is busy"; their copies stay.
    pub fn failing_discards(&self, count: u32) {
        self.state.borrow_mut().failing_discards = count;
    }

    /// Each landing looks at the proofs of `store` too.
    pub fn watch(&self, store: &Arc<StateWriter>) {
        self.state.borrow_mut().proofs.push(store.clone());
    }

    /// How many changes landed, including the merged requests [`Self::merge_all`] counts.
    pub fn landed(&self) -> u32 {
        self.state.borrow().landed.len() as u32
    }

    pub fn proofs_seen(&self) -> Vec<Option<Vec<String>>> {
        self.state.borrow().proofs_seen.clone()
    }

    pub fn guarded(&self) -> Vec<bool> {
        self.state.borrow().guarded.clone()
    }

    /// How many working copies were made.
    pub fn copies_made(&self) -> u32 {
        self.state.borrow().next_id
    }

    /// The ids of the working copies there are now.
    pub fn copies(&self) -> Vec<String> {
        self.state.borrow().copies.keys().cloned().collect()
    }

    /// The changes sent as a pull request that wait for it.
    pub fn waiting(&self) -> Vec<String> {
        self.state.borrow().waiting.keys().cloned().collect()
    }

    /// Someone merges the request of the sent `change_id`: master becomes its copy's text, which
    /// must still be kept. The merge does not count as a landing.
    pub fn merge(&self, change_id: &str) {
        let mut state = self.state.borrow_mut();
        assert!(
            state.waiting.remove(change_id).is_some(),
            "{change_id} was not sent"
        );
        let copy = state
            .copies
            .remove(change_id)
            .expect("the sent copy is kept");
        state.master = copy.text;
        state.revision += 1;
    }

    /// Someone closes the request of the sent `change_id` unmerged, abandoning the change.
    pub fn abandon(&self, change_id: &str) {
        let mut state = self.state.borrow_mut();
        assert!(
            state.waiting.remove(change_id).is_some(),
            "{change_id} was not sent"
        );
        state.copies.remove(change_id);
    }

    /// Someone merges every waiting request: master becomes its text, and each counts as landed.
    pub fn merge_all(&self) {
        let mut state = self.state.borrow_mut();
        let waiting = std::mem::take(&mut state.waiting);
        for (change_id, text) in waiting {
            state.master = text;
            state.landed.push(change_id);
        }
    }

    fn back_to_open(&self, change_id: &str) {
        if let Some(copy) = self.state.borrow_mut().copies.get_mut(change_id) {
            copy.landing = false;
        }
    }

    fn run_after_land(&self) {
        let after = self.state.borrow_mut().after_land.take();
        if let Some(after) = after {
            after();
        }
    }

    fn judge(&self, change_id: &str) -> Result<LandOutcome, ChecksError> {
        let mut state = self.state.borrow_mut();
        match state.judge {
            Judge::ByRevision => judge_by_revision(&mut state, change_id),
            Judge::IntoMaster => Ok(judge_into_master(&mut state, change_id)),
        }
    }
}

fn parse(text: &str) -> Registry {
    let (registry, findings) = flaky::parse(text);
    assert!(findings.is_empty(), "{findings:?}");
    registry
}

/// Whether the landing guard's own proof check passes every difference between `master` and
/// `change` against the proofs of some store.
fn guard_passes(master: Option<&str>, change: Option<&str>, stores: &[Arc<StateWriter>]) -> bool {
    diff(master, change).is_ok_and(|differences| {
        stores.iter().any(|store| {
            store.read(read_facts).is_ok_and(|facts| {
                differences
                    .iter()
                    .all(|difference| proven(difference, &facts))
            })
        })
    })
}

/// The record ids of the proof row some store holds for the entry the change adds or relinks.
fn proof_seen(state: &RegistryState, text: Option<&str>) -> Option<Vec<String>> {
    let master = state.master.as_deref().map(parse).unwrap_or_default();
    let landing = parse(text.unwrap_or_default());
    let changed = landing
        .tests
        .iter()
        .find(|entry| {
            master.lookup(&FlakeId::new(&entry.check, &entry.key), Platform::default())
                != Some(entry)
        })
        .or_else(|| {
            landing.tests.iter().find(|entry| {
                master
                    .lookup(&FlakeId::new(&entry.check, &entry.key), Platform::default())
                    .is_none()
            })
        });
    changed.and_then(|entry| {
        let signature =
            Registry::signature(&FlakeId::new(&entry.check, &entry.key), Platform::default());
        let kind = match master.lookup(&FlakeId::new(&entry.check, &entry.key), Platform::default())
        {
            None => ChangeKind::Add,
            Some(_) => ChangeKind::Relink,
        };
        state.proofs.iter().find_map(|store| {
            store
                .read(|read| get_proof(read, &signature, kind))
                .ok()
                .flatten()
                .filter(|proof| proof.item == entry.item)
                .map(|proof| proof.record_ids)
        })
    })
}

fn judge_by_revision(
    state: &mut RegistryState,
    change_id: &str,
) -> Result<LandOutcome, ChecksError> {
    let Some(base) = state.copies.get(change_id).map(|copy| copy.base) else {
        return Err(fail(format!("there is no change {change_id}")));
    };
    if base != state.revision {
        let revision = state.revision;
        if let Some(copy) = state.copies.get_mut(change_id) {
            copy.landing = false;
        }
        return Ok(LandOutcome::MasterMoved {
            reason: format!("master moved to r{revision} during the landing; land again"),
        });
    }
    let copy = state.copies.remove(change_id).expect("the copy is there");
    if !state.proofs.is_empty() {
        let seen = proof_seen(state, copy.text.as_deref());
        state.proofs_seen.push(seen);
        let guarded = guard_passes(state.master.as_deref(), copy.text.as_deref(), &state.proofs);
        state.guarded.push(guarded);
    }
    state.master = copy.text;
    state.revision += 1;
    state.landed.push(change_id.to_string());
    Ok(LandOutcome::Landed {
        commit: format!("r{}", state.revision),
    })
}

fn judge_into_master(state: &mut RegistryState, change_id: &str) -> LandOutcome {
    let text = state
        .copies
        .remove(change_id)
        .and_then(|copy| copy.text)
        .unwrap_or_default();
    if state.refusals > 0 {
        state.refusals -= 1;
        LandOutcome::Refused {
            reason: "the landing queue is down".to_string(),
        }
    } else if !guard_passes(state.master.as_deref(), Some(&text), &state.proofs) {
        LandOutcome::Refused {
            reason: "flaky.toml: the change has no proof".to_string(),
        }
    } else if std::mem::take(&mut state.send_next) {
        state.waiting.insert(change_id.to_string(), Some(text));
        LandOutcome::Sent {
            reason: "sent as pull request #7".to_string(),
        }
    } else {
        state.master = Some(text);
        state.landed.push(change_id.to_string());
        LandOutcome::Landed {
            commit: format!("r{}", state.landed.len()),
        }
    }
}

impl RegistryRepo for FakeRegistryRepo {
    fn master_registry(
        &self,
        project: &str,
        cx: &mut App,
    ) -> Task<Result<Option<String>, ChecksError>> {
        let gate = {
            let mut state = self.state.borrow_mut();
            state.calls.push(format!("read {project}"));
            if state.master_down {
                return Task::ready(Err(fail("the repository is busy")));
            }
            state.master_gate.take()
        };
        match gate {
            None => Task::ready(Ok(self.master_text())),
            Some(gate) => {
                let this = self.clone();
                cx.spawn(async move |_| {
                    gate.await.ok();
                    Ok(this.master_text())
                })
            }
        }
    }

    fn open_copies(
        &self,
        _project: &str,
        author: &Author,
        _cx: &mut App,
    ) -> Result<Vec<String>, ChecksError> {
        let state = self.state.borrow();
        if !state.lists_copies {
            return Ok(Vec::new());
        }
        Ok(state
            .copies
            .iter()
            .filter(|(_, copy)| !copy.landing && copy.author == *author)
            .map(|(id, _)| id.clone())
            .collect())
    }

    fn create_copy(
        &self,
        _project: &str,
        author: &Author,
        _cx: &mut App,
    ) -> Task<Result<String, ChecksError>> {
        let mut state = self.state.borrow_mut();
        state.next_id += 1;
        let id = format!("c{}", state.next_id);
        let copy = RegistryCopy {
            base: state.revision,
            author: author.clone(),
            text: state.master.clone(),
            landing: false,
        };
        state.copies.insert(id.clone(), copy);
        state.calls.push(format!("create {id}"));
        Task::ready(Ok(id))
    }

    fn write_registry(
        &self,
        _project: &str,
        change_id: &str,
        text: &str,
    ) -> Result<(), ChecksError> {
        let mut state = self.state.borrow_mut();
        state.calls.push(format!("write {change_id}"));
        let copy = state
            .copies
            .get_mut(change_id)
            .ok_or_else(|| fail(format!("there is no change {change_id}")))?;
        copy.text = Some(text.to_string());
        Ok(())
    }

    fn land(
        &self,
        _project: &str,
        change_id: &str,
        meta: ChangeMeta,
        cx: &mut App,
    ) -> Task<Result<LandOutcome, ChecksError>> {
        assert_eq!(meta.author, Author::workflow(WRITER));
        let script = {
            let mut state = self.state.borrow_mut();
            state.calls.push(format!("land {change_id}"));
            if let Some(copy) = state.copies.get_mut(change_id) {
                copy.landing = true;
            }
            match state.script.pop_front() {
                None if state.always_move => Some(Script::MoveMaster),
                script => script,
            }
        };
        let change_id = change_id.to_string();
        let outcome = match script {
            None => self.judge(&change_id),
            Some(Script::MoveMaster) => {
                {
                    let mut state = self.state.borrow_mut();
                    state.revision += 1;
                    let moved = state.master.clone().map(|text| format!("{text}# moved\n"));
                    state.master = moved;
                }
                self.judge(&change_id)
            }
            Some(Script::Refuse(reason)) => {
                self.back_to_open(&change_id);
                Ok(LandOutcome::Refused { reason })
            }
            Some(Script::Fail(error)) => {
                self.back_to_open(&change_id);
                Err(fail(error))
            }
            Some(Script::Send) => {
                let mut state = self.state.borrow_mut();
                let text = state
                    .copies
                    .get(&change_id)
                    .and_then(|copy| copy.text.clone());
                state.waiting.insert(change_id, text);
                Ok(LandOutcome::Sent {
                    reason: "sent as pull request #7".to_string(),
                })
            }
            Some(Script::Gate(gate)) => {
                let this = self.clone();
                return cx.spawn(async move |_| {
                    gate.await.ok();
                    let outcome = this.judge(&change_id);
                    this.run_after_land();
                    outcome
                });
            }
        };
        self.run_after_land();
        Task::ready(outcome)
    }

    fn discard(
        &self,
        _project: &str,
        change_id: &str,
        _cx: &mut App,
    ) -> Task<Result<(), ChecksError>> {
        let mut state = self.state.borrow_mut();
        if state.failing_discards > 0 {
            state.failing_discards -= 1;
            state.calls.push(format!("discard {change_id} failed"));
            return Task::ready(Err(fail("the worktree is busy")));
        }
        state.calls.push(format!("discard {change_id}"));
        state.copies.remove(change_id);
        Task::ready(Ok(()))
    }

    fn waits_for_request(
        &self,
        _project: &str,
        change_id: &str,
        _cx: &mut App,
    ) -> Result<bool, ChecksError> {
        let mut state = self.state.borrow_mut();
        state.calls.push(format!("waits {change_id}"));
        Ok(state.waiting.contains_key(change_id))
    }
}

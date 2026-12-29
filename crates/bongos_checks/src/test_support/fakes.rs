//! Fakes of the seams the checks engine reads: the task source, the workflow runs and the fix
//! queue of flaky tests.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use bongos_project_repo::{ProjectRepo, StateWriter};
use bongos_workflow::RunId;
use gpui::{App, Task};

use crate::flaky_seams::{FlakyItemState, FlakyQueue, ItemRef, NO_QUEUE, Sighting};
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
    /// While set, every call fails with [`NO_QUEUE`].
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
    /// A queue that refuses every call with [`NO_QUEUE`], while it records the key of every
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
    /// its error when refused, the fixed item, or [`NO_QUEUE`] while down.
    fn preempt(&self, call: QueueCall) -> Option<Result<ItemRef, String>> {
        let state = self.state.borrow();
        if let Some(why) = state.forbidden.get(&call) {
            unreachable!("{why}");
        }
        if let Some(error) = state.refused.get(&call) {
            return Some(Err(error.clone()));
        }
        if let Some(item) = &state.answer_all {
            return Some(Ok(item.clone()));
        }
        if state.down {
            return Some(Err(NO_QUEUE.to_string()));
        }
        None
    }
}

impl FlakyQueue for FakeQueue {
    fn file(&self, queue: &str, sighting: &Sighting) -> Task<Result<ItemRef, String>> {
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

    fn item(&self, _queue: &str, id: &str) -> Task<Result<ItemRef, String>> {
        if let Some(answer) = self.preempt(QueueCall::Item) {
            return Task::ready(answer);
        }
        let state = self.state.borrow();
        if state.item_down {
            return Task::ready(Err(NO_QUEUE.to_string()));
        }
        Task::ready(
            match state.items.iter().find(|item| item.id == id) {
                Some(item) => Ok(FakeQueue::reference(item)),
                None if state.strict_items => Err("no such item".to_string()),
                None => Ok(ItemRef {
                    queue: FAKE_QUEUE.to_string(),
                    id: id.to_string(),
                    state: FlakyItemState::Missing,
                    attempts: 0,
                    sightings: 0,
                }),
            },
        )
    }

    fn reopen_counted(&self, _queue: &str, id: &str, why: &str) -> Task<Result<ItemRef, String>> {
        if let Some(answer) = self.preempt(QueueCall::ReopenCounted) {
            return Task::ready(answer);
        }
        let mut state = self.state.borrow_mut();
        let item = state.items.iter_mut().find(|item| item.id == id).unwrap();
        if item.state != FlakyItemState::Done {
            return Task::ready(Err(format!("{id} is not done")));
        }
        item.state = FlakyItemState::Open;
        item.attempts += 1;
        let reference = FakeQueue::reference(item);
        state.reopens.push((id.to_string(), why.to_string()));
        Task::ready(Ok(reference))
    }

    fn close(&self, _queue: &str, id: &str, why: &str) -> Task<Result<ItemRef, String>> {
        if let Some(answer) = self.preempt(QueueCall::Close) {
            return Task::ready(answer);
        }
        let mut state = self.state.borrow_mut();
        if state.close_failures > 0 {
            state.close_failures -= 1;
            return Task::ready(Err("the queue is busy".to_string()));
        }
        let item = state.items.iter_mut().find(|item| item.id == id).unwrap();
        item.state = FlakyItemState::Closed;
        let reference = FakeQueue::reference(item);
        state.closes.push((id.to_string(), why.to_string()));
        Task::ready(Ok(reference))
    }

    fn note(&self, _queue: &str, id: &str, note: &str) -> Task<Result<ItemRef, String>> {
        if let Some(answer) = self.preempt(QueueCall::Note) {
            return Task::ready(answer);
        }
        let mut state = self.state.borrow_mut();
        if state.note_failures > 0 {
            state.note_failures -= 1;
            return Task::ready(Err("the queue is busy".to_string()));
        }
        let item = state.items.iter().find(|item| item.id == id).unwrap();
        let reference = FakeQueue::reference(item);
        state.notes.push((id.to_string(), note.to_string()));
        Task::ready(Ok(reference))
    }

    fn done_items(&self, queue: &str) -> Task<Result<Vec<(ItemRef, String)>, String>> {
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

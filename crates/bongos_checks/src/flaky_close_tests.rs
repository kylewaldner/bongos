//! Tests of the closer of flaky test items. The fix queue, the repository and the repeat runs are
//! fakes held in memory (no git, no subprocess, no sleep); each test has its own state store in a
//! temporary folder, and the clock of the proofs is injected.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use bongos_checks_model::evidence::{EvidenceRecord, Params, TreeKind};
use bongos_checks_model::flaky::{self, FlakyOutcome, Registry, TestOutcome, TestVerdict};
use bongos_checks_model::verdict::{NoVerdictReason, Verdict};
use bongos_project_repo::StateWriter;
use bongos_project_repo_model::{Author, ChangeMeta};
use futures::channel::oneshot;
use gpui::{App, AsyncApp, Task, TestAppContext};
use tempfile::TempDir;

use crate::evidence_store::store_record;
use crate::flaky_close::{
    CANNOT_VERIFY, Closer, Closing, NO_EVIDENCE, RepeatError, Repeats, Sighting as Sighted, Target,
    latest_sighting, passed_in_project_runs,
};
use crate::flaky_file::Filer;
use crate::flaky_guard::{diff, proven, read_facts};
use crate::flaky_seams::{FlakyItemState, FlakyQueue, ItemRef, Sighting};
use crate::flaky_state::{
    ChangeKind, ClosingRow, ClosingSource, SliceOf, WatchRow, get_closing, get_proof, get_watch,
    put_closing,
};
use crate::flaky_writer::{LandOutcome, RegistryRepo};
use crate::run::Now;
use crate::test_support::{record, writer};

const PROJECT: &str = "project-1";
const CHECK: &str = "tests";
const QUEUE: &str = "fixes";
const ITEM: &str = "fixes#1";
const RETRY: &str = "billing::retry";
const TASK: &str = "l1";
/// The head of the base branch the fake target names.
const HEAD: &str = "head-1";
/// What the injected clock says; an opaque stamp, never compared with the real clock.
const NOW: &str = "2026-12-20T10:31:00Z";

const EMPTY: &str = "version = 1\n\n[registry]\nqueue = \"fixes\"\n";

/// `billing::retry` names `fixes#1`.
fn registered() -> String {
    format!("{EMPTY}\n[[test]]\ncheck = \"tests\"\nkey = \"billing::retry\"\nitem = \"fixes#1\"\n")
}

fn parse(text: &str) -> Registry {
    let (registry, findings) = flaky::parse(text);
    assert!(findings.is_empty(), "{findings:?}");
    registry
}

fn now() -> Now {
    Arc::new(|| NOW.to_string())
}

fn signature() -> String {
    flaky::signature(CHECK, RETRY)
}

// The fake fix queue.

struct FakeItem {
    id: String,
    signature: String,
    state: FlakyItemState,
    attempts: u32,
}

#[derive(Default)]
struct QueueState {
    items: Vec<FakeItem>,
    /// The closes that took, each with its reason.
    closes: Vec<(String, String)>,
    /// The counted reopens that took, each with its reason.
    reopens: Vec<(String, String)>,
    /// How many of the next closes fail.
    close_failures: u32,
    /// The notes written, each with its item.
    notes: Vec<(String, String)>,
    /// How many of the next notes fail.
    note_failures: u32,
}

#[derive(Clone, Default)]
struct FakeQueue(Rc<RefCell<QueueState>>);

impl FakeQueue {
    /// A queue holding `fixes#1` of the test's signature in `state`.
    fn with_item(state: FlakyItemState) -> Self {
        let queue = FakeQueue::default();
        queue.0.borrow_mut().items.push(FakeItem {
            id: ITEM.to_string(),
            signature: signature(),
            state,
            attempts: 0,
        });
        queue
    }

    fn reference(item: &FakeItem) -> ItemRef {
        ItemRef {
            queue: QUEUE.to_string(),
            id: item.id.clone(),
            state: item.state,
            attempts: item.attempts,
            sightings: 0,
        }
    }

    /// The state and attempts of `fixes#1`.
    fn item_now(&self) -> (FlakyItemState, u32) {
        let state = self.0.borrow();
        let item = state.items.iter().find(|item| item.id == ITEM).unwrap();
        (item.state, item.attempts)
    }

    fn set_state(&self, to: FlakyItemState) {
        let mut state = self.0.borrow_mut();
        let item = state.items.iter_mut().find(|item| item.id == ITEM).unwrap();
        item.state = to;
    }

    fn closes(&self) -> Vec<(String, String)> {
        self.0.borrow().closes.clone()
    }

    fn reopens(&self) -> Vec<(String, String)> {
        self.0.borrow().reopens.clone()
    }

    fn notes(&self) -> Vec<(String, String)> {
        self.0.borrow().notes.clone()
    }

    fn fail_notes(&self, count: u32) {
        self.0.borrow_mut().note_failures = count;
    }

    fn fail_closes(&self, count: u32) {
        self.0.borrow_mut().close_failures = count;
    }

    /// A new sighting of the test, as filing makes it: a `Done` item reopens with an attempt.
    fn sight(&self) {
        let sighting = Sighting {
            check: CHECK.to_string(),
            key: RETRY.to_string(),
            group: None,
            signature: signature(),
            task: TASK.to_string(),
            run: None,
            evidence: "fail-2".to_string(),
            first_time: false,
            note: None,
        };
        drop(self.file(QUEUE, &sighting));
    }
}

impl FlakyQueue for FakeQueue {
    fn file(&self, _queue: &str, sighting: &Sighting) -> Task<Result<ItemRef, String>> {
        let mut state = self.0.borrow_mut();
        let item = state
            .items
            .iter_mut()
            .find(|item| item.signature == sighting.signature)
            .expect("the item of the sighting");
        if item.state == FlakyItemState::Done {
            item.state = FlakyItemState::Open;
            item.attempts += 1;
        }
        Task::ready(Ok(FakeQueue::reference(item)))
    }

    fn item(&self, _queue: &str, id: &str) -> Task<Result<ItemRef, String>> {
        let state = self.0.borrow();
        Task::ready(Ok(state
            .items
            .iter()
            .find(|item| item.id == id)
            .map(FakeQueue::reference)
            .unwrap_or(ItemRef {
                queue: QUEUE.to_string(),
                id: id.to_string(),
                state: FlakyItemState::Missing,
                attempts: 0,
                sightings: 0,
            })))
    }

    fn reopen_counted(&self, _queue: &str, id: &str, why: &str) -> Task<Result<ItemRef, String>> {
        let mut state = self.0.borrow_mut();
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
        let mut state = self.0.borrow_mut();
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
        let mut state = self.0.borrow_mut();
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
        assert_eq!(queue, QUEUE);
        let state = self.0.borrow();
        Task::ready(Ok(state
            .items
            .iter()
            .filter(|item| item.state == FlakyItemState::Done)
            .map(|item| (FakeQueue::reference(item), item.signature.clone()))
            .collect()))
    }

    fn changed(&self, _callback: Box<dyn Fn(&mut App)>) {}
}

// The fake repository: each landing runs the landing guard's proof check against the watched
// state stores and is refused when it does not pass.

#[derive(Default)]
struct RepoState {
    master: Option<String>,
    copies: BTreeMap<String, String>,
    next_id: u32,
    landed: u32,
    /// How many of the next landings are refused.
    refusals: u32,
    /// Whether the next landing is sent as a pull request.
    send_next: bool,
    /// The changes sent as a pull request that wait for it.
    waiting: BTreeMap<String, String>,
    proofs: Vec<Arc<StateWriter>>,
    /// Runs once right after the next landing.
    after_land: Option<Box<dyn FnOnce()>>,
    /// The next read of master waits for this gate.
    master_gate: Option<oneshot::Receiver<()>>,
}

#[derive(Clone, Default)]
struct FakeRepo(Rc<RefCell<RepoState>>);

impl FakeRepo {
    fn new(master: &str) -> Self {
        let repo = FakeRepo::default();
        repo.0.borrow_mut().master = Some(master.to_string());
        repo
    }

    fn watch(&self, state: &Arc<StateWriter>) {
        self.0.borrow_mut().proofs.push(state.clone());
    }

    fn master(&self) -> Registry {
        parse(self.0.borrow().master.as_deref().unwrap())
    }

    fn has_entry(&self) -> bool {
        self.master().lookup(CHECK, RETRY).is_some()
    }

    fn landed(&self) -> u32 {
        self.0.borrow().landed
    }

    fn refuse(&self, count: u32) {
        self.0.borrow_mut().refusals = count;
    }

    fn send_next(&self) {
        self.0.borrow_mut().send_next = true;
    }

    fn after_land(&self, run: impl FnOnce() + 'static) {
        self.0.borrow_mut().after_land = Some(Box::new(run));
    }

    /// The next read of master waits until the returned sender is used or dropped.
    fn gate_master(&self) -> oneshot::Sender<()> {
        let (open, gate) = oneshot::channel();
        self.0.borrow_mut().master_gate = Some(gate);
        open
    }

    /// Someone merges every waiting request: master becomes its text.
    fn merge_all(&self) {
        let mut state = self.0.borrow_mut();
        let waiting = std::mem::take(&mut state.waiting);
        for (_, text) in waiting {
            state.master = Some(text);
            state.landed += 1;
        }
    }
}

impl RegistryRepo for FakeRepo {
    fn master_registry(
        &self,
        _project: &str,
        cx: &mut App,
    ) -> Task<Result<Option<String>, String>> {
        let gate = self.0.borrow_mut().master_gate.take();
        match gate {
            None => Task::ready(Ok(self.0.borrow().master.clone())),
            Some(gate) => {
                let this = self.clone();
                cx.spawn(async move |_| {
                    gate.await.ok();
                    Ok(this.0.borrow().master.clone())
                })
            }
        }
    }

    fn open_copies(
        &self,
        _project: &str,
        _author: &Author,
        _cx: &mut App,
    ) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }

    fn create_copy(
        &self,
        _project: &str,
        _author: &Author,
        _cx: &mut App,
    ) -> Task<Result<String, String>> {
        let mut state = self.0.borrow_mut();
        state.next_id += 1;
        let id = format!("c{}", state.next_id);
        let text = state.master.clone().unwrap_or_default();
        state.copies.insert(id.clone(), text);
        Task::ready(Ok(id))
    }

    fn write_registry(&self, _project: &str, change_id: &str, text: &str) -> Result<(), String> {
        self.0
            .borrow_mut()
            .copies
            .insert(change_id.to_string(), text.to_string());
        Ok(())
    }

    fn land(
        &self,
        _project: &str,
        change_id: &str,
        _meta: ChangeMeta,
        _cx: &mut App,
    ) -> Task<Result<LandOutcome, String>> {
        let outcome = {
            let mut state = self.0.borrow_mut();
            let text = state.copies.remove(change_id).unwrap_or_default();
            if state.refusals > 0 {
                state.refusals -= 1;
                Ok(LandOutcome::Refused {
                    reason: "the landing queue is down".to_string(),
                })
            } else {
                let guarded = diff(state.master.as_deref(), Some(&text)).is_ok_and(|differences| {
                    state.proofs.iter().any(|store| {
                        store.read(read_facts).is_ok_and(|facts| {
                            differences
                                .iter()
                                .all(|difference| proven(difference, &facts))
                        })
                    })
                });
                if !guarded {
                    Ok(LandOutcome::Refused {
                        reason: "flaky.toml: the change has no proof".to_string(),
                    })
                } else if std::mem::take(&mut state.send_next) {
                    state.waiting.insert(change_id.to_string(), text);
                    Ok(LandOutcome::Sent {
                        reason: "sent as pull request #7".to_string(),
                    })
                } else {
                    state.master = Some(text);
                    state.landed += 1;
                    Ok(LandOutcome::Landed {
                        commit: format!("r{}", state.landed),
                    })
                }
            }
        };
        let after = self.0.borrow_mut().after_land.take();
        if let Some(after) = after {
            after();
        }
        Task::ready(outcome)
    }

    fn discard(&self, _project: &str, change_id: &str, _cx: &mut App) -> Task<Result<(), String>> {
        self.0.borrow_mut().copies.remove(change_id);
        Task::ready(Ok(()))
    }

    fn waits_for_request(
        &self,
        _project: &str,
        change_id: &str,
        _cx: &mut App,
    ) -> Result<bool, String> {
        Ok(self.0.borrow().waiting.contains_key(change_id))
    }
}

// The fake repeat runs.

#[derive(Default)]
struct RepeatsState {
    /// Every run asked for: its task, check and params.
    runs: Vec<(String, String, Params)>,
    /// What finding the target answers instead of one.
    target_error: Option<RepeatError>,
    /// The run (1 first) whose record fails the test.
    fail_at: Option<u32>,
    /// The run whose record has no verdict.
    no_verdict_at: Option<u32>,
    /// Runs right before the record of the run is answered, by repeat index.
    hooks: BTreeMap<u32, Box<dyn FnOnce()>>,
    /// The run that waits for its gate before it answers.
    gate: Option<(u32, oneshot::Receiver<()>)>,
    next_record: u32,
}

#[derive(Clone, Default)]
struct FakeRepeats(Rc<RefCell<RepeatsState>>);

impl FakeRepeats {
    fn runs(&self) -> usize {
        self.0.borrow().runs.len()
    }

    fn params(&self) -> Vec<Params> {
        self.0
            .borrow()
            .runs
            .iter()
            .map(|(_, _, params)| params.clone())
            .collect()
    }

    fn answer_target(&self, error: Option<RepeatError>) {
        self.0.borrow_mut().target_error = error;
    }

    fn fail_at(&self, run: u32) {
        self.0.borrow_mut().fail_at = Some(run);
    }

    fn no_verdict_at(&self, run: u32) {
        self.0.borrow_mut().no_verdict_at = Some(run);
    }

    fn at_run(&self, run: u32, hook: impl FnOnce() + 'static) {
        self.0.borrow_mut().hooks.insert(run, Box::new(hook));
    }

    /// Run `run` waits until the returned sender is used or dropped.
    fn gate_at(&self, run: u32) -> oneshot::Sender<()> {
        let (open, gate) = oneshot::channel();
        self.0.borrow_mut().gate = Some((run, gate));
        open
    }
}

impl Repeats for FakeRepeats {
    fn target(
        &self,
        _task_id: &str,
        _check: &str,
        _cx: &mut App,
    ) -> Task<Result<Target, RepeatError>> {
        Task::ready(match self.0.borrow().target_error.clone() {
            Some(error) => Err(error),
            None => Ok(Target {
                at: HEAD.to_string(),
                repeats: 10,
            }),
        })
    }

    fn run(
        &self,
        task_id: &str,
        check: &str,
        params: Params,
        cx: &mut App,
    ) -> Task<Result<Option<EvidenceRecord>, RepeatError>> {
        let (record, hook, gate) = {
            let mut state = self.0.borrow_mut();
            state
                .runs
                .push((task_id.to_string(), check.to_string(), params.clone()));
            state.next_record += 1;
            let index = params.repeat_index.unwrap_or(0);
            let mut record = record(
                task_id,
                "tree-base",
                check,
                &format!("repeat-{}", state.next_record),
            );
            record.tree = TreeKind::Base;
            record.base = params.at.clone();
            record.variant.params = Some(params);
            if state.fail_at == Some(index) {
                record.verdict = Verdict::Fail;
                record.failing = vec![RETRY.to_string()];
            } else if state.no_verdict_at == Some(index) {
                record.verdict = Verdict::NoVerdict(NoVerdictReason::Cancelled);
            }
            let hook = state.hooks.remove(&index);
            let gate = match state.gate.take() {
                Some((run, gate)) if run == index => Some(gate),
                other => {
                    state.gate = other;
                    None
                }
            };
            (record, hook, gate)
        };
        if let Some(hook) = hook {
            hook();
        }
        match gate {
            None => Task::ready(Ok(Some(record))),
            Some(gate) => cx.spawn(async move |_| {
                gate.await.ok();
                Ok(Some(record))
            }),
        }
    }

    fn close_repeats(&self, _project: &str, _check: &str, _cx: &mut App) -> u32 {
        10
    }
}

// The fixture: one engine's state, closer and fakes.

struct Fixture {
    state: Arc<StateWriter>,
    queue: FakeQueue,
    repo: FakeRepo,
    repeats: FakeRepeats,
    closer: Rc<Closer>,
    _root: TempDir,
}

/// The record of the test's latest sighting: a failed run of task `l1` it flaked in.
fn sighting_record() -> EvidenceRecord {
    let mut failed = record(TASK, "tree-1", CHECK, "fail-1");
    failed.verdict = Verdict::Fail;
    failed.failing = vec![RETRY.to_string()];
    failed.flaky = Some(FlakyOutcome {
        pin_commit: "c1".to_string(),
        tests: vec![TestOutcome {
            check: CHECK.to_string(),
            key: RETRY.to_string(),
            signature: signature(),
            verdict: TestVerdict::Known {
                reruns: vec!["rerun-1".to_string()],
            },
        }],
        skipped: None,
    });
    failed
}

/// An engine over `repo` and `queue`, holding the evidence of the test's latest sighting.
fn engine(repo: &FakeRepo, queue: &FakeQueue) -> Fixture {
    let fixture = engine_without_sighting(repo, queue);
    fixture
        .state
        .transact(|tx| store_record(tx, &sighting_record()).map(|_| ()))
        .unwrap();
    fixture
}

fn engine_without_sighting(repo: &FakeRepo, queue: &FakeQueue) -> Fixture {
    let root = TempDir::new().unwrap();
    let state = writer(&root);
    repo.watch(&state);
    let repeats = FakeRepeats::default();
    let filer = Rc::new(Filer::new(Rc::new(repo.clone()), 3, now()));
    let closer = Rc::new(Closer::new(filer, Rc::new(repeats.clone())));
    Fixture {
        state,
        queue: queue.clone(),
        repo: repo.clone(),
        repeats,
        closer,
        _root: root,
    }
}

/// An engine whose master registers the test with its item `Done`.
fn fixture() -> Fixture {
    engine(
        &FakeRepo::new(&registered()),
        &FakeQueue::with_item(FlakyItemState::Done),
    )
}

impl Fixture {
    async fn pass(&self, cx: &mut AsyncApp) -> Vec<(String, Closing)> {
        self.closer
            .pass(PROJECT, &self.state, &self.queue, cx)
            .await
    }

    fn closing(&self) -> Option<ClosingRow> {
        self.state
            .read(|read| get_closing(read, &signature()))
            .unwrap()
    }

    fn write_closing(&self, attempts: u32) {
        let row = ClosingRow {
            record_ids: (1..=10).map(|n| format!("repeat-{n}")).collect(),
            attempts,
            item: Some(ITEM.to_string()),
            sent: None,
            source: Default::default(),
        };
        self.state
            .transact(|tx| put_closing(tx, &signature(), &row))
            .unwrap();
    }
}

fn closed() -> Vec<(String, Closing)> {
    vec![(ITEM.to_string(), Closing::Closed)]
}

fn ended(closing: Closing) -> Vec<(String, Closing)> {
    vec![(ITEM.to_string(), closing)]
}

#[gpui::test]
async fn ten_passing_repeats_remove_the_entry_and_close_the_item(cx: &mut TestAppContext) {
    let fixture = fixture();

    let ended = fixture.pass(&mut cx.to_async()).await;

    assert_eq!(ended, closed());
    let params = fixture.repeats.params();
    assert_eq!(params.len(), 10);
    for (index, params) in params.iter().enumerate() {
        assert_eq!(
            params,
            &Params {
                items: vec![RETRY.to_string()],
                repeat_index: Some(index as u32 + 1),
                tree: Some(TreeKind::Base),
                at: Some(HEAD.to_string()),
                flaky_rerun: false,
            }
        );
    }
    let runs = fixture.repeats.0.borrow().runs.clone();
    assert!(
        runs.iter()
            .all(|(task, check, _)| task == TASK && check == CHECK)
    );
    // The removal passed the landing guard on the closing record and the remove proof.
    assert_eq!(fixture.repo.landed(), 1);
    assert!(!fixture.repo.has_entry());
    assert_eq!(
        fixture.queue.closes(),
        [(
            ITEM.to_string(),
            "flaky test passed 10 repeat runs".to_string()
        )]
    );
    assert_eq!(fixture.queue.item_now(), (FlakyItemState::Closed, 0));
    assert_eq!(fixture.closing(), None);
    let proof = fixture
        .state
        .read(|read| get_proof(read, &signature(), ChangeKind::Remove))
        .unwrap();
    assert_eq!(
        proof, None,
        "the proof is pruned once master holds the removal"
    );
}

#[gpui::test]
async fn a_failure_on_run_4_reopens_the_item_with_an_attempt_and_keeps_the_entry(
    cx: &mut TestAppContext,
) {
    let fixture = fixture();
    fixture.repeats.fail_at(4);

    let ended = fixture.pass(&mut cx.to_async()).await;

    let why = "repeat run 4 of 10 failed".to_string();
    assert_eq!(ended, self::ended(Closing::Reopened(why.clone())));
    assert_eq!(fixture.repeats.runs(), 4);
    assert_eq!(fixture.queue.reopens(), [(ITEM.to_string(), why)]);
    assert_eq!(fixture.queue.item_now(), (FlakyItemState::Open, 1));
    assert!(fixture.repo.has_entry());
    assert_eq!(fixture.repo.landed(), 0);
    assert!(fixture.queue.closes().is_empty());
    assert_eq!(fixture.closing(), None);
}

#[gpui::test]
async fn a_sighting_that_reopens_the_item_during_the_repeats_leaves_entry_and_open_item(
    cx: &mut TestAppContext,
) {
    let fixture = fixture();
    let queue = fixture.queue.clone();
    fixture.repeats.at_run(5, move || queue.sight());

    let ended = fixture.pass(&mut cx.to_async()).await;

    assert_eq!(ended, self::ended(Closing::Changed));
    assert_eq!(fixture.repeats.runs(), 10);
    assert!(fixture.repo.has_entry());
    assert_eq!(fixture.repo.landed(), 0);
    assert!(fixture.queue.closes().is_empty());
    assert_eq!(fixture.queue.item_now(), (FlakyItemState::Open, 1));
    assert_eq!(fixture.closing(), None, "the closing record is dropped");
}

#[gpui::test]
async fn a_reread_seeing_more_attempts_stops_without_removing_or_closing(cx: &mut TestAppContext) {
    // The item reopened and was set done again while the repeats ran: done, one more attempt.
    let fixture = fixture();
    let queue = fixture.queue.clone();
    fixture.repeats.at_run(5, move || {
        queue.sight();
        queue.set_state(FlakyItemState::Done);
    });

    let ended = fixture.pass(&mut cx.to_async()).await;

    assert_eq!(ended, self::ended(Closing::Changed));
    assert!(fixture.repo.has_entry());
    assert_eq!(fixture.repo.landed(), 0);
    assert!(fixture.queue.closes().is_empty());
    assert_eq!(fixture.queue.item_now(), (FlakyItemState::Done, 1));
    assert_eq!(fixture.closing(), None);
}

#[gpui::test]
async fn a_reopen_right_after_the_landing_leaves_the_item_open(cx: &mut TestAppContext) {
    let fixture = fixture();
    let queue = fixture.queue.clone();
    fixture.repo.after_land(move || queue.sight());

    let ended = fixture.pass(&mut cx.to_async()).await;

    assert_eq!(ended, self::ended(Closing::Changed));
    // The entry is gone, the item stays open: the next sighting folds into it and adds the
    // entry again as a first-time flake.
    assert!(!fixture.repo.has_entry());
    assert!(fixture.queue.closes().is_empty());
    assert_eq!(fixture.queue.item_now(), (FlakyItemState::Open, 1));
    assert_eq!(fixture.closing(), None);
}

#[gpui::test]
async fn a_crash_after_the_landing_closes_the_item_on_the_next_pass(cx: &mut TestAppContext) {
    // What a crash between the landing and the close leaves: the closing record, the entry gone,
    // the item still done.
    let fixture = engine(
        &FakeRepo::new(EMPTY),
        &FakeQueue::with_item(FlakyItemState::Done),
    );
    fixture.write_closing(0);

    let ended = fixture.pass(&mut cx.to_async()).await;

    assert_eq!(ended, closed());
    assert_eq!(fixture.repeats.runs(), 0, "no repeat runs again");
    assert_eq!(fixture.repo.landed(), 0);
    assert_eq!(
        fixture.queue.closes(),
        [(
            ITEM.to_string(),
            "flaky test passed 10 repeat runs".to_string()
        )]
    );
    assert_eq!(fixture.closing(), None);
    // Closed and its record gone: a further pass does nothing.
    assert!(fixture.pass(&mut cx.to_async()).await.is_empty());
    assert_eq!(fixture.queue.closes().len(), 1);
}

#[gpui::test]
async fn a_crash_after_the_closing_record_lands_and_closes_without_repeats(
    cx: &mut TestAppContext,
) {
    let fixture = fixture();
    fixture.write_closing(0);

    let ended = fixture.pass(&mut cx.to_async()).await;

    assert_eq!(ended, closed());
    assert_eq!(fixture.repeats.runs(), 0);
    assert_eq!(fixture.repo.landed(), 1);
    assert!(!fixture.repo.has_entry());
    assert_eq!(fixture.closing(), None);
}

#[gpui::test]
async fn a_closing_record_of_an_earlier_round_is_dropped_and_the_repeats_run(
    cx: &mut TestAppContext,
) {
    // The record names attempts the item no longer has: it speaks for nothing now.
    let fixture = fixture();
    fixture.write_closing(3);

    let ended = fixture.pass(&mut cx.to_async()).await;

    assert_eq!(ended, closed());
    assert_eq!(fixture.repeats.runs(), 10);
}

#[gpui::test]
async fn a_failed_landing_is_retried_on_the_next_pass_from_the_closing_record(
    cx: &mut TestAppContext,
) {
    let fixture = fixture();
    fixture.repo.refuse(1);

    let first = fixture.pass(&mut cx.to_async()).await;

    assert!(
        matches!(&first[..], [(item, Closing::Failed(_))] if item == ITEM),
        "{first:?}"
    );
    assert!(fixture.repo.has_entry());
    assert_eq!(fixture.queue.item_now(), (FlakyItemState::Done, 0));
    let row = fixture.closing().expect("the closing record stays");
    assert_eq!(row.record_ids.len(), 10);
    assert_eq!(row.attempts, 0);
    assert_eq!(row.item.as_deref(), Some(ITEM));

    let second = fixture.pass(&mut cx.to_async()).await;

    assert_eq!(second, closed());
    assert_eq!(fixture.repeats.runs(), 10, "the repeats do not run again");
    assert_eq!(fixture.repo.landed(), 1);
    assert!(!fixture.repo.has_entry());
}

#[gpui::test]
async fn a_failed_close_is_retried_on_the_next_pass_from_the_closing_record(
    cx: &mut TestAppContext,
) {
    let fixture = fixture();
    fixture.queue.fail_closes(1);

    let first = fixture.pass(&mut cx.to_async()).await;

    assert!(
        matches!(&first[..], [(item, Closing::Failed(_))] if item == ITEM),
        "{first:?}"
    );
    assert!(!fixture.repo.has_entry());
    assert_eq!(fixture.queue.item_now(), (FlakyItemState::Done, 0));
    assert!(fixture.closing().is_some());

    let second = fixture.pass(&mut cx.to_async()).await;

    assert_eq!(second, closed());
    assert_eq!(fixture.repeats.runs(), 10);
    assert_eq!(fixture.repo.landed(), 1);
    assert_eq!(fixture.queue.closes().len(), 1);
}

#[gpui::test]
async fn a_removal_sent_as_a_pull_request_closes_once_it_merged(cx: &mut TestAppContext) {
    let fixture = fixture();
    fixture.repo.send_next();

    assert_eq!(
        fixture.pass(&mut cx.to_async()).await,
        ended(Closing::Waiting)
    );
    assert!(fixture.closing().and_then(|row| row.sent).is_some());
    // While the request waits nothing is sent again.
    assert_eq!(
        fixture.pass(&mut cx.to_async()).await,
        ended(Closing::Waiting)
    );
    fixture.repo.merge_all();

    assert_eq!(fixture.pass(&mut cx.to_async()).await, closed());
    assert_eq!(fixture.repeats.runs(), 10);
    assert_eq!(fixture.repo.landed(), 1);
}

#[gpui::test]
async fn a_task_that_is_gone_leaves_the_item_done_with_its_note(cx: &mut TestAppContext) {
    let fixture = fixture();
    fixture.repeats.answer_target(Some(RepeatError::Gone));

    let ended = fixture.pass(&mut cx.to_async()).await;

    assert_eq!(ended, self::ended(Closing::CannotVerify));
    assert_eq!(fixture.closer.note(ITEM).as_deref(), Some(CANNOT_VERIFY));
    assert_eq!(
        fixture.queue.notes(),
        [(ITEM.to_string(), CANNOT_VERIFY.to_string())]
    );
    assert_eq!(fixture.queue.item_now(), (FlakyItemState::Done, 0));
    assert!(fixture.repo.has_entry());
    assert_eq!(fixture.repeats.runs(), 0);
    assert!(fixture.queue.reopens().is_empty());

    // The next pass finds the note written and does not write it again.
    assert_eq!(
        fixture.pass(&mut cx.to_async()).await,
        self::ended(Closing::CannotVerify)
    );
    assert_eq!(fixture.queue.notes().len(), 1);
}

#[gpui::test]
async fn a_note_that_failed_to_write_is_written_by_the_next_pass(cx: &mut TestAppContext) {
    let fixture = fixture();
    fixture.repeats.answer_target(Some(RepeatError::Gone));
    fixture.queue.fail_notes(1);

    let first = fixture.pass(&mut cx.to_async()).await;

    assert_eq!(first, ended(Closing::CannotVerify));
    assert!(fixture.queue.notes().is_empty());
    assert_eq!(fixture.closer.note(ITEM), None);

    fixture.pass(&mut cx.to_async()).await;

    assert_eq!(
        fixture.queue.notes(),
        [(ITEM.to_string(), CANNOT_VERIFY.to_string())]
    );
}

#[gpui::test]
async fn no_evidence_of_a_sighting_leaves_the_item_done_with_its_note(cx: &mut TestAppContext) {
    let unknown = engine_without_sighting(
        &FakeRepo::new(&registered()),
        &FakeQueue::with_item(FlakyItemState::Done),
    );
    unknown.queue.fail_notes(1);

    // The note failed to write: nothing is remembered, and the item is not touched.
    let ended = unknown.pass(&mut cx.to_async()).await;
    assert_eq!(ended, self::ended(Closing::NoEvidence));
    assert_eq!(unknown.closer.note(ITEM), None);
    assert!(unknown.queue.notes().is_empty());

    // The next pass writes it, and the one after does not write it again.
    assert_eq!(
        unknown.pass(&mut cx.to_async()).await,
        self::ended(Closing::NoEvidence)
    );
    assert_eq!(unknown.closer.note(ITEM).as_deref(), Some(NO_EVIDENCE));
    unknown.pass(&mut cx.to_async()).await;
    assert_eq!(
        unknown.queue.notes(),
        [(ITEM.to_string(), NO_EVIDENCE.to_string())]
    );
    assert_eq!(unknown.queue.item_now(), (FlakyItemState::Done, 0));
    assert!(unknown.queue.reopens().is_empty());
    assert!(unknown.queue.closes().is_empty());
}

#[gpui::test]
async fn a_busy_task_is_retried_after_its_run(cx: &mut TestAppContext) {
    let fixture = fixture();
    fixture.repeats.answer_target(Some(RepeatError::Busy));

    let ended = fixture.pass(&mut cx.to_async()).await;

    assert_eq!(ended, self::ended(Closing::Busy));
    assert_eq!(fixture.repeats.runs(), 0);
    assert_eq!(fixture.queue.item_now(), (FlakyItemState::Done, 0));
    assert!(fixture.closer.run_ended("other-task").is_empty());

    // The task's run ends: its project's closing is due, once.
    fixture.repeats.answer_target(None);
    let due = fixture.closer.run_ended(TASK);
    assert_eq!(due.into_iter().collect::<Vec<_>>(), [PROJECT.to_string()]);
    assert!(fixture.closer.run_ended(TASK).is_empty());

    assert_eq!(fixture.pass(&mut cx.to_async()).await, closed());
    assert_eq!(fixture.repeats.runs(), 10);
}

#[gpui::test]
async fn a_repeat_with_no_verdict_stops_without_reopening_or_closing(cx: &mut TestAppContext) {
    let fixture = fixture();
    fixture.repeats.no_verdict_at(2);

    let ended = fixture.pass(&mut cx.to_async()).await;

    assert!(
        matches!(&ended[..], [(item, Closing::Failed(_))] if item == ITEM),
        "{ended:?}"
    );
    assert_eq!(fixture.repeats.runs(), 2);
    assert_eq!(fixture.queue.item_now(), (FlakyItemState::Done, 0));
    assert!(fixture.queue.reopens().is_empty());
    assert!(fixture.repo.has_entry());
    assert_eq!(fixture.closing(), None);
}

#[gpui::test]
async fn no_done_item_or_no_registry_does_nothing(cx: &mut TestAppContext) {
    for queue in [
        FakeQueue::default(),
        FakeQueue::with_item(FlakyItemState::Open),
    ] {
        let fixture = engine(&FakeRepo::new(&registered()), &queue);
        assert!(fixture.pass(&mut cx.to_async()).await.is_empty());
        assert_eq!(fixture.repeats.runs(), 0);
        assert_eq!(fixture.repo.landed(), 0);
    }
    // A done item whose test has no entry is not the closer's.
    let unregistered = engine(
        &FakeRepo::new(EMPTY),
        &FakeQueue::with_item(FlakyItemState::Done),
    );
    assert!(unregistered.pass(&mut cx.to_async()).await.is_empty());
    assert_eq!(unregistered.repeats.runs(), 0);
    // No registry at master.
    let none = engine(
        &FakeRepo::default(),
        &FakeQueue::with_item(FlakyItemState::Done),
    );
    assert!(none.pass(&mut cx.to_async()).await.is_empty());
    assert_eq!(none.repeats.runs(), 0);
    assert!(none.queue.closes().is_empty());
}

#[gpui::test]
async fn two_engines_closing_one_item_find_it_closed_or_the_entry_gone(cx: &mut TestAppContext) {
    // Two engines, each its own state and closer, share master and the fix queue.
    let first = fixture();
    let second = engine(&first.repo, &first.queue);
    let open = second.repeats.gate_at(1);
    let second_pass = cx.spawn({
        let closer = second.closer.clone();
        let state = second.state.clone();
        let queue = second.queue.clone();
        move |mut cx| async move { closer.pass(PROJECT, &state, &queue, &mut cx).await }
    });
    cx.run_until_parked();

    // While the second engine's repeats run, the first closes the item.
    assert_eq!(first.pass(&mut cx.to_async()).await, closed());
    open.send(()).ok();
    let second_ended = second_pass.await;

    assert_eq!(second_ended, ended(Closing::Changed));
    assert_eq!(first.repo.landed(), 1);
    assert_eq!(first.queue.closes().len(), 1);
    assert_eq!(second.closing(), None);
    // Coming later, the second finds the entry gone and the item closed: nothing to do.
    assert!(second.pass(&mut cx.to_async()).await.is_empty());
    assert_eq!(second.repeats.runs(), 10);
}

#[gpui::test]
async fn one_pass_runs_per_project_and_a_second_ask_goes_over_the_items_again(
    cx: &mut TestAppContext,
) {
    let fixture = fixture();
    let open = fixture.repeats.gate_at(1);
    let first_pass = cx.spawn({
        let closer = fixture.closer.clone();
        let state = fixture.state.clone();
        let queue = fixture.queue.clone();
        move |mut cx| async move { closer.pass(PROJECT, &state, &queue, &mut cx).await }
    });
    cx.run_until_parked();

    let second = fixture.pass(&mut cx.to_async()).await;
    assert!(second.is_empty(), "the second ask runs nothing itself");
    open.send(()).ok();

    assert_eq!(first_pass.await, closed());
    assert_eq!(fixture.repeats.runs(), 10, "the item's repeats ran once");
    assert_eq!(fixture.queue.closes().len(), 1);
}

/// A newer sighting of the test in project run `r1`: its record names the run's subject, which
/// has no task to run the repeats on.
fn project_run_sighting() -> EvidenceRecord {
    let mut failed = sighting_record();
    failed.id = "fail-9".to_string();
    failed.task_id = crate::subject::run_subject("r1");
    failed.project_run = Some("r1".to_string());
    failed
}

#[gpui::test]
async fn the_closer_skips_a_project_run_sighting_and_verifies_on_the_task_sighting(
    cx: &mut TestAppContext,
) {
    let fixture = fixture();
    fixture
        .state
        .transact(|tx| store_record(tx, &project_run_sighting()).map(|_| ()))
        .unwrap();

    let ended = fixture.pass(&mut cx.to_async()).await;

    assert_eq!(ended, closed());
    let runs = fixture.repeats.0.borrow().runs.clone();
    assert_eq!(runs.len(), 10);
    assert!(runs.iter().all(|(task, _, _)| task == TASK), "{runs:?}");
    assert!(!fixture.repo.has_entry());
}

#[gpui::test]
async fn only_project_run_sightings_leave_the_item_done_with_no_evidence(cx: &mut TestAppContext) {
    let fixture = engine_without_sighting(
        &FakeRepo::new(&registered()),
        &FakeQueue::with_item(FlakyItemState::Done),
    );
    fixture
        .state
        .transact(|tx| store_record(tx, &project_run_sighting()).map(|_| ()))
        .unwrap();

    let ended = fixture.pass(&mut cx.to_async()).await;

    assert_eq!(ended, self::ended(Closing::NoEvidence));
    assert_eq!(fixture.repeats.runs(), 0);
    assert_eq!(
        fixture.queue.notes(),
        [(ITEM.to_string(), NO_EVIDENCE.to_string())]
    );
    assert_eq!(fixture.queue.item_now(), (FlakyItemState::Done, 0));
    assert!(fixture.queue.reopens().is_empty());
    assert!(fixture.queue.closes().is_empty());
    assert!(fixture.repo.has_entry());
}

#[test]
fn the_latest_sighting_is_a_project_run_only_when_the_setting_is_on() {
    let root = TempDir::new().unwrap();
    let state = writer(&root);
    let entry = flaky::Entry {
        check: CHECK.to_string(),
        key: RETRY.to_string(),
        group: None,
        first_seen: None,
        evidence: Vec::new(),
        item: Some(ITEM.to_string()),
        line: 1,
    };
    let mut task = sighting_record();
    task.id = "fail-1".to_string();
    let mut project = sighting_record();
    project.id = "fail-2".to_string();
    project.project_run = Some("run-1".to_string());
    project.started_by = bongos_checks_model::evidence::StartedBy::Run {
        run_id: "run-1".to_string(),
        node_key: "review[items=2]#1".to_string(),
    };
    state
        .transact(|tx| {
            store_record(tx, &task)?;
            store_record(tx, &project).map(|_| ())
        })
        .unwrap();
    assert_eq!(
        latest_sighting(&state, &entry, false),
        Some(Sighted::Task(TASK.to_string()))
    );
    assert_eq!(
        latest_sighting(&state, &entry, true),
        Some(Sighted::ProjectRun {
            check: CHECK.to_string(),
            slice: Some(SliceOf {
                fan: "review#1".to_string(),
                key: RETRY.to_string(),
            }),
        })
    );
    assert_eq!(
        passed_in_project_runs(10),
        "flaky test passed 10 repeat runs in project runs"
    );
}

// Closing through project runs (`flaky_project_close`).

/// Sets `task_checks.flaky_project_close` (with the registry on) in a fresh settings store.
fn project_close(cx: &mut TestAppContext, on: bool) {
    use ::settings::{Settings as _, SettingsStore};
    use gpui::BorrowAppContext as _;

    cx.update(|cx| {
        let store = SettingsStore::new(cx, &::settings::default_settings());
        cx.set_global(store);
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        crate::settings::TaskChecksSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let checks = content.task_checks.get_or_insert_default();
                checks.flaky_registry = Some(true);
                checks.flaky_project_close = Some(on);
            });
        });
    });
}

/// The node key of slice 1 of the fan `review` in pass 1, and the fan it is of.
const SLICE: &str = "review[items=2]#1";
const FAN: &str = "review#1";

/// The test's latest sighting: a slice of fan `review` in project run `r1` that it flaked in.
fn slice_sighting() -> EvidenceRecord {
    let mut failed = project_run_sighting();
    failed.started_by = bongos_checks_model::evidence::StartedBy::Run {
        run_id: "r1".to_string(),
        node_key: SLICE.to_string(),
    };
    failed
}

/// Passing slice `n` of fan `review` in a later project run, holding the test: a record id after
/// the sighting's.
fn slice_pass(n: u32) -> EvidenceRecord {
    let run = format!("r{}", n + 1);
    let mut passed = record(
        &crate::subject::run_subject(&run),
        "tree-2",
        CHECK,
        &format!("pass-{n:02}"),
    );
    passed.project_run = Some(run.clone());
    passed.started_by = bongos_checks_model::evidence::StartedBy::Run {
        run_id: run,
        node_key: "review[items=3]#1".to_string(),
    };
    passed.variant.params = Some(Params {
        items: vec![RETRY.to_string(), "billing::refund".to_string()],
        repeat_index: None,
        tree: None,
        at: None,
        flaky_rerun: false,
    });
    passed
}

/// An engine with the setting at `on` whose only sighting of the registered, `Done` test is a
/// project run's slice.
fn project_fixture(cx: &mut TestAppContext, on: bool) -> Fixture {
    project_close(cx, on);
    let fixture = engine_without_sighting(
        &FakeRepo::new(&registered()),
        &FakeQueue::with_item(FlakyItemState::Done),
    );
    fixture.store(&slice_sighting());
    fixture
}

impl Fixture {
    fn store(&self, record: &EvidenceRecord) {
        self.state
            .transact(|tx| store_record(tx, record).map(|_| ()))
            .unwrap();
    }

    fn watch(&self) -> Option<WatchRow> {
        self.state
            .read(|read| get_watch(read, &signature()))
            .unwrap()
    }
}

fn waiting_note() -> (String, String) {
    (
        ITEM.to_string(),
        "waiting for 10 passing project runs of tests (billing::retry)".to_string(),
    )
}

#[gpui::test]
async fn ten_passing_slice_runs_close_with_the_project_runs_text(cx: &mut TestAppContext) {
    let fixture = project_fixture(cx, true);

    // The first pass begins the watch after the newest record, counting nothing.
    assert_eq!(
        fixture.pass(&mut cx.to_async()).await,
        ended(Closing::Watching(0))
    );
    let watch = fixture.watch().expect("the watch row");
    assert_eq!(
        watch,
        WatchRow {
            item: ITEM.to_string(),
            attempts: 0,
            check: CHECK.to_string(),
            slice: Some(SliceOf {
                fan: FAN.to_string(),
                key: RETRY.to_string(),
            }),
            since: "fail-9".to_string(),
            passes: Vec::new(),
        }
    );
    assert_eq!(fixture.queue.notes(), [waiting_note()]);

    for n in 1..=10 {
        fixture.store(&slice_pass(n));
    }
    let ended = fixture.pass(&mut cx.to_async()).await;

    assert_eq!(ended, closed());
    assert_eq!(fixture.repeats.runs(), 0, "no repeat runs on a task");
    assert!(!fixture.repo.has_entry());
    assert_eq!(
        fixture.queue.closes(),
        [(ITEM.to_string(), passed_in_project_runs(10))]
    );
    assert_eq!(fixture.queue.item_now(), (FlakyItemState::Closed, 0));
    assert_eq!(fixture.watch(), None);
    assert_eq!(fixture.closing(), None);
}

#[gpui::test]
async fn nine_passing_slice_runs_do_not_close(cx: &mut TestAppContext) {
    let fixture = project_fixture(cx, true);
    fixture.pass(&mut cx.to_async()).await;
    for n in 1..=9 {
        fixture.store(&slice_pass(n));
    }

    assert_eq!(
        fixture.pass(&mut cx.to_async()).await,
        ended(Closing::Watching(9))
    );
    // Counted once: a further pass with nothing new keeps nine.
    assert_eq!(
        fixture.pass(&mut cx.to_async()).await,
        ended(Closing::Watching(9))
    );
    assert_eq!(fixture.watch().unwrap().passes.len(), 9);
    assert!(fixture.queue.closes().is_empty());
    assert!(fixture.repo.has_entry());
    assert_eq!(fixture.repo.landed(), 0);
    assert_eq!(fixture.queue.item_now(), (FlakyItemState::Done, 0));
    assert_eq!(fixture.closing(), None);
    assert_eq!(
        fixture.queue.notes(),
        [waiting_note()],
        "the note is written once"
    );
}

#[gpui::test]
async fn a_watched_run_failing_the_test_restarts_the_count(cx: &mut TestAppContext) {
    let fixture = project_fixture(cx, true);
    fixture.pass(&mut cx.to_async()).await;
    for n in 1..=9 {
        fixture.store(&slice_pass(n));
    }
    assert_eq!(
        fixture.pass(&mut cx.to_async()).await,
        ended(Closing::Watching(9))
    );

    // Run 10 fails the test: the nine passes before it no longer count.
    let mut failed = slice_pass(10);
    failed.verdict = Verdict::Fail;
    failed.failing = vec![RETRY.to_string()];
    fixture.store(&failed);
    for n in 11..=19 {
        fixture.store(&slice_pass(n));
    }
    assert_eq!(
        fixture.pass(&mut cx.to_async()).await,
        ended(Closing::Watching(9))
    );
    let watch = fixture.watch().expect("the watch row");
    assert_eq!(watch.since, "pass-10");
    assert_eq!(watch.item, ITEM);
    assert!(fixture.queue.closes().is_empty());
    assert!(fixture.repo.has_entry());

    fixture.store(&slice_pass(20));
    assert_eq!(fixture.pass(&mut cx.to_async()).await, closed());
    assert_eq!(
        fixture.queue.closes(),
        [(ITEM.to_string(), passed_in_project_runs(10))]
    );
    assert_eq!(fixture.watch(), None);
}

#[gpui::test]
async fn a_reopened_item_drops_the_watch(cx: &mut TestAppContext) {
    let fixture = project_fixture(cx, true);
    fixture.pass(&mut cx.to_async()).await;
    for n in 1..=4 {
        fixture.store(&slice_pass(n));
    }
    fixture.pass(&mut cx.to_async()).await;
    assert_eq!(fixture.watch().unwrap().passes.len(), 4);

    // A new sighting reopens the item: the next pass drops the watch.
    fixture.queue.sight();
    assert!(fixture.pass(&mut cx.to_async()).await.is_empty());
    assert_eq!(fixture.watch(), None);

    // Done again with an attempt more: a new watch begins after the newest record.
    fixture.queue.set_state(FlakyItemState::Done);
    assert_eq!(
        fixture.pass(&mut cx.to_async()).await,
        ended(Closing::Watching(0))
    );
    let watch = fixture.watch().unwrap();
    assert_eq!((watch.attempts, watch.since.as_str()), (1, "pass-04"));
    assert!(fixture.queue.closes().is_empty());
}

#[gpui::test]
async fn a_crash_after_the_project_runs_closing_row_finishes_on_the_next_pass(
    cx: &mut TestAppContext,
) {
    // What a crash right after the closing row leaves: the row of ten project-run passes, the
    // watch gone with it in one write, the entry still there.
    let fixture = project_fixture(cx, true);
    for n in 1..=10 {
        fixture.store(&slice_pass(n));
    }
    let row = ClosingRow {
        record_ids: (1..=10).map(|n| format!("pass-{n:02}")).collect(),
        attempts: 0,
        item: Some(ITEM.to_string()),
        sent: None,
        source: ClosingSource::ProjectRuns,
    };
    fixture
        .state
        .transact(|tx| put_closing(tx, &signature(), &row))
        .unwrap();

    let ended = fixture.pass(&mut cx.to_async()).await;

    assert_eq!(ended, closed());
    assert_eq!(fixture.repo.landed(), 1);
    assert!(!fixture.repo.has_entry());
    assert_eq!(
        fixture.queue.closes(),
        [(ITEM.to_string(), passed_in_project_runs(10))]
    );
    assert_eq!(fixture.closing(), None);
    assert_eq!(fixture.watch(), None);
}

#[gpui::test]
async fn the_guard_accepts_the_project_run_records(cx: &mut TestAppContext) {
    let fixture = project_fixture(cx, true);
    fixture.pass(&mut cx.to_async()).await;
    for n in 1..=10 {
        fixture.store(&slice_pass(n));
    }
    // The removal passes the fake repository's landing guard and is sent as a pull request, so
    // the closing row and its proof stay to be read.
    fixture.repo.send_next();
    assert_eq!(
        fixture.pass(&mut cx.to_async()).await,
        ended(Closing::Waiting)
    );
    let ids: Vec<String> = (1..=10).map(|n| format!("pass-{n:02}")).collect();
    let row = fixture.closing().expect("the closing row stays");
    assert_eq!(row.record_ids, ids);
    assert_eq!(row.source, ClosingSource::ProjectRuns);
    assert_eq!(fixture.watch(), None);

    // The guard proves the removal on those project-run records.
    let facts = fixture.state.read(read_facts).unwrap();
    let removed = registered();
    let differences = diff(Some(&removed), Some(EMPTY)).unwrap();
    assert!(!differences.is_empty());
    assert!(
        differences
            .iter()
            .all(|difference| proven(difference, &facts))
    );

    // Once the request merged, the next pass closes.
    fixture.repo.merge_all();
    assert_eq!(fixture.pass(&mut cx.to_async()).await, closed());
    assert_eq!(fixture.repo.landed(), 1);
    assert!(!fixture.repo.has_entry());
}

#[gpui::test]
async fn with_the_setting_off_a_project_run_sighting_keeps_no_evidence(cx: &mut TestAppContext) {
    let fixture = project_fixture(cx, false);
    for n in 1..=10 {
        fixture.store(&slice_pass(n));
    }

    let ended = fixture.pass(&mut cx.to_async()).await;

    assert_eq!(ended, self::ended(Closing::NoEvidence));
    assert_eq!(
        fixture.queue.notes(),
        [(ITEM.to_string(), NO_EVIDENCE.to_string())]
    );
    assert_eq!(fixture.watch(), None);
    assert_eq!(fixture.closing(), None);
    assert!(fixture.repo.has_entry());
    assert_eq!(fixture.queue.item_now(), (FlakyItemState::Done, 0));
}

#[gpui::test]
async fn two_passes_at_once_count_a_record_once(cx: &mut TestAppContext) {
    let fixture = project_fixture(cx, true);
    fixture.pass(&mut cx.to_async()).await;
    for n in 1..=3 {
        fixture.store(&slice_pass(n));
    }
    let open = fixture.repo.gate_master();
    let first = cx.spawn({
        let closer = fixture.closer.clone();
        let state = fixture.state.clone();
        let queue = fixture.queue.clone();
        move |mut cx| async move { closer.pass(PROJECT, &state, &queue, &mut cx).await }
    });
    cx.run_until_parked();

    // Asked again while the first runs: it goes over the items once more, counting nothing twice.
    assert!(fixture.pass(&mut cx.to_async()).await.is_empty());
    open.send(()).ok();
    let ended = first.await;

    assert_eq!(
        ended,
        [
            (ITEM.to_string(), Closing::Watching(3)),
            (ITEM.to_string(), Closing::Watching(3)),
        ]
    );
    assert_eq!(
        fixture.watch().unwrap().passes,
        ["pass-01", "pass-02", "pass-03"]
    );
}

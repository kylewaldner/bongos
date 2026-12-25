//! Tests of the filing of flaky tests. The fix queue and the repository are fakes held in memory
//! (no git, no subprocess); each test has its own state store in a temporary folder, and the
//! clock of the entries is injected.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;

use bongos_checks_model::evidence::{EvidenceRecord, Params, StartedBy};
use bongos_checks_model::flaky::{self, FlakyOutcome, Registry, TestOutcome, TestVerdict};
use bongos_checks_model::verdict::Verdict;
use bongos_project_repo::{RELEASED_MESSAGE, StateWriter};
use bongos_project_repo_model::{Author, ChangeMeta};
use futures::channel::oneshot;
use gpui::{App, AsyncApp, Task, TestAppContext};
use tempfile::TempDir;

use crate::evidence_store::{scan_records, store_record, task_prefix};
use crate::flaky_file::{ADD, Filer, Filing, SIGHTING, TOO_OFTEN};
use crate::flaky_guard::{diff, proven, read_facts};
use crate::flaky_seams::{FlakyItemState, FlakyQueue, ItemRef, NO_QUEUE, Sighting};
use crate::flaky_state::{ChangeKind, PendingRow, get_proof, scan_pending};
use crate::flaky_writer::{LandOutcome, RegistryRepo};
use crate::run::Now;
use crate::test_support::{record, writer};

const PROJECT: &str = "project-1";
const CHECK: &str = "tests";
const QUEUE: &str = "fixes";
const RETRY: &str = "billing::retry";
const REFUND: &str = "billing::refund";
const INVOICE: &str = "billing::invoice";
const FAILED_ID: &str = "fail-1";
/// What the injected clock says.
const NOW: &str = "2026-12-20T10:31:00Z";

const EMPTY: &str = "version = 1\n\n[registry]\nqueue = \"fixes\"\n";

/// `billing::retry` names `fixes#1`, `billing::refund` names `fixes#9`.
fn registered() -> String {
    format!(
        "{EMPTY}\n[[test]]\ncheck = \"tests\"\nkey = \"billing::retry\"\nitem = \"fixes#1\"\n\n\
         [[test]]\ncheck = \"tests\"\nkey = \"billing::refund\"\nitem = \"fixes#9\"\n"
    )
}

fn parse(text: &str) -> Registry {
    let (registry, findings) = flaky::parse(text);
    assert!(findings.is_empty(), "{findings:?}");
    registry
}

fn now() -> Now {
    Arc::new(|| NOW.to_string())
}

fn signature(key: &str) -> String {
    flaky::signature(CHECK, key)
}

// The fake fix queue.

struct FakeItem {
    id: String,
    signature: String,
    state: FlakyItemState,
    attempts: u32,
    sightings: Vec<Sighting>,
}

#[derive(Default)]
struct QueueState {
    items: Vec<FakeItem>,
    /// While set, every call fails.
    down: bool,
    /// While set, only `item` fails.
    item_down: bool,
    /// Released at the next filing, so every later write to it fails.
    release_at_file: Option<Arc<StateWriter>>,
    files: u32,
}

/// Folds a sighting into the live item of its signature, reopens a done one first (counting an
/// attempt), and otherwise opens a new item.
#[derive(Clone, Default)]
pub(crate) struct FakeQueue(Rc<RefCell<QueueState>>);

impl FakeQueue {
    pub(crate) fn with_item(self, signature: &str, state: FlakyItemState) -> Self {
        {
            let mut queue = self.0.borrow_mut();
            let id = format!("{QUEUE}#{}", queue.items.len() + 1);
            queue.items.push(FakeItem {
                id,
                signature: signature.to_string(),
                state,
                attempts: 0,
                sightings: Vec::new(),
            });
        }
        self
    }

    pub(crate) fn down(&self, down: bool) {
        self.0.borrow_mut().down = down;
    }

    fn item_down(&self, down: bool) {
        self.0.borrow_mut().item_down = down;
    }

    fn release_at_file(&self, state: &Arc<StateWriter>) {
        self.0.borrow_mut().release_at_file = Some(state.clone());
    }

    fn files(&self) -> u32 {
        self.0.borrow().files
    }

    /// Each item: id, state, sightings.
    pub(crate) fn items(&self) -> Vec<(String, FlakyItemState, usize)> {
        self.0
            .borrow()
            .items
            .iter()
            .map(|item| (item.id.clone(), item.state, item.sightings.len()))
            .collect()
    }

    pub(crate) fn sightings(&self, id: &str) -> Vec<Sighting> {
        self.0
            .borrow()
            .items
            .iter()
            .find(|item| item.id == id)
            .map(|item| item.sightings.clone())
            .unwrap_or_default()
    }

    fn reference(item: &FakeItem) -> ItemRef {
        ItemRef {
            queue: QUEUE.to_string(),
            id: item.id.clone(),
            state: item.state,
            attempts: item.attempts,
            sightings: item.sightings.len() as u32,
        }
    }
}

impl FlakyQueue for FakeQueue {
    fn file(&self, queue: &str, sighting: &Sighting) -> Task<Result<ItemRef, String>> {
        assert_eq!(queue, QUEUE);
        let mut state = self.0.borrow_mut();
        if state.down {
            return Task::ready(Err(NO_QUEUE.to_string()));
        }
        state.files += 1;
        if let Some(store) = state.release_at_file.take() {
            store.release();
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
        let id = format!("{QUEUE}#{}", state.items.len() + 1);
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
        let state = self.0.borrow();
        if state.down || state.item_down {
            return Task::ready(Err(NO_QUEUE.to_string()));
        }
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

    fn reopen_counted(&self, _queue: &str, _id: &str, _why: &str) -> Task<Result<ItemRef, String>> {
        unreachable!("filing never reopens an item itself")
    }

    fn close(&self, _queue: &str, _id: &str, _why: &str) -> Task<Result<ItemRef, String>> {
        unreachable!("filing never closes an item")
    }

    fn note(&self, _queue: &str, _id: &str, _note: &str) -> Task<Result<ItemRef, String>> {
        unreachable!("filing never notes an item")
    }

    fn done_items(&self, _queue: &str) -> Task<Result<Vec<(ItemRef, String)>, String>> {
        unreachable!("filing never lists done items")
    }

    fn changed(&self, _callback: Box<dyn Fn(&mut App)>) {}
}

// The fake repository.

enum Script {
    Refuse(String),
    /// Sent as a pull request: the change waits until [`FakeRepo::merge`] or
    /// [`FakeRepo::abandon`].
    Send,
    /// Waits for the sender before it is judged.
    Gate(oneshot::Receiver<()>),
}

struct FakeCopy {
    base: u32,
    text: Option<String>,
}

#[derive(Default)]
struct RepoState {
    master: Option<String>,
    revision: u32,
    copies: std::collections::BTreeMap<String, FakeCopy>,
    next_id: u32,
    script: VecDeque<Script>,
    landed: u32,
    /// The state stores whose proof rows each landing looks for.
    proofs: Vec<Arc<StateWriter>>,
    /// At each landing: whether a proof row of the change was in some watched store, and its
    /// record ids.
    proofs_seen: Vec<Option<Vec<String>>>,
    /// At each landing: whether the landing guard's own proof check passed every difference in
    /// some watched store.
    guarded: Vec<bool>,
    /// While set, reading master fails.
    master_down: bool,
    /// The changes sent as a pull request that wait for it.
    waiting: std::collections::BTreeSet<String>,
}

#[derive(Clone, Default)]
struct FakeRepo(Rc<RefCell<RepoState>>);

impl FakeRepo {
    fn new(master: Option<&str>) -> Self {
        let repo = FakeRepo::default();
        repo.0.borrow_mut().master = master.map(str::to_string);
        repo
    }

    fn watch(&self, state: &Arc<StateWriter>) {
        self.0.borrow_mut().proofs.push(state.clone());
    }

    fn master(&self) -> Registry {
        parse(
            self.0
                .borrow()
                .master
                .as_deref()
                .expect("master has a registry"),
        )
    }

    fn landed(&self) -> u32 {
        self.0.borrow().landed
    }

    fn proofs_seen(&self) -> Vec<Option<Vec<String>>> {
        self.0.borrow().proofs_seen.clone()
    }

    fn script(&self, script: Script) {
        self.0.borrow_mut().script.push_back(script);
    }

    fn guarded(&self) -> Vec<bool> {
        self.0.borrow().guarded.clone()
    }

    fn master_down(&self, down: bool) {
        self.0.borrow_mut().master_down = down;
    }

    /// How many working copies were made.
    fn copies_made(&self) -> u32 {
        self.0.borrow().next_id
    }

    fn waiting(&self) -> Vec<String> {
        self.0.borrow().waiting.iter().cloned().collect()
    }

    /// Someone merges the request of the sent `change_id`: master becomes its text.
    fn merge(&self, change_id: &str) {
        let mut state = self.0.borrow_mut();
        assert!(state.waiting.remove(change_id), "{change_id} was not sent");
        let copy = state
            .copies
            .remove(change_id)
            .expect("the sent copy is kept");
        state.master = copy.text;
        state.revision += 1;
    }

    /// Someone closes the request of the sent `change_id` unmerged, abandoning the change.
    fn abandon(&self, change_id: &str) {
        let mut state = self.0.borrow_mut();
        assert!(state.waiting.remove(change_id), "{change_id} was not sent");
        state.copies.remove(change_id);
    }

    fn judge(state: &RefCell<RepoState>, change_id: &str) -> Result<LandOutcome, String> {
        let mut state = state.borrow_mut();
        let copy = state
            .copies
            .remove(change_id)
            .ok_or_else(|| format!("there is no change {change_id}"))?;
        if copy.base != state.revision {
            return Ok(LandOutcome::MasterMoved {
                reason: format!("master moved to r{} during the landing", state.revision),
            });
        }
        // What the proof seam wrote for the change's test before this landing.
        let (master, text) = (
            parse(state.master.as_deref().unwrap_or(EMPTY)),
            copy.text.clone().unwrap_or_default(),
        );
        let landing = parse(&text);
        let changed = landing
            .tests
            .iter()
            .find(|entry| master.lookup(&entry.check, &entry.key) != Some(entry))
            .or_else(|| {
                landing
                    .tests
                    .iter()
                    .find(|entry| master.lookup(&entry.check, &entry.key).is_none())
            });
        let seen = changed.and_then(|entry| {
            let signature = flaky::signature(&entry.check, &entry.key);
            let kind = match master.lookup(&entry.check, &entry.key) {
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
        });
        state.proofs_seen.push(seen);
        // The landing guard's own check of the change, against the proofs of each store.
        let guarded =
            diff(state.master.as_deref(), copy.text.as_deref()).is_ok_and(|differences| {
                state.proofs.iter().any(|store| {
                    store.read(read_facts).is_ok_and(|facts| {
                        differences
                            .iter()
                            .all(|difference| proven(difference, &facts))
                    })
                })
            });
        state.guarded.push(guarded);
        state.master = copy.text;
        state.revision += 1;
        state.landed += 1;
        Ok(LandOutcome::Landed {
            commit: format!("r{}", state.revision),
        })
    }
}

impl RegistryRepo for FakeRepo {
    fn master_registry(
        &self,
        _project: &str,
        _cx: &mut App,
    ) -> Task<Result<Option<String>, String>> {
        let state = self.0.borrow();
        if state.master_down {
            return Task::ready(Err("the repository is busy".to_string()));
        }
        Task::ready(Ok(state.master.clone()))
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
        let copy = FakeCopy {
            base: state.revision,
            text: state.master.clone(),
        };
        state.copies.insert(id.clone(), copy);
        Task::ready(Ok(id))
    }

    fn write_registry(&self, _project: &str, change_id: &str, text: &str) -> Result<(), String> {
        let mut state = self.0.borrow_mut();
        let copy = state
            .copies
            .get_mut(change_id)
            .ok_or_else(|| format!("there is no change {change_id}"))?;
        copy.text = Some(text.to_string());
        Ok(())
    }

    fn land(
        &self,
        _project: &str,
        change_id: &str,
        _meta: ChangeMeta,
        cx: &mut App,
    ) -> Task<Result<LandOutcome, String>> {
        let script = self.0.borrow_mut().script.pop_front();
        let state = self.0.clone();
        let change_id = change_id.to_string();
        match script {
            None => Task::ready(FakeRepo::judge(&state, &change_id)),
            Some(Script::Refuse(reason)) => Task::ready(Ok(LandOutcome::Refused { reason })),
            Some(Script::Send) => {
                state.borrow_mut().waiting.insert(change_id);
                Task::ready(Ok(LandOutcome::Sent {
                    reason: "sent as pull request #7".to_string(),
                }))
            }
            Some(Script::Gate(gate)) => cx.spawn(async move |_| {
                gate.await.ok();
                FakeRepo::judge(&state, &change_id)
            }),
        }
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
        Ok(self.0.borrow().waiting.contains(change_id))
    }
}

// The outcomes.

fn outcome(tests: &[(&str, TestVerdict)]) -> FlakyOutcome {
    FlakyOutcome {
        pin_commit: "c1".to_string(),
        tests: tests
            .iter()
            .map(|(key, verdict)| TestOutcome {
                check: CHECK.to_string(),
                key: key.to_string(),
                signature: signature(key),
                verdict: verdict.clone(),
            })
            .collect(),
        skipped: None,
    }
}

fn known() -> TestVerdict {
    TestVerdict::Known {
        reruns: vec!["rerun-1".to_string()],
    }
}

fn first_time() -> TestVerdict {
    TestVerdict::FirstTime {
        tip: vec!["rerun-1".to_string()],
        base: vec!["rerun-2".to_string()],
    }
}

/// The failed record `id` naming the outcome's tests, with the outcome on it.
fn failed(id: &str, outcome: &FlakyOutcome) -> EvidenceRecord {
    let mut failed = record("l1", "tree-1", CHECK, id);
    failed.verdict = Verdict::Fail;
    failed.failing = outcome.tests.iter().map(|test| test.key.clone()).collect();
    failed.flaky = Some(outcome.clone());
    failed.started_by = StartedBy::Run {
        run_id: "run-7".to_string(),
        node_key: "checks".to_string(),
    };
    failed
}

struct Fixture {
    state: Arc<StateWriter>,
    queue: FakeQueue,
    repo: FakeRepo,
    filer: Rc<Filer>,
    _root: TempDir,
}

fn fixture(master: Option<&str>, queue: FakeQueue) -> Fixture {
    let root = TempDir::new().unwrap();
    let state = writer(&root);
    let repo = FakeRepo::new(master);
    repo.watch(&state);
    let filer = Rc::new(Filer::new(Rc::new(repo.clone()), 3, now()));
    Fixture {
        state,
        queue,
        repo,
        filer,
        _root: root,
    }
}

impl Fixture {
    async fn file(
        &self,
        registry: &str,
        record: &EvidenceRecord,
        cx: &mut AsyncApp,
    ) -> Vec<(String, Result<(), String>)> {
        let registry = parse(registry);
        let outcome = record.flaky.clone().expect("the record has an outcome");
        self.filer
            .file(
                Filing {
                    project: PROJECT,
                    state: &self.state,
                    registry: &registry,
                    record,
                    outcome: &outcome,
                    workflow: None,
                },
                &self.queue,
                cx,
            )
            .await
    }

    async fn retry(&self, cx: &mut AsyncApp) {
        self.filer
            .retry_pending(PROJECT, &self.state, &self.queue, cx)
            .await;
    }

    fn pending(&self) -> Vec<(String, PendingRow)> {
        self.state.read(scan_pending).unwrap()
    }
}

#[gpui::test]
async fn a_known_flake_folds_a_sighting_into_its_open_item(cx: &mut TestAppContext) {
    let master = registered();
    let queue = FakeQueue::default().with_item(&signature(RETRY), FlakyItemState::Open);
    let fixture = fixture(Some(&master), queue);
    let record = failed(FAILED_ID, &outcome(&[(RETRY, known())]));

    let results = fixture.file(&master, &record, &mut cx.to_async()).await;

    assert_eq!(results, [(signature(RETRY), Ok(()))]);
    assert_eq!(
        fixture.queue.items(),
        [("fixes#1".to_string(), FlakyItemState::Open, 1)]
    );
    let sighting = &fixture.queue.sightings("fixes#1")[0];
    assert_eq!(sighting.evidence, FAILED_ID);
    assert_eq!(sighting.run.as_deref(), Some("run-7"));
    assert!(!sighting.first_time);
    assert_eq!(sighting.note, None);
    // The entry already names the open item: nothing lands, nothing stays owed.
    assert_eq!(fixture.repo.landed(), 0);
    assert!(fixture.pending().is_empty());
}

#[gpui::test]
async fn a_known_flake_not_rerun_reopens_its_done_item_instead_of_opening_one(
    cx: &mut TestAppContext,
) {
    let master = registered();
    let queue = FakeQueue::default().with_item(&signature(RETRY), FlakyItemState::Done);
    let fixture = fixture(Some(&master), queue);
    let record = failed(FAILED_ID, &outcome(&[(RETRY, TestVerdict::KnownNotRerun)]));

    fixture.file(&master, &record, &mut cx.to_async()).await;

    assert_eq!(
        fixture.queue.items(),
        [("fixes#1".to_string(), FlakyItemState::Open, 1)]
    );
    assert_eq!(fixture.repo.landed(), 0);
    assert!(fixture.pending().is_empty());
}

#[gpui::test]
async fn a_first_time_flake_files_one_item_and_lands_one_entry_naming_it(cx: &mut TestAppContext) {
    let master = registered();
    let fixture = fixture(Some(&master), FakeQueue::default());
    let record = failed(FAILED_ID, &outcome(&[(INVOICE, first_time())]));

    let results = fixture.file(&master, &record, &mut cx.to_async()).await;

    assert_eq!(results, [(signature(INVOICE), Ok(()))]);
    assert_eq!(
        fixture.queue.items(),
        [("fixes#1".to_string(), FlakyItemState::Open, 1)]
    );
    assert!(fixture.queue.sightings("fixes#1")[0].first_time);
    assert_eq!(fixture.repo.landed(), 1);
    let master = fixture.repo.master();
    let entry = master.lookup(CHECK, INVOICE).expect("the entry landed");
    assert_eq!(entry.item.as_deref(), Some("fixes#1"));
    assert_eq!(entry.first_seen.as_deref(), Some(NOW));
    assert_eq!(entry.evidence, [FAILED_ID]);
    // The add proof was there at the landing, naming the record that holds the outcome; once
    // master holds the entry it is pruned.
    assert_eq!(
        fixture.repo.proofs_seen(),
        [Some(vec![FAILED_ID.to_string()])]
    );
    let proof = fixture
        .state
        .read(|read| get_proof(read, &signature(INVOICE), ChangeKind::Add))
        .unwrap();
    assert_eq!(proof, None);
    assert!(fixture.pending().is_empty());
}

#[gpui::test]
async fn a_first_time_flake_on_an_empty_registry_lands_its_first_entry(cx: &mut TestAppContext) {
    let fixture = fixture(Some(EMPTY), FakeQueue::default());
    let record = failed(FAILED_ID, &outcome(&[(INVOICE, first_time())]));

    fixture.file(EMPTY, &record, &mut cx.to_async()).await;

    let master = fixture.repo.master();
    assert_eq!(master.queue, QUEUE);
    assert_eq!(master.tests.len(), 1);
    assert_eq!(
        master.lookup(CHECK, INVOICE).and_then(|e| e.item.clone()),
        Some("fixes#1".to_string())
    );
    assert!(fixture.pending().is_empty());
}

#[gpui::test]
async fn two_lanes_on_the_same_new_test_end_with_one_entry_and_one_item(cx: &mut TestAppContext) {
    // Two engines (each its own state and writer) share the fix queue and master.
    let master = registered();
    let queue = FakeQueue::default();
    let first = fixture(Some(&master), queue.clone());
    let second_root = TempDir::new().unwrap();
    let second_state = writer(&second_root);
    first.repo.watch(&second_state);
    let second = Filer::new(Rc::new(first.repo.clone()), 3, now());
    // The first lane's landing waits until the second has landed.
    let (open_gate, gate) = oneshot::channel();
    first.repo.script(Script::Gate(gate));

    let registry = parse(&master);
    let first_record = failed("fail-a", &outcome(&[(INVOICE, first_time())]));
    let second_record = failed("fail-b", &outcome(&[(INVOICE, first_time())]));
    let second_outcome = second_record.flaky.clone().unwrap();
    let first_lane = cx.spawn({
        let filer = first.filer.clone();
        let state = first.state.clone();
        let registry = registry.clone();
        let queue = queue.clone();
        move |mut cx| async move {
            let outcome = first_record.flaky.clone().unwrap();
            filer
                .file(
                    Filing {
                        project: PROJECT,
                        state: &state,
                        registry: &registry,
                        record: &first_record,
                        outcome: &outcome,
                        workflow: None,
                    },
                    &queue,
                    &mut cx,
                )
                .await
        }
    });
    cx.run_until_parked();
    // The first lane filed its item and waits in its landing.
    assert_eq!(first.repo.landed(), 0);
    assert_eq!(
        queue.items(),
        [("fixes#1".to_string(), FlakyItemState::Open, 1)]
    );

    let second_filed = second
        .file(
            Filing {
                project: PROJECT,
                state: &second_state,
                registry: &registry,
                record: &second_record,
                outcome: &second_outcome,
                workflow: None,
            },
            &queue,
            &mut cx.to_async(),
        )
        .await;
    open_gate.send(()).ok();
    let first_filed = first_lane.await;

    assert_eq!(first_filed, [(signature(INVOICE), Ok(()))]);
    assert_eq!(second_filed, [(signature(INVOICE), Ok(()))]);
    assert_eq!(
        queue.items(),
        [("fixes#1".to_string(), FlakyItemState::Open, 2)]
    );
    assert_eq!(first.repo.landed(), 1);
    let master = first.repo.master();
    let entries: Vec<_> = master
        .tests
        .iter()
        .filter(|entry| entry.key == INVOICE)
        .collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].item.as_deref(), Some("fixes#1"));
    assert!(first.pending().is_empty());
    assert!(second_state.read(scan_pending).unwrap().is_empty());
}

#[gpui::test]
async fn a_failed_queue_call_leaves_a_pending_row_and_the_check_still_passes(
    cx: &mut TestAppContext,
) {
    let master = registered();
    let fixture = fixture(Some(&master), FakeQueue::default());
    fixture.queue.down(true);
    let record = failed(FAILED_ID, &outcome(&[(INVOICE, first_time())]));
    fixture
        .state
        .transact(|tx| store_record(tx, &record))
        .unwrap();
    let mut acx = cx.to_async();

    let results = fixture.file(&master, &record, &mut acx).await;

    assert_eq!(results, [(signature(INVOICE), Err(NO_QUEUE.to_string()))]);
    let pending = fixture.pending();
    assert_eq!(pending.len(), 1);
    let (key, row) = &pending[0];
    assert_eq!(*key, signature(INVOICE));
    assert_eq!(row.kind, ADD);
    assert_eq!(row.evidence, FAILED_ID);
    assert_eq!(row.queue.as_deref(), Some(QUEUE));
    assert_eq!(row.item, None);
    assert_eq!(row.error.as_deref(), Some(NO_QUEUE));
    // The record and its outcome are as they were: the row still counts as passing.
    let stored = fixture
        .state
        .read(|read| scan_records(read, &task_prefix("l1")))
        .unwrap();
    assert_eq!(stored, std::slice::from_ref(&record));
    assert!(stored[0].flaky.as_ref().unwrap().clears(&stored[0].failing));
    assert_eq!(fixture.repo.landed(), 0);

    // The queue is back: the retry files the item and lands the entry.
    fixture.queue.down(false);
    fixture.retry(&mut acx).await;

    assert_eq!(
        fixture.queue.items(),
        [("fixes#1".to_string(), FlakyItemState::Open, 1)]
    );
    assert_eq!(
        fixture
            .repo
            .master()
            .lookup(CHECK, INVOICE)
            .and_then(|e| e.item.clone()),
        Some("fixes#1".to_string())
    );
    assert!(fixture.pending().is_empty());
}

#[gpui::test]
async fn a_failed_landing_leaves_a_pending_row_that_files_no_second_sighting(
    cx: &mut TestAppContext,
) {
    let master = registered();
    let fixture = fixture(Some(&master), FakeQueue::default());
    fixture
        .repo
        .script(Script::Refuse("secrets: a key".to_string()));
    let record = failed(FAILED_ID, &outcome(&[(INVOICE, first_time())]));
    let mut acx = cx.to_async();

    let results = fixture.file(&master, &record, &mut acx).await;

    assert_eq!(
        results,
        [(signature(INVOICE), Err("secrets: a key".to_string()))]
    );
    let pending = fixture.pending();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].1.kind, ADD);
    assert_eq!(pending[0].1.item.as_deref(), Some("fixes#1"));
    assert_eq!(pending[0].1.error.as_deref(), Some("secrets: a key"));
    assert!(fixture.repo.master().lookup(CHECK, INVOICE).is_none());

    fixture.retry(&mut acx).await;

    assert_eq!(fixture.queue.files(), 1);
    assert_eq!(
        fixture
            .repo
            .master()
            .lookup(CHECK, INVOICE)
            .and_then(|e| e.item.clone()),
        Some("fixes#1".to_string())
    );
    assert!(fixture.pending().is_empty());
}

#[gpui::test]
async fn an_item_left_without_its_entry_by_a_crash_is_found_again_and_the_entry_lands(
    cx: &mut TestAppContext,
) {
    let master = registered();
    let fixture = fixture(Some(&master), FakeQueue::default());
    let registry = parse(&master);
    let record = failed(FAILED_ID, &outcome(&[(INVOICE, first_time())]));
    let outcome = record.flaky.clone().unwrap();
    let mut acx = cx.to_async();
    // The engine wrote what it owed and filed the item, then stopped before the entry.
    let crashed = Filer::new(Rc::new(fixture.repo.clone()), 3, now());
    let owed = crashed.owe(&Filing {
        project: PROJECT,
        state: &fixture.state,
        registry: &registry,
        record: &record,
        outcome: &outcome,
        workflow: None,
    });
    assert_eq!(owed.len(), 1);
    let sighting = Sighting {
        check: CHECK.to_string(),
        key: INVOICE.to_string(),
        group: None,
        signature: signature(INVOICE),
        task: "l1".to_string(),
        run: Some("run-7".to_string()),
        evidence: FAILED_ID.to_string(),
        first_time: true,
        note: None,
    };
    fixture.queue.file(QUEUE, &sighting).await.unwrap();
    drop(crashed);

    // The next engine start retries it.
    fixture
        .filer
        .start(PROJECT, &fixture.state, &fixture.queue, &mut acx)
        .await;

    assert_eq!(
        fixture.queue.items(),
        [("fixes#1".to_string(), FlakyItemState::Open, 2)]
    );
    assert_eq!(
        fixture
            .repo
            .master()
            .lookup(CHECK, INVOICE)
            .and_then(|e| e.item.clone()),
        Some("fixes#1".to_string())
    );
    assert!(fixture.pending().is_empty());
}

#[gpui::test]
async fn a_pending_add_whose_entry_is_at_master_is_deleted_unfiled(cx: &mut TestAppContext) {
    let master = registered();
    let fixture = fixture(Some(&master), FakeQueue::default());
    fixture.queue.down(true);
    let record = failed(FAILED_ID, &outcome(&[(INVOICE, first_time())]));
    let mut acx = cx.to_async();
    fixture.file(&master, &record, &mut acx).await;
    assert_eq!(fixture.pending().len(), 1);
    // Another lane landed the entry meanwhile.
    let landed = format!(
        "{master}\n[[test]]\ncheck = \"tests\"\nkey = \"billing::invoice\"\nitem = \"fixes#4\"\n"
    );
    fixture.repo.0.borrow_mut().master = Some(landed);
    fixture.queue.down(false);

    fixture.retry(&mut acx).await;

    assert!(fixture.pending().is_empty());
    assert_eq!(fixture.queue.files(), 0);
    assert_eq!(fixture.repo.landed(), 0);
}

#[gpui::test]
async fn a_test_that_flakes_after_its_entry_was_removed_files_a_new_item(cx: &mut TestAppContext) {
    // `billing::retry` had an entry naming `fixes#1`; the closer removed it and closed the item.
    let fixture = fixture(
        Some(EMPTY),
        FakeQueue::default().with_item(&signature(RETRY), FlakyItemState::Closed),
    );
    let record = failed(FAILED_ID, &outcome(&[(RETRY, first_time())]));

    fixture.file(EMPTY, &record, &mut cx.to_async()).await;

    assert_eq!(
        fixture.queue.items(),
        [
            ("fixes#1".to_string(), FlakyItemState::Closed, 0),
            ("fixes#2".to_string(), FlakyItemState::Open, 1),
        ]
    );
    assert_eq!(
        fixture
            .repo
            .master()
            .lookup(CHECK, RETRY)
            .and_then(|e| e.item.clone()),
        Some("fixes#2".to_string())
    );
    assert!(fixture.pending().is_empty());
}

#[gpui::test]
async fn an_entry_whose_item_is_closed_or_missing_is_relinked_to_the_new_item(
    cx: &mut TestAppContext,
) {
    // `billing::retry` names the closed `fixes#1`; `billing::refund` names `fixes#9`, which the
    // queue does not have.
    let master = registered();
    let fixture = fixture(
        Some(&master),
        FakeQueue::default().with_item(&signature(RETRY), FlakyItemState::Closed),
    );
    let record = failed(FAILED_ID, &outcome(&[(RETRY, known()), (REFUND, known())]));

    let results = fixture.file(&master, &record, &mut cx.to_async()).await;

    assert_eq!(
        results,
        [(signature(RETRY), Ok(())), (signature(REFUND), Ok(()))]
    );
    assert_eq!(
        fixture.queue.items(),
        [
            ("fixes#1".to_string(), FlakyItemState::Closed, 0),
            ("fixes#2".to_string(), FlakyItemState::Open, 1),
            ("fixes#3".to_string(), FlakyItemState::Open, 1),
        ]
    );
    let master = fixture.repo.master();
    let item = |key| master.lookup(CHECK, key).and_then(|e| e.item.clone());
    assert_eq!(item(RETRY), Some("fixes#2".to_string()));
    assert_eq!(item(REFUND), Some("fixes#3".to_string()));
    assert_eq!(fixture.repo.landed(), 2);
    // Each relink proof was there at its landing.
    assert_eq!(
        fixture.repo.proofs_seen(),
        [
            Some(vec![FAILED_ID.to_string()]),
            Some(vec![FAILED_ID.to_string()])
        ]
    );
    assert!(fixture.pending().is_empty());
}

#[gpui::test]
async fn a_test_over_the_rate_threshold_files_a_sighting_with_the_note(cx: &mut TestAppContext) {
    let master = registered();
    let queue = FakeQueue::default().with_item(&signature(RETRY), FlakyItemState::Open);
    let fixture = fixture(Some(&master), queue);
    let over = TestVerdict::NotAccepted {
        why: TOO_OFTEN.to_string(),
    };
    let record = failed(FAILED_ID, &outcome(&[(RETRY, over)]));

    let results = fixture.file(&master, &record, &mut cx.to_async()).await;

    assert_eq!(results, [(signature(RETRY), Ok(()))]);
    let sightings = fixture.queue.sightings("fixes#1");
    assert_eq!(sightings.len(), 1);
    assert_eq!(sightings[0].note.as_deref(), Some(TOO_OFTEN));
    assert!(!sightings[0].first_time);
    assert_eq!(fixture.repo.landed(), 0);
    assert!(fixture.pending().is_empty());
}

#[gpui::test]
async fn regressions_unclassified_and_capped_tests_file_nothing(cx: &mut TestAppContext) {
    let master = registered();
    let fixture = fixture(Some(&master), FakeQueue::default());
    let record = failed(
        FAILED_ID,
        &outcome(&[
            (
                RETRY,
                TestVerdict::Regression {
                    rerun: "rerun-1".to_string(),
                },
            ),
            (
                REFUND,
                TestVerdict::Unclassified {
                    why: "tip rerun was inconclusive".to_string(),
                },
            ),
            (
                INVOICE,
                TestVerdict::NotAccepted {
                    why: "3 tests not in the registry failed; at most 2 first-time flakes are accepted per run".to_string(),
                },
            ),
            (
                "billing::ledger",
                TestVerdict::Regression {
                    rerun: "rerun-2".to_string(),
                },
            ),
        ]),
    );

    let results = fixture.file(&master, &record, &mut cx.to_async()).await;

    assert!(results.is_empty());
    assert_eq!(fixture.queue.files(), 0);
    assert!(fixture.queue.items().is_empty());
    assert_eq!(fixture.repo.landed(), 0);
    assert!(fixture.pending().is_empty());
}

#[gpui::test]
async fn a_pending_sighting_is_retried_and_deleted_once_filed(cx: &mut TestAppContext) {
    let master = registered();
    let queue = FakeQueue::default().with_item(&signature(RETRY), FlakyItemState::Open);
    let fixture = fixture(Some(&master), queue);
    fixture.queue.down(true);
    let record = failed(FAILED_ID, &outcome(&[(RETRY, known())]));
    let mut acx = cx.to_async();
    fixture.file(&master, &record, &mut acx).await;
    let pending = fixture.pending();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].1.kind, SIGHTING);

    fixture.queue.down(false);
    fixture.retry(&mut acx).await;

    assert_eq!(
        fixture.queue.items(),
        [("fixes#1".to_string(), FlakyItemState::Open, 1)]
    );
    assert!(fixture.pending().is_empty());
}

/// Stores `record` in the fixture's state, as the engine did before it filed the outcome.
fn stored(fixture: &Fixture, record: &EvidenceRecord) {
    fixture
        .state
        .transact(|tx| store_record(tx, record))
        .unwrap();
}

#[gpui::test]
async fn a_relink_passes_the_landing_guard_also_for_a_test_over_the_rate_threshold(
    cx: &mut TestAppContext,
) {
    // `billing::retry` names the closed `fixes#1` and flakes too often; `billing::refund` names
    // `fixes#9`, which the queue does not have, and is a known flake.
    let master = registered();
    let fixture = fixture(
        Some(&master),
        FakeQueue::default().with_item(&signature(RETRY), FlakyItemState::Closed),
    );
    let over = TestVerdict::NotAccepted {
        why: TOO_OFTEN.to_string(),
    };
    let record = failed(FAILED_ID, &outcome(&[(RETRY, over), (REFUND, known())]));
    stored(&fixture, &record);

    let results = fixture.file(&master, &record, &mut cx.to_async()).await;

    assert_eq!(
        results,
        [(signature(RETRY), Ok(())), (signature(REFUND), Ok(()))]
    );
    let master = fixture.repo.master();
    let item = |key| master.lookup(CHECK, key).and_then(|e| e.item.clone());
    assert_eq!(item(RETRY), Some("fixes#2".to_string()));
    assert_eq!(item(REFUND), Some("fixes#3".to_string()));
    // The guard's own proof check passed both relinks.
    assert_eq!(fixture.repo.guarded(), [true, true]);
    assert!(fixture.pending().is_empty());
}

#[gpui::test]
async fn a_change_sent_as_a_pull_request_keeps_its_row_until_master_holds_the_entry(
    cx: &mut TestAppContext,
) {
    let master = registered();
    let fixture = fixture(Some(&master), FakeQueue::default());
    fixture.repo.script(Script::Send);
    let record = failed(FAILED_ID, &outcome(&[(INVOICE, first_time())]));
    let mut acx = cx.to_async();

    let results = fixture.file(&master, &record, &mut acx).await;

    // Sent is not a failure, but the row stays, naming the sent change.
    assert_eq!(results, [(signature(INVOICE), Ok(()))]);
    assert_eq!(fixture.repo.waiting(), ["c1"]);
    let pending = fixture.pending();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].1.sent.as_deref(), Some("c1"));
    assert_eq!(pending[0].1.item.as_deref(), Some("fixes#1"));
    assert_eq!(pending[0].1.error, None);

    // A later process (a filer of its own) finds the request still waiting: it sends nothing.
    let restarted = Filer::new(Rc::new(fixture.repo.clone()), 3, now());
    restarted
        .start(PROJECT, &fixture.state, &fixture.queue, &mut acx)
        .await;
    assert_eq!(fixture.repo.copies_made(), 1);
    assert_eq!(fixture.repo.landed(), 0);
    assert_eq!(fixture.pending().len(), 1);

    // The request is merged: the next retry finds the entry at master and the row goes.
    fixture.repo.merge("c1");
    restarted
        .retry_pending(PROJECT, &fixture.state, &fixture.queue, &mut acx)
        .await;
    assert!(fixture.pending().is_empty());
    assert_eq!(fixture.queue.files(), 1);
    assert_eq!(fixture.repo.copies_made(), 1);
    assert_eq!(
        fixture
            .repo
            .master()
            .lookup(CHECK, INVOICE)
            .and_then(|e| e.item.clone()),
        Some("fixes#1".to_string())
    );
}

#[gpui::test]
async fn a_test_that_flakes_again_while_its_pull_request_waits_sends_no_second_request(
    cx: &mut TestAppContext,
) {
    let master = registered();
    let fixture = fixture(Some(&master), FakeQueue::default());
    fixture.repo.script(Script::Send);
    let mut acx = cx.to_async();
    let first = failed(FAILED_ID, &outcome(&[(INVOICE, first_time())]));
    fixture.file(&master, &first, &mut acx).await;
    assert_eq!(fixture.repo.waiting(), ["c1"]);

    // The same test flakes again in another run, against the same pin, while c1 waits.
    let again = failed("failed-2", &outcome(&[(INVOICE, first_time())]));
    let results = fixture.file(&master, &again, &mut acx).await;

    assert_eq!(results, [(signature(INVOICE), Ok(()))]);
    // The new sighting folds into the same item, but no second change is made or sent.
    assert_eq!(fixture.queue.files(), 2);
    assert_eq!(fixture.repo.copies_made(), 1);
    assert_eq!(fixture.repo.waiting(), ["c1"]);
    let pending = fixture.pending();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].1.sent.as_deref(), Some("c1"));
    assert_eq!(pending[0].1.item.as_deref(), Some("fixes#1"));
    assert_eq!(pending[0].1.evidence, "failed-2");

    // Once c1 is merged, the retry finds the entry at master and the row goes.
    fixture.repo.merge("c1");
    fixture.retry(&mut acx).await;
    assert!(fixture.pending().is_empty());
    assert_eq!(fixture.repo.copies_made(), 1);
}

#[gpui::test]
async fn a_relink_sent_as_a_pull_request_is_sent_again_once_the_request_is_abandoned(
    cx: &mut TestAppContext,
) {
    let master = registered();
    let fixture = fixture(
        Some(&master),
        FakeQueue::default().with_item(&signature(RETRY), FlakyItemState::Closed),
    );
    fixture.repo.script(Script::Send);
    let record = failed(FAILED_ID, &outcome(&[(RETRY, known())]));
    let mut acx = cx.to_async();
    fixture.file(&master, &record, &mut acx).await;
    assert_eq!(fixture.pending()[0].1.sent.as_deref(), Some("c1"));

    fixture.repo.abandon("c1");
    fixture.retry(&mut acx).await;

    // Landed through a new change; the sighting was not filed twice.
    assert_eq!(fixture.repo.landed(), 1);
    assert_eq!(fixture.repo.copies_made(), 2);
    assert_eq!(fixture.queue.files(), 1);
    assert_eq!(
        fixture
            .repo
            .master()
            .lookup(CHECK, RETRY)
            .and_then(|e| e.item.clone()),
        Some("fixes#2".to_string())
    );
    assert!(fixture.pending().is_empty());
}

#[gpui::test]
async fn a_failed_item_read_in_the_relink_decision_leaves_a_pending_row(cx: &mut TestAppContext) {
    let master = registered();
    let fixture = fixture(
        Some(&master),
        FakeQueue::default().with_item(&signature(RETRY), FlakyItemState::Closed),
    );
    fixture.queue.item_down(true);
    let record = failed(FAILED_ID, &outcome(&[(RETRY, known())]));
    let mut acx = cx.to_async();

    let results = fixture.file(&master, &record, &mut acx).await;

    assert_eq!(results, [(signature(RETRY), Err(NO_QUEUE.to_string()))]);
    let pending = fixture.pending();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].1.item.as_deref(), Some("fixes#2"));
    assert_eq!(pending[0].1.error.as_deref(), Some(NO_QUEUE));
    assert_eq!(fixture.repo.landed(), 0);

    fixture.queue.item_down(false);
    fixture.retry(&mut acx).await;

    assert_eq!(fixture.queue.files(), 1);
    assert_eq!(
        fixture
            .repo
            .master()
            .lookup(CHECK, RETRY)
            .and_then(|e| e.item.clone()),
        Some("fixes#2".to_string())
    );
    assert!(fixture.pending().is_empty());
}

#[gpui::test]
async fn a_failed_master_read_leaves_a_pending_row_that_files_no_second_sighting(
    cx: &mut TestAppContext,
) {
    let master = registered();
    let fixture = fixture(Some(&master), FakeQueue::default());
    fixture.repo.master_down(true);
    let record = failed(FAILED_ID, &outcome(&[(INVOICE, first_time())]));
    let mut acx = cx.to_async();

    let results = fixture.file(&master, &record, &mut acx).await;

    assert_eq!(
        results,
        [(
            signature(INVOICE),
            Err("the repository is busy".to_string())
        )]
    );
    let pending = fixture.pending();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].1.item.as_deref(), Some("fixes#1"));
    assert_eq!(
        pending[0].1.error.as_deref(),
        Some("the repository is busy")
    );

    // A retry while master still cannot be read keeps the row and files nothing more.
    fixture.retry(&mut acx).await;
    assert_eq!(fixture.pending().len(), 1);
    assert_eq!(fixture.queue.files(), 1);

    fixture.repo.master_down(false);
    fixture.retry(&mut acx).await;

    assert_eq!(fixture.queue.files(), 1);
    assert_eq!(
        fixture
            .repo
            .master()
            .lookup(CHECK, INVOICE)
            .and_then(|e| e.item.clone()),
        Some("fixes#1".to_string())
    );
    assert!(fixture.pending().is_empty());
}

#[gpui::test]
async fn a_failed_pending_row_write_keeps_the_earlier_row_and_the_retry_folds_into_the_item(
    cx: &mut TestAppContext,
) {
    let master = registered();
    let fixture = fixture(Some(&master), FakeQueue::default());
    // Every write after the sighting fails: the row naming the item, the proof, the error.
    fixture.queue.release_at_file(&fixture.state);
    let record = failed(FAILED_ID, &outcome(&[(INVOICE, first_time())]));
    let mut acx = cx.to_async();

    let results = fixture.file(&master, &record, &mut acx).await;

    let (signature_of, result) = &results[0];
    assert_eq!(*signature_of, signature(INVOICE));
    let error = result.clone().unwrap_err();
    assert!(error.contains(RELEASED_MESSAGE), "{error}");
    // Nothing landed without its proof; the row is the one written before the sighting.
    assert_eq!(fixture.repo.landed(), 0);
    let pending = fixture.pending();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].1.item, None);
    assert_eq!(pending[0].1.error, None);

    fixture.state.retake().unwrap();
    fixture.retry(&mut acx).await;

    // The sighting is filed again and folds into the same item, whose entry lands.
    assert_eq!(
        fixture.queue.items(),
        [("fixes#1".to_string(), FlakyItemState::Open, 2)]
    );
    assert_eq!(
        fixture
            .repo
            .master()
            .lookup(CHECK, INVOICE)
            .and_then(|e| e.item.clone()),
        Some("fixes#1".to_string())
    );
    assert!(fixture.pending().is_empty());
}

#[gpui::test]
async fn sightings_of_one_test_owed_together_fold_into_one_row_and_file_one_item(
    cx: &mut TestAppContext,
) {
    let master = registered();
    let queue = FakeQueue::default().with_item(&signature(RETRY), FlakyItemState::Open);
    let fixture = fixture(Some(&master), queue);
    fixture.queue.down(true);
    let mut acx = cx.to_async();

    // Three records (the branches of a fan, say) sight one test while the queue is down.
    for id in ["fail-a", "fail-b", "fail-c"] {
        let record = failed(id, &outcome(&[(RETRY, known())]));
        let results = fixture.file(&master, &record, &mut acx).await;
        assert_eq!(results, [(signature(RETRY), Err(NO_QUEUE.to_string()))]);
    }

    // One row owes all three: the last record's sighting, the earlier ones folded in.
    let pending = fixture.pending();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].1.evidence, "fail-c");
    assert_eq!(pending[0].1.earlier, ["fail-a", "fail-b"]);

    fixture.queue.down(false);
    fixture.retry(&mut acx).await;

    // One item, one sighting for each record, oldest first; nothing stays owed.
    assert_eq!(
        fixture.queue.items(),
        [("fixes#1".to_string(), FlakyItemState::Open, 3)]
    );
    let evidence: Vec<String> = fixture
        .queue
        .sightings("fixes#1")
        .into_iter()
        .map(|sighting| sighting.evidence)
        .collect();
    assert_eq!(evidence, ["fail-a", "fail-b", "fail-c"]);
    assert!(fixture.pending().is_empty());
}

#[gpui::test]
async fn a_fold_whose_earlier_sighting_was_filed_files_only_the_new_one(cx: &mut TestAppContext) {
    let master = registered();
    let queue = FakeQueue::default().with_item(&signature(RETRY), FlakyItemState::Open);
    let fixture = fixture(Some(&master), queue);
    let mut acx = cx.to_async();
    // A row whose sighting is filed (it names its item) and whose work stopped after it.
    let row = PendingRow {
        kind: SIGHTING.to_string(),
        check: CHECK.to_string(),
        key: RETRY.to_string(),
        group: None,
        task: "l1".to_string(),
        run: None,
        run_name: None,
        evidence: "fail-a".to_string(),
        earlier: Vec::new(),
        earlier_labels: Default::default(),
        first_time: false,
        note: None,
        queue: Some(QUEUE.to_string()),
        error: Some(NO_QUEUE.to_string()),
        item: Some("fixes#1".to_string()),
        sent: None,
    };
    fixture
        .state
        .transact(|tx| crate::flaky_state::put_pending(tx, &signature(RETRY), &row))
        .unwrap();

    let record = failed("fail-b", &outcome(&[(RETRY, known())]));
    fixture.file(&master, &record, &mut acx).await;

    let evidence: Vec<String> = fixture
        .queue
        .sightings("fixes#1")
        .into_iter()
        .map(|sighting| sighting.evidence)
        .collect();
    assert_eq!(evidence, ["fail-b"]);
    assert!(fixture.pending().is_empty());
}

#[gpui::test]
async fn a_sighting_owed_while_its_signature_is_in_flight_is_filed_and_not_lost(
    cx: &mut TestAppContext,
) {
    let master = registered();
    let fixture = fixture(Some(&master), FakeQueue::default());
    let registry = parse(&master);
    // The first filing's landing waits on the gate, so its work is in flight.
    let (open_gate, gate) = oneshot::channel();
    fixture.repo.script(Script::Gate(gate));
    let first = failed("fail-a", &outcome(&[(INVOICE, first_time())]));
    let first_lane = cx.spawn({
        let filer = fixture.filer.clone();
        let state = fixture.state.clone();
        let registry = registry.clone();
        let queue = fixture.queue.clone();
        move |mut cx| async move {
            let outcome = first.flaky.clone().unwrap();
            filer
                .file(
                    Filing {
                        project: PROJECT,
                        state: &state,
                        registry: &registry,
                        record: &first,
                        outcome: &outcome,
                        workflow: None,
                    },
                    &queue,
                    &mut cx,
                )
                .await
        }
    });
    cx.run_until_parked();
    assert_eq!(
        fixture.queue.items(),
        [("fixes#1".to_string(), FlakyItemState::Open, 1)]
    );

    // A second record sights the test while the first's work runs: it folds into that row and
    // starts no second worker.
    let second = failed("fail-b", &outcome(&[(INVOICE, first_time())]));
    let second_filed = fixture.file(&master, &second, &mut cx.to_async()).await;
    assert!(second_filed.is_empty(), "{second_filed:?}");
    let pending = fixture.pending();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].1.evidence, "fail-a");
    assert_eq!(pending[0].1.earlier, ["fail-b"]);

    // The queue fails before the first's work gets to the folded evidence: the row stays.
    fixture.queue.down(true);
    open_gate.send(()).ok();
    let first_filed = first_lane.await;
    assert_eq!(
        first_filed,
        [(signature(INVOICE), Err(NO_QUEUE.to_string()))]
    );
    assert_eq!(fixture.repo.landed(), 1);
    let pending = fixture.pending();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].1.earlier, ["fail-b"]);
    assert_eq!(pending[0].1.item.as_deref(), Some("fixes#1"));

    // The retry files the second record's sighting once; nothing stays owed.
    fixture.queue.down(false);
    fixture.retry(&mut cx.to_async()).await;
    let evidence: Vec<String> = fixture
        .queue
        .sightings("fixes#1")
        .into_iter()
        .map(|sighting| sighting.evidence)
        .collect();
    assert_eq!(evidence, ["fail-a", "fail-b"]);
    assert_eq!(fixture.repo.landed(), 1);
    assert!(fixture.pending().is_empty());
}

#[gpui::test]
async fn a_sighting_folded_into_a_running_filing_is_filed_before_its_row_goes(
    cx: &mut TestAppContext,
) {
    let master = registered();
    let fixture = fixture(Some(&master), FakeQueue::default());
    let registry = parse(&master);
    let (open_gate, gate) = oneshot::channel();
    fixture.repo.script(Script::Gate(gate));
    let first = failed("fail-a", &outcome(&[(INVOICE, first_time())]));
    let first_lane = cx.spawn({
        let filer = fixture.filer.clone();
        let state = fixture.state.clone();
        let queue = fixture.queue.clone();
        move |mut cx| async move {
            let outcome = first.flaky.clone().unwrap();
            filer
                .file(
                    Filing {
                        project: PROJECT,
                        state: &state,
                        registry: &registry,
                        record: &first,
                        outcome: &outcome,
                        workflow: None,
                    },
                    &queue,
                    &mut cx,
                )
                .await
        }
    });
    cx.run_until_parked();

    let second = failed("fail-b", &outcome(&[(INVOICE, first_time())]));
    fixture.file(&master, &second, &mut cx.to_async()).await;
    open_gate.send(()).ok();
    let first_filed = first_lane.await;

    // The running work filed the folded sighting after its landing, then deleted the row.
    assert_eq!(first_filed, [(signature(INVOICE), Ok(()))]);
    let evidence: Vec<String> = fixture
        .queue
        .sightings("fixes#1")
        .into_iter()
        .map(|sighting| sighting.evidence)
        .collect();
    assert_eq!(evidence, ["fail-a", "fail-b"]);
    assert_eq!(fixture.repo.landed(), 1);
    assert!(fixture.pending().is_empty());
}

/// [`failed`] as project run `r1` recorded it: under the run's subject, carrying the run.
fn failed_in_run(id: &str, outcome: &FlakyOutcome) -> EvidenceRecord {
    let mut failed = failed(id, outcome);
    failed.task_id = crate::subject::run_subject("r1");
    failed.project_run = Some("r1".to_string());
    failed.started_by = StartedBy::Run {
        run_id: "r1".to_string(),
        node_key: "checks".to_string(),
    };
    failed
}

impl Fixture {
    async fn file_in_run(
        &self,
        registry: &str,
        record: &EvidenceRecord,
        workflow: Option<&str>,
        cx: &mut AsyncApp,
    ) -> Vec<(String, Result<(), String>)> {
        let registry = parse(registry);
        let outcome = record.flaky.clone().expect("the record has an outcome");
        self.filer
            .file(
                Filing {
                    project: PROJECT,
                    state: &self.state,
                    registry: &registry,
                    record,
                    outcome: &outcome,
                    workflow: workflow.map(str::to_string),
                },
                &self.queue,
                cx,
            )
            .await
    }
}

#[gpui::test]
async fn a_first_time_flake_in_a_subject_run_is_filed_naming_the_run_and_lands_its_entry(
    cx: &mut TestAppContext,
) {
    let master = registered();
    let fixture = fixture(Some(&master), FakeQueue::default());
    let record = failed_in_run(FAILED_ID, &outcome(&[(INVOICE, first_time())]));

    let results = fixture
        .file_in_run(&master, &record, Some("verify"), &mut cx.to_async())
        .await;

    assert_eq!(results, [(signature(INVOICE), Ok(()))]);
    let sighting = &fixture.queue.sightings("fixes#1")[0];
    assert_eq!(sighting.task, "run r1 of workflow verify");
    assert_eq!(sighting.run.as_deref(), Some("r1"));
    assert_eq!(sighting.evidence, FAILED_ID);
    assert!(sighting.first_time);
    // The entry lands through the same review as a task's, naming the item.
    assert_eq!(fixture.repo.landed(), 1);
    let entry = fixture.repo.master();
    let entry = entry.lookup(CHECK, INVOICE).expect("the entry landed");
    assert_eq!(entry.item.as_deref(), Some("fixes#1"));
    assert_eq!(entry.evidence, [FAILED_ID]);
    assert_eq!(
        fixture.repo.proofs_seen(),
        [Some(vec![FAILED_ID.to_string()])]
    );
    assert!(fixture.pending().is_empty());
}

#[gpui::test]
async fn a_failed_filing_of_a_subject_run_keeps_its_subject_and_names_the_run_alone(
    cx: &mut TestAppContext,
) {
    let master = registered();
    let queue = FakeQueue::default();
    queue.down(true);
    let fixture = fixture(Some(&master), queue);
    let record = failed_in_run(FAILED_ID, &outcome(&[(INVOICE, first_time())]));

    let results = fixture
        .file_in_run(&master, &record, None, &mut cx.to_async())
        .await;

    assert!(results[0].1.is_err(), "{results:?}");
    let pending = fixture.pending();
    assert_eq!(pending.len(), 1);
    let (signature_of, row) = &pending[0];
    assert_eq!(signature_of, &signature(INVOICE));
    assert_eq!(row.task, crate::subject::run_subject("r1"));
    assert_eq!(row.run_name.as_deref(), Some("run r1"));
    assert_eq!(row.kind, ADD);

    // The retry files it, naming the run.
    fixture.queue.down(false);
    fixture.retry(&mut cx.to_async()).await;
    assert_eq!(fixture.queue.sightings("fixes#1")[0].task, "run r1");
    assert_eq!(fixture.repo.landed(), 1);
    assert!(fixture.pending().is_empty());
}

#[gpui::test]
async fn folded_sightings_of_a_task_and_a_subject_run_each_keep_their_own_label(
    cx: &mut TestAppContext,
) {
    let master = registered();
    let queue = FakeQueue::default().with_item(&signature(RETRY), FlakyItemState::Open);
    let fixture = fixture(Some(&master), queue);
    fixture.queue.down(true);
    let mut acx = cx.to_async();
    let known_outcome = outcome(&[(RETRY, known())]);

    // A task's sighting, a run's, then a task's again, folded while the queue is down.
    let task_a = failed("fail-a", &known_outcome);
    let run_b = failed_in_run("fail-b", &known_outcome);
    let task_c = failed("fail-c", &known_outcome);
    fixture.file(&master, &task_a, &mut acx).await;
    fixture
        .file_in_run(&master, &run_b, Some("verify"), &mut acx)
        .await;
    fixture.file(&master, &task_c, &mut acx).await;
    assert_eq!(fixture.pending().len(), 1);

    fixture.queue.down(false);
    fixture.retry(&mut acx).await;

    let labels: Vec<(String, String, Option<String>)> = fixture
        .queue
        .sightings("fixes#1")
        .into_iter()
        .map(|sighting| (sighting.evidence, sighting.task, sighting.run))
        .collect();
    assert_eq!(
        labels,
        [
            (
                "fail-a".to_string(),
                task_a.task_id.clone(),
                Some("run-7".to_string())
            ),
            (
                "fail-b".to_string(),
                "run r1 of workflow verify".to_string(),
                Some("r1".to_string())
            ),
            (
                "fail-c".to_string(),
                task_c.task_id.clone(),
                Some("run-7".to_string())
            ),
        ]
    );
    assert!(fixture.pending().is_empty());
}

// First-time flakes of the slices of a parameterized run (`task_checks.flaky_slices`).

/// [`failed`], but a slice of a parameterized run, shard `shard`.
fn failed_slice(id: &str, shard: usize, outcome: &FlakyOutcome) -> EvidenceRecord {
    let mut failed = failed(id, outcome);
    failed.variant.params = Some(Params {
        items: vec![shard.to_string()],
        repeat_index: None,
        tree: None,
        at: None,
        flaky_rerun: false,
    });
    failed
}

#[gpui::test]
async fn twelve_concurrent_adoptions_of_one_new_flake_file_one_entry_and_one_item_with_twelve_evidences(
    cx: &mut TestAppContext,
) {
    let master = registered();
    let fixture = fixture(Some(&master), FakeQueue::default());
    let registry = parse(&master);
    // The first filing's landing waits until every slice has been adopted.
    let (open_gate, gate) = oneshot::channel();
    fixture.repo.script(Script::Gate(gate));
    let ids: Vec<String> = (1..=12).map(|n| format!("slice-{n}")).collect();
    let mut works = Vec::new();
    for (shard, id) in ids.iter().enumerate() {
        let record = failed_slice(id, shard + 1, &outcome(&[(INVOICE, first_time())]));
        let outcome = record.flaky.clone().unwrap();
        // As an adoption does: the record and its pending rows in one write, then the work runs
        // on its own.
        let mut rows = Vec::new();
        fixture
            .state
            .transact(|tx| {
                store_record(tx, &record)?;
                rows = fixture.filer.owe_in(
                    tx,
                    &Filing {
                        project: PROJECT,
                        state: &fixture.state,
                        registry: &registry,
                        record: &record,
                        outcome: &outcome,
                        workflow: None,
                    },
                    &[],
                )?;
                Ok(())
            })
            .unwrap();
        fixture.filer.enter_rows(PROJECT, &rows);
        let filer = fixture.filer.clone();
        let state = fixture.state.clone();
        let queue = fixture.queue.clone();
        works.push(cx.spawn(move |mut cx| async move {
            filer
                .work_owed(PROJECT, &state, rows, &queue, &mut cx)
                .await
        }));
        cx.run_until_parked();
    }
    // One worker filed the item and waits in its landing; the other eleven folded into its row.
    assert_eq!(fixture.repo.landed(), 0);
    assert_eq!(
        fixture.queue.items(),
        [("fixes#1".to_string(), FlakyItemState::Open, 1)]
    );
    let pending = fixture.pending();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].1.earlier, ids[1..]);

    open_gate.send(()).ok();
    let mut results = Vec::new();
    for work in works {
        results.extend(work.await);
    }

    assert_eq!(results, [(signature(INVOICE), Ok(()))], "one worker");
    assert_eq!(
        fixture.queue.items(),
        [("fixes#1".to_string(), FlakyItemState::Open, 12)]
    );
    let evidence: Vec<String> = fixture
        .queue
        .sightings("fixes#1")
        .into_iter()
        .map(|sighting| sighting.evidence)
        .collect();
    assert_eq!(evidence, ids);
    assert_eq!(fixture.repo.landed(), 1);
    let master = fixture.repo.master();
    let entries: Vec<_> = master
        .tests
        .iter()
        .filter(|entry| entry.key == INVOICE)
        .collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].item.as_deref(), Some("fixes#1"));
    assert!(fixture.pending().is_empty());
}

#[gpui::test]
async fn a_failed_queue_call_for_a_slice_leaves_a_pending_row_and_the_slice_result_unchanged(
    cx: &mut TestAppContext,
) {
    let master = registered();
    let fixture = fixture(Some(&master), FakeQueue::default());
    fixture.queue.down(true);
    let record = failed_slice(FAILED_ID, 3, &outcome(&[(INVOICE, first_time())]));
    fixture
        .state
        .transact(|tx| store_record(tx, &record))
        .unwrap();
    let cleared = crate::workflow_node::cleared_verdict(&record).expect("the slice is cleared");
    let mut acx = cx.to_async();

    let results = fixture.file(&master, &record, &mut acx).await;

    assert_eq!(results, [(signature(INVOICE), Err(NO_QUEUE.to_string()))]);
    let pending = fixture.pending();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].1.kind, ADD);
    assert_eq!(pending[0].1.evidence, FAILED_ID);
    assert_eq!(pending[0].1.error.as_deref(), Some(NO_QUEUE));
    // The record, its outcome and so the slice's result are as they were.
    let stored = fixture
        .state
        .read(|read| scan_records(read, &task_prefix("l1")))
        .unwrap();
    assert_eq!(stored, std::slice::from_ref(&record));
    assert_eq!(
        crate::workflow_node::cleared_verdict(&stored[0]),
        Some(cleared)
    );
    assert_eq!(fixture.repo.landed(), 0);

    // The queue is back: the next engine start files the item from the row and lands the entry.
    fixture.queue.down(false);
    fixture
        .filer
        .start(PROJECT, &fixture.state, &fixture.queue, &mut acx)
        .await;

    assert_eq!(
        fixture.queue.items(),
        [("fixes#1".to_string(), FlakyItemState::Open, 1)]
    );
    assert_eq!(
        fixture
            .repo
            .master()
            .lookup(CHECK, INVOICE)
            .and_then(|e| e.item.clone()),
        Some("fixes#1".to_string())
    );
    assert!(fixture.pending().is_empty());
}

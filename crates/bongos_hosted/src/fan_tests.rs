use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bongos_forge::{CallOptions, FakeForge, ForgeError, JobInfo, RepoRef, RunInfo};
use bongos_hosted_model::fan::{
    FAN_FILE, Failure, FanRequest, FanResult, FileReport, IndexState, branch_ref, cancel_all,
    evidence_key, evidence_record, file_key, file_record, head_ref, mark_dispatched, ref_prefix,
    request_id_with_nodes, request_record, result_record, round_run_name,
};
use bongos_hosted_model::note::{EndClass, HostedRun};
use bongos_hosted_model::{HostedSettings, WaitPolicy};
use bongos_project_repo_model::authority::RecordKey;
use serde_json::{Value, json};

use crate::dispatch::{PassWrite, Records, Stored};
use crate::fan::*;

const NOW: u64 = 1_800_000_000;
const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// The shared state, the code repository and the clock in memory, with one log of the calls.
#[derive(Default)]
struct Fake {
    records: RefCell<Records>,
    refs: RefCell<BTreeMap<String, String>>,
    log: RefCell<Vec<String>>,
    now: Cell<u64>,
    versions: Cell<u32>,
    fail_push: bool,
    fail_fetch: RefCell<BTreeSet<String>>,
    fail_delete: Cell<bool>,
    fail_swap: Cell<bool>,
    fail_read: Cell<bool>,
    /// Reads that name one of these records fail.
    fail_read_of: RefCell<Vec<RecordKey>>,
    /// The next swap lands and then reports an error, as a lost answer would.
    swap_lands_then_fails: Cell<bool>,
    /// Written over the request just before the next swap, as another writer would.
    before_swap: RefCell<Option<FanRequest>>,
    forge: Arc<FakeForge>,
}

fn name(key: &RecordKey) -> String {
    match key {
        RecordKey::Hosted(name) => name.clone(),
        other => format!("{other:?}"),
    }
}

impl Fake {
    fn new() -> Self {
        let fake = Self::default();
        fake.now.set(NOW);
        fake.forge.default_runs_list(Ok(Vec::new()));
        fake.forge.default_run_jobs(Ok(Vec::new()));
        fake.forge.default_run_cancel(Ok(()));
        fake.forge.default_run_view(Err(ForgeError::NotFound));
        fake
    }

    /// Lists `runs` as the fan workflow's runs from now on.
    fn runs(&self, runs: Vec<RunInfo>) {
        self.forge.default_runs_list(Ok(runs));
    }

    /// The run ids the driver canceled through the forge.
    fn canceled_runs(&self) -> Vec<String> {
        self.forge
            .calls()
            .into_iter()
            .filter(|call| call.method == "run_cancel")
            .map(|call| call.args[1].clone())
            .collect()
    }

    /// Gives `indexes` of the request `id` to `round`, dispatched at `at`.
    fn dispatch(&self, id: &str, indexes: &[u32], round: u32, at: u64) {
        let request = self.request(id);
        let next = mark_dispatched(&request, indexes, round, at).unwrap();
        self.put(request_record(id), next.to_toml_string());
    }

    fn note(&self, line: String) {
        self.log.borrow_mut().push(line);
    }

    fn log(&self) -> Vec<String> {
        self.log.borrow().clone()
    }

    fn put(&self, key: RecordKey, body: String) {
        self.versions.set(self.versions.get() + 1);
        let version = format!("v{}", self.versions.get());
        self.records
            .borrow_mut()
            .insert(key, Stored { version, body });
    }

    fn request(&self, id: &str) -> FanRequest {
        FanRequest::parse(&self.records.borrow()[&request_record(id)].body).unwrap()
    }

    /// Gives every index of the request `id` to round 1.
    fn dispatch_all(&self, id: &str) {
        let request = self.request(id);
        let indexes: Vec<u32> = (0..request.indexes.len() as u32).collect();
        let next = mark_dispatched(&request, &indexes, 1, NOW).unwrap();
        self.put(request_record(id), next.to_toml_string());
    }

    fn put_result(&self, result: &FanResult) {
        self.put(
            result_record(&result.request, result.index),
            result.to_toml_string(),
        );
    }
}

impl FanStore for Fake {
    fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String> {
        if self.fail_read.get()
            || keys
                .iter()
                .any(|key| self.fail_read_of.borrow().contains(key))
        {
            return Err("the remote cannot be reached".into());
        }
        let names: Vec<String> = keys.iter().map(name).collect();
        self.note(format!("read {}", names.join(" ")));
        let records = self.records.borrow();
        Ok(keys
            .iter()
            .filter_map(|key| Some((key.clone(), records.get(key)?.clone())))
            .collect())
    }

    fn swap(&self, writes: Vec<PassWrite>) -> Result<(), String> {
        if self.fail_swap.get() {
            return Err("the remote cannot be reached".into());
        }
        if let Some(other) = self.before_swap.borrow_mut().take() {
            self.put(request_record(&other.id()), other.to_toml_string());
        }
        for write in &writes {
            let current = self
                .records
                .borrow()
                .get(&write.key)
                .map(|stored| stored.version.clone());
            if current != write.expected {
                return Err("contention".into());
            }
        }
        for write in writes {
            self.note(format!("swap {}", name(&write.key)));
            self.put(write.key, write.body);
        }
        if self.swap_lands_then_fails.replace(false) {
            return Err("the answer was lost".into());
        }
        Ok(())
    }

    fn delete(&self, keys: Vec<(RecordKey, String)>) -> Result<(), String> {
        if self.fail_delete.get() {
            return Err("the remote cannot be reached".into());
        }
        let mut records = self.records.borrow_mut();
        for (key, version) in &keys {
            if records.get(key).map(|stored| &stored.version) != Some(version) {
                return Err("contention".into());
            }
        }
        let names: Vec<String> = keys.iter().map(|(key, _)| name(key)).collect();
        self.note(format!("delete {}", names.join(" ")));
        for (key, _) in keys {
            records.remove(&key);
        }
        Ok(())
    }
}

impl FanGit for Fake {
    fn push_create(&self, ref_name: &str, commit: &str) -> Result<(), String> {
        if self.fail_push {
            return Err("the code repository cannot be reached".into());
        }
        let mut refs = self.refs.borrow_mut();
        if refs.get(ref_name).is_some_and(|at| at != commit) {
            return Err("stale info".into());
        }
        refs.insert(ref_name.to_string(), commit.to_string());
        self.note(format!("push {ref_name}"));
        Ok(())
    }

    fn fetch(&self, ref_name: &str, branch: &str) -> Result<(), String> {
        if self.fail_fetch.borrow().contains(ref_name) {
            return Err("couldn't find remote ref".into());
        }
        self.note(format!("fetch {ref_name} {branch}"));
        Ok(())
    }

    fn list_refs(&self, prefix: &str) -> Result<Vec<String>, String> {
        Ok(self
            .refs
            .borrow()
            .keys()
            .filter(|name| name.starts_with(prefix))
            .cloned()
            .collect())
    }

    fn delete_ref(&self, ref_name: &str) -> Result<(), String> {
        if self.fail_delete.get() {
            return Err("the code repository cannot be reached".into());
        }
        self.refs.borrow_mut().remove(ref_name);
        self.note(format!("delete-ref {ref_name}"));
        Ok(())
    }
}

impl FanClock for Fake {
    fn now(&self) -> u64 {
        self.now.get()
    }
}

/// The defaults: `poll_seconds` 60, `wait_minutes` 30, `retries` 1, `start_grace_minutes` 10.
fn settings() -> HostedSettings {
    HostedSettings::default()
}

fn driver(fake: &Fake) -> Driver<'_> {
    let host = FanHost {
        forge: &*fake.forge,
        repo: RepoRef::parse("acme/widgets").unwrap(),
        call: CallOptions::default(),
    };
    Driver::new(fake, fake, fake, host, &settings())
}

/// The run of `round` of the request `id`, as the fan workflow's listing shows it.
fn run(id: &str, round: u32, run_id: u64, status: &str, conclusion: Option<&str>) -> RunInfo {
    RunInfo {
        id: run_id,
        status: status.to_string(),
        conclusion: conclusion.map(str::to_string),
        attempt: 1,
        workflow: FAN_FILE.to_string(),
        url: format!("https://example.invalid/runs/{run_id}"),
        created_at: String::new(),
        name: round_run_name(id, round),
    }
}

fn spec(items: Vec<Value>) -> FanSpec {
    FanSpec {
        run: "run-one".to_string(),
        attempt: 1,
        workflow: "ship".to_string(),
        layer: "project".to_string(),
        definition_commit: "d".repeat(40),
        fan: "tests".to_string(),
        node: "run-suite".to_string(),
        head: HEAD.to_string(),
        repository: "app".to_string(),
        label: "ubuntu-24.04".to_string(),
        class: bongos_hosted_model::dispatch::WorkClass::Step,
        items,
        inputs: BTreeMap::new(),
        upstream: BTreeMap::new(),
        driver: HostedRun {
            run_id: "4242".to_string(),
            attempt: 1,
            url: "https://example.invalid/runs/4242".to_string(),
        },
        local_branch: Box::new(|index| format!("fan/tests/{index}")),
        started_by: String::new(),
        nodes: Vec::new(),
        sides: Vec::new(),
        task: None,
        results: BTreeMap::new(),
        branch: String::new(),
        run_branch: String::new(),
        base_branch: String::new(),
        frozen: BTreeMap::new(),
        files: BTreeMap::new(),
    }
}

fn items(count: usize) -> Vec<Value> {
    (0..count).map(|index| json!({ "item": index })).collect()
}

fn placed(driver: &mut Driver, count: usize) -> String {
    match driver.place(spec(items(count))) {
        Placed::Request(id) => id,
        kept => panic!("not placed: {kept:?}"),
    }
}

fn finished(id: &str, index: u32) -> FanResult {
    FanResult {
        request: id.to_string(),
        index,
        round: 1,
        result: Some(json!({ "passed": index })),
        unavailable: None,
        branch_ref: Some(branch_ref(id, index, 1)),
        branch_sha: Some("b".repeat(40)),
        cost_usd: 0.25,
        elapsed_ms: 1200 + u64::from(index),
        failure: None,
        evidence: None,
        files: Default::default(),
    }
}

fn indexes_of(news: &[News]) -> Vec<u32> {
    news.iter()
        .map(|news| match news {
            News::Finished { key, .. }
            | News::Returned { key, .. }
            | News::Waited { key }
            | News::WaitedLong { key, .. }
            | News::GiveBack { key, .. } => key.index,
        })
        .collect()
}

#[test]
fn fan_place_pushes_the_head_before_writing_the_request() {
    let fake = Fake::new();
    let id = placed(&mut driver(&fake), 2);
    let record = name(&request_record(&id));
    assert_eq!(
        fake.log(),
        vec![
            format!("push {}", head_ref(&id)),
            format!("read {record}"),
            format!("swap {record}"),
        ]
    );
    assert_eq!(fake.refs.borrow()[&head_ref(&id)], HEAD);
    let request = fake.request(&id);
    assert_eq!(request.created_at, NOW);
    assert_eq!(request.indexes, vec![IndexState::Requested; 2]);
}

#[test]
fn fan_place_with_a_failed_push_writes_nothing() {
    let fake = Fake {
        fail_push: true,
        ..Fake::new()
    };
    let placed = driver(&fake).place(spec(items(2)));
    assert!(
        matches!(&placed, Placed::Kept(reason) if reason.contains("the head was not pushed")),
        "{placed:?}"
    );
    assert!(fake.log().is_empty());
    assert!(fake.records.borrow().is_empty());
}

#[test]
fn fan_place_with_no_items_is_kept_without_a_push() {
    let fake = Fake::new();
    assert_eq!(
        driver(&fake).place(spec(Vec::new())),
        Placed::Kept("no items".to_string())
    );
    assert!(fake.log().is_empty());
}

#[test]
fn fan_place_adopts_the_same_request_without_writing_it() {
    let fake = Fake::new();
    let id = placed(&mut driver(&fake), 3);
    let before = fake.records.borrow()[&request_record(&id)].clone();
    fake.now.set(NOW + 500);
    let mut restarted = driver(&fake);
    assert_eq!(placed(&mut restarted, 3), id);
    let swaps = fake
        .log()
        .iter()
        .filter(|line| line.starts_with("swap"))
        .count();
    assert_eq!(swaps, 1);
    assert_eq!(fake.records.borrow()[&request_record(&id)], before);
}

#[test]
fn fan_place_refuses_a_request_with_another_branch_list() {
    let fake = Fake::new();
    let id = placed(&mut driver(&fake), 3);
    let placed = driver(&fake).place(spec(items(4)));
    assert_eq!(
        placed,
        Placed::Kept(format!("request {id} exists with another branch_list"))
    );
    assert_eq!(fake.request(&id).items, items(3));
}

#[test]
fn fan_eight_results_finish_in_branch_order_each_after_its_fetch() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 8);
    fake.dispatch_all(&id);
    for index in (0..8).rev() {
        fake.put_result(&finished(&id, index));
    }
    let start = fake.log().len();
    let report = driver.poll();
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    assert_eq!(indexes_of(&report.news), (0..8).collect::<Vec<_>>());
    let fetches: Vec<String> = fake.log()[start..]
        .iter()
        .filter(|line| line.starts_with("fetch"))
        .cloned()
        .collect();
    let expected: Vec<String> = (0..8)
        .map(|index| format!("fetch {} fan/tests/{index}", branch_ref(&id, index, 1)))
        .collect();
    assert_eq!(fetches, expected);
    assert_eq!(
        report.news[3],
        News::Finished {
            key: BranchKey {
                request: id,
                index: 3,
            },
            result: Some(json!({ "passed": 3 })),
            failure: None,
            cost_usd: 0.25,
            elapsed_ms: 1203,
            bundle: None,
            files: Vec::new(),
        }
    );
    fake.now.set(NOW + 60);
    let again = driver.poll();
    assert!(again.news.is_empty(), "{:?}", again.news);
}

#[test]
fn fan_mismatched_request_is_refused_and_its_results_are_not_read() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 2);
    fake.dispatch_all(&id);
    fake.put_result(&finished(&id, 0));
    let mut tampered = fake.request(&id);
    tampered.head = "c".repeat(40);
    fake.put(request_record(&id), tampered.to_toml_string());
    let start = fake.log().len();
    let report = driver.poll();
    assert!(report.news.is_empty());
    assert_eq!(
        report.problems,
        vec![format!("request {} mismatch: head", tampered.id())]
    );
    let result_prefix = format!("fan-{id}-");
    assert!(
        fake.log()[start..]
            .iter()
            .all(|line| !line.contains(&result_prefix) && !line.starts_with("fetch")),
        "{:?}",
        fake.log()
    );
}

#[test]
fn fan_unavailable_returns_the_index_unlost_and_fetches_nothing() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 1);
    fake.dispatch_all(&id);
    fake.put_result(&FanResult {
        unavailable: Some("no runner".to_string()),
        ..finished(&id, 0)
    });
    let report = driver.poll();
    assert_eq!(
        report.news,
        vec![News::Returned {
            key: BranchKey {
                request: id,
                index: 0,
            },
            reason: "no runner".to_string(),
            lost: false,
            class: None,
        }]
    );
    assert!(fake.log().iter().all(|line| !line.starts_with("fetch")));
}

#[test]
fn fan_failed_fetch_emits_nothing_and_the_next_poll_retries_it() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 2);
    fake.dispatch_all(&id);
    fake.put_result(&finished(&id, 0));
    fake.put_result(&finished(&id, 1));
    fake.fail_fetch.borrow_mut().insert(branch_ref(&id, 1, 1));
    let first = driver.poll();
    assert_eq!(indexes_of(&first.news), vec![0]);
    assert_eq!(first.problems.len(), 1, "{:?}", first.problems);
    fake.fail_fetch.borrow_mut().clear();
    fake.now.set(NOW + 60);
    let second = driver.poll();
    assert_eq!(indexes_of(&second.news), vec![1]);
    assert!(second.problems.is_empty());
}

#[test]
fn fan_poll_before_poll_seconds_reads_nothing() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 1);
    fake.dispatch_all(&id);
    assert!(driver.poll().news.is_empty());
    fake.put_result(&finished(&id, 0));
    let start = fake.log().len();
    fake.now.set(NOW + 59);
    assert_eq!(driver.poll(), PollReport::default());
    assert_eq!(fake.log().len(), start);
    fake.now.set(NOW + 60);
    assert_eq!(indexes_of(&driver.poll().news), vec![0]);
}

#[test]
fn fan_results_of_indexes_not_dispatched_are_ignored() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 5);
    let mut request = fake.request(&id);
    request.indexes = vec![
        IndexState::Local,
        IndexState::Canceled,
        IndexState::Dispatched(1),
        IndexState::Requested,
        IndexState::Retry,
    ];
    fake.put(request_record(&id), request.to_toml_string());
    for index in 0..5 {
        fake.put_result(&finished(&id, index));
    }
    let report = driver.poll();
    // The local index is returned (its result ignored); the others wait or are done.
    assert_eq!(indexes_of(&report.news), vec![0, 2]);
    assert!(matches!(
        &report.news[0],
        News::Returned { lost: false, .. }
    ));
    let fetches: Vec<String> = fake
        .log()
        .into_iter()
        .filter(|line| line.starts_with("fetch"))
        .collect();
    assert_eq!(
        fetches,
        vec![format!("fetch {} fan/tests/2", branch_ref(&id, 2, 1))]
    );
}

#[test]
fn fan_cleanup_deletes_refs_then_results_then_the_request() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 2);
    fake.dispatch_all(&id);
    for index in 0..2 {
        fake.put_result(&finished(&id, index));
        fake.refs
            .borrow_mut()
            .insert(branch_ref(&id, index, 1), "b".repeat(40));
    }
    let start = fake.log().len();
    assert!(driver.cleanup(&id).is_empty());
    let deletes: Vec<String> = fake.log()[start..]
        .iter()
        .filter(|line| line.starts_with("delete"))
        .cloned()
        .collect();
    assert_eq!(
        deletes,
        vec![
            format!("delete-ref {}", branch_ref(&id, 0, 1)),
            format!("delete-ref {}", branch_ref(&id, 1, 1)),
            format!("delete-ref {}", head_ref(&id)),
            format!("delete fan-{id}-0 fan-{id}-1"),
            format!("delete fan-{id}"),
        ]
    );
    assert!(fake.records.borrow().is_empty());
    assert!(fake.list_refs(&ref_prefix(&id)).unwrap().is_empty());
    assert_eq!(driver.poll(), PollReport::default());
}

#[test]
fn fan_failed_cleanup_is_reported_and_the_next_one_finishes() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 1);
    fake.fail_delete.set(true);
    assert_eq!(driver.cleanup(&id).len(), 1);
    assert_eq!(fake.records.borrow().len(), 1);
    fake.fail_delete.set(false);
    assert!(driver.cleanup(&id).is_empty());
    assert!(fake.records.borrow().is_empty());
    assert!(fake.refs.borrow().is_empty());
}

#[test]
fn fan_place_with_a_failed_request_write_deletes_the_head_ref() {
    let fake = Fake::new();
    fake.fail_swap.set(true);
    let placed = driver(&fake).place(spec(items(2)));
    assert!(
        matches!(&placed, Placed::Kept(reason) if reason.contains("not written")),
        "{placed:?}"
    );
    assert!(fake.refs.borrow().is_empty());
    assert!(fake.records.borrow().is_empty());
}

#[test]
fn fan_place_with_a_failed_read_keeps_the_head_ref() {
    let fake = Fake::new();
    fake.fail_read.set(true);
    let placed = driver(&fake).place(spec(items(2)));
    assert!(
        matches!(&placed, Placed::Kept(reason) if reason.contains("the head ref is kept")),
        "{placed:?}"
    );
    assert_eq!(fake.refs.borrow().len(), 1);
}

#[test]
fn fan_failed_read_in_poll_emits_nothing_and_the_next_poll_retries() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 1);
    fake.dispatch_all(&id);
    fake.put_result(&finished(&id, 0));
    fake.fail_read.set(true);
    let first = driver.poll();
    assert!(first.news.is_empty());
    assert_eq!(first.problems.len(), 1, "{:?}", first.problems);
    fake.fail_read.set(false);
    fake.now.set(NOW + 60);
    let second = driver.poll();
    assert_eq!(indexes_of(&second.news), vec![0]);
    assert!(second.problems.is_empty());
}

#[test]
fn fan_result_naming_a_foreign_ref_is_not_fetched() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 1);
    fake.dispatch_all(&id);
    fake.put_result(&FanResult {
        branch_ref: Some("refs/heads/main".to_string()),
        ..finished(&id, 0)
    });
    let report = driver.poll();
    assert!(report.news.is_empty());
    assert_eq!(report.problems.len(), 1, "{:?}", report.problems);
    assert!(fake.log().iter().all(|line| !line.starts_with("fetch")));
}

const WAIT: u64 = 30 * 60;
const GRACE: u64 = 10 * 60;

fn cancel_record(run_id: u64) -> RecordKey {
    RecordKey::Hosted(crate::progress::cancel_name(&run_id.to_string()))
}

fn fetches(fake: &Fake) -> Vec<String> {
    fake.log()
        .into_iter()
        .filter(|line| line.starts_with("fetch"))
        .collect()
}

/// Places five branches, gives them all to round 1 and lets its run complete with every
/// result but index 3's; returns the id after the poll that saw it.
fn lose_index_3_in_round_1<'a>(fake: &'a Fake, driver: &mut Driver<'a>) -> (String, PollReport) {
    let id = placed(driver, 5);
    fake.dispatch_all(&id);
    for index in [0, 1, 2, 4] {
        fake.put_result(&finished(&id, index));
    }
    fake.runs(vec![run(&id, 1, 501, "completed", Some("success"))]);
    let report = driver.poll();
    (id, report)
}

#[test]
fn fan_completed_round_missing_index_3_retries_3_alone() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let (id, report) = lose_index_3_in_round_1(&fake, &mut driver);
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    assert_eq!(indexes_of(&report.news), vec![0, 1, 2, 4]);
    let request = fake.request(&id);
    assert_eq!(
        request.indexes,
        vec![
            IndexState::Dispatched(1),
            IndexState::Dispatched(1),
            IndexState::Dispatched(1),
            IndexState::Retry,
            IndexState::Dispatched(1),
        ]
    );
    // The next round can take index 3 alone.
    assert!(mark_dispatched(&request, &[3], 2, NOW + 120).is_ok());
}

#[test]
fn fan_lost_twice_returns_locally_after_the_swap() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let (id, _) = lose_index_3_in_round_1(&fake, &mut driver);
    fake.dispatch(&id, &[3], 2, NOW + 120);
    fake.runs(vec![
        run(&id, 2, 502, "completed", Some("timed_out")),
        run(&id, 1, 501, "completed", Some("success")),
    ]);
    fake.now.set(NOW + 600);
    let report = driver.poll();
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    assert_eq!(
        report.news,
        vec![News::Returned {
            key: BranchKey {
                request: id.clone(),
                index: 3,
            },
            reason: "the branch job was lost: job time limit reached (fan.job_minutes)".to_string(),
            lost: true,
            class: Some(EndClass::JobTimeLimit),
        }]
    );
    assert_eq!(fake.request(&id).indexes[3], IndexState::Local);
}

#[test]
fn fan_result_arriving_after_take_local_is_ignored() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let (id, _) = lose_index_3_in_round_1(&fake, &mut driver);
    fake.dispatch(&id, &[3], 2, NOW + 120);
    fake.runs(vec![run(&id, 2, 502, "completed", Some("failure"))]);
    fake.now.set(NOW + 600);
    assert_eq!(indexes_of(&driver.poll().news), vec![3]);
    fake.put_result(&FanResult {
        round: 2,
        branch_ref: Some(branch_ref(&id, 3, 2)),
        ..finished(&id, 3)
    });
    let before = fetches(&fake);
    fake.now.set(NOW + 660);
    let report = driver.poll();
    assert!(report.news.is_empty(), "{:?}", report.news);
    assert_eq!(fetches(&fake), before);
}

#[test]
fn fan_request_never_dispatched_goes_local_and_reports_waited() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 2);
    fake.now.set(NOW + WAIT - 1);
    assert!(driver.poll().news.is_empty());
    fake.now.set(NOW + WAIT + 59);
    let report = driver.poll();
    let key = |index| BranchKey {
        request: id.clone(),
        index,
    };
    assert_eq!(
        report.news,
        vec![News::Waited { key: key(0) }, News::Waited { key: key(1) }]
    );
    assert_eq!(fake.request(&id).indexes, vec![IndexState::Local; 2]);
    assert!(fake.canceled_runs().is_empty());
}

#[test]
fn fan_queued_round_past_the_wait_goes_local_and_its_run_is_canceled() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 2);
    fake.dispatch_all(&id);
    fake.runs(vec![run(&id, 1, 601, "queued", None)]);
    fake.now.set(NOW + WAIT - 60);
    assert!(driver.poll().news.is_empty());
    fake.now.set(NOW + WAIT);
    let report = driver.poll();
    assert_eq!(indexes_of(&report.news), vec![0, 1]);
    assert!(
        report
            .news
            .iter()
            .all(|news| matches!(news, News::Waited { .. }))
    );
    assert_eq!(fake.request(&id).indexes, vec![IndexState::Local; 2]);
    assert_eq!(fake.canceled_runs(), vec!["601".to_string()]);
}

#[test]
fn fan_failed_result_is_finished_not_lost() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 1);
    fake.dispatch_all(&id);
    let failure = Failure {
        reason: "TestsFailed".to_string(),
        detail: "3 failed".to_string(),
    };
    fake.put_result(&FanResult {
        result: None,
        failure: Some(failure.clone()),
        ..finished(&id, 0)
    });
    fake.runs(vec![run(&id, 1, 701, "completed", Some("failure"))]);
    let report = driver.poll();
    assert!(
        matches!(&report.news[..], [News::Finished { failure: Some(f), .. }] if *f == failure),
        "{:?}",
        report.news
    );
    assert_eq!(fake.request(&id).indexes, vec![IndexState::Dispatched(1)]);
}

#[test]
fn fan_cancel_cancels_live_rounds_and_retries_nothing() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 3);
    fake.dispatch(&id, &[0, 1], 1, NOW);
    fake.dispatch(&id, &[2], 2, NOW);
    fake.refs
        .borrow_mut()
        .insert(branch_ref(&id, 0, 1), "b".repeat(40));
    fake.put_result(&finished(&id, 0));
    fake.runs(vec![
        run(&id, 2, 802, "in_progress", None),
        run(&id, 1, 801, "completed", Some("cancelled")),
    ]);
    let start = fake.log().len();
    assert_eq!(driver.cancel(&id), Vec::<String>::new());
    assert_eq!(fake.canceled_runs(), vec!["802".to_string()]);
    let writes: Vec<String> = fake.log()[start..]
        .iter()
        .filter(|line| !line.starts_with("read"))
        .cloned()
        .collect();
    assert_eq!(
        writes,
        vec![
            format!("swap fan-{id}"),
            format!("delete-ref {}", branch_ref(&id, 0, 1)),
            format!("delete-ref {}", head_ref(&id)),
            format!("delete fan-{id}-0"),
            format!("delete fan-{id}"),
        ]
    );
    assert!(fake.records.borrow().is_empty());
    fake.now.set(NOW + GRACE * 10);
    assert_eq!(driver.poll(), PollReport::default());
}

#[test]
fn fan_cancel_with_a_failed_run_cancel_deletes_nothing_and_the_next_cancel_retries() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 1);
    fake.dispatch_all(&id);
    fake.runs(vec![run(&id, 1, 802, "in_progress", None)]);
    fake.forge.default_run_cancel(Err(ForgeError::Offline));
    let problems = driver.cancel(&id);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(fake.records.borrow().contains_key(&request_record(&id)));
    assert!(fake.refs.borrow().contains_key(&head_ref(&id)));
    fake.forge.default_run_cancel(Ok(()));
    assert_eq!(driver.cancel(&id), Vec::<String>::new());
    assert_eq!(
        fake.canceled_runs(),
        vec!["802".to_string(), "802".to_string()]
    );
    assert!(fake.records.borrow().is_empty());
    assert!(!fake.refs.borrow().contains_key(&head_ref(&id)));
}

#[test]
fn fan_cancel_with_a_failed_runs_list_deletes_nothing_and_the_next_cancel_retries() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 1);
    fake.dispatch_all(&id);
    fake.forge.default_runs_list(Err(ForgeError::Offline));
    assert_eq!(driver.cancel(&id).len(), 1);
    assert!(fake.records.borrow().contains_key(&request_record(&id)));
    fake.runs(vec![run(&id, 1, 803, "in_progress", None)]);
    assert_eq!(driver.cancel(&id), Vec::<String>::new());
    assert_eq!(fake.canceled_runs(), vec!["803".to_string()]);
    assert!(fake.records.borrow().is_empty());
}

#[test]
fn fan_completed_run_reads_its_jobs_so_progress_ends_final() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 1);
    fake.dispatch_all(&id);
    fake.runs(vec![run(&id, 1, 9, "completed", Some("success"))]);
    fake.forge.set_run_jobs(
        9,
        Ok(vec![JobInfo {
            name: "branch 0".to_string(),
            status: "completed".to_string(),
            conclusion: Some("success".to_string()),
            url: "https://example.invalid/jobs/90".to_string(),
            started_at: Some("2027-01-15T08:00:00Z".to_string()),
        }]),
    );
    driver.poll();
    assert_eq!(
        driver.progress(&id)[&0],
        BranchProgress {
            status: "success".to_string(),
            started_at: Some("2027-01-15T08:00:00Z".to_string()),
            url: "https://example.invalid/jobs/90".to_string(),
        }
    );
}

#[test]
fn fan_run_named_by_a_cancel_record_is_cancelled_not_retried() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 1);
    fake.dispatch_all(&id);
    fake.runs(vec![run(&id, 1, 77, "completed", Some("cancelled"))]);
    fake.put(cancel_record(77), "reason = \"person\"\n".to_string());
    let report = driver.poll();
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    assert!(
        matches!(
            &report.news[..],
            [News::Finished { result: None, failure: Some(f), .. }] if f.reason == CANCELLED
        ),
        "{:?}",
        report.news
    );
    assert_eq!(fake.request(&id).indexes, vec![IndexState::Dispatched(1)]);
    // Not retried on the next poll either, and the news is not repeated.
    fake.now.set(NOW + 60);
    assert!(driver.poll().news.is_empty());
    assert_eq!(fake.request(&id).indexes, vec![IndexState::Dispatched(1)]);
}

#[test]
fn fan_completed_run_without_a_cancel_record_is_runner_lost_and_retried() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 1);
    fake.dispatch_all(&id);
    fake.runs(vec![run(&id, 1, 78, "completed", Some("cancelled"))]);
    assert!(driver.poll().news.is_empty());
    assert_eq!(fake.request(&id).indexes, vec![IndexState::Retry]);
}

#[test]
fn fan_each_index_carries_its_job_url_once_listed() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 2);
    fake.dispatch_all(&id);
    fake.runs(vec![run(&id, 1, 9, "in_progress", None)]);
    fake.forge.set_run_jobs(
        9,
        Ok(vec![JobInfo {
            name: "branch 1".to_string(),
            status: "in_progress".to_string(),
            conclusion: None,
            url: "https://example.invalid/jobs/91".to_string(),
            started_at: Some("2027-01-15T08:00:00Z".to_string()),
        }]),
    );
    driver.poll();
    let progress = driver.progress(&id);
    assert_eq!(
        progress[&1],
        BranchProgress {
            status: "in_progress".to_string(),
            started_at: Some("2027-01-15T08:00:00Z".to_string()),
            url: "https://example.invalid/jobs/91".to_string(),
        }
    );
    assert_eq!(
        progress[&0],
        BranchProgress {
            status: "in_progress".to_string(),
            started_at: None,
            url: "https://example.invalid/runs/9".to_string(),
        }
    );
    // A failed jobs read keeps the last answer.
    fake.forge.set_run_jobs(9, Err(ForgeError::Offline));
    fake.now.set(NOW + 60);
    let report = driver.poll();
    assert_eq!(report.problems.len(), 1, "{:?}", report.problems);
    assert_eq!(driver.progress(&id), progress);
    let jobs_calls = fake
        .forge
        .calls()
        .iter()
        .filter(|call| call.method == "run_jobs")
        .count();
    assert_eq!(jobs_calls, 2);
}

#[test]
fn fan_forge_error_listing_runs_decides_no_loss() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 1);
    fake.dispatch_all(&id);
    fake.forge.default_runs_list(Err(ForgeError::Offline));
    fake.now.set(NOW + GRACE * 3);
    let report = driver.poll();
    assert!(report.news.is_empty(), "{:?}", report.news);
    assert_eq!(report.problems.len(), 1, "{:?}", report.problems);
    assert_eq!(fake.request(&id).indexes, vec![IndexState::Dispatched(1)]);
}

#[test]
fn fan_round_with_no_run_past_the_start_grace_is_lost() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 1);
    fake.dispatch_all(&id);
    fake.now.set(NOW + GRACE - 1);
    driver.poll();
    assert_eq!(fake.request(&id).indexes, vec![IndexState::Dispatched(1)]);
    fake.now.set(NOW + GRACE + 59);
    driver.poll();
    assert_eq!(fake.request(&id).indexes, vec![IndexState::Retry]);
}

#[test]
fn fan_run_seen_before_and_gone_from_the_listing_is_read_by_id() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 1);
    fake.dispatch_all(&id);
    fake.runs(vec![run(&id, 1, 33, "in_progress", None)]);
    driver.poll();
    fake.runs(Vec::new());
    fake.forge
        .default_run_view(Ok(run(&id, 1, 33, "in_progress", None)));
    fake.now.set(NOW + GRACE * 2);
    driver.poll();
    assert_eq!(fake.request(&id).indexes, vec![IndexState::Dispatched(1)]);
}

#[test]
fn fan_reloaded_driver_returns_a_local_index_left_by_a_crash() {
    let fake = Fake::new();
    let id = placed(&mut driver(&fake), 2);
    fake.dispatch_all(&id);
    let mut request = fake.request(&id);
    request.indexes[1] = IndexState::Local;
    fake.put(request_record(&id), request.to_toml_string());
    let mut reloaded = driver(&fake);
    assert_eq!(placed(&mut reloaded, 2), id);
    let report = reloaded.poll();
    assert_eq!(
        report.news,
        vec![News::Returned {
            key: BranchKey {
                request: id,
                index: 1,
            },
            reason: "the request has it local".to_string(),
            lost: false,
            class: None,
        }]
    );
    fake.now.set(NOW + 60);
    assert!(reloaded.poll().news.is_empty());
}

#[test]
fn fan_swap_lost_to_a_dispatch_is_decided_again_from_a_fresh_read() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 2);
    let dispatched = mark_dispatched(&fake.request(&id), &[0, 1], 1, NOW + WAIT).unwrap();
    *fake.before_swap.borrow_mut() = Some(dispatched);
    fake.now.set(NOW + WAIT);
    let report = driver.poll();
    assert!(report.news.is_empty(), "{:?}", report.news);
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    assert_eq!(
        fake.request(&id).indexes,
        vec![IndexState::Dispatched(1); 2]
    );
}

#[test]
fn fan_retried_index_waits_from_when_it_was_seen_waiting() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 1);
    fake.dispatch_all(&id);
    // The run took longer than the wait and was lost.
    fake.runs(vec![run(&id, 1, 40, "completed", Some("failure"))]);
    fake.now.set(NOW + WAIT * 2);
    driver.poll();
    assert_eq!(fake.request(&id).indexes, vec![IndexState::Retry]);
    fake.now.set(NOW + WAIT * 2 + 60);
    assert!(driver.poll().news.is_empty());
    fake.now.set(NOW + WAIT * 3 + 60);
    let report = driver.poll();
    assert!(
        matches!(&report.news[..], [News::Waited { .. }]),
        "{:?}",
        report.news
    );
}

#[test]
fn fan_place_adopts_a_request_whose_swap_answer_was_lost() {
    let fake = Fake::new();
    fake.swap_lands_then_fails.set(true);
    let mut driver = driver(&fake);
    let placed = driver.place(spec(items(2)));
    let Placed::Request(id) = placed else {
        panic!("not adopted: {placed:?}");
    };
    assert_eq!(fake.refs.borrow()[&head_ref(&id)], HEAD);
    assert_eq!(fake.request(&id).indexes, vec![IndexState::Requested; 2]);
}

#[test]
fn fan_place_shows_a_head_ref_that_was_not_deleted() {
    let fake = Fake::new();
    fake.fail_swap.set(true);
    fake.fail_delete.set(true);
    let placed = driver(&fake).place(spec(items(2)));
    assert!(
        matches!(&placed, Placed::Kept(reason) if reason.contains("the head ref was not deleted")),
        "{placed:?}"
    );
    assert_eq!(fake.refs.borrow().len(), 1);
}

#[test]
fn fan_result_with_the_right_ref_and_a_wrong_round_is_not_taken() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 2);
    let mut request = fake.request(&id);
    request = mark_dispatched(&request, &[0, 1], 1, NOW).unwrap();
    request = bongos_hosted_model::fan::retry(&request, 0).unwrap();
    request = bongos_hosted_model::fan::retry(&request, 1).unwrap();
    request = mark_dispatched(&request, &[0, 1], 2, NOW).unwrap();
    fake.put(request_record(&id), request.to_toml_string());
    // Index 0: round 1's result naming round 2's ref; index 1: a late round 1 unavailable.
    fake.put_result(&FanResult {
        round: 1,
        branch_ref: Some(branch_ref(&id, 0, 2)),
        ..finished(&id, 0)
    });
    fake.put_result(&FanResult {
        round: 1,
        branch_ref: None,
        unavailable: Some("no runner".to_string()),
        ..finished(&id, 1)
    });
    let report = driver.poll();
    assert!(report.news.is_empty(), "{:?}", report.news);
    assert_eq!(report.problems.len(), 2, "{:?}", report.problems);
    assert!(fetches(&fake).is_empty());
}

#[test]
fn fan_cleanup_cancels_the_request_before_deleting_refs() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 2);
    fake.dispatch_all(&id);
    let start = fake.log().len();
    assert!(driver.cleanup(&id).is_empty());
    let log = fake.log()[start..].to_vec();
    let swap = log
        .iter()
        .position(|line| line == &format!("swap fan-{id}"));
    let delete = log.iter().position(|line| line.starts_with("delete-ref"));
    assert!(swap.is_some() && swap < delete, "{log:?}");
    assert!(fake.canceled_runs().is_empty());
}

#[test]
fn fan_cleanup_deletes_results_when_the_request_is_gone() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed(&mut driver, 2);
    fake.put_result(&finished(&id, 1));
    fake.records.borrow_mut().remove(&request_record(&id));
    assert!(driver.cleanup(&id).is_empty());
    assert!(fake.records.borrow().is_empty());
}

#[test]
fn fan_cancel_of_a_request_that_is_not_toml_deletes_its_refs_results_and_record() {
    let fake = Fake::new();
    let id = placed(&mut driver(&fake), 3);
    for index in 0..2 {
        fake.put_result(&finished(&id, index));
        fake.refs
            .borrow_mut()
            .insert(branch_ref(&id, index, 1), "b".repeat(40));
    }
    fake.put(request_record(&id), "not = [toml".to_string());
    // A driver that never knew the request: only the refs tell how many results it has.
    let mut fresh = driver(&fake);
    assert_eq!(fresh.cancel(&id), Vec::<String>::new());
    assert!(fake.records.borrow().is_empty());
    assert!(fake.refs.borrow().is_empty());
    assert!(fake.canceled_runs().is_empty(), "its rounds are unknown");
}

#[test]
fn fan_cancel_of_a_request_that_does_not_parse_deletes_the_results_its_indexes_name() {
    let fake = Fake::new();
    let id = placed(&mut driver(&fake), 3);
    fake.put_result(&finished(&id, 2));
    fake.put(
        request_record(&id),
        "indexes = [\"requested\", \"requested\", \"requested\"]\n".to_string(),
    );
    let mut fresh = driver(&fake);
    assert_eq!(fresh.cancel(&id), Vec::<String>::new());
    assert!(fake.records.borrow().is_empty());
    assert!(fake.refs.borrow().is_empty());
}

#[test]
fn fan_adopt_takes_up_only_its_own_attempt_with_an_index_left_to_run() {
    let fake = Fake::new();
    let id = placed(&mut driver(&fake), 3);
    let branch = || -> Box<dyn Fn(u32) -> String> { Box::new(|index| format!("fan/{index}")) };

    let other_attempt = driver(&fake).adopt(&id, "run-one", 2, None, branch());
    assert!(other_attempt.unwrap_err().contains("attempt 1"));
    let other_run = driver(&fake).adopt(&id, "run-two", 1, None, branch());
    assert!(other_run.unwrap_err().contains("run run-one"));
    assert_eq!(
        driver(&fake).adopt(&id, "run-one", 1, None, branch()),
        Ok(items(3))
    );

    let canceled = cancel_all(&fake.request(&id));
    fake.put(request_record(&id), canceled.to_toml_string());
    let ended = driver(&fake).adopt(&id, "run-one", 1, None, branch());
    assert!(ended.unwrap_err().contains("no index is left"));
}

#[test]
fn fan_adopt_records_the_restarted_job_as_driver_and_restarts_the_age() {
    let fake = Fake::new();
    let id = placed(&mut driver(&fake), 3);
    assert_eq!(fake.request(&id).driver.run_id, "4242");
    fake.now.set(NOW + 100_000);
    let restarted = HostedRun {
        run_id: "5555".to_string(),
        attempt: 1,
        url: "https://example.invalid/runs/5555".to_string(),
    };
    let branch: Box<dyn Fn(u32) -> String> = Box::new(|index| format!("fan/{index}"));
    assert_eq!(
        driver(&fake).adopt(&id, "run-one", 1, Some(restarted.clone()), branch),
        Ok(items(3))
    );
    let request = fake.request(&id);
    assert_eq!(request.driver, restarted);
    assert_eq!(request.created_at, NOW + 100_000);
}

#[test]
fn fan_place_stores_the_class_of_its_spec() {
    let fake = Fake::new();
    let mut fix = spec(items(2));
    fix.class = bongos_hosted_model::dispatch::WorkClass::Fix;
    let Placed::Request(id) = driver(&fake).place(fix) else {
        panic!("not placed");
    };
    assert_eq!(
        fake.request(&id).class,
        bongos_hosted_model::dispatch::WorkClass::Fix
    );
}

/// A driver under the hosted job budget with `fan.wait_policy = policy`.
fn budget_driver(fake: &Fake, policy: WaitPolicy) -> Driver<'_> {
    let host = FanHost {
        forge: &*fake.forge,
        repo: RepoRef::parse("acme/widgets").unwrap(),
        call: CallOptions::default(),
    };
    let mut settings = settings();
    settings.fan.wait_policy = policy;
    settings.fan.allow_local = policy == WaitPolicy::Local;
    Driver::new(fake, fake, fake, host, &settings).with_budget(true)
}

fn swaps(fake: &Fake) -> usize {
    fake.log()
        .iter()
        .filter(|line| line.starts_with("swap"))
        .count()
}

fn waited_text() -> String {
    "no hosted job took a branch within 30 minutes".to_string()
}

#[test]
fn fan_wait_policy_wait_keeps_a_requested_index_and_tells_once() {
    let fake = Fake::new();
    let mut driver = budget_driver(&fake, WaitPolicy::Wait);
    let id = placed(&mut driver, 2);
    let placed_swaps = swaps(&fake);
    // A request no pass started changes nothing while it waits.
    fake.now.set(NOW + WAIT - 1);
    assert_eq!(driver.poll(), PollReport::default());
    fake.now.set(NOW + WAIT + 59);
    let report = driver.poll();
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    assert_eq!(
        report.news,
        vec![News::WaitedLong {
            key: BranchKey {
                request: id.clone(),
                index: 0,
            },
            minutes: 30,
            policy: WaitPolicy::Wait,
        }]
    );
    fake.now.set(NOW + WAIT * 3);
    assert_eq!(driver.poll(), PollReport::default());
    assert_eq!(fake.request(&id).indexes, vec![IndexState::Requested; 2]);
    assert_eq!(
        swaps(&fake),
        placed_swaps,
        "nothing is written while it waits"
    );
    // A pass that starts it later is followed as usual.
    fake.dispatch_all(&id);
    fake.put_result(&finished(&id, 0));
    fake.put_result(&finished(&id, 1));
    fake.now.set(NOW + WAIT * 4);
    assert_eq!(indexes_of(&driver.poll().news), vec![0, 1]);
}

#[test]
fn fan_wait_policy_wait_leaves_a_queued_run_queued() {
    let fake = Fake::new();
    let mut driver = budget_driver(&fake, WaitPolicy::Wait);
    let id = placed(&mut driver, 2);
    fake.dispatch_all(&id);
    fake.runs(vec![run(&id, 1, 601, "queued", None)]);
    fake.now.set(NOW + WAIT);
    let report = driver.poll();
    assert!(
        matches!(&report.news[..], [News::WaitedLong { .. }]),
        "{report:?}"
    );
    fake.now.set(NOW + WAIT * 2);
    assert!(driver.poll().news.is_empty());
    assert_eq!(
        fake.request(&id).indexes,
        vec![IndexState::Dispatched(1); 2]
    );
    assert!(fake.canceled_runs().is_empty());
}

#[test]
fn fan_wait_policy_give_back_cancels_every_round_and_the_request_first() {
    let fake = Fake::new();
    let mut driver = budget_driver(&fake, WaitPolicy::GiveBack);
    let id = placed(&mut driver, 3);
    fake.dispatch(&id, &[0, 1], 1, NOW);
    fake.dispatch(&id, &[2], 2, NOW);
    fake.runs(vec![
        run(&id, 2, 902, "in_progress", None),
        run(&id, 1, 901, "queued", None),
    ]);
    fake.now.set(NOW + WAIT);
    let report = driver.poll();
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    assert_eq!(
        report.news,
        vec![News::GiveBack {
            key: BranchKey {
                request: id,
                index: 0,
            },
            class: EndClass::FanWaited,
            reason: waited_text(),
        }]
    );
    let mut canceled = fake.canceled_runs();
    canceled.sort();
    assert_eq!(canceled, vec!["901".to_string(), "902".to_string()]);
    assert!(fake.records.borrow().is_empty(), "the request is gone");
    assert!(fake.refs.borrow().is_empty());
    fake.now.set(NOW + WAIT * 2);
    assert_eq!(driver.poll(), PollReport::default());
}

#[test]
fn fan_wait_policy_give_back_with_a_failed_cancel_tells_only_once_it_is_gone() {
    let fake = Fake::new();
    let mut driver = budget_driver(&fake, WaitPolicy::GiveBack);
    let id = placed(&mut driver, 1);
    fake.dispatch_all(&id);
    fake.runs(vec![run(&id, 1, 911, "queued", None)]);
    fake.forge.default_run_cancel(Err(ForgeError::Offline));
    fake.now.set(NOW + WAIT);
    let report = driver.poll();
    assert!(report.news.is_empty(), "{:?}", report.news);
    assert_eq!(report.problems.len(), 1, "{:?}", report.problems);
    // The request was canceled before any news: a restarted driver finds nothing to take up.
    assert_eq!(fake.request(&id).indexes, vec![IndexState::Canceled]);
    let branch: Box<dyn Fn(u32) -> String> = Box::new(|index| format!("fan/{index}"));
    assert!(
        budget_driver(&fake, WaitPolicy::GiveBack)
            .adopt(&id, "run-one", 1, None, branch)
            .is_err()
    );
    fake.forge.default_run_cancel(Ok(()));
    fake.now.set(NOW + WAIT + 60);
    let report = driver.poll();
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    assert!(
        matches!(
            &report.news[..],
            [News::GiveBack {
                class: EndClass::FanWaited,
                ..
            }]
        ),
        "{report:?}"
    );
    assert!(fake.records.borrow().is_empty());
    assert_eq!(
        fake.canceled_runs(),
        vec!["911".to_string(), "911".to_string()]
    );
    fake.now.set(NOW + WAIT + 120);
    assert_eq!(driver.poll(), PollReport::default());
}

#[test]
fn fan_wait_policy_local_takes_waiting_branches_local_as_before() {
    let fake = Fake::new();
    let mut driver = budget_driver(&fake, WaitPolicy::Local);
    let id = placed(&mut driver, 2);
    fake.now.set(NOW + WAIT);
    let report = driver.poll();
    let key = |index| BranchKey {
        request: id.clone(),
        index,
    };
    assert_eq!(
        report.news,
        vec![News::Waited { key: key(0) }, News::Waited { key: key(1) }]
    );
    assert_eq!(fake.request(&id).indexes, vec![IndexState::Local; 2]);
}

#[test]
fn fan_wait_policy_is_not_followed_without_the_budget() {
    let fake = Fake::new();
    let host = FanHost {
        forge: &*fake.forge,
        repo: RepoRef::parse("acme/widgets").unwrap(),
        call: CallOptions::default(),
    };
    let mut settings = settings();
    settings.fan.wait_policy = WaitPolicy::GiveBack;
    let mut driver = Driver::new(&fake, &fake, &fake, host, &settings);
    let id = placed(&mut driver, 1);
    fake.now.set(NOW + WAIT);
    let report = driver.poll();
    assert!(
        matches!(&report.news[..], [News::Waited { .. }]),
        "{report:?}"
    );
    assert_eq!(fake.request(&id).indexes, vec![IndexState::Local]);
}

#[test]
fn fan_loss_past_retries_goes_local_only_under_local() {
    for policy in [WaitPolicy::Local, WaitPolicy::Wait, WaitPolicy::GiveBack] {
        let fake = Fake::new();
        let mut driver = budget_driver(&fake, policy);
        let (id, _) = lose_index_3_in_round_1(&fake, &mut driver);
        fake.dispatch(&id, &[3], 2, NOW + 120);
        fake.runs(vec![
            run(&id, 2, 502, "completed", Some("failure")),
            run(&id, 1, 501, "completed", Some("success")),
        ]);
        fake.now.set(NOW + 600);
        let report = driver.poll();
        assert!(
            report.problems.is_empty(),
            "{policy:?}: {:?}",
            report.problems
        );
        let key = BranchKey {
            request: id.clone(),
            index: 3,
        };
        if policy == WaitPolicy::Local {
            assert_eq!(
                report.news,
                vec![News::Returned {
                    key,
                    reason: "the branch job was lost: runner lost".to_string(),
                    lost: true,
                    class: Some(EndClass::RunnerLost),
                }]
            );
            assert_eq!(fake.request(&id).indexes[3], IndexState::Local);
        } else {
            assert_eq!(
                report.news,
                vec![News::GiveBack {
                    key,
                    class: EndClass::RunnerLost,
                    reason: "a branch job was lost past its retries: runner lost".to_string(),
                }],
                "{policy:?}"
            );
            assert!(fake.records.borrow().is_empty(), "{policy:?}");
        }
    }
}

#[test]
fn fan_class_text_names_the_wait() {
    assert_eq!(
        class_text(EndClass::FanWaited),
        "waited for a free hosted job"
    );
}

/// A program fan's spec: `each` runs a program for every item, with the run's identity.
fn program_spec(items: Vec<Value>) -> FanSpec {
    FanSpec {
        node: "each".to_string(),
        task: Some("t-7".to_string()),
        branch: "task/t-7".to_string(),
        run_branch: "run/t-7-0001".to_string(),
        base_branch: "main".to_string(),
        ..spec(items)
    }
}

fn placed_spec(driver: &mut Driver, spec: FanSpec) -> String {
    match driver.place(spec) {
        Placed::Request(id) => id,
        kept => panic!("not placed: {kept:?}"),
    }
}

/// A result of `round` that names its round's evidence record.
fn with_evidence(id: &str, index: u32, round: u32) -> FanResult {
    FanResult {
        round,
        branch_ref: Some(branch_ref(id, index, round)),
        cost_usd: 0.0,
        evidence: Some(evidence_key(id, index, round)),
        ..finished(id, index)
    }
}

fn reads_of(fake: &Fake, key: &RecordKey) -> usize {
    let wanted = name(key);
    fake.log()
        .iter()
        .filter(|line| {
            line.strip_prefix("read ")
                .is_some_and(|names| names.split(' ').any(|read| read == wanted))
        })
        .count()
}

#[test]
fn fan_place_writes_the_runs_identity_nodes_and_frozen_text() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let nodes = vec!["unit".to_string(), "verify".to_string(), "unit".to_string()];
    let id = placed_spec(
        &mut driver,
        FanSpec {
            nodes: nodes.clone(),
            node: "unit".to_string(),
            results: BTreeMap::from([("triage".to_string(), json!({ "kind": "bug" }))]),
            frozen: BTreeMap::from([("verify".to_string(), "[history]\n".to_string())]),
            ..program_spec(nodes.iter().cloned().map(Value::from).collect())
        },
    );
    assert_eq!(
        id,
        request_id_with_nodes("run-one", 1, "tests", "unit", HEAD, &nodes)
    );
    let request = fake.request(&id);
    assert_eq!(request.nodes, nodes);
    assert_eq!(request.task.as_deref(), Some("t-7"));
    assert_eq!(request.branch, "task/t-7");
    assert_eq!(request.run_branch, "run/t-7-0001");
    assert_eq!(request.base_branch, "main");
    assert_eq!(request.results["triage"], json!({ "kind": "bug" }));
    assert_eq!(request.frozen["verify"], "[history]\n");
}

#[test]
fn fan_eight_program_results_finish_with_no_bundle_at_no_cost() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed_spec(&mut driver, program_spec(items(8)));
    fake.dispatch_all(&id);
    for index in 0..8 {
        fake.put_result(&FanResult {
            cost_usd: 0.0,
            ..finished(&id, index)
        });
    }
    let report = driver.poll();
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    assert_eq!(report.news.len(), 8);
    for (index, news) in report.news.iter().enumerate() {
        let News::Finished {
            key,
            cost_usd,
            bundle,
            failure,
            ..
        } = news
        else {
            panic!("not finished: {news:?}");
        };
        assert_eq!(key.index, index as u32);
        assert_eq!(*cost_usd, 0.0);
        assert_eq!(*bundle, None);
        assert_eq!(*failure, None);
    }
    // No result names evidence, so none is read.
    assert!(
        !fake.log().iter().any(|line| line.contains("-evidence")),
        "{:?}",
        fake.log()
    );
}

#[test]
fn fan_checks_result_passes_its_bundle_on_after_reading_it_and_fetching() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed_spec(&mut driver, program_spec(items(2)));
    fake.dispatch_all(&id);
    let bundle = "schema = 1\nresult = \"{}\"\n".to_string();
    fake.put(evidence_record(&id, 1, 1), bundle.clone());
    fake.put_result(&with_evidence(&id, 1, 1));
    let start = fake.log().len();
    let report = driver.poll();
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    let [
        News::Finished {
            key, bundle: told, ..
        },
    ] = &report.news[..]
    else {
        panic!("{:?}", report.news);
    };
    assert_eq!(key.index, 1);
    assert_eq!(told.as_deref(), Some(bundle.as_str()));
    let log = fake.log()[start..].to_vec();
    let read = log
        .iter()
        .position(|line| *line == format!("read fan-{id}-1-r1-evidence"))
        .expect("the evidence is read");
    let fetched = log
        .iter()
        .position(|line| line.starts_with("fetch"))
        .expect("the branch is fetched");
    assert!(read < fetched, "{log:?}");
}

#[test]
fn fan_failed_evidence_read_emits_nothing_and_the_next_poll_retries() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed_spec(&mut driver, program_spec(items(1)));
    fake.dispatch_all(&id);
    fake.put(evidence_record(&id, 0, 1), "schema = 1\n".to_string());
    fake.put_result(&with_evidence(&id, 0, 1));
    fake.runs(vec![run(&id, 1, 501, "completed", Some("success"))]);
    fake.fail_read_of
        .borrow_mut()
        .push(evidence_record(&id, 0, 1));
    let report = driver.poll();
    assert!(report.news.is_empty(), "{:?}", report.news);
    assert_eq!(report.problems.len(), 1, "{:?}", report.problems);
    assert!(
        fetches(&fake).is_empty(),
        "nothing is fetched before the evidence is read"
    );
    // Not lost: the index is still its round's.
    assert_eq!(fake.request(&id).indexes[0], IndexState::Dispatched(1));
    fake.fail_read_of.borrow_mut().clear();
    fake.now.set(NOW + 60);
    let again = driver.poll();
    assert!(matches!(
        &again.news[..],
        [News::Finished {
            bundle: Some(_),
            ..
        }]
    ));
}

#[test]
fn fan_missing_evidence_a_result_names_loses_the_round() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed_spec(&mut driver, program_spec(items(2)));
    fake.dispatch_all(&id);
    fake.put_result(&with_evidence(&id, 0, 1));
    let report = driver.poll();
    assert!(report.news.is_empty(), "never a pass: {:?}", report.news);
    assert!(
        report
            .problems
            .iter()
            .any(|problem| problem.contains("is missing")),
        "{:?}",
        report.problems
    );
    // The round is lost: its result is gone, so the next round's job can write one.
    assert!(!fake.records.borrow().contains_key(&result_record(&id, 0)));
    let request = fake.request(&id);
    assert_eq!(request.indexes[0], IndexState::Retry);
    assert_eq!(request.indexes[1], IndexState::Dispatched(1));
    assert!(fetches(&fake).is_empty());
}

#[test]
fn fan_result_naming_another_rounds_evidence_loses_the_round() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed_spec(&mut driver, program_spec(items(2)));
    fake.dispatch_all(&id);
    // Round 1's result names round 2's record, which is there but never its to read.
    fake.put(evidence_record(&id, 0, 2), "schema = 1\n".to_string());
    fake.put_result(&FanResult {
        evidence: Some(evidence_key(&id, 0, 2)),
        ..with_evidence(&id, 0, 1)
    });
    let report = driver.poll();
    assert!(report.news.is_empty(), "never a pass: {:?}", report.news);
    assert!(
        report
            .problems
            .iter()
            .any(|problem| problem.contains("not its round 1 record: round 1 is lost")),
        "{:?}",
        report.problems
    );
    assert_eq!(reads_of(&fake, &evidence_record(&id, 0, 2)), 0);
    assert!(!fake.records.borrow().contains_key(&result_record(&id, 0)));
    let request = fake.request(&id);
    assert_eq!(request.indexes[0], IndexState::Retry);
    assert_eq!(request.indexes[1], IndexState::Dispatched(1));
    assert!(fetches(&fake).is_empty());
}

#[test]
fn fan_lost_rounds_evidence_is_never_read_and_the_retried_rounds_is() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed_spec(&mut driver, program_spec(items(1)));
    fake.dispatch_all(&id);
    // The job of round 1 wrote its evidence and died before its result.
    fake.put(evidence_record(&id, 0, 1), "partial = true\n".to_string());
    fake.runs(vec![run(&id, 1, 501, "completed", Some("failure"))]);
    let lost = driver.poll();
    assert!(lost.news.is_empty(), "{:?}", lost.news);
    assert_eq!(fake.request(&id).indexes[0], IndexState::Retry);
    fake.dispatch(&id, &[0], 2, NOW + 120);
    fake.put(evidence_record(&id, 0, 2), "whole = true\n".to_string());
    fake.put_result(&with_evidence(&id, 0, 2));
    fake.runs(vec![
        run(&id, 2, 502, "completed", Some("success")),
        run(&id, 1, 501, "completed", Some("failure")),
    ]);
    fake.now.set(NOW + 600);
    let report = driver.poll();
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    assert!(
        matches!(
            &report.news[..],
            [News::Finished { bundle: Some(bundle), .. }] if bundle == "whole = true\n"
        ),
        "{:?}",
        report.news
    );
    assert_eq!(reads_of(&fake, &evidence_record(&id, 0, 1)), 0);
    assert_eq!(reads_of(&fake, &evidence_record(&id, 0, 2)), 1);
}

#[test]
fn fan_cleanup_leaves_no_evidence_record() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed_spec(&mut driver, program_spec(items(3)));
    fake.dispatch(&id, &[0, 1], 1, NOW);
    fake.dispatch(&id, &[2], 2, NOW + 60);
    for (index, round) in [(0, 1), (1, 1), (2, 1), (2, 2)] {
        fake.put(
            evidence_record(&id, index, round),
            "schema = 1\n".to_string(),
        );
    }
    fake.put_result(&with_evidence(&id, 0, 1));
    assert!(driver.cleanup(&id).is_empty());
    let left: Vec<String> = fake.records.borrow().keys().map(name).collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn fan_cancel_of_an_unreadable_request_deletes_the_evidence_its_refs_bound() {
    let fake = Fake::new();
    let id = placed(&mut driver(&fake), 2);
    fake.refs
        .borrow_mut()
        .insert(branch_ref(&id, 1, 2), "b".repeat(40));
    fake.put(evidence_record(&id, 0, 2), "schema = 1\n".to_string());
    fake.put(evidence_record(&id, 1, 1), "schema = 1\n".to_string());
    fake.put(request_record(&id), "not = [toml".to_string());
    let mut fresh = driver(&fake);
    assert_eq!(fresh.cancel(&id), Vec::<String>::new());
    let left: Vec<String> = fake.records.borrow().keys().map(name).collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn fan_job_time_limit_loss_of_a_program_branch_names_fan_job_minutes() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed_spec(&mut driver, program_spec(items(1)));
    fake.dispatch_all(&id);
    fake.runs(vec![run(&id, 1, 501, "completed", Some("timed_out"))]);
    driver.poll();
    fake.dispatch(&id, &[0], 2, NOW + 120);
    fake.runs(vec![
        run(&id, 2, 502, "completed", Some("timed_out")),
        run(&id, 1, 501, "completed", Some("timed_out")),
    ]);
    fake.now.set(NOW + 600);
    let report = driver.poll();
    let [News::Returned { reason, class, .. }] = &report.news[..] else {
        panic!("{:?}", report.news);
    };
    assert_eq!(*class, Some(EndClass::JobTimeLimit));
    assert!(reason.contains("fan.job_minutes"), "{reason}");
}

#[test]
fn fan_wait_policy_give_back_cancels_the_side_rounds_too() {
    let fake = Fake::new();
    let mut driver = budget_driver(&fake, WaitPolicy::GiveBack);
    let id = match driver.place(FanSpec {
        sides: vec!["perf".to_string()],
        ..spec(items(2))
    }) {
        Placed::Request(id) => id,
        kept => panic!("not placed: {kept:?}"),
    };
    assert_eq!(fake.request(&id).indexes, vec![IndexState::Requested; 3]);
    // The items run in round 1 and the side index in round 2.
    fake.dispatch(&id, &[0, 1], 1, NOW);
    fake.dispatch(&id, &[2], 2, NOW);
    fake.runs(vec![
        run(&id, 1, 901, "queued", None),
        run(&id, 2, 902, "queued", None),
    ]);
    fake.now.set(NOW + WAIT);
    let report = driver.poll();
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    assert!(
        matches!(
            &report.news[..],
            [News::GiveBack {
                class: EndClass::FanWaited,
                ..
            }]
        ),
        "{report:?}"
    );
    let mut canceled = fake.canceled_runs();
    canceled.sort();
    assert_eq!(canceled, vec!["901".to_string(), "902".to_string()]);
    assert!(fake.records.borrow().is_empty(), "the request is gone");
    assert!(fake.refs.borrow().is_empty());
}

fn declare_files(fake: &Fake, id: &str, count: usize) {
    let mut request = fake.request(id);
    request.files.insert(
        "each".to_string(),
        (0..count).map(|slot| format!("f{slot}.txt")).collect(),
    );
    fake.put(request_record(id), request.to_toml_string());
}

fn file_report(id: &str, index: u32, round: u32, slot: u8) -> FileReport {
    FileReport {
        slot,
        name: format!("f{slot}.txt"),
        path: format!("out/f{slot}.txt"),
        bytes: 4,
        missing: false,
        sha256: String::new(),
        record: Some(file_key(id, index, round, slot)),
    }
}

/// A result of `round` that reports and names the records of file `slots`.
fn with_files(id: &str, index: u32, round: u32, slots: &[u8]) -> FanResult {
    FanResult {
        files: slots
            .iter()
            .map(|slot| file_report(id, index, round, *slot))
            .collect(),
        ..with_evidence(id, index, round)
    }
}

fn put_files(fake: &Fake, id: &str, index: u32, round: u32, slots: &[u8]) {
    for slot in slots {
        fake.put(
            file_record(id, index, round, *slot),
            format!("body {index} {slot}"),
        );
    }
}

#[test]
fn fan_twelve_branches_of_eight_files_take_twelve_reads() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed_spec(&mut driver, program_spec(items(12)));
    fake.dispatch_all(&id);
    let slots: Vec<u8> = (0..8).collect();
    for index in 0..12 {
        fake.put(evidence_record(&id, index, 1), "schema = 1\n".to_string());
        put_files(&fake, &id, index, 1, &slots);
        fake.put_result(&with_files(&id, index, 1, &slots));
    }
    let start = fake.log().len();
    let report = driver.poll();
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    assert_eq!(report.news.len(), 12);
    for (index, news) in report.news.iter().enumerate() {
        let News::Finished { files, bundle, .. } = news else {
            panic!("not finished: {news:?}");
        };
        assert_eq!(bundle.as_deref(), Some("schema = 1\n"));
        assert_eq!(files.len(), 8);
        for (slot, file) in files.iter().enumerate() {
            assert_eq!(file.report.slot as usize, slot);
            assert_eq!(file.body, Some(format!("body {index} {slot}")));
        }
    }
    let reads = fake.log()[start..]
        .iter()
        .filter(|line| line.contains("-evidence") || line.contains("-file-"))
        .count();
    assert_eq!(reads, 12);
}

#[test]
fn fan_result_without_files_reads_nothing_more_than_before() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed_spec(&mut driver, program_spec(items(1)));
    fake.dispatch_all(&id);
    fake.put(evidence_record(&id, 0, 1), "schema = 1\n".to_string());
    fake.put_result(&with_evidence(&id, 0, 1));
    let start = fake.log().len();
    let report = driver.poll();
    let [News::Finished { files, .. }] = &report.news[..] else {
        panic!("{:?}", report.news);
    };
    assert!(files.is_empty());
    let reads: Vec<String> = fake.log()[start..]
        .iter()
        .filter(|line| line.contains("-evidence"))
        .cloned()
        .collect();
    assert_eq!(reads, vec![format!("read fan-{id}-0-r1-evidence")]);
}

#[test]
fn fan_missing_file_record_a_result_names_loses_the_round() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed_spec(&mut driver, program_spec(items(2)));
    fake.dispatch_all(&id);
    fake.put(evidence_record(&id, 0, 1), "schema = 1\n".to_string());
    put_files(&fake, &id, 0, 1, &[0]);
    fake.put_result(&with_files(&id, 0, 1, &[0, 1]));
    let report = driver.poll();
    assert!(report.news.is_empty(), "{:?}", report.news);
    assert!(
        report
            .problems
            .iter()
            .any(|problem| problem.contains("is missing") && problem.contains("is lost")),
        "{:?}",
        report.problems
    );
    assert!(!fake.records.borrow().contains_key(&result_record(&id, 0)));
    assert_eq!(fake.request(&id).indexes[0], IndexState::Retry);
    assert!(fetches(&fake).is_empty());
}

#[test]
fn fan_misnamed_or_out_of_range_file_slot_loses_the_round_and_reads_nothing() {
    for bad in ["round", "slot", "range"] {
        let fake = Fake::new();
        let mut driver = driver(&fake);
        let id = placed_spec(&mut driver, program_spec(items(2)));
        fake.dispatch_all(&id);
        fake.put(evidence_record(&id, 0, 1), "schema = 1\n".to_string());
        put_files(&fake, &id, 0, 1, &[0, 1]);
        put_files(&fake, &id, 0, 2, &[0]);
        let mut result = with_files(&id, 0, 1, &[0, 1]);
        match bad {
            "round" => result.files[1].record = Some(file_key(&id, 0, 2, 1)),
            "slot" => result.files[1].record = Some(file_key(&id, 0, 1, 0)),
            _ => {
                result.files[1].slot = 8;
                result.files[1].record = Some(file_key(&id, 0, 1, 8));
            }
        }
        fake.put_result(&result);
        let start = fake.log().len();
        let report = driver.poll();
        assert!(report.news.is_empty(), "{bad}: {:?}", report.news);
        assert!(
            report
                .problems
                .iter()
                .any(|problem| problem.contains("round 1 is lost")),
            "{bad}: {:?}",
            report.problems
        );
        let read_any = fake.log()[start..]
            .iter()
            .any(|line| line.contains("-evidence") || line.contains("-file-"));
        assert!(!read_any, "{bad}: {:?}", fake.log());
        assert!(!fake.records.borrow().contains_key(&result_record(&id, 0)));
        assert_eq!(fake.request(&id).indexes[0], IndexState::Retry);
    }
}

#[test]
fn fan_lost_rounds_file_records_are_never_read_and_the_retried_rounds_are() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed_spec(&mut driver, program_spec(items(1)));
    fake.dispatch_all(&id);
    put_files(&fake, &id, 0, 1, &[0, 1]);
    fake.runs(vec![run(&id, 1, 501, "completed", Some("failure"))]);
    let lost = driver.poll();
    assert!(lost.news.is_empty(), "{:?}", lost.news);
    fake.dispatch(&id, &[0], 2, NOW + 120);
    fake.put(evidence_record(&id, 0, 2), "whole = true\n".to_string());
    put_files(&fake, &id, 0, 2, &[0, 1]);
    fake.put_result(&with_files(&id, 0, 2, &[0, 1]));
    fake.runs(vec![
        run(&id, 2, 502, "completed", Some("success")),
        run(&id, 1, 501, "completed", Some("failure")),
    ]);
    fake.now.set(NOW + 600);
    let report = driver.poll();
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    let [News::Finished { files, .. }] = &report.news[..] else {
        panic!("{:?}", report.news);
    };
    assert_eq!(files.len(), 2);
    for slot in 0..2 {
        assert_eq!(reads_of(&fake, &file_record(&id, 0, 1, slot)), 0);
        assert_eq!(reads_of(&fake, &file_record(&id, 0, 2, slot)), 1);
    }
}

#[test]
fn fan_failed_file_read_is_a_problem_and_the_next_poll_retries() {
    let fake = Fake::new();
    let mut driver = driver(&fake);
    let id = placed_spec(&mut driver, program_spec(items(1)));
    fake.dispatch_all(&id);
    put_files(&fake, &id, 0, 1, &[0, 1]);
    fake.put(evidence_record(&id, 0, 1), "schema = 1\n".to_string());
    fake.put_result(&with_files(&id, 0, 1, &[0, 1]));
    fake.runs(vec![run(&id, 1, 501, "completed", Some("success"))]);
    fake.fail_read_of
        .borrow_mut()
        .push(file_record(&id, 0, 1, 1));
    let report = driver.poll();
    assert!(report.news.is_empty(), "{:?}", report.news);
    assert_eq!(report.problems.len(), 1, "{:?}", report.problems);
    assert!(fetches(&fake).is_empty());
    assert!(fake.records.borrow().contains_key(&result_record(&id, 0)));
    assert_eq!(fake.request(&id).indexes[0], IndexState::Dispatched(1));
    fake.fail_read_of.borrow_mut().clear();
    fake.now.set(NOW + 60);
    let again = driver.poll();
    let [News::Finished { files, .. }] = &again.news[..] else {
        panic!("{:?}", again.news);
    };
    assert_eq!(files.len(), 2);
}

fn put_all_file_slots(fake: &Fake, id: &str) {
    let slots: Vec<u8> = (0..8).collect();
    for (index, round) in [(0, 1), (1, 1), (1, 2)] {
        put_files(fake, id, index, round, &slots);
    }
}

#[test]
fn fan_cleanup_and_cancel_delete_every_declared_file_slot() {
    for cancel in [false, true] {
        let fake = Fake::new();
        let mut driver = driver(&fake);
        let id = placed_spec(&mut driver, program_spec(items(2)));
        declare_files(&fake, &id, 8);
        fake.dispatch(&id, &[0], 1, NOW);
        fake.dispatch(&id, &[1], 2, NOW + 60);
        put_all_file_slots(&fake, &id);
        let problems = if cancel {
            driver.cancel(&id)
        } else {
            driver.cleanup(&id)
        };
        assert!(problems.is_empty(), "{problems:?}");
        let left: Vec<String> = fake.records.borrow().keys().map(name).collect();
        assert!(left.is_empty(), "cancel={cancel}: {left:?}");
    }
}

#[test]
fn fan_cleanup_and_cancel_with_the_request_gone_delete_every_file_slot() {
    for cancel in [false, true] {
        let fake = Fake::new();
        let id = placed(&mut driver(&fake), 2);
        fake.refs
            .borrow_mut()
            .insert(branch_ref(&id, 1, 2), "b".repeat(40));
        put_all_file_slots(&fake, &id);
        fake.records.borrow_mut().remove(&request_record(&id));
        let mut fresh = driver(&fake);
        let problems = if cancel {
            fresh.cancel(&id)
        } else {
            fresh.cleanup(&id)
        };
        assert!(problems.is_empty(), "{problems:?}");
        let left: Vec<String> = fake.records.borrow().keys().map(name).collect();
        assert!(left.is_empty(), "cancel={cancel}: {left:?}");
    }
}

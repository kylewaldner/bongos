use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};

use bongos_hosted_model::FanSettings;
use bongos_hosted_model::fan::{
    FanRequest, FanResult, IndexState, branch_ref, head_ref, mark_dispatched, ref_prefix,
    request_record, result_record,
};
use bongos_hosted_model::note::HostedRun;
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
        fake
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
        if self.fail_read.get() {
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

fn settings() -> FanSettings {
    FanSettings {
        poll_seconds: 60,
        ..FanSettings::default()
    }
}

fn driver(fake: &Fake) -> Driver<'_> {
    Driver::new(fake, fake, fake, settings())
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
        items,
        inputs: BTreeMap::new(),
        upstream: BTreeMap::new(),
        driver: HostedRun {
            run_id: "4242".to_string(),
            attempt: 1,
            url: "https://example.invalid/runs/4242".to_string(),
        },
        local_branch: Box::new(|index| format!("fan/tests/{index}")),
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
    }
}

fn indexes_of(news: &[News]) -> Vec<u32> {
    news.iter()
        .map(|news| match news {
            News::Finished { key, .. } | News::Returned { key, .. } => key.index,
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
    assert_eq!(indexes_of(&report.news), vec![2]);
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
fn fan_place_with_a_failed_read_deletes_the_head_ref() {
    let fake = Fake::new();
    fake.fail_read.set(true);
    let placed = driver(&fake).place(spec(items(2)));
    assert!(matches!(placed, Placed::Kept(_)), "{placed:?}");
    assert!(fake.refs.borrow().is_empty());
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

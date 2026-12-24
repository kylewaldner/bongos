use std::cell::RefCell;
use std::collections::BTreeMap;

use bongos_forge::{FakeForge, ForgeError, RunInfo};
use bongos_hosted_model::fan::{
    FAN_FILE, FanRequest, FanResult, IndexState, Round, branch_list, head_ref, ref_prefix,
    request_record, result_record, round_run_name,
};
use bongos_hosted_model::note::HostedRun;
use bongos_project_repo_model::authority::RecordKey;
use serde_json::json;

use crate::dispatch::*;
use crate::dispatch_tests::{FakeStore, dispatch_calls, forge, options, ready, settings};
use crate::fan_pass::*;

const NOW: u64 = 1_800_000_000;
const DRIVER_RUN: u64 = 77;

fn request(indexes: Vec<IndexState>, rounds: Vec<Round>, age_minutes: u64) -> FanRequest {
    let items: Vec<_> = (0..indexes.len())
        .map(|i| json!(format!("item {i}")))
        .collect();
    FanRequest {
        run: "run-one".into(),
        attempt: 1,
        workflow: "ship".into(),
        layer: "project".into(),
        definition_commit: "d".repeat(40),
        fan: "tests".into(),
        node: "run-suite".into(),
        head: "a".repeat(40),
        repository: "app".into(),
        label: "ubuntu-24.04".into(),
        created_at: NOW - age_minutes * 60,
        branch_list: branch_list(&items),
        items,
        inputs: BTreeMap::new(),
        upstream: BTreeMap::new(),
        indexes,
        driver: HostedRun {
            run_id: DRIVER_RUN.to_string(),
            attempt: 1,
            url: "https://example.invalid/run/77".into(),
        },
        rounds,
        started_by: String::new(),
        nodes: Vec::new(),
        task: None,
        results: BTreeMap::new(),
        branch: String::new(),
        run_branch: String::new(),
        base_branch: String::new(),
        frozen: BTreeMap::new(),
    }
}

fn hosted_name(key: &RecordKey) -> String {
    match key {
        RecordKey::Hosted(name) => name.clone(),
        other => format!("{other:?}"),
    }
}

/// A verified store holding `request` (listed, as the remote lists it).
fn store_with(forge: &std::sync::Arc<FakeForge>, request: &FanRequest) -> FakeStore {
    let mut store = crate::dispatch_tests::verified_store(forge, &["build"]);
    let key = request_record(&request.id());
    store.listed = vec![hosted_name(&key)];
    store.put(key, &request.to_toml_string());
    store
}

fn add_result(store: &mut FakeStore, request: &FanRequest, index: u32, round: u32) {
    let id = request.id();
    let key = result_record(&id, index);
    store.listed.push(hosted_name(&key));
    let result = FanResult {
        request: id,
        index,
        round,
        result: Some(json!("ok")),
        unavailable: None,
        branch_ref: None,
        branch_sha: None,
        cost_usd: 0.0,
        elapsed_ms: 1,
        failure: None,
        evidence: None,
    };
    store.put(key, &result.to_toml_string());
}

fn stored_request(store: &FakeStore, id: &str) -> Option<FanRequest> {
    store
        .records
        .borrow()
        .get(&request_record(id))
        .map(|stored| FanRequest::parse(&stored.body).unwrap())
}

fn fan_dispatches(forge: &FakeForge) -> Vec<Vec<String>> {
    dispatch_calls(forge)
        .into_iter()
        .filter(|call| call[1] == FAN_FILE)
        .collect()
}

fn fan_run(id: u64, name: &str, status: &str) -> RunInfo {
    RunInfo {
        id,
        ..crate::dispatch_tests::run(name, status)
    }
}

fn completed_driver() -> RunInfo {
    RunInfo {
        id: DRIVER_RUN,
        attempt: 1,
        conclusion: Some("success".into()),
        ..crate::dispatch_tests::run("bongos build-1", "completed")
    }
}

fn opts(health_actions: bool) -> PassOptions {
    let mut settings = settings(&[("build", 1)], true);
    settings.switches.health_actions = health_actions;
    let mut options = options(settings, &["build"]);
    options.now = NOW;
    options
}

/// The code repository's refs in memory; every call is logged in `log`, which the store's
/// deletes share.
struct FakeRefs<'a> {
    refs: RefCell<Vec<String>>,
    log: &'a RefCell<Vec<String>>,
}

impl FanRefs for FakeRefs<'_> {
    fn list_refs(&self, repository: &str, prefix: &str) -> Result<Vec<String>, String> {
        self.log
            .borrow_mut()
            .push(format!("list refs {repository} {prefix}"));
        Ok(self
            .refs
            .borrow()
            .iter()
            .filter(|name| name.starts_with(prefix))
            .cloned()
            .collect())
    }

    fn delete_ref(&self, repository: &str, ref_name: &str) -> Result<(), String> {
        self.log
            .borrow_mut()
            .push(format!("delete ref {repository} {ref_name}"));
        self.refs.borrow_mut().retain(|name| name != ref_name);
        Ok(())
    }
}

/// The store with its deletes logged in the shared log.
struct LoggedStore<'a> {
    inner: &'a FakeStore,
    log: &'a RefCell<Vec<String>>,
}

impl PassStore for LoggedStore<'_> {
    fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String> {
        self.inner.read_fresh(keys)
    }

    fn list_hosted(&self) -> Result<Vec<String>, String> {
        self.inner.list_hosted()
    }

    fn swap(&self, writes: Vec<PassWrite>) -> Result<(), String> {
        self.inner.swap(writes)
    }

    fn delete(&self, keys: Vec<(RecordKey, String)>) -> Result<(), String> {
        let names: Vec<String> = keys.iter().map(|(key, _)| hosted_name(key)).collect();
        self.log
            .borrow_mut()
            .push(format!("delete {}", names.join(" ")));
        self.inner.delete(keys)
    }
}

/// The pass's seams with only the fans step, over `store` and `refs`.
struct FanSeams<'a> {
    store: &'a dyn PassStore,
    refs: &'a dyn FanRefs,
}

impl PassSeams for FanSeams<'_> {
    fn fans(&mut self, input: &SeamInput) -> SeamReport {
        clean_up(self.store, self.refs, input)
    }
}

fn refs_of(id: &str) -> Vec<String> {
    vec![
        head_ref(id),
        format!("{}branch-0-r1", ref_prefix(id)),
        "refs/bongos/fan/fother/head".to_string(),
    ]
}

/// One pass with the fans step over `store` and refs of the request `id`; the log and the refs
/// left after it.
fn cleanup_pass(
    store: &FakeStore,
    forge: &FakeForge,
    options: &PassOptions,
    id: &str,
) -> (PassReport, Vec<String>, Vec<String>) {
    let log = RefCell::new(Vec::new());
    let refs = FakeRefs {
        refs: RefCell::new(refs_of(id)),
        log: &log,
    };
    let logged = LoggedStore {
        inner: store,
        log: &log,
    };
    let report = run_pass(
        &logged,
        forge,
        &mut FanSeams {
            store: &logged,
            refs: &refs,
        },
        &ready(&[]),
        options,
    )
    .unwrap();
    let left = refs.refs.borrow().clone();
    (report, log.into_inner(), left)
}

#[test]
fn fan_pass_a_fitting_request_is_dispatched_once_with_its_inputs() {
    let forge = forge();
    let req = request(vec![IndexState::Requested; 3], Vec::new(), 1);
    let id = req.id();
    let store = store_with(&forge, &req);
    let report = run_pass(&store, &*forge, &mut EmptySeams, &ready(&[]), &opts(false)).unwrap();
    assert_eq!(
        fan_dispatches(&forge),
        vec![vec![
            "owner/project".to_string(),
            FAN_FILE.to_string(),
            "main".to_string(),
            format!("request={id}"),
            "round=1".to_string(),
            "indexes=[0,1,2]".to_string(),
            "label=ubuntu-24.04".to_string(),
        ]]
    );
    // The mark was swapped at the version read, before the pass record and every dispatch.
    let swaps = store.swaps.borrow();
    assert_eq!(swaps[0].0[0].key, request_record(&id));
    assert_eq!(swaps[0].0[0].expected.as_deref(), Some("v2"));
    assert_eq!(swaps[0].1, 0, "the mark precedes every dispatch call");
    assert_eq!(swaps[1].0[0].key, RecordKey::Hosted(PASS_RECORD.into()));
    drop(swaps);
    let marked = stored_request(&store, &id).unwrap();
    assert_eq!(marked.indexes, vec![IndexState::Dispatched(1); 3]);
    assert_eq!(marked.rounds.len(), 1);
    assert_eq!(marked.rounds[0].dispatched_at, NOW);
    let record = store.pass_record().unwrap();
    assert_eq!(record.fan_started.len(), 1);
    assert_eq!(record.fan_started[0].indexes, vec![0, 1, 2]);
    assert_eq!(record.fan_started[0].failed, None);
    assert!(record.fan_waiting.is_empty());
    assert!(
        report
            .text()
            .contains(&format!("fan request {id} ({FAN_FILE}): round 1 started")),
        "{}",
        report.text()
    );
    // The next pass finds nothing waiting: no second run.
    let mut later = opts(false);
    later.now = NOW + 60;
    run_pass(&store, &*forge, &mut EmptySeams, &ready(&[]), &later).unwrap();
    assert_eq!(fan_dispatches(&forge).len(), 1);
}

/// A store whose reads answer what was there before another pass wrote. Its writes go to the
/// shared store, which checks versions.
struct ReadBefore<'a> {
    shared: &'a FakeStore,
    snapshot: Records,
}

impl PassStore for ReadBefore<'_> {
    fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String> {
        Ok(keys
            .iter()
            .filter_map(|key| Some((key.clone(), self.snapshot.get(key)?.clone())))
            .collect())
    }

    fn list_hosted(&self) -> Result<Vec<String>, String> {
        self.shared.list_hosted()
    }

    fn swap(&self, writes: Vec<PassWrite>) -> Result<(), String> {
        self.shared.swap(writes)
    }
}

#[test]
fn fan_pass_two_passes_cannot_both_mark_a_request() {
    let forge = forge();
    let req = request(vec![IndexState::Requested; 2], Vec::new(), 1);
    let id = req.id();
    let store = store_with(&forge, &req);
    let snapshot = store.records.borrow().clone();
    run_pass(&store, &*forge, &mut EmptySeams, &ready(&[]), &opts(false)).unwrap();
    assert_eq!(fan_dispatches(&forge).len(), 1);
    // The second pass read the request at the version the first one replaced.
    let second = ReadBefore {
        shared: &store,
        snapshot,
    };
    let (fans, _) = listed_fans(&second.read_fresh(&[request_record(&id)]).unwrap());
    let (marked, notes) = mark(
        &second,
        &*forge,
        &opts(false),
        &fans,
        std::slice::from_ref(&id),
    );
    assert!(marked.is_empty(), "{marked:?}");
    assert!(notes[0].contains("not marked"), "{notes:?}");
    // And a whole pass on that read dispatches no second run.
    let result = run_pass(&second, &*forge, &mut EmptySeams, &ready(&[]), &opts(false));
    assert!(matches!(result, Err(PassError::State(_))), "{result:?}");
    assert_eq!(fan_dispatches(&forge).len(), 1);
    assert_eq!(stored_request(&store, &id).unwrap().rounds.len(), 1);
}

#[test]
fn fan_pass_a_failed_dispatch_is_recorded_and_not_repeated_blind() {
    let forge = forge();
    forge.push_workflow_dispatch(Err(ForgeError::Other("boom".into())));
    let req = request(vec![IndexState::Requested; 2], Vec::new(), 1);
    let id = req.id();
    let mut store = store_with(&forge, &req);
    let report = run_pass(&store, &*forge, &mut EmptySeams, &ready(&[]), &opts(false)).unwrap();
    assert_eq!(fan_dispatches(&forge).len(), 1);
    assert!(
        report.fan_started[0]
            .failed
            .as_deref()
            .unwrap()
            .contains("boom")
    );
    let record = store.pass_record().unwrap();
    assert!(
        record.fan_started[0]
            .failed
            .as_deref()
            .unwrap()
            .contains("boom"),
        "{record:?}"
    );
    // The indexes stay dispatched: the next pass does not dispatch them again.
    assert_eq!(
        stored_request(&store, &id).unwrap().indexes,
        vec![IndexState::Dispatched(1); 2]
    );
    let mut later = opts(false);
    later.now = NOW + 60;
    run_pass(&store, &*forge, &mut EmptySeams, &ready(&[]), &later).unwrap();
    assert_eq!(fan_dispatches(&forge).len(), 1);

    // The driver's grace rule found no run and marked them for another round, yet the errored
    // dispatch did create its run: the pass lists it and does not dispatch round 2.
    let mut retried = stored_request(&store, &id).unwrap();
    retried.indexes = vec![IndexState::Retry; 2];
    store.put(request_record(&id), &retried.to_toml_string());
    store.listed = vec![hosted_name(&request_record(&id))];
    forge.default_runs_list(Ok(vec![fan_run(9, &round_run_name(&id, 1), "in_progress")]));
    later.now = NOW + 120;
    let report = run_pass(&store, &*forge, &mut EmptySeams, &ready(&[]), &later).unwrap();
    assert_eq!(fan_dispatches(&forge).len(), 1);
    assert!(
        report
            .seams
            .notes
            .iter()
            .any(|note| note.contains("round 2 not dispatched")),
        "{:?}",
        report.seams.notes
    );
    assert_eq!(stored_request(&store, &id).unwrap().rounds.len(), 1);
    assert!(
        forge
            .calls()
            .iter()
            .any(|call| call.method == "runs_list" && call.args.contains(&FAN_FILE.to_string()))
    );

    // Once that run completed, round 2 is dispatched with the waiting indexes.
    forge.default_runs_list(Ok(vec![fan_run(9, &round_run_name(&id, 1), "completed")]));
    later.now = NOW + 180;
    run_pass(&store, &*forge, &mut EmptySeams, &ready(&[]), &later).unwrap();
    let calls = fan_dispatches(&forge);
    assert_eq!(calls.len(), 2);
    assert!(calls[1].contains(&"round=2".to_string()), "{calls:?}");
    assert!(calls[1].contains(&"indexes=[0,1]".to_string()), "{calls:?}");
}

#[test]
fn fan_pass_a_request_whose_driver_ended_past_the_limit_is_removed_with_its_refs() {
    let forge = forge();
    forge.push_run_view(Ok(completed_driver()));
    forge.default_run_cancel(Ok(()));
    let req = request(
        vec![
            IndexState::Dispatched(1),
            IndexState::Dispatched(1),
            IndexState::Requested,
        ],
        vec![Round {
            round: 1,
            indexes: vec![0, 1],
            dispatched_at: NOW - 40 * 60,
        }],
        45,
    );
    let id = req.id();
    let mut store = store_with(&forge, &req);
    add_result(&mut store, &req, 0, 1);
    // Index 1's job wrote its evidence and died before its result.
    store.put(
        bongos_hosted_model::fan::evidence_record(&id, 1, 1),
        "schema = 1\n",
    );
    forge.default_runs_list(Ok(vec![fan_run(9, &round_run_name(&id, 1), "in_progress")]));
    let (report, log, left) = cleanup_pass(&store, &forge, &opts(true), &id);
    assert_eq!(
        log,
        vec![
            format!("list refs app {}", ref_prefix(&id)),
            format!("delete ref app {}", head_ref(&id)),
            format!("delete ref app {}branch-0-r1", ref_prefix(&id)),
            format!("delete fan-{id}-0 fan-{id}-1-r1-evidence"),
            format!("delete fan-{id}"),
        ]
    );
    assert_eq!(left, vec!["refs/bongos/fan/fother/head".to_string()]);
    assert!(
        !store
            .records
            .borrow()
            .keys()
            .any(|key| hosted_name(key).ends_with("-evidence"))
    );
    // The live round's run was canceled before anything was deleted.
    let calls = forge.calls();
    let cancel = calls.iter().position(|call| call.method == "run_cancel");
    assert_eq!(calls[cancel.unwrap()].args[1], "9");
    assert!(stored_request(&store, &id).is_none());
    assert!(!store.records.borrow().contains_key(&result_record(&id, 0)));
    // What it removed asks for no branch job.
    assert!(fan_dispatches(&forge).is_empty());
    assert!(report.plan.fan_starts.is_empty());
    assert!(
        report
            .seams
            .notes
            .iter()
            .any(|note| note.contains("removed")),
        "{:?}",
        report.seams.notes
    );
}

#[test]
fn fan_pass_a_live_or_unknown_driver_is_left_alone() {
    let answers = [
        Ok(crate::dispatch_tests::run("driver", "in_progress")),
        Err(ForgeError::Offline),
    ];
    for answer in answers {
        let unknown = answer.is_err();
        let forge = forge();
        forge.push_run_view(answer);
        let req = request(vec![IndexState::Dispatched(1); 2], Vec::new(), 45);
        let id = req.id();
        let store = store_with(&forge, &req);
        let (report, log, left) = cleanup_pass(&store, &forge, &opts(true), &id);
        assert!(log.is_empty(), "{log:?}");
        assert_eq!(left, refs_of(&id));
        assert!(stored_request(&store, &id).is_some());
        assert!(forge.calls().iter().all(|call| call.method != "run_cancel"));
        assert_eq!(
            report
                .seams
                .notes
                .iter()
                .any(|note| note.contains("could not be read")),
            unknown,
            "{:?}",
            report.seams.notes
        );
    }
}

#[test]
fn fan_pass_health_actions_off_or_report_removes_nothing() {
    for report_only in [false, true] {
        let forge = forge();
        forge.default_run_view(Ok(completed_driver()));
        let req = request(
            vec![IndexState::Requested, IndexState::Dispatched(1)],
            vec![Round {
                round: 1,
                indexes: vec![1],
                dispatched_at: NOW - 40 * 60,
            }],
            45,
        );
        let id = req.id();
        let store = store_with(&forge, &req);
        let mut options = opts(report_only);
        options.report_only = report_only;
        let before = store.records.borrow().clone();
        let (report, log, left) = cleanup_pass(&store, &forge, &options, &id);
        assert!(log.is_empty(), "{log:?}");
        assert_eq!(left, refs_of(&id));
        assert!(
            report
                .seams
                .notes
                .iter()
                .any(|note| note.contains("would remove")),
            "{:?}",
            report.seams.notes
        );
        if report_only {
            assert!(store.swaps.borrow().is_empty());
            assert_eq!(*store.records.borrow(), before);
            assert!(dispatch_calls(&forge).is_empty());
            assert!(
                report
                    .text()
                    .contains(&format!("fan request {id} ({FAN_FILE}): would start")),
                "{}",
                report.text()
            );
        }
        assert!(forge.calls().iter().all(|call| call.method != "run_cancel"));
    }
}

#[test]
fn fan_pass_a_request_younger_than_the_limit_is_left() {
    let forge = forge();
    forge.default_run_view(Ok(completed_driver()));
    let req = request(vec![IndexState::Dispatched(1); 2], Vec::new(), 29);
    let id = req.id();
    let store = store_with(&forge, &req);
    let (_, log, left) = cleanup_pass(&store, &forge, &opts(true), &id);
    assert!(log.is_empty(), "{log:?}");
    assert_eq!(left, refs_of(&id));
    assert!(stored_request(&store, &id).is_some());
    assert!(forge.calls().iter().all(|call| call.method != "run_view"));
}

#[test]
fn fan_pass_with_no_fan_record_the_pass_is_as_today() {
    let run = |with_fans: bool| {
        let forge = forge();
        let store = crate::dispatch_tests::verified_store(&forge, &["build"]);
        let log = RefCell::new(Vec::new());
        let refs = FakeRefs {
            refs: RefCell::new(Vec::new()),
            log: &log,
        };
        let report = if with_fans {
            run_pass(
                &store,
                &*forge,
                &mut FanSeams {
                    store: &store,
                    refs: &refs,
                },
                &ready(&[("build", 1)]),
                &opts(true),
            )
        } else {
            run_pass(
                &store,
                &*forge,
                &mut EmptySeams,
                &ready(&[("build", 1)]),
                &opts(true),
            )
        }
        .unwrap();
        let calls: Vec<(String, Vec<String>)> = forge
            .calls()
            .into_iter()
            .map(|call| (call.method.to_string(), call.args))
            .collect();
        let swaps = store.swaps.borrow().len();
        (
            report.text(),
            calls,
            store.records.borrow().clone(),
            swaps,
            log.into_inner(),
        )
    };
    let today = run(false);
    let with_fans = run(true);
    assert_eq!(with_fans, today);
    assert!(with_fans.4.is_empty());
    assert_eq!(with_fans.3, 1);
    assert!(!with_fans.0.contains("fan request"));
}

#[test]
fn fan_pass_a_program_fan_above_caps_fan_out_waits_whole() {
    let forge = forge();
    // A program fan whose indexes run different program nodes: a request like an agent fan's.
    let req = FanRequest {
        nodes: vec!["lint".into(), "unit".into(), "unit".into()],
        node: "lint".into(),
        ..request(vec![IndexState::Requested; 3], Vec::new(), 1)
    };
    let id = req.id();
    let store = store_with(&forge, &req);
    let mut options = opts(false);
    options.settings.caps.fan_out = 2;
    run_pass(&store, &*forge, &mut EmptySeams, &ready(&[]), &options).unwrap();

    assert!(fan_dispatches(&forge).is_empty(), "no part of it starts");
    assert_eq!(
        stored_request(&store, &id).unwrap().indexes,
        vec![IndexState::Requested; 3]
    );
    let record = store.pass_record().unwrap();
    assert!(record.fan_started.is_empty());
    assert_eq!(
        record.fan_waiting,
        vec![FanWaiting {
            request: id,
            cap: "fan-out".to_string(),
        }]
    );
}

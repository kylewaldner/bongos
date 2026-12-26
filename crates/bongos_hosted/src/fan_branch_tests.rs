use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};

use bongos_hosted_model::HostedSettings;
use bongos_hosted_model::fan::{
    BranchKind, Failure, FanRequest, FanResult, IndexState, branch_list, branch_ref, head_ref,
    mark_dispatched, request_record, result_record, retry, take_local,
};
use bongos_hosted_model::note::HostedRun;
use bongos_hosted_model::plan::fixtures::{Fixture, host_is_project, private_with_host};
use bongos_project_repo_model::authority::RecordKey;
use bongos_project_repo_model::{DeclaredRepository, declared_repositories};
use bongos_workflow_model::branch_files::{CollectedFile, FILE_BYTES_MAX, FileDecl};
use bongos_workflow_model::{EnvEdit, FailureReason};
use serde_json::json;

use crate::dispatch::{PassWrite, Records, Stored};
use crate::fan::FanStore;
use crate::fan_branch::*;
use crate::scrub::Scrub;

const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const DEFINITION: &str = "dddddddddddddddddddddddddddddddddddddddd";
const TIP: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const OTHER: &str = "cccccccccccccccccccccccccccccccccccccccc";

/// The shared state, the code repository and the node runner in memory, with one log of the
/// calls in the order they were made.
struct Fake {
    records: RefCell<Records>,
    refs: RefCell<BTreeMap<String, String>>,
    log: RefCell<Vec<String>>,
    versions: Cell<u32>,
    definition: RefCell<Result<String, String>>,
    outcome: RefCell<NodeOutcome>,
    profile: RefCell<Vec<EnvEdit>>,
    /// The environment each node run was given.
    runs: RefCell<Vec<Vec<EnvEdit>>>,
    /// Each node run as it was given.
    branch_runs: RefCell<Vec<BranchRun>>,
    /// What each node of the definition is; a node not here is unknown.
    kinds: RefCell<BTreeMap<String, BranchKind>>,
    fail_fetch: Cell<bool>,
    fail_push: Cell<bool>,
    swap_lands_then_fails: Cell<bool>,
    /// A write of an evidence record fails and writes nothing.
    fail_evidence: Cell<bool>,
    /// A write of a file record fails and writes nothing.
    fail_file: Cell<bool>,
    /// What the definition's node declares.
    decls: RefCell<Vec<FileDecl>>,
}

fn name(key: &RecordKey) -> String {
    match key {
        RecordKey::Hosted(name) => name.clone(),
        other => format!("{other:?}"),
    }
}

fn finished() -> NodeOutcome {
    NodeOutcome::Finished {
        result: Some(json!({ "verdict": "pass" })),
        failure: None,
        cost_usd: 0.25,
        elapsed_ms: 1200,
        branch_tip: Some(TIP.to_string()),
        bundle: None,
        files: Vec::new(),
    }
}

impl Fake {
    fn new() -> Self {
        let fake = Self {
            records: RefCell::default(),
            refs: RefCell::default(),
            log: RefCell::default(),
            versions: Cell::new(0),
            definition: RefCell::new(Ok(DEFINITION.to_string())),
            outcome: RefCell::new(finished()),
            profile: RefCell::default(),
            runs: RefCell::default(),
            branch_runs: RefCell::default(),
            kinds: RefCell::new(BTreeMap::from([(
                "run-suite".to_string(),
                BranchKind::Agent,
            )])),
            fail_fetch: Cell::new(false),
            fail_push: Cell::new(false),
            swap_lands_then_fails: Cell::new(false),
            fail_evidence: Cell::new(false),
            fail_file: Cell::new(false),
            decls: RefCell::default(),
        };
        fake.refs
            .borrow_mut()
            .insert(head_ref(&request().id()), HEAD.to_string());
        fake
    }

    /// A fake holding `request` with every index dispatched to round 1.
    fn dispatched() -> (Self, String) {
        let fake = Self::new();
        let request = request();
        let id = request.id();
        let next = mark_dispatched(&request, &[0, 1, 2], 1, 10).unwrap();
        fake.put(request_record(&id), next.to_toml_string());
        (fake, id)
    }

    fn put(&self, key: RecordKey, body: String) {
        self.versions.set(self.versions.get() + 1);
        let version = format!("v{}", self.versions.get());
        self.records
            .borrow_mut()
            .insert(key, Stored { version, body });
    }

    fn note(&self, line: String) {
        self.log.borrow_mut().push(line);
    }

    fn log(&self) -> Vec<String> {
        self.log.borrow().clone()
    }

    fn stored(&self, id: &str) -> FanRequest {
        FanRequest::parse(&self.records.borrow()[&request_record(id)].body).unwrap()
    }

    fn result(&self, id: &str, index: u32) -> Option<FanResult> {
        self.records
            .borrow()
            .get(&result_record(id, index))
            .map(|stored| FanResult::parse(&stored.body).unwrap())
    }

    fn snapshot(&self) -> (Vec<(String, String)>, BTreeMap<String, String>) {
        let mut records: Vec<(String, String)> = self
            .records
            .borrow()
            .iter()
            .map(|(key, stored)| (name(key), stored.body.clone()))
            .collect();
        records.sort();
        (records, self.refs.borrow().clone())
    }
}

impl FanStore for Fake {
    fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String> {
        let names: Vec<String> = keys.iter().map(name).collect();
        self.note(format!("read {}", names.join(" ")));
        let records = self.records.borrow();
        Ok(keys
            .iter()
            .filter_map(|key| Some((key.clone(), records.get(key)?.clone())))
            .collect())
    }

    fn swap(&self, writes: Vec<PassWrite>) -> Result<(), String> {
        if self.fail_evidence.get()
            && writes
                .iter()
                .any(|write| name(&write.key).ends_with("-evidence"))
        {
            return Err("the shared state cannot be reached".into());
        }
        if self.fail_file.get()
            && writes
                .iter()
                .any(|write| name(&write.key).contains("-file-"))
        {
            return Err("the shared state cannot be reached".into());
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
            self.note(format!("write {}", name(&write.key)));
            self.put(write.key, write.body);
        }
        if self.swap_lands_then_fails.replace(false) {
            return Err("the answer was lost".into());
        }
        Ok(())
    }

    fn delete(&self, _keys: Vec<(RecordKey, String)>) -> Result<(), String> {
        panic!("a branch job deletes nothing");
    }
}

impl BranchHost for Fake {
    fn definition_commit(&self, _request: &FanRequest) -> Result<String, String> {
        self.note("definition".to_string());
        self.definition.borrow().clone()
    }

    fn fetch_head(&self, _request: &FanRequest, ref_name: &str) -> Result<Option<String>, String> {
        if self.fail_fetch.get() {
            return Err("the code repository cannot be reached".into());
        }
        self.note(format!("fetch {ref_name}"));
        Ok(self.refs.borrow().get(ref_name).cloned())
    }

    fn profile_env(&self, _request: &FanRequest) -> Vec<EnvEdit> {
        self.profile.borrow().clone()
    }

    fn node_kind(&self, node: &str) -> Option<BranchKind> {
        self.kinds.borrow().get(node).copied()
    }

    fn file_decls(&self, _node: &str) -> Vec<FileDecl> {
        self.decls.borrow().clone()
    }

    fn run_node(&self, run: &BranchRun) -> NodeOutcome {
        self.note(format!("run {} {}", run.index, run.branch));
        self.runs.borrow_mut().push(run.env.clone());
        self.branch_runs.borrow_mut().push(run.clone());
        self.outcome.borrow().clone()
    }

    fn push_create(
        &self,
        _request: &FanRequest,
        ref_name: &str,
        commit: &str,
    ) -> Result<Pushed, String> {
        if self.fail_push.get() {
            return Err("the code repository cannot be reached".into());
        }
        let mut refs = self.refs.borrow_mut();
        match refs.get(ref_name) {
            Some(at) if at == commit => Ok(Pushed::At),
            Some(_) => {
                self.log.borrow_mut().push(format!("push taken {ref_name}"));
                Ok(Pushed::Taken)
            }
            None => {
                refs.insert(ref_name.to_string(), commit.to_string());
                self.log.borrow_mut().push(format!("push {ref_name}"));
                Ok(Pushed::At)
            }
        }
    }
}

fn request() -> FanRequest {
    let items = vec![json!("alpha"), json!({ "name": "beta" }), json!(3)];
    FanRequest {
        run: "run-one".to_string(),
        attempt: 1,
        workflow: "ship".to_string(),
        layer: "project".to_string(),
        definition_commit: DEFINITION.to_string(),
        fan: "tests".to_string(),
        node: "run-suite".to_string(),
        head: HEAD.to_string(),
        repository: "app".to_string(),
        label: "ubuntu-24.04".to_string(),
        created_at: 1,
        class: bongos_hosted_model::dispatch::WorkClass::Step,
        branch_list: branch_list(&items),
        indexes: vec![IndexState::Requested; items.len()],
        items,
        inputs: BTreeMap::from([("topic".to_string(), json!("login"))]),
        upstream: BTreeMap::new(),
        driver: HostedRun {
            run_id: "4242".to_string(),
            attempt: 1,
            url: "https://example.invalid/runs/4242".to_string(),
        },
        rounds: Vec::new(),
        started_by: String::new(),
        nodes: Vec::new(),
        sides: Vec::new(),
        task: None,
        results: BTreeMap::new(),
        branch: String::new(),
        run_branch: String::new(),
        base_branch: String::new(),
        frozen: BTreeMap::new(),
        files: Default::default(),
    }
}

fn job(id: &str, round: u32, index: u32) -> BranchJob {
    BranchJob {
        request: id.to_string(),
        round,
        index,
    }
}

fn run(fake: &Fake, job: &BranchJob) -> BranchEnd {
    let fixture = host_is_project();
    let repositories = declared_repositories(&fixture.project);
    run_with(fake, job, &fixture.hosted, &repositories)
}

fn run_with(
    fake: &Fake,
    job: &BranchJob,
    settings: &HostedSettings,
    repositories: &[DeclaredRepository],
) -> BranchEnd {
    run_branch(
        fake,
        job,
        &BranchContext {
            settings,
            repositories,
            scrub: Some(&Scrub::default()),
        },
    )
}

fn position(log: &[String], line: &str) -> usize {
    log.iter()
        .position(|entry| entry == line)
        .unwrap_or_else(|| panic!("no {line:?} in {log:?}"))
}

/// Whether the job read any result record of the request `id`.
fn reads_result(log: &[String], id: &str) -> bool {
    let prefix = format!("fan-{id}-");
    log.iter()
        .any(|line| line.starts_with("read ") && line.contains(&prefix))
}

#[test]
fn a_run_pushes_its_ref_and_then_writes_its_result() {
    let (fake, id) = Fake::dispatched();
    let end = run(&fake, &job(&id, 1, 1));
    assert_eq!(end.code(), EXIT_DONE, "{end:?}");
    let reference = branch_ref(&id, 1, 1);
    let log = fake.log();
    assert_eq!(
        log,
        [
            format!("read fan-{id}"),
            "definition".to_string(),
            format!("fetch {}", head_ref(&id)),
            format!("read fan-{id}-1"),
            format!("run 1 {}", local_branch(&id, 1, 1)),
            format!("push {reference}"),
            format!("write fan-{id}-1"),
        ]
    );
    assert!(
        position(&log, &format!("push {reference}")) < position(&log, &format!("write fan-{id}-1"))
    );
    let result = fake.result(&id, 1).unwrap();
    assert_eq!(result.branch_ref.as_deref(), Some(reference.as_str()));
    assert_eq!(result.branch_sha.as_deref(), Some(TIP));
    assert_eq!(result.round, 1);
    assert_eq!(result.result, Some(json!({ "verdict": "pass" })));
    // The result names a ref that exists, at the commit it says.
    assert_eq!(
        fake.refs.borrow().get(&reference).map(String::as_str),
        Some(TIP)
    );
    assert_eq!(end, BranchEnd::Wrote(result));
}

#[test]
fn a_second_job_for_one_index_changes_nothing() {
    let (fake, id) = Fake::dispatched();
    assert_eq!(run(&fake, &job(&id, 1, 0)).code(), EXIT_DONE);
    let before = fake.snapshot();
    fake.log.borrow_mut().clear();

    let end = run(&fake, &job(&id, 1, 0));
    assert!(matches!(end, BranchEnd::Skipped(_)), "{end:?}");
    assert_eq!(end.code(), EXIT_DONE);
    assert_eq!(fake.snapshot(), before);
    let log = fake.log();
    assert!(!log.iter().any(|line| line.starts_with("run ")), "{log:?}");
    assert!(!log.iter().any(|line| line.starts_with("push")), "{log:?}");
    assert!(!log.iter().any(|line| line.starts_with("write")), "{log:?}");
}

#[test]
fn of_two_jobs_racing_for_one_index_the_first_push_stands() {
    let (fake, id) = Fake::dispatched();
    // Another job of the index pushed its branch first (its result not written yet).
    let reference = branch_ref(&id, 2, 1);
    fake.refs
        .borrow_mut()
        .insert(reference.clone(), OTHER.to_string());
    let before = fake.snapshot();

    let end = run(&fake, &job(&id, 1, 2));
    assert!(matches!(end, BranchEnd::Skipped(_)), "{end:?}");
    assert_eq!(end.code(), EXIT_DONE);
    assert_eq!(fake.snapshot(), before);
    assert!(fake.log().contains(&format!("push taken {reference}")));

    // Or the other job wrote its result between this job's read and its write.
    let (fake, id) = Fake::dispatched();
    let theirs = FanResult {
        request: id.clone(),
        index: 0,
        round: 1,
        result: Some(json!({ "verdict": "theirs" })),
        unavailable: None,
        branch_ref: None,
        branch_sha: None,
        cost_usd: 0.0,
        elapsed_ms: 0,
        failure: None,
        evidence: None,
        files: Default::default(),
    };
    *fake.outcome.borrow_mut() = NodeOutcome::Unavailable("needs a pool".into());
    let racing = Racing {
        inner: &fake,
        theirs: theirs.clone(),
    };
    let end = run_branch(
        &racing,
        &job(&id, 1, 0),
        &BranchContext {
            settings: &host_is_project().hosted,
            repositories: &[],
            scrub: Some(&Scrub::default()),
        },
    );
    assert!(matches!(end, BranchEnd::Skipped(_)), "{end:?}");
    assert_eq!(fake.result(&id, 0), Some(theirs));
}

/// A host whose node run lets another job write the index's result first.
struct Racing<'a> {
    inner: &'a Fake,
    theirs: FanResult,
}

impl FanStore for Racing<'_> {
    fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String> {
        self.inner.read_fresh(keys)
    }
    fn swap(&self, writes: Vec<PassWrite>) -> Result<(), String> {
        self.inner.swap(writes)
    }
    fn delete(&self, keys: Vec<(RecordKey, String)>) -> Result<(), String> {
        self.inner.delete(keys)
    }
}

impl BranchHost for Racing<'_> {
    fn definition_commit(&self, request: &FanRequest) -> Result<String, String> {
        self.inner.definition_commit(request)
    }
    fn fetch_head(&self, request: &FanRequest, ref_name: &str) -> Result<Option<String>, String> {
        self.inner.fetch_head(request, ref_name)
    }
    fn profile_env(&self, request: &FanRequest) -> Vec<EnvEdit> {
        self.inner.profile_env(request)
    }
    fn node_kind(&self, node: &str) -> Option<BranchKind> {
        self.inner.node_kind(node)
    }
    fn run_node(&self, run: &BranchRun) -> NodeOutcome {
        self.inner.put(
            result_record(&self.theirs.request, self.theirs.index),
            self.theirs.to_toml_string(),
        );
        self.inner.run_node(run)
    }
    fn push_create(
        &self,
        request: &FanRequest,
        ref_name: &str,
        commit: &str,
    ) -> Result<Pushed, String> {
        self.inner.push_create(request, ref_name, commit)
    }
}

#[test]
fn an_index_not_dispatched_in_this_round_exits_0_without_running() {
    let base = mark_dispatched(&request(), &[0, 1, 2], 1, 10).unwrap();
    let id = base.id();
    let cases: Vec<(&str, FanRequest)> = vec![
        ("local", take_local(&base, 0).unwrap()),
        ("canceled", bongos_hosted_model::fan::cancel_all(&base)),
        ("retry", retry(&base, 0).unwrap()),
        ("requested", request()),
    ];
    for (state, stored) in cases {
        let fake = Fake::new();
        fake.put(request_record(&id), stored.to_toml_string());
        let before = fake.snapshot();
        let end = run(&fake, &job(&id, 1, 0));
        assert_eq!(end.code(), EXIT_DONE, "{state}");
        let BranchEnd::Skipped(why) = &end else {
            panic!("{state}: {end:?}");
        };
        assert!(why.contains(state), "{state}: {why}");
        assert_eq!(fake.snapshot(), before, "{state}");
        let log = fake.log();
        assert!(
            !log.iter()
                .any(|line| line.starts_with("run ") || line.starts_with("fetch")),
            "{state}: {log:?}"
        );
    }
}

#[test]
fn an_index_dispatched_to_another_round_is_skipped() {
    let (fake, id) = Fake::dispatched();
    let before = fake.snapshot();
    let end = run(&fake, &job(&id, 2, 0));
    assert_eq!(end.code(), EXIT_DONE);
    let BranchEnd::Skipped(why) = &end else {
        panic!("{end:?}");
    };
    assert!(why.contains("dispatched-1, not dispatched-2"), "{why}");
    assert_eq!(fake.snapshot(), before);
    assert!(!fake.log().iter().any(|line| line.starts_with("run ")));
}

#[test]
fn a_missing_request_or_index_exits_0_and_writes_nothing() {
    let fake = Fake::new();
    let id = request().id();
    let end = run(&fake, &job(&id, 1, 0));
    assert_eq!(end.code(), EXIT_DONE);
    assert!(matches!(end, BranchEnd::Skipped(_)), "{end:?}");
    assert_eq!(fake.log(), [format!("read fan-{id}")]);

    let (fake, id) = Fake::dispatched();
    let before = fake.snapshot();
    let end = run(&fake, &job(&id, 1, 7));
    assert_eq!(end.code(), EXIT_DONE);
    assert!(matches!(end, BranchEnd::Skipped(_)), "{end:?}");
    assert_eq!(fake.snapshot(), before);
    assert!(!fake.log().iter().any(|line| line.starts_with("run ")));
}

#[test]
fn a_missing_head_is_repository_unavailable() {
    let (fake, id) = Fake::dispatched();
    fake.refs.borrow_mut().clear();
    let end = run(&fake, &job(&id, 1, 0));
    assert_eq!(end.code(), EXIT_DONE, "{end:?}");
    let result = fake.result(&id, 0).unwrap();
    assert_eq!(
        result
            .failure
            .as_ref()
            .map(|failure| failure.reason.as_str()),
        Some(FailureReason::RepositoryUnavailable.label())
    );
    assert_eq!(result.branch_ref, None);
    assert_eq!(result.result, None);
    let log = fake.log();
    assert!(!log.iter().any(|line| line.starts_with("run ")), "{log:?}");
    assert!(!log.iter().any(|line| line.starts_with("push")), "{log:?}");
}

#[test]
fn a_mismatched_request_is_refused_without_reading_its_results() {
    // The items were changed after the branch list was recorded.
    let (fake, id) = Fake::dispatched();
    let mut changed = fake.stored(&id);
    changed.items[1] = json!("gamma");
    fake.put(request_record(&id), changed.to_toml_string());
    let end = run(&fake, &job(&id, 1, 1));
    assert_eq!(
        end,
        BranchEnd::Refused(format!("request {id} mismatch: branch_list"))
    );
    assert_eq!(end.code(), EXIT_FAILED);
    assert_eq!(
        fake.log(),
        [format!("read fan-{id}"), "definition".to_string()]
    );

    // The definition commit this job reads is another.
    let (fake, id) = Fake::dispatched();
    *fake.definition.borrow_mut() = Ok(OTHER.to_string());
    let end = run(&fake, &job(&id, 1, 1));
    assert_eq!(
        end,
        BranchEnd::Refused(format!("request {id} mismatch: definition_commit"))
    );
    assert_eq!(
        fake.log(),
        [format!("read fan-{id}"), "definition".to_string()]
    );

    // The head ref is at another commit than the request records.
    let (fake, id) = Fake::dispatched();
    fake.refs
        .borrow_mut()
        .insert(head_ref(&id), OTHER.to_string());
    let end = run(&fake, &job(&id, 1, 1));
    assert_eq!(
        end,
        BranchEnd::Refused(format!("request {id} mismatch: head"))
    );
    let log = fake.log();
    assert_eq!(
        log,
        [
            format!("read fan-{id}"),
            "definition".to_string(),
            format!("fetch {}", head_ref(&id)),
        ]
    );
    assert!(!reads_result(&log, &id), "{log:?}");
    assert_eq!(fake.result(&id, 1), None);
}

#[test]
fn a_failed_fetch_or_push_writes_no_result() {
    let (fake, id) = Fake::dispatched();
    fake.fail_fetch.set(true);
    let end = run(&fake, &job(&id, 1, 0));
    assert_eq!(end.code(), EXIT_FAILED, "{end:?}");
    assert!(matches!(end, BranchEnd::Failed(_)));
    assert_eq!(fake.result(&id, 0), None);
    assert!(!fake.log().iter().any(|line| line.starts_with("run ")));

    let (fake, id) = Fake::dispatched();
    fake.fail_push.set(true);
    let end = run(&fake, &job(&id, 1, 0));
    assert_eq!(end.code(), EXIT_FAILED, "{end:?}");
    assert_eq!(fake.result(&id, 0), None);
    assert!(!fake.log().iter().any(|line| line.starts_with("write")));

    // A finished node whose tip git could not say is not reported either.
    let (fake, id) = Fake::dispatched();
    *fake.outcome.borrow_mut() = NodeOutcome::Finished {
        result: Some(json!({})),
        failure: None,
        cost_usd: 0.0,
        elapsed_ms: 0,
        branch_tip: None,
        bundle: None,
        files: Vec::new(),
    };
    assert_eq!(run(&fake, &job(&id, 1, 0)).code(), EXIT_FAILED);
    assert_eq!(fake.result(&id, 0), None);
}

#[test]
fn an_unavailable_node_writes_an_unavailable_result_and_pushes_nothing() {
    let (fake, id) = Fake::dispatched();
    *fake.outcome.borrow_mut() = NodeOutcome::Unavailable("the node waits for a pool".into());
    let end = run(&fake, &job(&id, 1, 2));
    assert_eq!(end.code(), EXIT_DONE);
    let result = fake.result(&id, 2).unwrap();
    assert_eq!(
        result.unavailable.as_deref(),
        Some("the node waits for a pool")
    );
    assert_eq!(result.branch_ref, None);
    assert!(!fake.log().iter().any(|line| line.starts_with("push")));
}

#[test]
fn a_failed_node_writes_its_failure_with_no_ref() {
    let (fake, id) = Fake::dispatched();
    let failure = Failure {
        reason: "ProgramExitedNonzero".into(),
        detail: "exit 2".into(),
    };
    *fake.outcome.borrow_mut() = NodeOutcome::Finished {
        result: None,
        failure: Some(failure.clone()),
        cost_usd: 0.1,
        elapsed_ms: 50,
        branch_tip: Some(TIP.to_string()),
        bundle: None,
        files: Vec::new(),
    };
    assert_eq!(run(&fake, &job(&id, 1, 0)).code(), EXIT_DONE);
    let result = fake.result(&id, 0).unwrap();
    assert_eq!(result.failure, Some(failure));
    assert_eq!(result.branch_ref, None);
    assert!(!fake.log().iter().any(|line| line.starts_with("push")));
}

#[test]
fn a_result_whose_write_answer_was_lost_is_written() {
    let (fake, id) = Fake::dispatched();
    fake.swap_lands_then_fails.set(true);
    let end = run(&fake, &job(&id, 1, 0));
    assert!(matches!(end, BranchEnd::Wrote(_)), "{end:?}");
    assert!(fake.result(&id, 0).is_some());
}

/// Every secret name a fixture declares that can write: the project token, the wake token, the
/// Actions credential (the job's own token has no secret name) and each code repository's token
/// (and read token).
fn token_names(fixture: &Fixture) -> BTreeSet<String> {
    let tokens = &fixture.hosted.tokens;
    let mut names: BTreeSet<String> = [&tokens.project, &tokens.wake, &tokens.actions]
        .into_iter()
        .flatten()
        .filter(|name| *name != bongos_hosted_model::JOB_TOKEN)
        .cloned()
        .collect();
    for repository in declared_repositories(&fixture.project) {
        names.extend(repository.token);
        names.extend(repository.read_token);
    }
    names
}

/// A profile that binds a variable to each name in `secrets` (an engine-only one is refused by
/// the profile already), one to a plain profile secret and one plain value.
fn profile_binding(secrets: &BTreeSet<String>, engine_only: &BTreeSet<String>) -> Vec<EnvEdit> {
    let mut edits: Vec<EnvEdit> = secrets
        .iter()
        .map(|secret| {
            let name = format!("BOUND_{secret}");
            if engine_only.contains(secret) {
                EnvEdit::Refused {
                    name,
                    secret: secret.clone(),
                }
            } else {
                EnvEdit::secret(name, secret.clone(), "value".into())
            }
        })
        .collect();
    // The same variable set again by a later scope from a value is dropped too.
    edits.push(EnvEdit::Set {
        name: "GH_TOKEN".into(),
        value: "plain".into(),
    });
    edits.push(EnvEdit::secret(
        "GH_TOKEN".into(),
        "APP_TOKEN".into(),
        "value".into(),
    ));
    edits.push(EnvEdit::secret(
        "DEPLOY_KEY".into(),
        "DEPLOY_TOKEN".into(),
        "value".into(),
    ));
    edits.push(EnvEdit::Set {
        name: "RUST_LOG".into(),
        value: "info".into(),
    });
    edits
}

#[test]
fn the_node_environment_holds_no_write_token_whatever_the_profile_binds() {
    for fixture in [host_is_project(), private_with_host()] {
        let tokens = token_names(&fixture);
        let engine_only: BTreeSet<String> = {
            let t = &fixture.hosted.tokens;
            [&t.project, &t.wake]
                .into_iter()
                .flatten()
                .cloned()
                .chain(
                    t.actions
                        .clone()
                        .filter(|name| name != bongos_hosted_model::JOB_TOKEN),
                )
                .collect()
        };
        let repositories = declared_repositories(&fixture.project);
        let (fake, id) = Fake::dispatched();
        *fake.profile.borrow_mut() = profile_binding(&tokens, &engine_only);
        let end = run_with(&fake, &job(&id, 1, 0), &fixture.hosted, &repositories);
        assert_eq!(end.code(), EXIT_DONE, "{end:?}");
        let runs = fake.runs.borrow();
        assert_eq!(runs.len(), 1);
        let env = &runs[0];
        for edit in env {
            match edit {
                EnvEdit::SetSecret { name, secret, .. } => {
                    assert!(!tokens.contains(secret), "{name} holds {secret}");
                }
                EnvEdit::Refused { name, secret } => {
                    panic!("{name} bound to {secret} reached the node")
                }
                EnvEdit::Set { name, .. } => assert_ne!(name, "GH_TOKEN"),
                _ => {}
            }
        }
        let names: BTreeSet<&str> = env
            .iter()
            .filter_map(|edit| match edit {
                EnvEdit::Set { name, .. } | EnvEdit::SetSecret { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(names, BTreeSet::from(["DEPLOY_KEY", "RUST_LOG"]));
    }
}

#[test]
fn the_branch_env_drops_by_name_and_keeps_the_rest_in_order() {
    let fixture = private_with_host();
    let repositories = declared_repositories(&fixture.project);
    let edits = vec![
        EnvEdit::Set {
            name: "A".into(),
            value: "1".into(),
        },
        EnvEdit::secret("PUSH".into(), "HOST_TOKEN".into(), "v".into()),
        EnvEdit::PrependPath {
            dirs: vec!["/opt/bin".into()],
        },
        EnvEdit::Refused {
            name: "WAKE".into(),
            secret: "WAKE_TOKEN".into(),
        },
        EnvEdit::Set {
            name: "B".into(),
            value: "2".into(),
        },
    ];
    let (kept, dropped) = branch_env(
        &fixture.hosted,
        &repositories,
        edits.clone(),
        BranchKind::Agent,
    );
    assert_eq!(
        kept,
        vec![edits[0].clone(), edits[2].clone(), edits[4].clone()]
    );
    assert_eq!(
        dropped,
        BTreeSet::from(["PUSH".to_string(), "WAKE".to_string()])
    );
}

#[test]
fn the_end_texts_name_ids_and_reasons_only() {
    let (fake, id) = Fake::dispatched();
    let end = run(&fake, &job(&id, 1, 1));
    assert_eq!(
        end.text(),
        format!("request {id} index 1 round 1: finished; the result is written")
    );
}

/// A checks bundle as the checks node renders one, naming `text` in a record's output tail.
fn bundle_naming(text: &str) -> String {
    format!("schema = 1\n\n[[outputs]]\nrecord = \"r-1\"\ntail = \"{text}\"\ntruncated_bytes = 0\n")
}

fn set_kind(fake: &Fake, kind: BranchKind) {
    fake.kinds
        .borrow_mut()
        .insert("run-suite".to_string(), kind);
}

fn names(fake: &Fake) -> Vec<String> {
    fake.records.borrow().keys().map(name).collect()
}

#[test]
fn a_program_branch_pushes_its_ref_and_writes_its_result_at_no_cost() {
    let (fake, id) = Fake::dispatched();
    set_kind(&fake, BranchKind::Program);
    *fake.outcome.borrow_mut() = NodeOutcome::Finished {
        result: Some(json!({ "verdict": "pass" })),
        failure: None,
        cost_usd: 0.0,
        elapsed_ms: 40,
        branch_tip: Some(TIP.to_string()),
        bundle: None,
        files: Vec::new(),
    };
    let end = run(&fake, &job(&id, 1, 1));
    assert_eq!(end.code(), EXIT_DONE, "{end:?}");
    let result = fake.result(&id, 1).unwrap();
    assert_eq!(result.cost_usd, 0.0);
    assert_eq!(result.branch_ref, Some(branch_ref(&id, 1, 1)));
    assert_eq!(result.result, Some(json!({ "verdict": "pass" })));
    // A program leaves no evidence.
    assert_eq!(result.evidence, None);
    assert!(!names(&fake).iter().any(|name| name.ends_with("-evidence")));
    let runs = fake.branch_runs.borrow();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].kind, BranchKind::Program);
    assert_eq!(runs[0].node, "run-suite");
    assert_eq!(runs[0].item, Some(json!({ "name": "beta" })));
}

#[test]
fn a_checks_branch_writes_its_evidence_and_then_its_result() {
    let (fake, id) = Fake::dispatched();
    set_kind(&fake, BranchKind::Checks);
    let bundle = bundle_naming("all green");
    *fake.outcome.borrow_mut() = NodeOutcome::Finished {
        result: Some(json!({ "verdict": "pass" })),
        failure: None,
        cost_usd: 0.0,
        elapsed_ms: 40,
        branch_tip: Some(TIP.to_string()),
        bundle: Some(bundle.clone()),
        files: Vec::new(),
    };
    let end = run(&fake, &job(&id, 1, 2));
    assert_eq!(end.code(), EXIT_DONE, "{end:?}");
    let evidence = format!("fan-{id}-2-r1-evidence");
    let log = fake.log();
    assert!(
        position(&log, &format!("write {evidence}")) < position(&log, &format!("write fan-{id}-2")),
        "{log:?}"
    );
    let result = fake.result(&id, 2).unwrap();
    // The result names the evidence, which is there.
    assert_eq!(
        result.evidence,
        Some(bongos_hosted_model::fan::evidence_key(&id, 2, 1))
    );
    let stored = fake.records.borrow()[&bongos_hosted_model::fan::evidence_record(&id, 2, 1)]
        .body
        .clone();
    assert_eq!(
        toml::from_str::<toml::Table>(&stored).unwrap(),
        toml::from_str::<toml::Table>(&bundle).unwrap()
    );
}

#[test]
fn a_failed_evidence_write_writes_no_result() {
    let (fake, id) = Fake::dispatched();
    set_kind(&fake, BranchKind::Checks);
    *fake.outcome.borrow_mut() = NodeOutcome::Finished {
        result: Some(json!({ "verdict": "fail" })),
        failure: None,
        cost_usd: 0.0,
        elapsed_ms: 40,
        branch_tip: Some(TIP.to_string()),
        bundle: Some(bundle_naming("one failed")),
        files: Vec::new(),
    };
    fake.fail_evidence.set(true);
    let end = run(&fake, &job(&id, 1, 0));
    assert_eq!(end.code(), EXIT_FAILED, "{end:?}");
    assert_eq!(fake.result(&id, 0), None);
    assert!(!names(&fake).iter().any(|name| name.ends_with("-evidence")));
}

#[test]
fn a_private_name_reaches_no_record_of_a_program_or_checks_branch() {
    let secret = "s3cr3t-value-123";
    let scrub = Scrub::new(
        [secret],
        ["acme/private-app", "acme/actions-host"],
        Some("acme/actions-host"),
    );
    let fixture = host_is_project();
    for kind in [BranchKind::Program, BranchKind::Checks] {
        for failed in [false, true] {
            let (fake, id) = Fake::dispatched();
            set_kind(&fake, kind);
            let words = format!("acme/private-app broke with {secret} in private-app");
            *fake.outcome.borrow_mut() = NodeOutcome::Finished {
                result: (!failed).then(|| {
                    json!({
                        "verdict": "fail",
                        "summary": words,
                        "acme/private-app": { (secret): "x" },
                    })
                }),
                failure: failed.then(|| Failure {
                    reason: "ProgramExitedNonzero".into(),
                    detail: words.clone(),
                }),
                cost_usd: 0.0,
                elapsed_ms: 1,
                branch_tip: Some(TIP.to_string()),
                bundle: (kind == BranchKind::Checks).then(|| bundle_naming(&words)),
                files: Vec::new(),
            };
            let end = run_branch(
                &fake,
                &job(&id, 1, 0),
                &BranchContext {
                    settings: &fixture.hosted,
                    repositories: &[],
                    scrub: Some(&scrub),
                },
            );
            assert_eq!(end.code(), EXIT_DONE, "{kind:?} {end:?}");
            assert!(fake.result(&id, 0).is_some());
            for (record, body) in fake.snapshot().0 {
                assert!(
                    !body.contains("private-app") && !body.contains(secret),
                    "{kind:?}: {record} holds a private name: {body}"
                );
            }
        }
    }
}

#[test]
fn with_no_scrub_a_checks_branch_is_unavailable_and_an_agent_branch_runs_as_before() {
    let fixture = host_is_project();
    let unscrubbed = BranchContext {
        settings: &fixture.hosted,
        repositories: &[],
        scrub: None,
    };
    for kind in [BranchKind::Checks, BranchKind::Program] {
        let (fake, id) = Fake::dispatched();
        set_kind(&fake, kind);
        let end = run_branch(&fake, &job(&id, 1, 0), &unscrubbed);
        assert_eq!(end.code(), EXIT_DONE, "{end:?}");
        let result = fake.result(&id, 0).unwrap();
        assert_eq!(result.unavailable.as_deref(), Some(UNSCRUBBED));
        assert_eq!(result.result, None);
        assert_eq!(result.evidence, None);
        let log = fake.log();
        assert!(!log.iter().any(|line| line.starts_with("run ")), "{log:?}");
        assert!(!log.iter().any(|line| line.starts_with("push")), "{log:?}");
    }
    // An agent branch: its result as the node gave it, unscrubbed, its ref pushed.
    let (fake, id) = Fake::dispatched();
    let words = json!({ "verdict": "pass", "summary": "acme/private-app is fine" });
    *fake.outcome.borrow_mut() = NodeOutcome::Finished {
        result: Some(words.clone()),
        failure: None,
        cost_usd: 0.25,
        elapsed_ms: 1200,
        branch_tip: Some(TIP.to_string()),
        bundle: None,
        files: Vec::new(),
    };
    let end = run_branch(&fake, &job(&id, 1, 0), &unscrubbed);
    assert_eq!(end.code(), EXIT_DONE, "{end:?}");
    let result = fake.result(&id, 0).unwrap();
    assert_eq!(result.result, Some(words));
    assert_eq!(result.cost_usd, 0.25);
    assert_eq!(result.unavailable, None);
    assert_eq!(result.branch_ref, Some(branch_ref(&id, 0, 1)));
}

#[test]
fn a_program_branch_env_is_the_profiles_less_the_dropped_names_and_the_agent_credential() {
    let mut fixture = private_with_host();
    fixture.hosted.tokens.agent = Some("AGENT_TOKEN".to_string());
    let repositories = declared_repositories(&fixture.project);
    let tokens = token_names(&fixture);
    let write_token = tokens
        .iter()
        .find(|name| {
            repositories
                .iter()
                .any(|repository| repository.token.as_deref() == Some(name.as_str()))
        })
        .cloned()
        .expect("the fixture declares a repository token");
    let profile = vec![
        EnvEdit::Set {
            name: "RUST_LOG".into(),
            value: "info".into(),
        },
        EnvEdit::secret("AGENT_KEY".into(), "AGENT_TOKEN".into(), "value".into()),
        EnvEdit::PrependPath {
            dirs: vec!["/opt/bin".into()],
        },
        EnvEdit::secret("PUSH".into(), write_token, "value".into()),
        EnvEdit::secret("DEPLOY_KEY".into(), "DEPLOY_TOKEN".into(), "value".into()),
    ];
    for (kind, dropped) in [
        (BranchKind::Program, vec!["AGENT_KEY", "PUSH"]),
        (BranchKind::Checks, vec!["AGENT_KEY", "PUSH"]),
        (BranchKind::Agent, vec!["PUSH"]),
    ] {
        let (fake, id) = Fake::dispatched();
        set_kind(&fake, kind);
        *fake.profile.borrow_mut() = profile.clone();
        let end = run_branch(
            &fake,
            &job(&id, 1, 0),
            &BranchContext {
                settings: &fixture.hosted,
                repositories: &repositories,
                scrub: Some(&Scrub::default()),
            },
        );
        assert_eq!(end.code(), EXIT_DONE, "{kind:?} {end:?}");
        // What a local node of the lane gets, less the dropped names, in order.
        let expected: Vec<EnvEdit> = profile
            .iter()
            .filter(|edit| match edit {
                EnvEdit::Set { name, .. } | EnvEdit::SetSecret { name, .. } => {
                    !dropped.contains(&name.as_str())
                }
                _ => true,
            })
            .cloned()
            .collect();
        assert_eq!(fake.runs.borrow()[0], expected, "{kind:?}");
    }
}

#[test]
fn a_list_branch_runs_its_own_node_with_no_item() {
    let fake = Fake::new();
    let listed = FanRequest {
        nodes: vec!["lint".into(), "unit".into(), "lint".into()],
        ..request()
    };
    let id = listed.id();
    fake.refs
        .borrow_mut()
        .insert(head_ref(&id), HEAD.to_string());
    fake.put(
        request_record(&id),
        mark_dispatched(&listed, &[0, 1, 2], 1, 10)
            .unwrap()
            .to_toml_string(),
    );
    fake.kinds
        .borrow_mut()
        .insert("unit".to_string(), BranchKind::Checks);
    let end = run(&fake, &job(&id, 1, 1));
    assert_eq!(end.code(), EXIT_DONE, "{end:?}");
    let runs = fake.branch_runs.borrow();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].node, "unit");
    assert_eq!(runs[0].kind, BranchKind::Checks);
    assert_eq!(runs[0].item, None);
}

#[test]
fn an_unavailable_program_or_checks_branch_reason_is_scrubbed() {
    let secret = "s3cr3t-value-123";
    let scrub = Scrub::new(
        [secret],
        ["acme/private-app", "acme/actions-host"],
        Some("acme/actions-host"),
    );
    let fixture = host_is_project();
    let words = format!("acme/private-app needs {secret}");
    for kind in [BranchKind::Program, BranchKind::Checks, BranchKind::Agent] {
        let (fake, id) = Fake::dispatched();
        set_kind(&fake, kind);
        *fake.outcome.borrow_mut() = NodeOutcome::Unavailable(words.clone());
        let end = run_branch(
            &fake,
            &job(&id, 1, 0),
            &BranchContext {
                settings: &fixture.hosted,
                repositories: &[],
                scrub: Some(&scrub),
            },
        );
        assert_eq!(end.code(), EXIT_DONE, "{kind:?} {end:?}");
        let reason = fake.result(&id, 0).unwrap().unavailable.unwrap();
        if kind == BranchKind::Agent {
            // An agent branch reports as it always has.
            assert_eq!(reason, words);
        } else {
            assert!(
                !reason.contains(secret) && !reason.contains("private-app"),
                "{kind:?}: {reason}"
            );
            assert!(reason.contains("needs"), "{kind:?}: {reason}");
        }
    }
}

#[test]
fn a_bundle_the_scrub_lengthens_past_evidence_bytes_fails_and_writes_no_evidence() {
    // The scrub writes `<secret>` for the two-letter secret, so the bundle grows.
    let scrub = Scrub::new(["k9"], Vec::<String>::new(), None);
    let bundle = bundle_naming("k9 k9 k9 k9 k9 k9");
    let mut fixture = host_is_project();
    for (limit, fits) in [(bundle.len(), false), (bundle.len() * 4, true)] {
        fixture.hosted.fan.evidence_bytes = limit as u32;
        let (fake, id) = Fake::dispatched();
        set_kind(&fake, BranchKind::Checks);
        *fake.outcome.borrow_mut() = NodeOutcome::Finished {
            result: Some(json!({ "verdict": "pass" })),
            failure: None,
            cost_usd: 0.0,
            elapsed_ms: 40,
            branch_tip: Some(TIP.to_string()),
            bundle: Some(bundle.clone()),
            files: Vec::new(),
        };
        let end = run_branch(
            &fake,
            &job(&id, 1, 0),
            &BranchContext {
                settings: &fixture.hosted,
                repositories: &[],
                scrub: Some(&scrub),
            },
        );
        assert_eq!(end.code(), EXIT_DONE, "{end:?}");
        let result = fake.result(&id, 0).unwrap();
        let evidence = names(&fake).iter().any(|name| name.ends_with("-evidence"));
        if fits {
            assert_eq!(result.failure, None);
            assert!(evidence);
            let stored = fake.records.borrow()
                [&bongos_hosted_model::fan::evidence_record(&id, 0, 1)]
                .body
                .clone();
            assert!(stored.len() <= limit && !stored.contains("k9"), "{stored}");
        } else {
            let failure = result.failure.expect("a bundle past the limit fails");
            assert_eq!(failure.reason, FailureReason::ProgramResultInvalid.label());
            assert!(failure.detail.contains("fan.evidence_bytes"), "{failure:?}");
            assert_eq!(result.result, None);
            assert_eq!(result.evidence, None);
            assert_eq!(result.branch_ref, None);
            assert!(!evidence);
        }
    }
}

/// A fake holding `request`, its head ref there, with every index dispatched to round 1.
fn dispatched_with(request: FanRequest) -> (Fake, String) {
    let fake = Fake::new();
    let id = request.id();
    fake.refs
        .borrow_mut()
        .insert(head_ref(&id), HEAD.to_string());
    let next = mark_dispatched(&request, &[0, 1, 2], 1, 10).unwrap();
    fake.put(request_record(&id), next.to_toml_string());
    (fake, id)
}

#[test]
fn a_taskless_checks_branch_gets_a_task_branchs_env_and_repository_and_no_token() {
    for fixture in [host_is_project(), private_with_host()] {
        let tokens = token_names(&fixture);
        let engine_only: BTreeSet<String> = {
            let t = &fixture.hosted.tokens;
            [&t.project, &t.wake]
                .into_iter()
                .flatten()
                .cloned()
                .chain(
                    t.actions
                        .clone()
                        .filter(|name| name != bongos_hosted_model::JOB_TOKEN),
                )
                .collect()
        };
        let repositories = declared_repositories(&fixture.project);
        let with_task = FanRequest {
            task: Some("T-7".to_string()),
            branch: "feature/login".to_string(),
            run_branch: "bongos/run-one".to_string(),
            base_branch: "main".to_string(),
            ..request()
        };
        // A project run's request: no task and no task branch, the same repository and base.
        let taskless = FanRequest {
            task: None,
            branch: String::new(),
            ..with_task.clone()
        };
        let mut runs = Vec::new();
        for request in [with_task, taskless] {
            let (fake, id) = dispatched_with(request);
            set_kind(&fake, BranchKind::Checks);
            *fake.profile.borrow_mut() = profile_binding(&tokens, &engine_only);
            let end = run_with(&fake, &job(&id, 1, 0), &fixture.hosted, &repositories);
            assert_eq!(end.code(), EXIT_DONE, "{end:?}");
            runs.push(fake.branch_runs.borrow()[0].clone());
        }
        let (task_run, project_run) = (&runs[0], &runs[1]);
        assert_eq!(project_run.kind, BranchKind::Checks);
        assert_eq!(project_run.env, task_run.env);
        assert_eq!(project_run.request.repository, task_run.request.repository);
        assert_eq!(project_run.head, task_run.head);
        for edit in &project_run.env {
            match edit {
                EnvEdit::SetSecret { name, secret, .. } => {
                    assert!(!tokens.contains(secret), "{name} holds {secret}");
                }
                EnvEdit::Refused { name, secret } => {
                    panic!("{name} bound to {secret} reached the node")
                }
                EnvEdit::Set { name, .. } => assert_ne!(name, "GH_TOKEN"),
                _ => {}
            }
        }
    }
}

#[test]
fn a_side_index_runs_its_side_node_with_no_item() {
    let mut request = request();
    request.sides = vec!["perf".to_string()];
    request.indexes.push(IndexState::Requested);
    let fake = Fake::new();
    let id = request.id();
    fake.refs
        .borrow_mut()
        .insert(head_ref(&id), HEAD.to_string());
    let next = mark_dispatched(&request, &[3], 1, 10).unwrap();
    fake.put(request_record(&id), next.to_toml_string());
    fake.kinds
        .borrow_mut()
        .insert("perf".to_string(), BranchKind::Program);

    let end = run(&fake, &job(&id, 1, 3));
    assert_eq!(end.code(), EXIT_DONE, "{end:?}");
    let runs = fake.branch_runs.borrow();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].index, 3);
    assert_eq!(runs[0].node, "perf");
    assert_eq!(runs[0].kind, BranchKind::Program);
    assert_eq!(runs[0].item, None);
    let result = fake.result(&id, 3).unwrap();
    assert_eq!(result.branch_ref, Some(branch_ref(&id, 3, 1)));
}

#[test]
fn the_file_limit_is_the_evidence_limit() {
    assert_eq!(
        FILE_BYTES_MAX,
        u64::from(bongos_hosted_model::FAN_EVIDENCE_BYTES_MAX)
    );
}

fn decl(name: &str, path: &str, max_bytes: Option<u64>) -> FileDecl {
    FileDecl {
        name: name.to_string(),
        path: path.to_string(),
        max_bytes,
        ..FileDecl::default()
    }
}

fn collected(name: &str, path: &str, text: Option<&str>) -> CollectedFile {
    CollectedFile {
        name: name.to_string(),
        path: path.to_string(),
        bytes: text.map_or(0, |text| text.len() as u64),
        missing: text.is_none(),
        sha256: format!("sha-{name}"),
        text: text.map(str::to_string),
    }
}

fn with_files(fake: &Fake, decls: Vec<FileDecl>, files: Vec<CollectedFile>) {
    set_kind(fake, BranchKind::Program);
    *fake.decls.borrow_mut() = decls;
    *fake.outcome.borrow_mut() = NodeOutcome::Finished {
        result: Some(json!({ "verdict": "pass" })),
        failure: None,
        cost_usd: 0.0,
        elapsed_ms: 40,
        branch_tip: Some(TIP.to_string()),
        bundle: None,
        files,
    };
}

fn two_files(fake: &Fake) {
    with_files(
        fake,
        vec![
            decl("timings", "target/perf/timings.json", None),
            decl("notes", "notes.txt", None),
        ],
        vec![
            collected("timings", "target/perf/timings.json", Some("{\"a\":1}")),
            collected("notes", "notes.txt", None),
        ],
    );
}

#[test]
fn file_records_are_written_after_the_ref_and_before_the_result_that_names_them() {
    let (fake, id) = Fake::dispatched();
    two_files(&fake);
    let end = run(&fake, &job(&id, 1, 1));
    assert_eq!(end.code(), EXIT_DONE, "{end:?}");
    let log = fake.log();
    let pushed = position(&log, &format!("push {}", branch_ref(&id, 1, 1)));
    let file = position(&log, &format!("write fan-{id}-1-r1-file-0"));
    let result = position(&log, &format!("write fan-{id}-1"));
    assert!(pushed < file && file < result, "{log:?}");
    assert!(!log.iter().any(|line| line.contains("-file-1")), "{log:?}");
    let result = fake.result(&id, 1).unwrap();
    assert_eq!(result.files.len(), 2);
    assert_eq!(result.files[0].slot, 0);
    assert_eq!(
        result.files[0].record,
        Some(bongos_hosted_model::fan::file_key(&id, 1, 1, 0))
    );
    assert_eq!(
        result.files[0].sha256,
        bongos_workflow_model::branch_files::sha256_text(b"{\"a\":1}")
    );
    // A missing optional file is reported with no record.
    assert!(result.files[1].missing);
    assert_eq!(result.files[1].record, None);
    let body = fake.records.borrow()[&bongos_hosted_model::fan::file_record(&id, 1, 1, 0)]
        .body
        .clone();
    assert_eq!(body, "{\"a\":1}");
}

#[test]
fn a_file_the_scrub_lengthens_past_its_limit_fails_the_branch_naming_both_sizes() {
    let (fake, id) = Fake::dispatched();
    with_files(
        &fake,
        vec![decl("timings", "target/perf/timings.json", Some(10))],
        vec![collected(
            "timings",
            "target/perf/timings.json",
            Some("k9 k9 k9"),
        )],
    );
    let scrub = Scrub::new(["k9"], Vec::<String>::new(), None);
    let fixture = host_is_project();
    let end = run_branch(
        &fake,
        &job(&id, 1, 0),
        &BranchContext {
            settings: &fixture.hosted,
            repositories: &[],
            scrub: Some(&scrub),
        },
    );
    assert_eq!(end.code(), EXIT_DONE, "{end:?}");
    let result = fake.result(&id, 0).unwrap();
    let failure = result.failure.unwrap();
    assert_eq!(failure.reason, FailureReason::OutputFileInvalid.label());
    assert_eq!(
        failure.detail,
        "run-suite: timings: target/perf/timings.json is 26 bytes after the scrub, above \
         max_bytes 10 bytes"
    );
    assert!(result.files.is_empty());
    assert_eq!(result.branch_ref, None);
    assert!(!names(&fake).iter().any(|name| name.contains("-file-")));
}

#[test]
fn a_reported_file_carries_the_size_and_digest_of_its_scrubbed_body() {
    let (fake, id) = Fake::dispatched();
    with_files(
        &fake,
        vec![decl("timings", "target/perf/timings.json", None)],
        vec![collected(
            "timings",
            "target/perf/timings.json",
            Some("k9 k9 k9"),
        )],
    );
    let scrub = Scrub::new(["k9"], Vec::<String>::new(), None);
    let fixture = host_is_project();
    let end = run_branch(
        &fake,
        &job(&id, 1, 0),
        &BranchContext {
            settings: &fixture.hosted,
            repositories: &[],
            scrub: Some(&scrub),
        },
    );
    assert_eq!(end.code(), EXIT_DONE, "{end:?}");
    let body = fake.records.borrow()[&bongos_hosted_model::fan::file_record(&id, 1, 0, 0)]
        .body
        .clone();
    assert_ne!(body, "k9 k9 k9");
    let file = &fake.result(&id, 0).unwrap().files[0];
    assert_eq!(file.bytes, body.len() as u64);
    assert_eq!(
        file.sha256,
        bongos_workflow_model::branch_files::sha256_text(body.as_bytes())
    );
}

#[test]
fn with_no_scrub_a_branch_with_files_is_unavailable() {
    let (fake, id) = Fake::dispatched();
    two_files(&fake);
    set_kind(&fake, BranchKind::Agent);
    let fixture = host_is_project();
    let end = run_branch(
        &fake,
        &job(&id, 1, 0),
        &BranchContext {
            settings: &fixture.hosted,
            repositories: &[],
            scrub: None,
        },
    );
    assert_eq!(end.code(), EXIT_DONE, "{end:?}");
    let result = fake.result(&id, 0).unwrap();
    assert_eq!(result.unavailable.as_deref(), Some(UNSCRUBBED));
    assert!(result.files.is_empty());
    assert!(!names(&fake).iter().any(|name| name.contains("-file-")));
    assert!(fake.branch_runs.borrow().is_empty(), "the agent ran");
}

#[test]
fn another_jobs_file_body_at_the_slot_skips() {
    let (fake, id) = Fake::dispatched();
    two_files(&fake);
    fake.put(
        bongos_hosted_model::fan::file_record(&id, 1, 1, 0),
        "another job's body".to_string(),
    );
    let end = run(&fake, &job(&id, 1, 1));
    assert!(matches!(end, BranchEnd::Skipped(_)), "{end:?}");
    assert_eq!(fake.result(&id, 1), None);
}

#[test]
fn a_failed_file_write_writes_no_result() {
    let (fake, id) = Fake::dispatched();
    two_files(&fake);
    fake.fail_file.set(true);
    let end = run(&fake, &job(&id, 1, 1));
    assert_eq!(end.code(), EXIT_FAILED, "{end:?}");
    assert_eq!(fake.result(&id, 1), None);
}

#[test]
fn a_branch_without_files_writes_the_result_it_always_did() {
    let (fake, id) = Fake::dispatched();
    let end = run(&fake, &job(&id, 1, 1));
    assert_eq!(end.code(), EXIT_DONE, "{end:?}");
    let result = fake.result(&id, 1).unwrap();
    assert!(result.files.is_empty());
    let body = fake.records.borrow()[&result_record(&id, 1)].body.clone();
    assert!(!body.contains("files"), "{body}");
    let written: Vec<String> = fake
        .log()
        .into_iter()
        .filter(|line| line.starts_with("write "))
        .collect();
    assert_eq!(written, vec![format!("write fan-{id}-1")]);
}

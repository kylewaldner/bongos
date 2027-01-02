use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bongos_forge::{CallOptions, FakeForge, FileContent, ForgeError, RepoRef};
use bongos_hosted_model::HostedSettings;
use bongos_hosted_model::dispatch::{Hold, VerifyState, WorkItem};
use bongos_hosted_model::generate::{
    FINISH_STEP, FileTarget, GenerateOptions, GeneratedFile, content_hash, generate_checked,
    lane_file,
};
use bongos_hosted_model::plan::HostedPlan;
use bongos_hosted_model::plan::fixtures::{host_is_project, private_with_host};
use bongos_project_repo_model::authority::RecordKey;
use bongos_workflow_model::FailureReason;

use crate::checkouts::Repository;
use crate::dispatch::{
    DISPATCHER_ENGINE, EmptySeams, PassOptions, PassStore, PassWrite, Records, Stored,
    VERIFY_RECORD, VerifyCheck, VerifyRecord, may_turn_on_dispatch, run_pass, verify_paths,
};
use crate::job::JobClock;
use crate::verify_job::*;

const PRIVATE_URL: &str = "https://example.com/secret-co/hidden-project.git";

fn options() -> GenerateOptions {
    GenerateOptions {
        definitions_commit: "a".repeat(40),
    }
}

fn plan_solo() -> HostedPlan {
    host_is_project().build().unwrap()
}

fn plan_private() -> HostedPlan {
    private_with_host().build().unwrap()
}

fn host_files(plan: &HostedPlan) -> BTreeMap<String, String> {
    generate_checked(plan, &options())
        .unwrap()
        .into_iter()
        .filter(|file| file.target == FileTarget::WorkflowHost)
        .map(|file| (file.path, file.content))
        .collect()
}

/// Runner checks with a scripted answer for each.
struct Checks {
    sandbox: Result<String, String>,
    agent: Result<String, String>,
    /// Repositories (by name) that do not clone, with why.
    unclonable: BTreeMap<String, FailureReason>,
    profile: Result<String, String>,
    cloned: Vec<String>,
    /// Repositories (by name) whose token cannot write, with why.
    unwritable: BTreeMap<String, String>,
    pushed: Vec<String>,
    /// The alert token check; `None` with alerts off.
    alert_token: Option<VerifyCheck>,
}

impl Default for Checks {
    fn default() -> Self {
        Self {
            sandbox: Ok("a node sandbox started".into()),
            agent: Ok("claude 2.1.400".into()),
            unclonable: BTreeMap::new(),
            profile: Ok("installed; verify --deep passed".into()),
            cloned: Vec::new(),
            unwritable: BTreeMap::new(),
            pushed: Vec::new(),
            alert_token: None,
        }
    }
}

impl RunnerChecks for Checks {
    fn sandbox(&mut self) -> Result<String, String> {
        self.sandbox.clone()
    }
    fn agent(&mut self) -> Result<String, String> {
        self.agent.clone()
    }
    fn clone_repository(&mut self, repository: &Repository) -> Result<String, FailureReason> {
        self.cloned.push(repository.name.clone());
        match self.unclonable.get(&repository.name) {
            Some(reason) => Err(*reason),
            None => Ok(format!("cloned {}", repository.name)),
        }
    }
    fn push_repository(&mut self, repository: &Repository) -> Result<String, String> {
        self.pushed.push(repository.name.clone());
        match self.unwritable.get(&repository.name) {
            Some(why) => Err(why.clone()),
            None => Ok(format!("{} can be written", repository.name)),
        }
    }
    fn profile(&mut self) -> Result<String, String> {
        self.profile.clone()
    }
    fn alert_token(&mut self) -> Option<VerifyCheck> {
        self.alert_token.clone()
    }
}

fn input(plan: HostedPlan, nonce: &str) -> VerifyInput {
    VerifyInput {
        nonce: nonce.into(),
        plan,
        project_url: Some(PRIVATE_URL.into()),
    }
}

fn reader(files: BTreeMap<String, String>) -> impl Fn(&str) -> Result<String, String> {
    move |path| {
        files
            .get(path)
            .cloned()
            .ok_or_else(|| "not found".to_string())
    }
}

fn check<'a>(record: &'a VerifyRecord, name: &str) -> &'a crate::dispatch::VerifyCheck {
    record
        .checks
        .iter()
        .find(|check| check.name == name)
        .unwrap_or_else(|| panic!("no check {name} in {:?}", record.checks))
}

/// A shared state in memory; optionally its swap fails, as when the job dies before it.
#[derive(Default)]
struct Store {
    records: RefCell<Records>,
    swaps: Cell<u32>,
    fail_swap: bool,
    /// Bumps the verify record's version before this many swaps, as a concurrent writer would.
    contend: Cell<u32>,
}

impl PassStore for Store {
    fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String> {
        let records = self.records.borrow();
        Ok(keys
            .iter()
            .filter_map(|key| Some((key.clone(), records.get(key)?.clone())))
            .collect())
    }
    fn list_hosted(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
    fn swap(&self, writes: Vec<PassWrite>) -> Result<(), String> {
        if self.fail_swap {
            return Err("the job died".into());
        }
        let mut records = self.records.borrow_mut();
        if self.contend.get() > 0 {
            self.contend.set(self.contend.get() - 1);
            let key = RecordKey::Hosted(VERIFY_RECORD.into());
            records.insert(
                key,
                Stored {
                    version: format!("other{}", self.contend.get()),
                    body: "nonce = \"other\"\npassed = false\n".into(),
                },
            );
        }
        for write in &writes {
            if records.get(&write.key).map(|s| s.version.clone()) != write.expected {
                return Err("contention".into());
            }
        }
        self.swaps.set(self.swaps.get() + 1);
        for write in writes {
            records.insert(
                write.key,
                Stored {
                    version: format!("w{}", self.swaps.get()),
                    body: write.body,
                },
            );
        }
        Ok(())
    }
}

impl Store {
    fn verify(&self) -> Option<VerifyRecord> {
        self.records
            .borrow()
            .get(&RecordKey::Hosted(VERIFY_RECORD.into()))
            .map(|stored| toml::from_str(&stored.body).unwrap())
    }
}

/// A plan with one warm profile, which names no keyed cache.
fn plan_warm() -> HostedPlan {
    let mut plan = plan_private();
    plan.warm.push(bongos_hosted_model::plan::PlanWarm {
        profile: "ci".into(),
        label: Some("ubuntu-24.04".into()),
        repository: "app".into(),
        run: "make".into(),
        env: BTreeMap::new(),
        every_hours: None,
        minutes: None,
    });
    plan
}

#[test]
fn verify_host_paths_hold_the_warm_file_only_with_a_warm_profile() {
    let warm = ".github/workflows/bongos-warm.yml".to_string();
    assert!(!host_paths(&plan_solo()).contains(&warm));
    assert!(!host_paths(&plan_private()).contains(&warm));
    assert!(host_paths(&plan_warm()).contains(&warm));
}

#[test]
fn verify_the_warm_file_is_checked_for_edits_safety_and_private_names() {
    let plan = plan_warm();
    let warm = ".github/workflows/bongos-warm.yml";
    let files = host_files(&plan);
    assert!(files.contains_key(warm));
    let record = run_checks(
        &input(plan.clone(), "n1"),
        &mut Checks::default(),
        &reader(files.clone()),
    );
    assert!(record.passed, "{:?}", record.checks);
    assert!(record.hashes.contains_key(warm));
    // Without its build step the warm file fails the safety check.
    let mut broken = files.clone();
    let text = broken.get_mut(warm).unwrap();
    *text = text.replace("bongos-warm-build", "other");
    let record = run_checks(
        &input(plan.clone(), "n2"),
        &mut Checks::default(),
        &reader(broken),
    );
    assert!(!record.passed);
    assert!(
        check(&record, CHECK_SAFETY)
            .reason
            .contains("bongos-warm-build")
    );
    // A name of the project repository in it fails the private-name check.
    let mut named = files;
    named.get_mut(warm).unwrap().push_str("# hidden-project\n");
    let record = run_checks(&input(plan, "n3"), &mut Checks::default(), &reader(named));
    assert!(!check(&record, CHECK_PRIVATE).passed);
    assert!(check(&record, CHECK_PRIVATE).reason.contains(warm));
}

#[test]
fn verify_every_check_passes_with_a_reason_and_the_record_has_each_hash() {
    let plan = plan_private();
    let files = host_files(&plan);
    let mut checks = Checks::default();
    let record = run_checks(&input(plan.clone(), "n1"), &mut checks, &reader(files));
    assert!(record.passed, "{:?}", record.checks);
    assert_eq!(record.nonce, "n1");
    for check in &record.checks {
        assert!(check.passed, "{check:?}");
        assert!(!check.reason.is_empty(), "{check:?}");
    }
    let names: Vec<&str> = record.checks.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        names,
        [
            CHECK_INSTALL,
            CHECK_SANDBOX,
            CHECK_AGENT,
            "clone actions-host",
            "push actions-host",
            "clone app",
            "push app",
            CHECK_PROFILE,
            CHECK_EDITED,
            CHECK_SAFETY,
            CHECK_PRIVATE,
        ]
    );
    assert_eq!(checks.cloned, ["actions-host", "app"]);
    assert_eq!(checks.pushed, ["actions-host", "app"]);
    let paths: Vec<&String> = record.hashes.keys().collect();
    let mut expected: Vec<String> = host_paths(&plan);
    expected.sort();
    assert_eq!(paths, expected.iter().collect::<Vec<_>>());
    // The dispatcher's files are all among them.
    let kinds: Vec<String> = plan.kinds.iter().map(|k| k.name.clone()).collect();
    for path in verify_paths(&kinds, plan.caps.fan_out) {
        assert!(record.hashes.contains_key(&path), "{path}");
    }
    // Each file's whole content is hashed too, as it was read.
    let read = host_files(&plan);
    assert_eq!(
        record.contents.keys().collect::<Vec<_>>(),
        expected.iter().collect::<Vec<_>>()
    );
    for (path, hash) in &record.contents {
        assert_eq!(*hash, content_hash(&read[path]), "{path}");
    }
}

#[test]
fn verify_each_runner_check_fails_with_its_reason() {
    for (name, set) in [(CHECK_SANDBOX, 0), (CHECK_AGENT, 1), (CHECK_PROFILE, 2)] {
        let plan = plan_solo();
        let files = host_files(&plan);
        let mut checks = Checks::default();
        let why = format!("{name} broke");
        match set {
            0 => checks.sandbox = Err(why.clone()),
            1 => checks.agent = Err(why.clone()),
            _ => checks.profile = Err(why.clone()),
        }
        let record = run_checks(&input(plan, "n"), &mut checks, &reader(files));
        assert!(!record.passed, "{name}");
        let found = check(&record, name);
        assert!(!found.passed);
        assert_eq!(found.reason, why);
        // The other checks still ran and passed.
        assert_eq!(record.checks.iter().filter(|c| !c.passed).count(), 1);
    }
}

#[test]
fn verify_a_check_that_could_not_run_is_a_fail_with_its_reason_never_a_pass() {
    let plan = plan_private();
    let mut checks = Checks::default();
    checks.agent = Err("the agent check did not answer in time".into());
    // No file can be read from the host.
    let record = run_checks(&input(plan.clone(), "n"), &mut checks, &|_| {
        Err("HTTP 502".to_string())
    });
    assert!(!record.passed);
    assert!(!check(&record, CHECK_AGENT).passed);
    for name in [CHECK_EDITED, CHECK_SAFETY, CHECK_PRIVATE] {
        let found = check(&record, name);
        assert!(!found.passed, "{name}");
        assert!(
            found.reason.contains("could not be read: HTTP 502"),
            "{found:?}"
        );
    }
    assert!(record.hashes.is_empty());

    // With the project repository's URL unknown, the private-name check cannot run: a fail.
    let files = host_files(&plan);
    let mut unknown = input(plan, "n");
    unknown.project_url = None;
    let record = run_checks(&unknown, &mut Checks::default(), &reader(files));
    let found = check(&record, CHECK_PRIVATE);
    assert!(!found.passed);
    assert!(found.reason.contains("not known"), "{found:?}");
    assert!(!record.passed);
}

#[test]
fn verify_a_repository_that_does_not_clone_fails_naming_its_secret() {
    let plan = plan_private();
    let files = host_files(&plan);
    let mut checks = Checks::default();
    checks
        .unclonable
        .insert("app".into(), FailureReason::RepositoryUnavailable);
    let record = run_checks(&input(plan, "n"), &mut checks, &reader(files));
    assert!(!record.passed);
    let found = check(&record, "clone app");
    assert!(!found.passed);
    assert!(found.reason.contains("APP_TOKEN"), "{found:?}");
    assert!(found.reason.contains("is unavailable"), "{found:?}");
    assert!(check(&record, "clone actions-host").passed);
}

#[test]
fn verify_a_failed_clone_records_and_logs_no_url_only_its_reason_and_secret() {
    let plan = plan_private();
    let urls: Vec<String> = plan.repositories.iter().map(|r| r.url.clone()).collect();
    let files = host_files(&plan);
    let mut checks = Checks::default();
    checks
        .unclonable
        .insert("app".into(), FailureReason::HostingRateLimit);
    let store = Store::default();
    let mut lines = Vec::new();
    let code = run_verify_job(
        &input(plan, "n"),
        &mut checks,
        &reader(files),
        &store,
        &mut |line| lines.push(line.to_string()),
    );
    assert_eq!(code, EXIT_FAILED);
    let found = store.verify().unwrap();
    let found = check(&found, "clone app").clone();
    assert!(found.reason.contains("APP_TOKEN"), "{found:?}");
    assert!(found.reason.contains("rate limit"), "{found:?}");
    let body = store.records.borrow()[&RecordKey::Hosted(VERIFY_RECORD.into())]
        .body
        .clone();
    for url in &urls {
        assert!(!body.contains(url.as_str()), "{body}");
        for line in &lines {
            assert!(!line.contains(url.as_str()), "{line}");
        }
    }
}

/// A lane file edited by hand to drop its `bongos-finish` step, its header kept.
fn without_finish(content: &str) -> String {
    // Renamed, the step is no longer the safety step.
    content.replace(&format!("id: {FINISH_STEP}\n"), "id: finish-renamed\n")
}

#[test]
fn verify_an_edited_lane_file_without_bongos_finish_fails() {
    let plan = plan_solo();
    let mut files = host_files(&plan);
    let lane = lane_file(&plan.kinds[0].name);
    let edited = without_finish(&files[&lane]);
    assert_ne!(
        edited, files[&lane],
        "the fixture lane file has a bongos-finish id"
    );
    files.insert(lane.clone(), edited);
    let record = run_checks(&input(plan, "n"), &mut Checks::default(), &reader(files));
    assert!(!record.passed);
    let safety = check(&record, CHECK_SAFETY);
    assert!(!safety.passed);
    assert!(safety.reason.contains(&lane), "{safety:?}");
    assert!(safety.reason.contains(FINISH_STEP), "{safety:?}");
    // The edited lane file is kept by the edited check; its safety steps decide.
    let edited_check = check(&record, CHECK_EDITED);
    assert!(edited_check.passed, "{edited_check:?}");
    assert!(edited_check.reason.contains(&lane));
}

#[test]
fn verify_an_edited_dispatcher_file_fails_and_a_file_naming_the_project_fails() {
    let plan = plan_private();
    let mut files = host_files(&plan);
    let dispatch = bongos_hosted_model::generate::DISPATCH_FILE.to_string();
    let text = files[&dispatch].clone() + "# hidden-project\n";
    files.insert(dispatch.clone(), text);
    let record = run_checks(&input(plan, "n"), &mut Checks::default(), &reader(files));
    let edited = check(&record, CHECK_EDITED);
    assert!(!edited.passed);
    assert!(edited.reason.contains(&dispatch), "{edited:?}");
    let private = check(&record, CHECK_PRIVATE);
    assert!(!private.passed);
    assert!(private.reason.contains("name"), "{private:?}");
    // The value itself is not repeated.
    assert!(!private.reason.contains("hidden-project"), "{private:?}");
}

#[test]
fn verify_the_record_is_one_swap_written_last() {
    let plan = plan_solo();
    let files = host_files(&plan);
    let store = Store::default();
    let mut lines = Vec::new();
    let code = run_verify_job(
        &input(plan, "n7"),
        &mut Checks::default(),
        &reader(files),
        &store,
        &mut |line| lines.push(line.to_string()),
    );
    assert_eq!(code, EXIT_PASSED);
    assert_eq!(store.swaps.get(), 1);
    let record = store.verify().unwrap();
    assert_eq!(record.nonce, "n7");
    assert!(record.passed);
    assert!(lines.last().unwrap().contains("written for nonce n7"));
}

#[test]
fn verify_a_job_that_dies_leaves_no_record() {
    let plan = plan_solo();
    let files = host_files(&plan);
    let store = Store {
        fail_swap: true,
        ..Store::default()
    };
    let code = run_verify_job(
        &input(plan, "n"),
        &mut Checks::default(),
        &reader(files),
        &store,
        &mut |_| {},
    );
    assert_eq!(code, EXIT_NO_RECORD);
    assert!(store.verify().is_none());
    assert_eq!(store.swaps.get(), 0);
}

#[test]
fn verify_a_failed_check_writes_a_failed_record_and_exits_failed() {
    let plan = plan_solo();
    let files = host_files(&plan);
    let store = Store::default();
    let mut checks = Checks::default();
    checks.sandbox = Err("bwrap: setting up uid map: Permission denied".into());
    let code = run_verify_job(
        &input(plan, "n"),
        &mut checks,
        &reader(files),
        &store,
        &mut |_| {},
    );
    assert_eq!(code, EXIT_FAILED);
    let record = store.verify().unwrap();
    assert!(!record.passed);
    assert!(!check(&record, CHECK_SANDBOX).passed);
}

#[test]
fn verify_a_concurrent_writer_between_read_and_swap_is_retried() {
    let plan = plan_solo();
    let files = host_files(&plan);
    let store = Store::default();
    store.contend.set(1);
    let code = run_verify_job(
        &input(plan, "mine"),
        &mut Checks::default(),
        &reader(files),
        &store,
        &mut |_| {},
    );
    assert_eq!(code, EXIT_PASSED);
    assert_eq!(store.verify().unwrap().nonce, "mine");
}

#[test]
fn verify_parse_nonce_needs_one() {
    assert_eq!(
        parse_nonce(&["--nonce".into(), "abc".into()]).unwrap(),
        "abc"
    );
    assert!(parse_nonce(&[]).is_err());
    assert!(parse_nonce(&["--nonce".into()]).is_err());
    assert!(parse_nonce(&["--other".into()]).is_err());
}

// ---- the window's half ----

struct StepClock {
    now: Cell<Duration>,
}

impl JobClock for StepClock {
    fn now(&self) -> Duration {
        self.now.get()
    }
    fn sleep(&self, duration: Duration) {
        self.now.set(self.now.get() + duration);
    }
}

fn record_body(nonce: &str, passed: bool) -> String {
    toml::to_string(&VerifyRecord {
        nonce: nonce.into(),
        passed,
        ..VerifyRecord::default()
    })
    .unwrap()
}

#[test]
fn verify_another_nonce_is_ignored_and_the_window_waits_for_its_own() {
    let clock = StepClock {
        now: Cell::new(Duration::ZERO),
    };
    // Another window's record, a failed read, then this window's.
    let answers = RefCell::new(vec![
        Ok(Some(record_body("theirs", true))),
        Err("offline".to_string()),
        Ok(None),
        Ok(Some(record_body("mine", false))),
    ]);
    let mut read = || answers.borrow_mut().remove(0);
    let wait = wait_for_verify(
        &mut read,
        "mine",
        &clock,
        Duration::from_secs(5),
        Duration::from_secs(600),
    );
    let VerifyWait::Done(record) = wait else {
        panic!("{wait:?}")
    };
    assert_eq!(record.nonce, "mine");
    assert!(!record.passed);
    assert_eq!(clock.now(), Duration::from_secs(15));
}

#[test]
fn verify_concurrent_windows_each_take_only_their_nonce() {
    let body = record_body("window-a", true);
    assert!(VerifyRecord::for_nonce(&body, "window-a").is_some());
    assert!(VerifyRecord::for_nonce(&body, "window-b").is_none());
    let clock = StepClock {
        now: Cell::new(Duration::ZERO),
    };
    let mut read = || Ok(Some(body.clone()));
    assert_eq!(
        wait_for_verify(
            &mut read,
            "window-b",
            &clock,
            Duration::from_secs(5),
            Duration::from_secs(20),
        ),
        VerifyWait::TimedOut
    );
}

#[test]
fn verify_the_window_dispatches_the_verify_workflow_with_its_nonce() {
    let forge = FakeForge::new();
    forge.default_workflow_dispatch(Ok(()));
    let host = RepoRef::parse("owner/project").unwrap();
    start_verify(&*forge, &CallOptions::default(), &host, "main", "n42").unwrap();
    let calls = forge.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, "workflow_dispatch");
    assert_eq!(
        calls[0].args,
        ["owner/project", VERIFY_WORKFLOW, "main", "nonce=n42"]
    );
}

#[test]
fn verify_files_on_host_waits_for_every_file_as_generated() {
    let plan = plan_solo();
    let files: Vec<GeneratedFile> = generate_checked(&plan, &options()).unwrap();
    let host = RepoRef::parse("owner/project").unwrap();
    let call = CallOptions::default();
    let forge = FakeForge::new();
    for file in &files {
        forge.push_file_view(Ok(FileContent {
            text: file.content.clone(),
            sha: "s".into(),
        }));
    }
    assert!(files_on_host(&*forge, &call, &host, "main", &files).unwrap());
    let forge = FakeForge::new();
    forge.push_file_view(Err(ForgeError::NotFound));
    assert!(!files_on_host(&*forge, &call, &host, "main", &files).unwrap());
}

// ---- the dispatcher's input ----

fn pass_options(kinds: &[&str]) -> PassOptions {
    let mut settings = HostedSettings::default();
    settings.switches.dispatch = true;
    for kind in kinds {
        settings.caps.kinds.insert(kind.to_string(), 1);
    }
    PassOptions {
        engine: DISPATCHER_ENGINE.into(),
        report_only: false,
        now: 1_800_000_000,
        settings,
        kinds: kinds.iter().map(|k| k.to_string()).collect(),
        task_ids: vec!["t1".into()],
        repo: RepoRef::parse("owner/project").unwrap(),
        git_ref: "main".into(),
        call: CallOptions::default(),
        queues: Vec::new(),
        budget: false,
    }
}

/// The record the verify job wrote over the host's files, and a forge serving those files.
fn verified(plan: &HostedPlan) -> (Store, Arc<FakeForge>) {
    let files = host_files(plan);
    let store = Store::default();
    let code = run_verify_job(
        &input(plan.clone(), "n"),
        &mut Checks::default(),
        &reader(files),
        &store,
        &mut |_| {},
    );
    assert_eq!(code, EXIT_PASSED);
    let forge = FakeForge::new();
    forge.default_runs_list(Ok(Vec::new()));
    forge.default_workflow_dispatch(Ok(()));
    (store, forge)
}

fn serve(forge: &FakeForge, plan: &HostedPlan, edit: Option<&str>) {
    let files = host_files(plan);
    let kinds: Vec<String> = plan.kinds.iter().map(|k| k.name.clone()).collect();
    for path in verify_paths(&kinds, plan.caps.fan_out) {
        let mut text = files[&path].clone();
        if edit == Some(path.as_str()) {
            // Regenerated from other definitions: a new header hash.
            text = text.replacen(&"a".repeat(40), &"b".repeat(40), 1);
            let body_start = text.find("\nname:").unwrap();
            text = format!(
                "# bongos-generated: sha256={}{}",
                "f".repeat(64),
                &text[body_start..]
            );
        }
        forge.push_file_view(Ok(FileContent {
            text,
            sha: "s".into(),
        }));
    }
}

fn ready(kinds: &[&str]) -> impl Fn(&Records) -> BTreeMap<String, Vec<WorkItem>> {
    let map: BTreeMap<String, Vec<WorkItem>> = kinds
        .iter()
        .map(|kind| (kind.to_string(), vec![WorkItem::default()]))
        .collect();
    move |_| map.clone()
}

fn lane_dispatches(forge: &FakeForge) -> usize {
    forge
        .calls()
        .iter()
        .filter(|call| {
            call.method == "workflow_dispatch"
                && call
                    .args
                    .get(1)
                    .is_some_and(|w| w.starts_with("bongos-lane-"))
        })
        .count()
}

#[test]
fn verify_the_written_record_lets_the_pass_start_its_jobs() {
    let plan = plan_solo();
    let (store, forge) = verified(&plan);
    serve(&forge, &plan, None);
    let kinds: Vec<&str> = plan.kinds.iter().map(|k| k.name.as_str()).collect();
    let options = pass_options(&kinds);
    let records = store
        .read_fresh(&[RecordKey::Hosted(VERIFY_RECORD.into())])
        .unwrap();
    serve(&forge, &plan, None);
    assert_eq!(may_turn_on_dispatch(&records, &options, &*forge), Ok(()));
    let report = run_pass(&store, &*forge, &mut EmptySeams, &ready(&kinds), &options).unwrap();
    assert_eq!(report.plan.held, None, "{}", report.text());
    assert_eq!(lane_dispatches(&forge), kinds.len());
}

#[test]
fn verify_changed_files_invalidate_a_passed_verify_and_the_plan_starts_nothing() {
    let plan = plan_solo();
    let (store, forge) = verified(&plan);
    let lane = lane_file(&plan.kinds[0].name);
    serve(&forge, &plan, Some(&lane));
    let kinds: Vec<&str> = plan.kinds.iter().map(|k| k.name.as_str()).collect();
    let options = pass_options(&kinds);
    let report = run_pass(&store, &*forge, &mut EmptySeams, &ready(&kinds), &options).unwrap();
    assert_eq!(report.plan.held, Some(Hold::VerifyNotPassed));
    assert!(report.plan.starts.is_empty());
    assert_eq!(lane_dispatches(&forge), 0);
    assert!(
        report
            .verify_note
            .as_deref()
            .is_some_and(|note| note.contains("changed since it was verified")),
        "{:?}",
        report.verify_note
    );
}

#[test]
fn verify_a_body_edit_that_keeps_the_header_invalidates_a_passed_verify() {
    let plan = plan_solo();
    let (store, forge) = verified(&plan);
    let files = host_files(&plan);
    let lane = lane_file(&plan.kinds[0].name);
    let kinds: Vec<String> = plan.kinds.iter().map(|k| k.name.clone()).collect();
    for path in verify_paths(&kinds, plan.caps.fan_out) {
        let mut text = files[&path].clone();
        if path == lane {
            // Its bongos-finish step dropped by hand; the header line is untouched.
            text = without_finish(&text);
            assert_ne!(text, files[&path]);
            assert_eq!(
                text.lines().take(3).collect::<Vec<_>>(),
                files[&path].lines().take(3).collect::<Vec<_>>()
            );
        }
        forge.push_file_view(Ok(FileContent {
            text,
            sha: "s".into(),
        }));
    }
    let kinds: Vec<&str> = kinds.iter().map(String::as_str).collect();
    let options = pass_options(&kinds);
    let report = run_pass(&store, &*forge, &mut EmptySeams, &ready(&kinds), &options).unwrap();
    assert_eq!(report.plan.held, Some(Hold::VerifyNotPassed));
    assert!(report.plan.starts.is_empty());
    assert_eq!(lane_dispatches(&forge), 0);
    assert!(
        report
            .verify_note
            .as_deref()
            .is_some_and(|note| note.contains(&lane) && note.contains("changed since")),
        "{:?}",
        report.verify_note
    );
}

#[test]
fn verify_an_older_record_without_content_hashes_verifies_nothing() {
    let plan = plan_solo();
    let (store, forge) = verified(&plan);
    let key = RecordKey::Hosted(VERIFY_RECORD.into());
    let mut record = store.verify().unwrap();
    assert!(!record.contents.is_empty());
    record.contents.clear();
    store.records.borrow_mut().get_mut(&key).unwrap().body = toml::to_string(&record).unwrap();
    serve(&forge, &plan, None);
    let kinds: Vec<&str> = plan.kinds.iter().map(|k| k.name.as_str()).collect();
    let records = store.read_fresh(&[key]).unwrap();
    let refused = may_turn_on_dispatch(&records, &pass_options(&kinds), &*forge).unwrap_err();
    assert!(refused.contains("was not verified"), "{refused}");
}

#[test]
fn verify_no_record_means_dispatch_cannot_be_turned_on() {
    let plan = plan_solo();
    let forge = FakeForge::new();
    serve(&forge, &plan, None);
    let kinds: Vec<&str> = plan.kinds.iter().map(|k| k.name.as_str()).collect();
    let options = pass_options(&kinds);
    let refused = may_turn_on_dispatch(&Records::new(), &options, &*forge).unwrap_err();
    assert!(refused.contains("no verify record"), "{refused}");
    let (state, note) = crate::dispatch::verify_state(&Records::new(), &options, &*forge).unwrap();
    assert_eq!(state, VerifyState::NotPassed);
    assert_eq!(note.as_deref(), Some("no verify record"));
    // Nothing is read from the host without a record.
    assert!(forge.calls().is_empty());
}

#[test]
fn verify_a_failed_record_means_dispatch_cannot_be_turned_on() {
    let plan = plan_solo();
    let forge = FakeForge::new();
    let kinds: Vec<&str> = plan.kinds.iter().map(|k| k.name.as_str()).collect();
    let options = pass_options(&kinds);
    let mut records = Records::new();
    records.insert(
        RecordKey::Hosted(VERIFY_RECORD.into()),
        Stored {
            version: "v1".into(),
            body: record_body("n", false),
        },
    );
    let refused = may_turn_on_dispatch(&records, &options, &*forge).unwrap_err();
    assert!(refused.contains("failed"), "{refused}");
}

/// A `github.toml` whose caps come only from `caps.hosted_jobs`: no `caps.fan_out` is written,
/// so only the job budget gives the plan a fan file.
const BUDGET_HOSTED: &str = r#"
schema = 1
release_source = "https://example.com/owner/repo/releases"
trigger_kind = "implement"
[switches]
dispatch = true
[caps]
hosted_jobs = 20
[tokens]
project = "PROJECT_TOKEN"
project_repository = "PROJECT_REPOSITORY"
actions = "job"
agent = "AGENT_TOKEN"
"#;

#[test]
fn verify_under_the_job_budget_checks_every_file_set_up_writes_and_the_pass_expects() {
    let fixture = host_is_project().with_hosted(BUDGET_HOSTED);
    let plan = fixture.build_with_budget().unwrap();
    let kinds: Vec<String> = plan.kinds.iter().map(|k| k.name.clone()).collect();
    // The fan cap the pass reads under the budget.
    let fan_out = bongos_hosted_model::budget::derive(&fixture.hosted, &kinds)
        .fan_out
        .number;
    assert!(fan_out > 0);
    assert_eq!(plan.caps.fan_out, fan_out);
    // The generator writes the fan file from the same plan.
    let files = host_files(&plan);
    let fan = bongos_hosted_model::generate::fan_file();
    assert!(files.contains_key(&fan));
    let record = run_checks(
        &input(plan.clone(), "n"),
        &mut Checks::default(),
        &reader(files.clone()),
    );
    assert!(record.passed, "{:?}", record.checks);
    for path in verify_paths(&kinds, fan_out) {
        assert!(record.hashes.contains_key(&path), "{path} not verified");
        assert!(record.contents.contains_key(&path), "{path} not hashed");
    }
    assert!(!files[&fan].contains("max-parallel"));
    assert!(!crate::github_words::fan_file_pending(&plan, &files[&fan]));
    // Without the budget the same settings give another fan file (one with `max-parallel`):
    // both sides take the setting.
    let unbudgeted = fixture.build().unwrap();
    assert_ne!(host_files(&unbudgeted)[&fan], files[&fan]);
}

#[test]
fn a_fan_file_with_another_body_is_pending() {
    let fixture = host_is_project().with_hosted(BUDGET_HOSTED);
    let plan = fixture.build_with_budget().unwrap();
    let fan = bongos_hosted_model::generate::fan_file();
    let body = "name: another body\n";
    let other = format!(
        "# Generated by bongos.\n{}{}\n{body}",
        bongos_hosted_model::generate::HASH_MARKER,
        content_hash(body)
    );
    assert!(!other.contains("max-parallel"));
    assert_ne!(host_files(&plan)[&fan], other);
    assert!(crate::github_words::fan_file_pending(&plan, &other));
}

#[test]
fn stale_files_lists_an_unedited_older_body_and_not_an_edited_one() {
    let fixture = host_is_project().with_hosted(BUDGET_HOSTED);
    let plan = fixture.build_with_budget().unwrap();
    let files = host_files(&plan);
    let fan = bongos_hosted_model::generate::fan_file();
    let older = |body: &str| {
        format!(
            "# Generated by bongos.\n{}{}\n{body}",
            bongos_hosted_model::generate::HASH_MARKER,
            content_hash(body)
        )
    };
    let mut disk = files;
    assert!(crate::github_words::stale_files(&plan, |p| disk.get(p).cloned()).is_empty());
    disk.insert(fan.clone(), older("name: older body\n"));
    assert_eq!(
        crate::github_words::stale_files(&plan, |p| disk.get(p).cloned()),
        vec![fan.clone()]
    );
    // Edited by hand: the header hash no longer matches the body.
    disk.insert(
        fan.clone(),
        format!("{}# hand edit\n", older("name: older body\n")),
    );
    assert!(crate::github_words::stale_files(&plan, |p| disk.get(p).cloned()).is_empty());
    // Missing: skipped.
    disk.remove(&fan);
    assert!(crate::github_words::stale_files(&plan, |p| disk.get(p).cloned()).is_empty());
}

#[test]
fn verify_files_on_host_ignores_a_header_only_difference() {
    let plan = plan_solo();
    let files: Vec<GeneratedFile> = generate_checked(&plan, &options()).unwrap();
    let newer: Vec<GeneratedFile> = generate_checked(
        &plan,
        &GenerateOptions {
            definitions_commit: "b".repeat(40),
        },
    )
    .unwrap();
    assert_ne!(files[0].content, newer[0].content);
    let host = RepoRef::parse("owner/project").unwrap();
    let call = CallOptions::default();
    let forge = FakeForge::new();
    for file in &files {
        forge.push_file_view(Ok(FileContent {
            text: file.content.clone(),
            sha: "s".into(),
        }));
    }
    assert!(files_on_host(&*forge, &call, &host, "main", &newer).unwrap());
    // A hand edit still never counts as landed.
    let forge = FakeForge::new();
    forge.push_file_view(Ok(FileContent {
        text: files[0].content.replacen("name:", "name: edited", 1),
        sha: "s".into(),
    }));
    assert!(!files_on_host(&*forge, &call, &host, "main", &newer).unwrap());
}

#[test]
fn verify_a_token_that_clones_but_cannot_write_fails_its_push_check() {
    let plan = plan_private();
    let files = host_files(&plan);
    let mut checks = Checks::default();
    checks.unwritable.insert(
        "app".into(),
        "the token of APP_TOKEN cannot write: it lacks Contents: write".into(),
    );
    let record = run_checks(
        &input(plan.clone(), "n1"),
        &mut checks,
        &reader(files.clone()),
    );
    assert!(!record.passed);
    assert!(check(&record, "clone app").passed);
    let push = check(&record, "push app");
    assert!(!push.passed, "{push:?}");
    assert!(push.reason.contains("Contents: write"), "{push:?}");
    assert!(check(&record, "push actions-host").passed);

    // A repository that does not clone is not probed for writing.
    let mut checks = Checks::default();
    checks
        .unclonable
        .insert("app".into(), FailureReason::RepositoryUnavailable);
    let record = run_checks(&input(plan, "n2"), &mut checks, &reader(files));
    assert!(!check(&record, "clone app").passed);
    assert_eq!(checks.pushed, ["actions-host"]);
}

#[test]
fn verify_the_write_probe_names_the_permission_and_uses_the_default_token() {
    use bongos_forge::FakeForge;
    let plan = plan_private();
    let mut repository = repositories(&plan).remove(1);
    assert_eq!(repository.name, "app");
    repository.url = "https://github.com/acme/app.git".into();
    let env = |name: &str| (name == repository.token_variable).then(|| "secret-value".to_string());
    let forge = FakeForge::default();
    let ok = probe_push(&forge, &repository, &env);
    assert!(ok.is_ok(), "{ok:?}");
    // The call carried the repository's token, not another one.
    let calls = forge.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].method, "write_probe");
    assert!(calls[0].had_token);
    assert_eq!(calls[0].args, ["acme/app"]);
    forge.inject_method_failure("write_probe", ForgeError::Forbidden);
    let why = probe_push(&forge, &repository, &env).unwrap_err();
    assert!(why.contains("Contents: write"), "{why}");
    assert!(why.contains(&repository.token_variable), "{why}");
    assert!(!why.contains("secret-value"), "{why}");
    // An answer that says nothing about the token does not fail the check.
    forge.inject_method_failure("write_probe", ForgeError::Unsupported);
    assert!(probe_push(&forge, &repository, &env).is_ok());
    // A token not set, or a repository off GitHub, is not probed.
    assert!(probe_push(&forge, &repository, &|_| None).is_ok());
    repository.url = "/some/path".into();
    assert!(probe_push(&forge, &repository, &env).is_ok());
}

#[test]
fn verify_an_alert_token_without_issue_access_fails_its_check_naming_issues() {
    let plan = plan_solo();
    let files = host_files(&plan);
    let mut checks = Checks {
        alert_token: Some(VerifyCheck {
            name: CHECK_ALERT_TOKEN.into(),
            passed: false,
            reason: "the alert token ALERTS_TOKEN lacks the permission Issues: read and write"
                .into(),
        }),
        ..Checks::default()
    };
    let record = run_checks(
        &input(plan.clone(), "n1"),
        &mut checks,
        &reader(files.clone()),
    );
    assert!(!record.passed);
    let alert = check(&record, CHECK_ALERT_TOKEN);
    assert!(!alert.passed, "{alert:?}");
    assert!(alert.reason.contains("Issues: read and write"), "{alert:?}");

    // With alerts off there is no alert token check at all.
    let record = run_checks(&input(plan, "n2"), &mut Checks::default(), &reader(files));
    assert!(record.passed, "{:?}", record.checks);
    assert!(
        record
            .checks
            .iter()
            .all(|check| check.name != CHECK_ALERT_TOKEN),
        "{:?}",
        record.checks
    );
}

#[test]
fn verify_the_alert_token_probe_names_the_missing_permission() {
    use bongos_forge::TokenScope;
    use bongos_hosted_model::Alerts;
    let alert_repo = RepoRef::parse("owner/alerts").unwrap();
    let alerts = Alerts::on_for_tests("owner/alerts");
    let env = |name: &str| (name == "ALERTS_TOKEN").then(|| "alert-secret".to_string());
    let forge = FakeForge::default();

    // Alerts off: no check, no call.
    assert_eq!(probe_alert_token(&forge, &Alerts::default(), &env), None);
    assert!(forge.calls().is_empty());

    // The reason of a failed alert token check.
    let failed = |check: Option<VerifyCheck>| {
        let check = check.expect("a check with alerts on");
        assert_eq!(check.name, CHECK_ALERT_TOKEN);
        assert!(!check.passed, "{check:?}");
        check.reason
    };

    // No issue access on the alert repository.
    forge.set_token_scope(&alert_repo, TokenScope::default());
    let why = failed(probe_alert_token(&forge, &alerts, &env));
    assert!(why.contains("Issues: read and write"), "{why}");
    assert!(why.contains("ALERTS_TOKEN"), "{why}");
    assert!(!why.contains("alert-secret"), "{why}");
    let calls = forge.calls();
    assert_eq!(calls.last().unwrap().method, "token_probe");
    assert!(calls.last().unwrap().had_token);
    assert_eq!(calls.last().unwrap().args, ["owner/alerts"]);

    // A token that can do more than manage issues fails too.
    forge.set_token_scope(
        &alert_repo,
        TokenScope {
            issues: true,
            contents_write: true,
            ..TokenScope::default()
        },
    );
    let why = failed(probe_alert_token(&forge, &alerts, &env));
    assert!(why.contains("contents write"), "{why}");

    // Issues only passes.
    forge.set_token_scope(
        &alert_repo,
        TokenScope {
            issues: true,
            ..TokenScope::default()
        },
    );
    let ok = probe_alert_token(&forge, &alerts, &env).unwrap();
    assert!(ok.passed, "{ok:?}");

    // A host that refuses the token outright names the permission as well.
    forge.inject_method_failure("token_probe", ForgeError::Forbidden);
    let why = failed(probe_alert_token(&forge, &alerts, &env));
    assert!(why.contains("Issues: read and write"), "{why}");

    // An unusable configuration fails, naming what is missing.
    let unset = failed(probe_alert_token(&forge, &alerts, &|_| None));
    assert!(unset.contains("ALERTS_TOKEN is not set"), "{unset}");
    let unnamed = Alerts {
        token: None,
        ..alerts.clone()
    };
    let why = failed(probe_alert_token(&forge, &unnamed, &env));
    assert!(why.contains("[alerts] token"), "{why}");
    let bad = Alerts {
        issue_repository: Some("not a slug".into()),
        ..alerts
    };
    let why = failed(probe_alert_token(&forge, &bad, &env));
    assert!(why.contains("owner/name"), "{why}");
}

#[test]
fn verify_the_alert_hook_runs_before_the_record_and_its_lines_are_logged() {
    let plan = plan_solo();
    let store = Store::default();
    let mut lines = Vec::new();
    let mut seen = Vec::new();
    let code = run_verify_job_with(
        &input(plan, "n9"),
        &mut Checks::default(),
        &reader(BTreeMap::new()),
        &store,
        &mut |record| {
            seen.push((record.passed, store.swaps.get(), store.verify().is_some()));
            vec!["alerts: opened".to_string()]
        },
        &mut |line| lines.push(line.to_string()),
    );
    assert_eq!(code, EXIT_FAILED);
    assert_eq!(seen, vec![(false, 0, false)]);
    assert_eq!(store.swaps.get(), 1);
    assert!(
        lines.iter().any(|line| line.contains("alerts: opened")),
        "{lines:?}"
    );
    assert!(lines.last().unwrap().contains("written for nonce n9"));
}

#[test]
fn verify_a_hook_that_reports_failure_does_not_change_the_exit_code() {
    let plan = plan_solo();
    let files = host_files(&plan);
    let store = Store::default();
    let mut lines = Vec::new();
    let code = run_verify_job_with(
        &input(plan, "n"),
        &mut Checks::default(),
        &reader(files),
        &store,
        &mut |_| vec!["alerts: the alert repository is unreachable: offline".to_string()],
        &mut |line| lines.push(line.to_string()),
    );
    assert_eq!(code, EXIT_PASSED);
    assert_eq!(store.swaps.get(), 1);
    assert!(
        lines.iter().any(|line| line.contains("unreachable")),
        "{lines:?}"
    );
}

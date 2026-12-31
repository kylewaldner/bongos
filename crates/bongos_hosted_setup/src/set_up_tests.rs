//! The verify after the headless set up, over the same local repositories as the apply tests.
//! Every wait runs on a fake clock that only moves when the code sleeps; no test reads the wall
//! clock or the network.

use std::cell::Cell;
use std::sync::Mutex;
use std::time::Duration;

use bongos_forge::{
    ActionsPermissions, EnvironmentInfo, ForgeError, RepoRef, SelectedActions, WorkflowInfo,
    WorkflowState,
};
use bongos_hosted::dispatch::VerifyRecord;
use bongos_hosted::job::JobClock;
use bongos_hosted::offline::{HostedRule, OfflineInput, Origin, RULES, refusals_with};
use bongos_hosted::set_up::{Outcome, Proposal, Refusal, Report, Step, Writes, propose_with};
use bongos_hosted::verify_wait::{VerifyKind, VerifyTimes};
use bongos_hosted_model::generate::{FileTarget, content_hash};
use bongos_hosted_model::plan::fixtures::{host_is_project, private_with_host};
use bongos_hosted_model::requirements::{Kind, Presence, Requirement};

use crate::apply::{ApplyOutput, ApplyRequest, apply_plan_with};
use crate::apply_tests::{HOST, PROJECT, PROJECT_ID, TestWrites, World, clock, has_line, now};
use crate::plan::PlanVerb;
use crate::set_up::{PolicyInput, SetUpVerify, VerifyStep, run_verify, verify_after_apply};

/// A clock that only moves when the code under test sleeps.
pub(crate) struct StepClock {
    now: Mutex<Duration>,
    sleeps: Mutex<u32>,
}

impl StepClock {
    pub(crate) fn new() -> Self {
        Self {
            now: Mutex::new(Duration::ZERO),
            sleeps: Mutex::new(0),
        }
    }

    fn elapsed(&self) -> Duration {
        *self.now.lock().unwrap()
    }

    fn sleeps(&self) -> u32 {
        *self.sleeps.lock().unwrap()
    }
}

impl JobClock for StepClock {
    fn now(&self) -> Duration {
        self.elapsed()
    }

    fn sleep(&self, duration: Duration) {
        *self.sleeps.lock().unwrap() += 1;
        *self.now.lock().unwrap() += duration;
    }
}

pub(crate) fn times() -> VerifyTimes {
    VerifyTimes::from_seconds(60, 120, 10)
}

type Read<'a> = &'a mut dyn FnMut() -> Result<Option<String>, String>;

pub(crate) fn ready(world: &World) {
    world.hub.fake.default_workflow_dispatch(Ok(()));
}

pub(crate) const ALL_SECRETS: [&str; 9] = [
    "AGENT_TOKEN",
    "APP_TOKEN",
    "APP_READ_TOKEN",
    "PROJECT_TOKEN",
    "PROJECT_REPOSITORY",
    "ACTIONS_TOKEN",
    "WAKE_TOKEN",
    "HOST_TOKEN",
    "DEPLOY_TOKEN",
];

/// A world in which every read the requirements make answers well, so that nothing but the
/// verify decides whether the apply is done.
pub(crate) fn green(separate: bool) -> World {
    let world = if separate {
        World::with(
            &private_with_host(),
            &[(PROJECT, "main"), (HOST, "trunk"), ("owner/app", "main")],
        )
    } else {
        World::with(
            &host_is_project(),
            &[(PROJECT, "main"), ("owner/app", "main")],
        )
    };
    let fake = &world.hub.fake;
    fake.default_secret_names(Ok(ALL_SECRETS
        .iter()
        .map(|name| name.to_string())
        .collect()));
    fake.default_workflow_view(Ok(WorkflowInfo {
        id: 1,
        path: ".github/workflows/lane.yml".into(),
        state: WorkflowState::Enabled,
    }));
    fake.set_environment_view(EnvironmentInfo {
        exists: true,
        wait_timer: Some(5),
    });
    fake.set_branch_required_checks(vec!["ci".into()]);
    fake.set_branch_rules(Vec::new());
    fake.set_actions_permissions(ActionsPermissions {
        enabled: true,
        allowed_actions: Some("all".into()),
    });
    fake.set_selected_actions(SelectedActions {
        github_owned_allowed: false,
        verified_allowed: false,
        patterns_allowed: Vec::new(),
    });
    fake.set_organization_secret_names(Vec::new());
    world
}

/// The apply with the verify after it, with `writes` for the git writes.
fn apply_verifying(
    world: &World,
    line: &str,
    no_wait: bool,
    nonce: &str,
    step: &StepClock,
    read: Read<'_>,
    writes: &dyn Fn(&Proposal) -> Box<dyn Writes>,
) -> ApplyOutput {
    let hub = &world.hub;
    let root = world.keys.root.key_id().to_string();
    let approval = world.keys.approval();
    let mut verify = SetUpVerify {
        times: times(),
        nonce: nonce.to_string(),
        no_wait,
        clock: step,
        read_record: read,
        rules: RULES,
    };
    apply_plan_with(
        &ApplyRequest {
            verb: PlanVerb::SetUp,
            project_id: PROJECT_ID,
            line: Some(line),
            input: &world.input,
            forge: hub.forge(),
            writes_for: writes,
            clock: &clock(),
            limits: Default::default(),
            list_workflows: &|repo| hub.list(repo),
            env: &*world.env,
            trusted: &world.keys.trusted,
            pinned_root: Some(&root),
            approval: &approval,
            now: now(),
        },
        Some(&mut verify),
    )
}

pub(crate) fn real_writes(world: &World) -> Box<dyn Fn(&Proposal) -> Box<dyn Writes>> {
    let hub = world.hub.clone();
    Box::new(move |_| {
        Box::new(TestWrites {
            inner: hub.writes(),
            fail_land: false,
        })
    })
}

pub(crate) fn verifying(
    world: &World,
    no_wait: bool,
    nonce: &str,
    read: Read<'_>,
) -> (ApplyOutput, StepClock) {
    ready(world);
    let clock = StepClock::new();
    let line = world.line(PlanVerb::SetUp);
    let output = apply_verifying(
        world,
        &line,
        no_wait,
        nonce,
        &clock,
        read,
        &real_writes(world),
    );
    (output, clock)
}

/// The generated files bound for the host: `(path, text)`.
pub(crate) fn host_files(world: &World) -> Vec<(String, String)> {
    world
        .plan(PlanVerb::SetUp)
        .proposal
        .files
        .into_iter()
        .filter(|file| file.target == FileTarget::WorkflowHost)
        .map(|file| (file.path, file.content))
        .collect()
}

/// A `hosted/verify` body: `nonce` verified `files`.
pub(crate) fn record(nonce: &str, passed: bool, files: &[(String, String)]) -> String {
    toml::to_string(&VerifyRecord {
        nonce: nonce.into(),
        passed,
        contents: files
            .iter()
            .map(|(path, text)| (path.clone(), content_hash(text)))
            .collect(),
        ..VerifyRecord::default()
    })
    .unwrap()
}

/// The nonces `bongos-verify.yml` was dispatched with so far.
pub(crate) fn dispatched(world: &World) -> Vec<String> {
    world
        .hub
        .fake
        .calls()
        .into_iter()
        .filter(|call| call.method == "workflow_dispatch")
        .filter_map(|call| {
            call.args
                .iter()
                .find_map(|arg| arg.strip_prefix("nonce=").map(str::to_string))
        })
        .collect()
}

/// The last line of the verify: the requirement lines follow it.
fn last(output: &ApplyOutput) -> &str {
    output
        .stdout
        .iter()
        .rev()
        .find(|line| line.starts_with("verify:"))
        .map(String::as_str)
        .unwrap_or("")
}

#[test]
fn an_open_pull_request_is_pending_and_exits_5() {
    let world = green(true);
    let reads = Cell::new(0u32);
    let mut read = || {
        reads.set(reads.get() + 1);
        Ok(None)
    };
    let (output, clock) = verifying(&world, false, "n-open", &mut read);
    assert!(output.stderr.is_empty(), "{output:?}");
    assert!(has_line(&output, "pull request #1: "), "{output:?}");
    assert!(
        has_line(&output, "disable bongos-dispatch.yml: PENDING"),
        "{output:?}"
    );
    assert!(has_line(&output, "verify: NOT STARTED"), "{output:?}");
    assert_eq!(output.code, 5, "{output:?}");
    // The files cannot be on the default branch while the pull request is open: no wait, no
    // dispatch, no read of the record.
    assert!(dispatched(&world).is_empty());
    assert_eq!(clock.sleeps(), 0);
    assert_eq!(reads.get(), 0);
}

#[test]
fn after_a_fake_merge_the_rerun_disables_and_verifies() {
    let world = green(true);
    let mut none = || Ok(None);
    let (first, _) = verifying(&world, false, "n-first", &mut none);
    assert_eq!(first.code, 5, "{first:?}");
    assert_eq!(world.hub.count("pr_open"), 1);

    world.hub.merge(HOST);

    // The job that the rerun's dispatch starts answers with the nonce it was given.
    let files = host_files(&world);
    let mut read = || {
        Ok(dispatched(&world)
            .last()
            .map(|nonce| record(nonce, true, &files)))
    };
    let (second, _) = verifying(&world, false, "n-second", &mut read);
    assert!(second.stderr.is_empty(), "{second:?}");
    assert!(
        has_line(&second, "disable bongos-dispatch.yml: disabled"),
        "{second:?}"
    );
    assert!(has_line(&second, "verify: passed"), "{second:?}");
    assert!(!has_line(&second, "requirement "), "{second:?}");
    assert_eq!(dispatched(&world), ["n-second"]);
    assert_eq!(second.code, 0, "{second:?}");
}

#[test]
fn a_verify_that_times_out_on_the_fake_clock_is_pending() {
    let world = green(false);
    let mut read = || Ok(None);
    let (output, clock) = verifying(&world, false, "n-late", &mut read);
    assert_eq!(
        last(&output),
        "verify: PENDING, dispatched with nonce n-late; the verify job is still running; github: status and github: switch accept the record when it lands"
    );
    assert_eq!(output.code, 5, "{output:?}");
    let limit = times().verify_limit;
    assert!(clock.elapsed() >= limit);
    assert!(clock.elapsed() < limit + times().verify_poll * 2);
}

#[test]
fn the_wait_for_the_record_follows_the_plans_verify_minutes() {
    let world = green(false);
    // Land the files on the host first, so that the verify has files to wait for.
    let mut none = || Ok(None);
    verifying(&world, true, "n-first", &mut none);
    let files = host_files(&world);
    let mut plan = world.input.plan.clone();
    plan.as_mut().unwrap().timing.verify_minutes = 90;
    let offline = OfflineInput {
        plan: &plan,
        ..world.input.offline()
    };
    let clock = StepClock::new();
    // The record lands at 75 minutes: past the default 60, within the 90 minutes and the margin.
    let landing = Duration::from_secs(75 * 60);
    let body = record("n-long", true, &files);
    let mut read = || Ok((clock.elapsed() >= landing).then(|| body.clone()));
    let outcome = run_verify(
        world.hub.forge(),
        &world.input.call,
        &RepoRef::parse(PROJECT).unwrap(),
        &world.plan(PlanVerb::SetUp).proposal.files,
        false,
        &offline,
        &mut SetUpVerify {
            times: VerifyTimes::from_settings(60, None, 10),
            nonce: "n-long".into(),
            no_wait: false,
            clock: &clock,
            read_record: &mut read,
            rules: RULES,
        },
    );
    assert_eq!(
        outcome.kind,
        VerifyKind::Verified { passed: true },
        "{outcome:?}"
    );
    assert!(
        outcome
            .lines
            .iter()
            .any(|line| line.starts_with("verify: passed")),
        "{outcome:?}"
    );
    assert!(clock.elapsed() >= landing);
}

#[test]
fn another_nonces_record_is_ignored() {
    let world = green(false);
    let files = host_files(&world);
    // A stale record of an earlier verify of other files, under another nonce.
    let stale = record("theirs", true, &[("other.yml".into(), "x\n".into())]);
    let mut read = || Ok(Some(stale.clone()));
    let (output, _) = verifying(&world, false, "mine", &mut read);
    assert!(!has_line(&output, "verify: passed"), "{output:?}");
    assert_eq!(
        last(&output),
        "verify: PENDING, dispatched with nonce mine; the verify job is still running; github: status and github: switch accept the record when it lands"
    );
    assert_eq!(output.code, 5, "{output:?}");

    // A second wait of the same files, over the same store, takes only its own nonce's record.
    let forge = world.hub.forge();
    let call = world.input.call.clone();
    let host = RepoRef::parse(PROJECT).unwrap();
    let proposal_files = world.plan(PlanVerb::SetUp).proposal.files;
    let body = record("wait-a", true, &files);
    let wait = |nonce: &str| {
        let clock = StepClock::new();
        let mut read = || Ok(Some(body.clone()));
        let times = times();
        // The record shortcut would answer for the files themselves; ask the wait directly.
        let outcome = bongos_hosted::verify_wait::after_set_up_outcome(
            forge,
            &call,
            &host,
            &proposal_files,
            &mut read,
            &clock,
            &bongos_hosted::verify_wait::WaitOptions {
                times: &times,
                nonce,
                no_wait: false,
            },
        );
        (outcome, clock.sleeps())
    };
    let (a, a_sleeps) = wait("wait-a");
    let (b, _) = wait("wait-b");
    assert_eq!(a.kind, VerifyKind::Verified { passed: true });
    assert_eq!(a_sleeps, 0);
    assert_eq!(b.kind, VerifyKind::Pending);
    assert_eq!(
        b.lines.last().map(String::as_str),
        Some(
            "verify: PENDING, dispatched with nonce wait-b; the verify job is still running; github: status and github: switch accept the record when it lands"
        )
    );
}

#[test]
fn no_wait_dispatches_and_returns() {
    let world = green(false);
    let mut read = || -> Result<Option<String>, String> { panic!("no record is read") };
    let (output, clock) = verifying(&world, true, "n-now", &mut read);
    assert_eq!(dispatched(&world), ["n-now"]);
    assert_eq!(
        last(&output),
        "verify: PENDING, dispatched with nonce n-now; the verify job is still running; github: status and github: switch accept the record when it lands"
    );
    assert_eq!(output.code, 5, "{output:?}");
    assert_eq!(clock.sleeps(), 0);
}

#[test]
fn a_forbidden_environment_put_does_not_stop_the_verify_when_the_environment_exists() {
    let world = green(false);
    world
        .hub
        .fail("environment_put", bongos_forge::ForgeError::Forbidden);
    let mut read = || -> Result<Option<String>, String> { panic!("no record is read") };
    let (output, _) = verifying(&world, true, "n-admin", &mut read);
    assert!(!has_line(&output, "verify: NOT STARTED"), "{output:?}");
    assert!(
        !has_line(&output, "timer environment: FAILED"),
        "{output:?}"
    );
    assert_eq!(dispatched(&world), ["n-admin"]);
    assert_eq!(world.hub.count("environment_put"), 0);
}

#[test]
fn a_requirement_that_fails_after_writing_exits_1_after_the_whole_report() {
    let world = green(false);
    ready(&world);
    // The landing silently drops a workflow file, so the file is missing afterwards.
    struct Dropping(TestWrites);
    impl Writes for Dropping {
        fn push_branch(
            &self,
            repo: &RepoRef,
            base: &str,
            branch: &str,
            files: &[bongos_hosted_model::generate::GeneratedFile],
            message: &str,
        ) -> Result<(), String> {
            self.0.push_branch(repo, base, branch, files, message)
        }
        fn land(
            &self,
            files: &[bongos_hosted_model::generate::GeneratedFile],
            message: &str,
        ) -> Result<(), String> {
            self.land_removing(files, &[], message)
        }
        fn land_removing(
            &self,
            files: &[bongos_hosted_model::generate::GeneratedFile],
            removals: &[String],
            message: &str,
        ) -> Result<(), String> {
            let kept: Vec<_> = files
                .iter()
                .filter(|file| !file.path.ends_with("bongos-verify.yml"))
                .cloned()
                .collect();
            self.0.land_removing(&kept, removals, message)
        }
        fn push_branch_removing(
            &self,
            repo: &RepoRef,
            base: &str,
            branch: &str,
            files: &[bongos_hosted_model::generate::GeneratedFile],
            removals: &[String],
            message: &str,
        ) -> Result<(), String> {
            self.0
                .push_branch_removing(repo, base, branch, files, removals, message)
        }
    }
    let hub = world.hub.clone();
    let writes = move |_: &Proposal| -> Box<dyn Writes> {
        Box::new(Dropping(TestWrites {
            inner: hub.writes(),
            fail_land: false,
        }))
    };
    let clock = StepClock::new();
    let mut read = || -> Result<Option<String>, String> { panic!("no record is read") };
    let line = world.line(PlanVerb::SetUp);
    let output = apply_verifying(&world, &line, false, "n-fail", &clock, &mut read, &writes);
    // The report is whole and before the failure, and nothing waited for a verify.
    assert_eq!(
        output.stdout[0],
        "proof: weaker (paired from another machine)"
    );
    assert!(has_line(&output, "land workflow files: "), "{output:?}");
    assert!(has_line(&output, "requirement missing: "), "{output:?}");
    assert!(has_line(&output, "verify: NOT STARTED"), "{output:?}");
    assert!(dispatched(&world).is_empty());
    assert_eq!(clock.sleeps(), 0);
    assert_eq!(output.code, 1, "{output:?}");
}

#[test]
fn a_dispatch_that_fails_for_good_exits_1() {
    let world = green(false);
    world
        .hub
        .fail("workflow_dispatch", ForgeError::Other("HTTP 422".into()));
    let mut read = || Ok(None);
    let (output, clock) = verifying(&world, false, "n-422", &mut read);
    assert!(
        output
            .stdout
            .iter()
            .any(|line| line
                .starts_with("verify: FAILED, bongos-verify.yml could not be dispatched")),
        "{output:?}"
    );
    assert!(!has_line(&output, "verify: PENDING"), "{output:?}");
    assert_eq!(output.code, 1, "{output:?}");
    assert_eq!(clock.sleeps(), 0);
}

#[test]
fn the_verify_lines_are_scrubbed() {
    const TOKEN: &str = "ghp_Zx9SECRETvalue0123456789";
    let mut world = green(false);
    world.env = Box::new(|name| (name == "APP_TOKEN").then(|| TOKEN.to_string()));
    world.hub.fail(
        "workflow_dispatch",
        ForgeError::Other(format!("denied for the token {TOKEN}")),
    );
    let mut read = || Ok(None);
    let (output, _) = verifying(&world, false, "n-secret", &mut read);
    let text = output.stdout.join("\n");
    assert!(
        has_line(
            &output,
            "verify: FAILED, bongos-verify.yml could not be dispatched"
        ),
        "{text}"
    );
    assert!(!text.contains(TOKEN), "{text}");
    assert!(text.contains(bongos_hosted::scrub::SECRET), "{text}");
}

#[test]
fn a_record_read_that_fails_is_retried_then_pending() {
    let world = green(false);
    let reads = Cell::new(0u32);
    let mut read = || {
        reads.set(reads.get() + 1);
        Err("offline".to_string())
    };
    let (output, clock) = verifying(&world, false, "n-read", &mut read);
    // Once per poll until the limit, the shortcut's read before the dispatch besides.
    let polls = times().verify_limit.as_secs() / times().verify_poll.as_secs();
    assert!(u64::from(reads.get()) > polls, "{}", reads.get());
    assert_eq!(
        last(&output),
        "verify: PENDING, dispatched with nonce n-read; the verify job is still running; github: status and github: switch accept the record when it lands"
    );
    assert_eq!(output.code, 5, "{output:?}");
    assert!(clock.elapsed() >= times().verify_limit);
}

#[test]
fn a_host_read_that_keeps_failing_exits_1_after_a_bounded_retry() {
    let world = green(false);
    // The apply itself reads the host, so only the wait's own reads fail: after the writes.
    let mut none = || Ok(None);
    let (first, _) = verifying(&world, true, "n-seed", &mut none);
    assert_eq!(first.code, 5, "{first:?}");
    let files = world.plan(PlanVerb::SetUp).proposal.files;
    world.hub.fail("repo_view", ForgeError::Offline);
    let clock = StepClock::new();
    let forge = world.hub.forge();
    let host = RepoRef::parse(PROJECT).unwrap();
    let mut read = || -> Result<Option<String>, String> { panic!("no record is read") };
    let outcome = run_verify(
        forge,
        &world.input.call,
        &host,
        &files,
        false,
        &world.input.offline(),
        &mut SetUpVerify {
            times: times(),
            nonce: "n-down".into(),
            no_wait: false,
            clock: &clock,
            read_record: &mut read,
            rules: RULES,
        },
    );
    assert_eq!(outcome.kind, VerifyKind::Failed);
    assert!(outcome.lines[0].starts_with("verify: FAILED, reading the default branch"));
    assert_eq!(crate::verify::exit_class(outcome.kind).code(), 1);
    // Bounded: a few tries with a backoff, not the whole wait.
    assert!(
        clock.sleeps() >= 1 && clock.sleeps() < 5,
        "{}",
        clock.sleeps()
    );
}

#[test]
fn a_rerun_finds_the_record_of_the_files_on_the_host() {
    let world = green(false);
    // The first child dispatched and went away.
    let mut none = || Ok(None);
    let (first, _) = verifying(&world, true, "n-crashed", &mut none);
    assert_eq!(dispatched(&world), ["n-crashed"]);
    assert_eq!(first.code, 5, "{first:?}");

    // The job finished meanwhile; the rerun does not know the nonce. The record verified the
    // files the host holds now: it is reported, but it is not the answer, so the rerun dispatches
    // its own verify and, with no record of its nonce, ends pending.
    let files = host_files(&world);
    let body = record("n-crashed", true, &files);
    let mut read = || Ok(Some(body.clone()));
    let (second, _) = verifying(&world, false, "n-rerun", &mut read);
    assert!(
        has_line(
            &second,
            "last verify of these files: passed (nonce n-crashed)"
        ),
        "{second:?}"
    );
    assert_eq!(dispatched(&world), ["n-crashed", "n-rerun"]);
    assert_eq!(
        last(&second),
        "verify: PENDING, dispatched with nonce n-rerun; the verify job is still running; github: status and github: switch accept the record when it lands"
    );
    assert_eq!(second.code, 5, "{second:?}");

    // A record of changed files is not even reported.
    let stale = record(
        "n-crashed",
        true,
        &[(files[0].0.clone(), "changed\n".into())],
    );
    let mut read = || Ok(Some(stale.clone()));
    let (third, _) = verifying(&world, false, "n-again", &mut read);
    assert_eq!(dispatched(&world), ["n-crashed", "n-rerun", "n-again"]);
    assert!(!has_line(&third, "last verify of these files"), "{third:?}");
    assert_eq!(
        last(&third),
        "verify: PENDING, dispatched with nonce n-again; the verify job is still running; github: status and github: switch accept the record when it lands"
    );
}

#[test]
fn a_regenerate_starts_no_verify() {
    let world = green(false);
    ready(&world);
    let line = world.line(PlanVerb::SetUp);
    let mut none = || Ok(None);
    let applied = apply_verifying(
        &world,
        &line,
        true,
        "n-set-up",
        &StepClock::new(),
        &mut none,
        &real_writes(&world),
    );
    assert_eq!(dispatched(&world), ["n-set-up"], "{applied:?}");

    // The regeneration is handed a verify too, and takes no part in it.
    let line = world.line(PlanVerb::Regenerate);
    let root = world.keys.root.key_id().to_string();
    let approval = world.keys.approval();
    let hub = &world.hub;
    let writes = real_writes(&world);
    let step = StepClock::new();
    let mut read = || -> Result<Option<String>, String> { panic!("no record is read") };
    let mut verify = SetUpVerify {
        times: times(),
        nonce: "n-regenerate".into(),
        no_wait: false,
        clock: &step,
        read_record: &mut read,
        rules: RULES,
    };
    let output = apply_plan_with(
        &ApplyRequest {
            verb: PlanVerb::Regenerate,
            project_id: PROJECT_ID,
            line: Some(&line),
            input: &world.input,
            forge: hub.forge(),
            writes_for: &*writes,
            clock: &clock(),
            limits: Default::default(),
            list_workflows: &|repo| hub.list(repo),
            env: &*world.env,
            trusted: &world.keys.trusted,
            pinned_root: Some(&root),
            approval: &approval,
            now: now(),
        },
        Some(&mut verify),
    );
    assert!(!has_line(&output, "verify:"), "{output:?}");
    assert_eq!(dispatched(&world), ["n-set-up"]);
    assert_eq!(step.sleeps(), 0);
}

/// The verify over `offline` with a forge that answers nothing and records every call.
fn verify_offline(
    offline: &OfflineInput<'_>,
    rules: &[HostedRule],
) -> (bongos_hosted::verify_wait::VerifyOutcome, Vec<String>) {
    let forge = bongos_forge::FakeForge::new();
    let clock = StepClock::new();
    let mut read = || -> Result<Option<String>, String> { panic!("no record is read") };
    let outcome = run_verify(
        &*forge,
        &bongos_forge::CallOptions::default(),
        &RepoRef::parse(PROJECT).unwrap(),
        &[],
        false,
        offline,
        &mut SetUpVerify {
            times: times(),
            nonce: "n-offline".into(),
            no_wait: false,
            clock: &clock,
            read_record: &mut read,
            rules,
        },
    );
    assert_eq!(clock.sleeps(), 0);
    let calls = forge
        .calls()
        .into_iter()
        .map(|call| call.method.to_string())
        .collect();
    (outcome, calls)
}

#[test]
fn verify_refuses_offline_before_any_forge_call() {
    let world = green(false);
    let offline = OfflineInput {
        local_authority: true,
        origin: Origin::NotGiven,
        ..world.input.offline()
    };
    let (outcome, calls) = verify_offline(&offline, RULES);
    assert!(calls.is_empty(), "{calls:?}");
    assert_eq!(outcome.kind, VerifyKind::Refused);
    assert_eq!(
        outcome.lines,
        [format!("verify: REFUSED, {}", Refusal::LocalAuthority)]
    );
    assert_eq!(crate::verify::exit_class(outcome.kind).code(), 1);
}

fn test_rule(_: &OfflineInput<'_>) -> Vec<Refusal> {
    vec![Refusal::UnknownRepository(
        "the test rule's repository".into(),
    )]
}

#[test]
fn a_rule_added_to_the_list_shows_in_set_up_verify_and_refusals() {
    let world = green(true);
    let mut rules = RULES.to_vec();
    rules.push(HostedRule {
        name: "test-rule",
        check: test_rule,
    });
    let expected = Refusal::UnknownRepository("the test rule's repository".into());

    assert!(propose_with(RULES, &world.input).is_ok());
    assert_eq!(propose_with(&rules, &world.input), Err(expected.clone()));

    assert_eq!(
        refusals_with(&rules, &world.input.offline()),
        std::slice::from_ref(&expected)
    );

    let (outcome, calls) = verify_offline(&world.input.offline(), &rules);
    assert!(calls.is_empty(), "{calls:?}");
    assert_eq!(outcome.kind, VerifyKind::Refused);
    assert_eq!(outcome.lines, [format!("verify: REFUSED, {expected}")]);
}

fn requirement(kind: Kind, presence: Presence) -> Requirement {
    Requirement {
        kind,
        name: "policy-test".into(),
        purpose: "a requirement for the policy tests".into(),
        scope: "none".into(),
        location: "somewhere".into(),
        presence,
        nodes: Vec::new(),
        notes: Vec::new(),
        gate: None,
    }
}

fn failed_report() -> Report {
    Report {
        steps: vec![Step {
            name: "a step".into(),
            outcome: Outcome::Failed("it failed".into()),
        }],
        ..Report::default()
    }
}

/// The policy over `report`, `open_pr` and `requirements`, with a verify that reads no record.
/// Returns the step and the methods the forge was called with.
fn policy(
    offline: Option<OfflineInput<'_>>,
    report: &Report,
    open_pr: bool,
    requirements: &[Requirement],
    ask: bool,
) -> (VerifyStep, Vec<String>) {
    let world = green(true);
    let proposal = world.plan(PlanVerb::SetUp).proposal;
    let forge = bongos_forge::FakeForge::new();
    let clock = StepClock::new();
    let mut read = || -> Result<Option<String>, String> { panic!("no record is read") };
    let mut verify = SetUpVerify {
        times: times(),
        nonce: "n-policy".into(),
        no_wait: false,
        clock: &clock,
        read_record: &mut read,
        rules: RULES,
    };
    let offline = offline.unwrap_or_else(|| world.input.offline());
    let step = verify_after_apply(
        &*forge,
        &bongos_forge::CallOptions::default(),
        &proposal,
        &PolicyInput {
            report,
            open_pr,
            requirements,
            offline: &offline,
        },
        ask.then_some(&mut verify),
    );
    assert_eq!(clock.sleeps(), 0);
    let calls = forge
        .calls()
        .into_iter()
        .map(|call| call.method.to_string())
        .collect();
    (step, calls)
}

#[test]
fn no_verify_given_is_not_asked() {
    let (step, calls) = policy(None, &Report::default(), false, &[], false);
    assert_eq!(step, VerifyStep::NotAsked);
    assert!(calls.is_empty(), "{calls:?}");
}

#[test]
fn a_failed_step_skips_the_verify_and_dispatches_nothing() {
    let (step, calls) = policy(None, &failed_report(), false, &[], true);
    assert_eq!(step, VerifyStep::Skipped);
    assert!(calls.is_empty(), "{calls:?}");
}

#[test]
fn a_missing_requirement_skips_the_verify() {
    let missing = [requirement(Kind::Secret, Presence::Missing)];
    let (step, calls) = policy(None, &Report::default(), false, &missing, true);
    assert_eq!(step, VerifyStep::Skipped);
    assert!(calls.is_empty(), "{calls:?}");
}

#[test]
fn a_missing_workflow_file_the_open_pull_request_carries_does_not_skip() {
    let missing = [requirement(Kind::WorkflowFile, Presence::Missing)];
    let (step, _) = policy(None, &Report::default(), true, &missing, true);
    let VerifyStep::Ran(outcome) = step else {
        panic!("the verify did not run: {step:?}");
    };
    assert_eq!(outcome.kind, VerifyKind::NotStarted);
    assert_eq!(outcome.lines.len(), 1, "{outcome:?}");
    assert!(outcome.lines[0].starts_with("verify:"), "{outcome:?}");

    // Without the open pull request the same requirement skips.
    let (step, _) = policy(None, &Report::default(), false, &missing, true);
    assert_eq!(step, VerifyStep::Skipped);
}

#[test]
fn an_offline_refusal_ends_the_policy_before_any_forge_call() {
    let world = green(false);
    let offline = OfflineInput {
        local_authority: true,
        origin: Origin::NotGiven,
        ..world.input.offline()
    };
    let (step, calls) = policy(Some(offline), &Report::default(), false, &[], true);
    let VerifyStep::Ran(outcome) = step else {
        panic!("the verify did not run: {step:?}");
    };
    assert_eq!(outcome.kind, VerifyKind::Refused);
    assert!(calls.is_empty(), "{calls:?}");
}

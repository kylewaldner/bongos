//! The set up session over the same local repositories as the apply tests: the order of its
//! parts, a declined confirmation, and the headless front end's lines.

use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use bongos_forge::RepoRef;
use bongos_hosted::offline::RULES;
use bongos_hosted::set_up::Writes;
use bongos_hosted_model::generate::GeneratedFile;
use bongos_hosted_model::setup::{ExitClass, SetupListing};

use crate::apply_tests::{Hub, TestWrites, World, clock};
use crate::session::{
    Finished, HeadlessFrontEnd, Proposed, ReportPart, SetUpEnding, SetUpFrontEnd, SetUpSession,
    propose, pull_request_line,
};
use crate::set_up::{SetUpVerify, VerifyStep, skipped_line};
use crate::set_up_tests::{StepClock, dispatched, green, host_files, ready, record, times};

/// A front end that logs every call in order, delegates to the headless one, and answers
/// `confirm` with `answer`.
struct Recording<'a> {
    answer: bool,
    log: &'a Mutex<Vec<String>>,
    inner: HeadlessFrontEnd,
    /// What the world had seen when the applied part arrived: dispatches made so far.
    dispatched_at_applied: Mutex<Option<usize>>,
    /// The forge calls made when the applied part arrived.
    calls_at_applied: Mutex<Option<usize>>,
    hub: &'a Hub,
}

impl<'a> Recording<'a> {
    fn new(world: &'a World, log: &'a Mutex<Vec<String>>, answer: bool) -> Self {
        Self {
            answer,
            log,
            inner: HeadlessFrontEnd::new(),
            dispatched_at_applied: Mutex::new(None),
            calls_at_applied: Mutex::new(None),
            hub: &world.hub,
        }
    }
}

impl SetUpFrontEnd for Recording<'_> {
    fn confirm(&self, listing: &SetupListing) -> Pin<Box<dyn Future<Output = bool> + Send + '_>> {
        self.log.lock().unwrap().push("confirm".into());
        assert!(!listing.writes.is_empty());
        Box::pin(std::future::ready(self.answer))
    }

    fn progress(&self, _line: &str) {}

    fn report(&self, part: ReportPart<'_>) {
        let name = match &part {
            ReportPart::Applied(_) => {
                *self.dispatched_at_applied.lock().unwrap() =
                    Some(self.hub.count("workflow_dispatch"));
                *self.calls_at_applied.lock().unwrap() = Some(self.hub.forge().calls().len());
                "applied"
            }
            ReportPart::Finished(_) => "finished",
        };
        self.log.lock().unwrap().push(name.into());
        self.inner.report(part);
    }
}

/// Writes that count every call and write nothing.
#[derive(Default)]
struct CountingWrites(AtomicUsize);

impl Writes for CountingWrites {
    fn push_branch(
        &self,
        _repo: &RepoRef,
        _base: &str,
        _branch: &str,
        _files: &[GeneratedFile],
        _message: &str,
    ) -> Result<(), String> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err("counted".into())
    }

    fn land(&self, _files: &[GeneratedFile], _message: &str) -> Result<(), String> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err("counted".into())
    }

    fn push_branch_removing(
        &self,
        _repo: &RepoRef,
        _base: &str,
        _branch: &str,
        _files: &[GeneratedFile],
        _removals: &[String],
        _message: &str,
    ) -> Result<(), String> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err("counted".into())
    }

    fn land_removing(
        &self,
        _files: &[GeneratedFile],
        _removals: &[String],
        _message: &str,
    ) -> Result<(), String> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err("counted".into())
    }
}

fn proposed(world: &World) -> Proposed {
    match propose(&world.input, world.hub.forge()) {
        Ok(proposed) => proposed,
        Err(refusal) => panic!("a proposal: {refusal}"),
    }
}

fn finished(ending: SetUpEnding) -> Finished {
    match ending {
        SetUpEnding::Finished(finished) => finished,
        SetUpEnding::Declined => panic!("declined"),
    }
}

fn real_writes(world: &World, fail_land: bool) -> TestWrites {
    TestWrites {
        inner: world.hub.writes(),
        fail_land,
    }
}

#[test]
fn a_declined_session_touches_nothing() {
    let world = World::separate();
    let proposed = proposed(&world);
    let before = world.hub.snapshot();
    let calls_before = world.hub.forge().calls().len();
    let writes = CountingWrites::default();
    let log = Mutex::new(Vec::new());
    let front = Recording::new(&world, &log, false);
    let mut none = || Ok(None);
    let step = StepClock::new();
    let ending = smol::block_on(
        SetUpSession {
            input: &world.input,
            forge: world.hub.forge(),
            writes: &writes,
            limits: Default::default(),
            clock: &clock(),
            verify: Some(SetUpVerify {
                times: times(),
                nonce: "n-declined".into(),
                no_wait: false,
                clock: &step,
                read_record: &mut none,
                rules: RULES,
            }),
        }
        .run(&proposed, &front),
    );
    assert!(matches!(ending, SetUpEnding::Declined));
    assert_eq!(*log.lock().unwrap(), ["confirm"]);
    assert_eq!(writes.0.load(Ordering::SeqCst), 0);
    assert_eq!(world.hub.forge().calls().len(), calls_before);
    for method in [
        "pr_open",
        "environment_put",
        "workflow_disable",
        "workflow_enable",
    ] {
        assert_eq!(world.hub.count(method), 0, "{method}");
    }
    assert_eq!(world.hub.snapshot(), before);
    assert!(front.inner.lines().is_empty());
}

/// Runs a verifying session over `world` and returns what ended it, the log of the front end and
/// the record reads, and the count of forge calls when the applied part arrived.
fn ordered_session(world: &World, nonce: &str) -> (Finished, Vec<String>, usize) {
    ready(world);
    let proposed = proposed(world);
    let log = Mutex::new(Vec::new());
    let front = Recording::new(world, &log, true);
    let files = host_files(world);
    let mut read = || {
        log.lock().unwrap().push("read_record".into());
        Ok(dispatched(world)
            .last()
            .map(|nonce| record(nonce, true, &files)))
    };
    let step = StepClock::new();
    let writes = real_writes(world, false);
    let ending = smol::block_on(
        SetUpSession {
            input: &world.input,
            forge: world.hub.forge(),
            writes: &writes,
            limits: Default::default(),
            clock: &clock(),
            verify: Some(SetUpVerify {
                times: times(),
                nonce: nonce.into(),
                no_wait: false,
                clock: &step,
                read_record: &mut read,
                rules: RULES,
            }),
        }
        .run(&proposed, &front),
    );
    let calls_at_applied = front.calls_at_applied.lock().unwrap().unwrap();
    // Nothing was dispatched when the applied part arrived.
    assert_eq!(*front.dispatched_at_applied.lock().unwrap(), Some(0));
    let log = log.lock().unwrap().clone();
    assert_eq!(log.first().map(String::as_str), Some("confirm"));
    assert_eq!(log.get(1).map(String::as_str), Some("applied"));
    assert_eq!(log.last().map(String::as_str), Some("finished"));
    assert_eq!(log.iter().filter(|e| *e == "applied").count(), 1);
    assert_eq!(log.iter().filter(|e| *e == "finished").count(), 1);
    (finished(ending), log, calls_at_applied)
}

#[test]
fn the_applied_part_comes_before_the_requirements_read_when_the_verify_waits_for_a_pull_request() {
    let world = green(true);
    let (finished, _log, calls_at_applied) = ordered_session(&world, "n-order");
    // The open pull request of a separate host keeps the verify from dispatching, but the
    // requirements are still read, after the applied part.
    assert!(world.hub.forge().calls().len() > calls_at_applied);
    assert!(dispatched(&world).is_empty());
    assert!(matches!(finished.verify, VerifyStep::Ran(_)));
}

#[test]
fn the_applied_part_comes_before_every_verify_call_and_the_finished_part_last() {
    // The host is the project: the files land at once and the verify really dispatches.
    let world = green(false);
    let (finished, log, calls_at_applied) = ordered_session(&world, "n-verify");
    let calls = world.hub.forge().calls();
    let first_dispatch = calls
        .iter()
        .position(|call| call.method == "workflow_dispatch")
        .expect("the verify dispatched");
    assert!(calls_at_applied <= first_dispatch, "{calls_at_applied}");
    let applied_at = log.iter().position(|e| e == "applied").unwrap();
    let finished_at = log.iter().position(|e| e == "finished").unwrap();
    let reads: Vec<usize> = log
        .iter()
        .enumerate()
        .filter(|(_, e)| *e == "read_record")
        .map(|(at, _)| at)
        .collect();
    assert!(!reads.is_empty(), "{log:?}");
    assert!(
        reads.iter().all(|at| applied_at < *at && *at < finished_at),
        "{log:?}"
    );
    assert!(matches!(finished.verify, VerifyStep::Ran(_)));
}

#[test]
fn the_headless_lines_are_the_report_the_pull_request_the_verify_and_the_requirements() {
    let world = green(true);
    ready(&world);
    let proposed = proposed(&world);
    let front = HeadlessFrontEnd::new();
    let mut none = || Ok(None);
    let step = StepClock::new();
    let writes = real_writes(&world, false);
    let ending = smol::block_on(
        SetUpSession {
            input: &world.input,
            forge: world.hub.forge(),
            writes: &writes,
            limits: Default::default(),
            clock: &clock(),
            verify: Some(SetUpVerify {
                times: times(),
                nonce: "n-lines".into(),
                no_wait: false,
                clock: &step,
                read_record: &mut none,
                rules: RULES,
            }),
        }
        .run(&proposed, &front),
    );
    let finished = finished(ending);
    let mut expected = finished.report.lines();
    expected.extend(pull_request_line(&finished.report));
    match &finished.verify {
        VerifyStep::Ran(outcome) => expected.extend(outcome.lines.clone()),
        VerifyStep::Skipped => expected.push(skipped_line()),
        VerifyStep::NotAsked => {}
    }
    expected.extend(finished.requirement_lines.clone());
    assert_eq!(front.into_lines(), expected);
    // The separate host's pull request is open: the line is there and the verify not started.
    assert!(
        expected
            .iter()
            .any(|line| line.starts_with("pull request #1: ")),
        "{expected:?}"
    );
    assert!(matches!(finished.verify, VerifyStep::Ran(_)));
    assert_eq!(finished.class, ExitClass::Pending);
}

#[test]
fn a_failing_write_is_its_steps_failed_line_and_the_verify_is_skipped() {
    let world = green(true);
    ready(&world);
    let proposed = proposed(&world);
    let front = HeadlessFrontEnd::new();
    let mut none = || Ok(None);
    let step = StepClock::new();
    let writes = real_writes(&world, true);
    let ending = smol::block_on(
        SetUpSession {
            input: &world.input,
            forge: world.hub.forge(),
            writes: &writes,
            limits: Default::default(),
            clock: &clock(),
            verify: Some(SetUpVerify {
                times: times(),
                nonce: "n-failed".into(),
                no_wait: false,
                clock: &step,
                read_record: &mut none,
                rules: RULES,
            }),
        }
        .run(&proposed, &front),
    );
    let finished = finished(ending);
    let lines = front.into_lines();
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("land wake workflow: FAILED")),
        "{lines:?}"
    );
    assert_eq!(finished.verify, VerifyStep::Skipped);
    assert_eq!(lines.iter().filter(|l| **l == skipped_line()).count(), 1);
    assert_eq!(finished.class, ExitClass::Refused);
    assert!(dispatched(&world).is_empty());
}

#[test]
fn a_session_without_a_verify_asks_for_none() {
    let world = green(false);
    let proposed = proposed(&world);
    let front = HeadlessFrontEnd::new();
    let writes = real_writes(&world, false);
    let ending = smol::block_on(
        SetUpSession {
            input: &world.input,
            forge: world.hub.forge(),
            writes: &writes,
            limits: Default::default(),
            clock: &clock(),
            verify: None,
        }
        .run(&proposed, &front),
    );
    assert_eq!(finished(ending).verify, VerifyStep::NotAsked);
}

#[test]
fn claude_md_states_the_one_set_up_session_rule() {
    let text = include_str!("../../../CLAUDE.md");
    let (_, section) = text
        .split_once("## Hosted set up and the forge")
        .expect("CLAUDE.md has the hosted set up section");
    let section = section.split("\n## ").next().unwrap_or(section);
    for phrase in [
        "one session with a front end",
        "crates/bongos_hosted_setup",
        "`Forge` trait",
        "`FakeForge`",
        "`test-support`",
        "`[dev-dependencies]`",
        "script/bongos/forge-check",
    ] {
        assert!(section.contains(phrase), "the section lacks {phrase}");
    }
}

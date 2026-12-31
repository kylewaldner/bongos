use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::time::Duration;

use bongos_forge::{CallOptions, FakeForge, FileContent, ForgeError, RepoInfo, RepoRef};
use bongos_hosted_model::generate::{FileTarget, GeneratedFile};

use crate::dispatch::VerifyRecord;
use crate::job::JobClock;
use crate::retry::BACKOFF;
use crate::verify_job::VERIFY_WORKFLOW;
use crate::verify_wait::*;

/// A clock that only moves when the code under test sleeps.
struct StepClock {
    now: Cell<Duration>,
    sleeps: Cell<u32>,
}

impl JobClock for StepClock {
    fn now(&self) -> Duration {
        self.now.get()
    }
    fn sleep(&self, duration: Duration) {
        self.sleeps.set(self.sleeps.get() + 1);
        self.now.set(self.now.get() + duration);
    }
}

fn clock() -> StepClock {
    StepClock {
        now: Cell::new(Duration::ZERO),
        sleeps: Cell::new(0),
    }
}

fn host() -> RepoRef {
    RepoRef::parse("owner/actions-host").unwrap()
}

fn host_files() -> Vec<GeneratedFile> {
    ["a", "b"]
        .iter()
        .map(|name| GeneratedFile {
            path: format!(".github/workflows/bongos-{name}.yml"),
            content: format!("name: {name}\n"),
            target: FileTarget::WorkflowHost,
        })
        .collect()
}

/// A forge on `main` whose files are all on the host as generated.
fn forge_with_files_landed() -> Arc<FakeForge> {
    let forge = forge_on_main();
    for file in host_files() {
        forge.push_file_view(Ok(FileContent {
            text: file.content,
            sha: "s".into(),
        }));
    }
    forge
}

fn forge_on_main() -> Arc<FakeForge> {
    let forge = FakeForge::new();
    forge.default_repo_view(Ok(RepoInfo {
        default_branch: "main".into(),
        visibility: "private".into(),
        private: true,
        allow_merge_commit: false,
        allow_squash_merge: true,
        allow_rebase_merge: false,
    }));
    forge.default_workflow_dispatch(Ok(()));
    forge
}

fn dispatches(forge: &FakeForge) -> Vec<Vec<String>> {
    forge
        .calls()
        .into_iter()
        .filter(|call| call.method == "workflow_dispatch")
        .map(|call| call.args)
        .collect()
}

fn record_body(nonce: &str, passed: bool) -> String {
    toml::to_string(&VerifyRecord {
        nonce: nonce.into(),
        passed,
        ..VerifyRecord::default()
    })
    .unwrap()
}

/// [`run`] with the wait for the record on.
fn run_wait(
    forge: &FakeForge,
    read: &mut dyn FnMut() -> Result<Option<String>, String>,
    clock: &StepClock,
    nonce: &str,
) -> String {
    run(forge, read, clock, nonce, false)
}

/// The lines of the wait's outcome, as one text.
fn run(
    forge: &FakeForge,
    read: &mut dyn FnMut() -> Result<Option<String>, String>,
    clock: &StepClock,
    nonce: &str,
    no_wait: bool,
) -> String {
    let outcome = after_set_up_outcome(
        forge,
        &CallOptions::default(),
        &host(),
        &host_files(),
        read,
        clock,
        &WaitOptions {
            times: &VerifyTimes::default(),
            nonce,
            no_wait,
        },
    );
    let mut text = outcome.lines.join("\n");
    text.push('\n');
    text
}

#[test]
fn the_times_come_from_plain_seconds() {
    let times = VerifyTimes::from_seconds(600, 300, 10);
    assert_eq!(times.files_limit, Duration::from_secs(600));
    assert_eq!(times.verify_limit, Duration::from_secs(300));
    assert_eq!(times.files_poll, Duration::from_secs(10));
    assert_eq!(times.verify_poll, Duration::from_secs(10));
    // The default waits for the verify job's own 60 minutes and the margin.
    assert_eq!(
        VerifyTimes::default(),
        VerifyTimes::from_settings(600, None, 10)
    );
    assert_eq!(
        VerifyTimes::default().verify_limit,
        Duration::from_secs(4200)
    );
    assert_eq!(
        VerifyTimes::from_seconds(5, 5, 0).files_poll,
        Duration::from_secs(1)
    );
}

#[test]
fn a_nonce_is_32_hex_digits_and_not_repeated() {
    let (first, second) = (new_nonce(), new_nonce());
    assert_eq!(first.len(), 32);
    assert!(first.chars().all(|c| c.is_ascii_hexdigit()));
    assert_ne!(first, second);
}

#[test]
fn verify_is_dispatched_once_the_files_land_on_the_third_poll() {
    let files = host_files();
    let forge = forge_on_main();
    // Two polls while the pull request is open, then both files as generated.
    forge.push_file_view(Err(ForgeError::NotFound));
    forge.push_file_view(Err(ForgeError::NotFound));
    for file in &files {
        forge.push_file_view(Ok(FileContent {
            text: file.content.clone(),
            sha: "s".into(),
        }));
    }
    let clock = clock();
    let reads = RefCell::new(0);
    let mut read = || {
        *reads.borrow_mut() += 1;
        Ok(Some(record_body("n1", true)))
    };
    let text = run(&forge, &mut read, &clock, "n1", false);
    assert_eq!(
        dispatches(&forge),
        [vec![
            "owner/actions-host".to_string(),
            VERIFY_WORKFLOW.to_string(),
            "main".to_string(),
            "nonce=n1".to_string(),
        ]]
    );
    // Two waits between the three polls; none once the record was there.
    assert_eq!(clock.sleeps.get(), 2);
    assert_eq!(clock.now(), VerifyTimes::default().files_poll * 2);
    assert_eq!(*reads.borrow(), 1);
    assert!(
        text.contains("dispatched on owner/actions-host (main) with nonce n1"),
        "{text}"
    );
    assert!(text.contains("verify: passed"), "{text}");
}

#[test]
fn files_that_never_land_give_the_not_started_line_and_no_dispatch() {
    let forge = forge_on_main();
    forge.default_file_view(Err(ForgeError::NotFound));
    let clock = clock();
    let mut read = || -> Result<Option<String>, String> { panic!("no record is read") };
    let text = run(&forge, &mut read, &clock, "n1", false);
    assert!(dispatches(&forge).is_empty());
    assert_eq!(text, format!("{}\n", files_not_landed_line(&host())));
    assert!(
        text.contains("set up again once the pull request is merged"),
        "{text}"
    );
    // Bounded: it stopped at the limit.
    let times = VerifyTimes::default();
    assert!(clock.now() >= times.files_limit);
    assert!(clock.now() < times.files_limit + times.files_poll * 2);
}

#[test]
fn the_wait_finds_its_own_nonce_and_ignores_another() {
    let forge = forge_with_files_landed();
    let clock = clock();
    let answers = RefCell::new(vec![
        Ok(Some(record_body("theirs", true))),
        Ok(Some(record_body("mine", false))),
    ]);
    let mut read = || answers.borrow_mut().remove(0);
    let text = run(&forge, &mut read, &clock, "mine", false);
    assert!(text.contains("verify: FAILED"), "{text}");
    assert!(!text.contains("PENDING"), "{text}");
    // One poll sleep: the first answer was the other nonce's.
    assert_eq!(clock.now(), VerifyTimes::default().verify_poll);
}

#[test]
fn two_waits_each_take_only_their_own_nonce_from_one_record() {
    // The record in the store is window a's; window b must not take it.
    let body = record_body("window-a", true);
    let forge_a = forge_with_files_landed();
    let forge_b = forge_with_files_landed();
    let (clock_a, clock_b) = (clock(), clock());
    let mut read_a = || Ok(Some(body.clone()));
    let mut read_b = || Ok(Some(body.clone()));
    let text_a = run(&forge_a, &mut read_a, &clock_a, "window-a", false);
    let text_b = run(&forge_b, &mut read_b, &clock_b, "window-b", false);
    assert!(text_a.contains("verify: passed"), "{text_a}");
    assert!(!text_b.contains("verify: passed"), "{text_b}");
    assert!(
        text_b.ends_with(&format!("{}\n", pending_line("window-b", None))),
        "{text_b}"
    );
    assert_eq!(clock_a.sleeps.get(), 0);
}

#[test]
fn a_wait_that_times_out_ends_with_the_pending_line() {
    let forge = forge_with_files_landed();
    let clock = clock();
    let mut read = || Ok(None);
    let text = run(&forge, &mut read, &clock, "n7", false);
    assert_eq!(
        text.lines().last(),
        Some(
            "verify: PENDING, dispatched with nonce n7; the verify job is still running; github: status and github: switch accept the record when it lands"
        ),
        "{text}"
    );
    assert!(text.contains("dispatched on owner/actions-host (main) with nonce n7"));
    // The fake clock stopped at the limit; nothing really slept.
    let times = VerifyTimes::default();
    assert!(clock.now() >= times.verify_limit);
    assert!(clock.now() < times.verify_limit + times.verify_poll * 2);
}

#[test]
fn a_verify_that_takes_twenty_minutes_is_waited_for_with_the_default_times() {
    let forge = forge_with_files_landed();
    let clock = clock();
    let landed_at = Duration::from_secs(20 * 60);
    let mut read = || Ok((clock.now() >= landed_at).then(|| record_body("slow", true)));
    let text = run(&forge, &mut read, &clock, "slow", false);
    assert!(text.contains("verify: passed"), "{text}");
    assert!(!text.contains("PENDING"), "{text}");
    assert!(clock.now() >= landed_at);
}

#[test]
fn a_record_that_cannot_be_read_is_retried_then_pending() {
    let forge = forge_with_files_landed();
    let clock = clock();
    let reads = Cell::new(0u32);
    let mut read = || {
        reads.set(reads.get() + 1);
        Err("offline".to_string())
    };
    let text = run(&forge, &mut read, &clock, "n8", false);
    assert!(reads.get() > 1);
    assert_eq!(
        text.lines().last(),
        Some(
            "verify: PENDING, dispatched with nonce n8; the verify job is still running; github: status and github: switch accept the record when it lands"
        )
    );
}

#[test]
fn no_wait_dispatches_and_ends_pending_without_reading_or_sleeping() {
    let forge = forge_on_main();
    forge.default_file_view(Err(ForgeError::NotFound));
    let clock = clock();
    let mut read = || -> Result<Option<String>, String> { panic!("no record is read") };
    let text = run(&forge, &mut read, &clock, "n9", true);
    assert_eq!(dispatches(&forge).len(), 1);
    assert_eq!(
        text.lines().last(),
        Some(
            "verify: PENDING, dispatched with nonce n9; the verify job is still running; github: status and github: switch accept the record when it lands"
        )
    );
    assert_eq!(clock.sleeps.get(), 0);
    assert!(
        forge.calls().iter().all(|call| call.method != "file_view"),
        "no file is read"
    );
}

#[test]
fn a_dispatch_that_fails_transiently_is_retried() {
    let forge = forge_with_files_landed();
    forge.push_workflow_dispatch(Err(ForgeError::Offline));
    forge.push_workflow_dispatch(Ok(()));
    let clock = clock();
    let mut read = || Ok(Some(record_body("n10", true)));
    let text = run(&forge, &mut read, &clock, "n10", false);
    assert_eq!(dispatches(&forge).len(), 2);
    assert_eq!(clock.now(), BACKOFF);
    assert!(text.contains("verify: passed"), "{text}");
}

#[test]
fn a_dispatch_that_keeps_failing_ends_pending() {
    let forge = forge_with_files_landed();
    forge.default_workflow_dispatch(Err(ForgeError::Offline));
    let clock = clock();
    let mut read = || -> Result<Option<String>, String> { panic!("no record is read") };
    let text = run(&forge, &mut read, &clock, "n11", false);
    assert_eq!(dispatches(&forge).len(), DISPATCH_ATTEMPTS as usize);
    assert_eq!(clock.now(), BACKOFF * 3);
    assert!(
        text.starts_with("verify: FAILED, bongos-verify.yml could not be dispatched"),
        "{text}"
    );
}

fn outcome(
    forge: &FakeForge,
    read: &mut dyn FnMut() -> Result<Option<String>, String>,
    clock: &StepClock,
    nonce: &str,
) -> VerifyOutcome {
    after_set_up_outcome(
        forge,
        &CallOptions::default(),
        &host(),
        &host_files(),
        read,
        clock,
        &WaitOptions {
            times: &VerifyTimes::default(),
            nonce,
            no_wait: false,
        },
    )
}

#[test]
fn the_outcome_says_how_the_wait_ended() {
    let mut never = || -> Result<Option<String>, String> { Ok(None) };

    let landed = forge_with_files_landed();
    let passed = outcome(
        &landed,
        &mut || Ok(Some(record_body("a", true))),
        &clock(),
        "a",
    );
    assert_eq!(passed.kind, VerifyKind::Verified { passed: true });
    let failed = outcome(
        &forge_with_files_landed(),
        &mut || Ok(Some(record_body("b", false))),
        &clock(),
        "b",
    );
    assert_eq!(failed.kind, VerifyKind::Verified { passed: false });
    let pending = outcome(&forge_with_files_landed(), &mut never, &clock(), "c");
    assert_eq!(pending.kind, VerifyKind::Pending);

    let missing = forge_on_main();
    missing.default_file_view(Err(ForgeError::NotFound));
    let not_started = outcome(&missing, &mut never, &clock(), "d");
    assert_eq!(not_started.kind, VerifyKind::NotStarted);
    assert_eq!(not_started.lines, [files_not_landed_line(&host())]);

    let refused = forge_with_files_landed();
    refused.default_workflow_dispatch(Err(ForgeError::Other("HTTP 422".into())));
    let dispatch_failed = outcome(&refused, &mut never, &clock(), "e");
    assert_eq!(dispatch_failed.kind, VerifyKind::DispatchFailed);
    // Not transient: tried once.
    assert_eq!(dispatches(&refused).len(), 1);
}

#[test]
fn a_host_read_that_fails_transiently_is_retried_a_bounded_number_of_times() {
    let forge = forge_on_main();
    forge.push_repo_view(Err(ForgeError::Offline));
    forge.push_repo_view(Err(ForgeError::Offline));
    for file in host_files() {
        forge.push_file_view(Ok(FileContent {
            text: file.content,
            sha: "s".into(),
        }));
    }
    let clock = clock();
    let mut read = || Ok(Some(record_body("n", true)));
    let recovered = outcome(&forge, &mut read, &clock, "n");
    assert_eq!(recovered.kind, VerifyKind::Verified { passed: true });
    assert_eq!(clock.now(), BACKOFF * 3);

    let down = forge_on_main();
    down.default_repo_view(Err(ForgeError::Offline));
    let clock = self::clock();
    let failed = outcome(&down, &mut read, &clock, "n");
    assert_eq!(failed.kind, VerifyKind::Failed);
    assert!(failed.lines[0].starts_with("verify: FAILED, reading the default branch"));
    assert_eq!(clock.sleeps.get(), READ_ATTEMPTS - 1);

    // A read that fails for good is not retried.
    let denied = forge_on_main();
    denied.default_repo_view(Err(ForgeError::Forbidden));
    let clock = self::clock();
    assert_eq!(
        outcome(&denied, &mut read, &clock, "n").kind,
        VerifyKind::Failed
    );
    assert_eq!(clock.sleeps.get(), 0);

    // The files' read is bounded the same way.
    let files_down = forge_on_main();
    files_down.default_file_view(Err(ForgeError::Offline));
    let clock = self::clock();
    let failed = outcome(&files_down, &mut read, &clock, "n");
    assert_eq!(failed.kind, VerifyKind::Failed);
    assert!(failed.lines[0].starts_with("verify: FAILED, reading the files on"));
    assert_eq!(clock.sleeps.get(), READ_ATTEMPTS - 1);
}

#[test]
fn retries_of_the_files_wait_share_one_deadline() {
    let times = VerifyTimes::from_seconds(60, 60, 10);
    let forge = forge_on_main();
    forge.default_file_view(Err(ForgeError::NotFound));
    // Four polls find nothing, the fifth read fails transiently, then nothing lands.
    for _ in 0..4 {
        forge.push_file_view(Err(ForgeError::NotFound));
    }
    forge.push_file_view(Err(ForgeError::Offline));
    let clock = clock();
    let mut read = || -> Result<Option<String>, String> { panic!("no record is read") };
    let ended = after_set_up_outcome(
        &*forge,
        &CallOptions::default(),
        &host(),
        &host_files(),
        &mut read,
        &clock,
        &WaitOptions {
            times: &times,
            nonce: "n-deadline",
            no_wait: false,
        },
    );
    assert_eq!(ended.kind, VerifyKind::NotStarted);
    assert!(clock.sleeps.get() > 4);
    // A fresh limit for the retry would end near 40s + backoff + 60s.
    assert!(
        clock.now() <= times.files_limit + times.files_poll + BACKOFF,
        "{:?}",
        clock.now()
    );
}

#[test]
fn the_wait_for_the_record_follows_verify_minutes_and_an_override_wins() {
    assert_eq!(
        VerifyTimes::default().with_verify_minutes(90).verify_limit,
        Duration::from_secs(5400 + u64::from(VERIFY_WAIT_MARGIN_SECONDS))
    );
    let overridden = VerifyTimes::from_settings(600, Some(30), 10);
    assert_eq!(
        overridden.with_verify_minutes(90).verify_limit,
        Duration::from_secs(30)
    );
    assert_eq!(verify_wait_seconds(60, None), 4200);
    assert_eq!(verify_wait_seconds(60, Some(5)), 5);
}

#[test]
fn the_pending_line_says_the_job_runs_and_where_the_record_is_accepted() {
    let line = pending_line("n1", Some("https://example.test/runs/9"));
    assert_eq!(
        line,
        "verify: PENDING, dispatched with nonce n1; the verify job is still running \
         (https://example.test/runs/9); github: status and github: switch accept the record \
         when it lands"
    );
    assert!(pending_line("n1", None).contains("the verify job is still running; github: status"));
}

#[test]
fn a_timed_out_wait_links_the_run_named_after_its_nonce() {
    use bongos_forge::RunInfo;
    let run = |id: u64, name: &str| RunInfo {
        id,
        status: "in_progress".into(),
        conclusion: None,
        attempt: 1,
        workflow: VERIFY_WORKFLOW.into(),
        url: format!("https://example.test/runs/{id}"),
        created_at: String::new(),
        name: name.into(),
    };
    let forge = forge_with_files_landed();
    forge.default_runs_list(Ok(vec![
        run(1, "bongos verify other"),
        run(2, "bongos verify n12"),
    ]));
    let clock = clock();
    let mut read = || Ok(None);
    let text = run_wait(&forge, &mut read, &clock, "n12");
    assert!(text.contains("(https://example.test/runs/2)"), "{text}");
}

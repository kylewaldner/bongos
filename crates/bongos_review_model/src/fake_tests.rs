use futures::executor::block_on;

use crate::fake::{FakeGitHub, RecordedWrite};
use crate::github::{GhError, GitHub, NewThread};
use crate::github_parse::{Operation, parse_pr, parse_stack, parse_threads};
use crate::key::{PrKey, RefName, parse_pr_ref};
use crate::types::{Side, ThreadState, Verdict};

const PR: &str = include_str!("../test-fixtures/pr.json");
const THREADS_PAGE1: &str = include_str!("../test-fixtures/threads_page1.json");
const THREADS_PAGE2: &str = include_str!("../test-fixtures/threads_page2.json");
const STACK_ABOVE: &str = include_str!("../test-fixtures/stack_above.json");

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync + 'static>() {}
    assert_send_sync::<FakeGitHub>();
};

fn key() -> PrKey {
    parse_pr_ref("acme/billing#418").unwrap()
}

fn ref_name(name: &str) -> RefName {
    RefName::new(name).unwrap()
}

fn new_thread() -> NewThread {
    NewThread {
        commit: "3f2c1a9b".to_string(),
        path: "src/export.rs".to_string(),
        line: 42,
        side: Side::Right,
        start_line: Some(40),
        body: "--flag".to_string(),
    }
}

/// Runs `operation` once on `fake` and returns its result without the value.
fn call(fake: &FakeGitHub, operation: Operation) -> Result<(), GhError> {
    match operation {
        Operation::AuthStatus => block_on(fake.auth_status()),
        Operation::FetchPr => block_on(fake.fetch_pr(key())).map(drop),
        Operation::FetchThreads => block_on(fake.fetch_threads(key())).map(drop),
        Operation::FetchStack => {
            block_on(fake.fetch_stack(key(), ref_name("main"), ref_name("feature"))).map(drop)
        }
        Operation::Reply => {
            block_on(fake.reply("PRRT_1".to_string(), "@/etc/passwd".to_string())).map(drop)
        }
        Operation::SetResolved => block_on(fake.set_resolved("PRRT_1".to_string(), true)),
        Operation::NewThread => block_on(fake.new_thread(key(), new_thread())).map(drop),
        Operation::PrComment => block_on(fake.pr_comment(key(), "--flag".to_string())).map(drop),
        Operation::SubmitReview => block_on(fake.submit_review(
            key(),
            "3f2c1a9b".to_string(),
            Verdict::Approve,
            "Looks good".to_string(),
        ))
        .map(drop),
    }
}

/// A fake with every read scripted.
fn scripted() -> FakeGitHub {
    let fake = FakeGitHub::new();
    fake.set_pr(parse_pr(key(), PR).unwrap());
    fake.set_threads(
        key(),
        parse_threads(&format!("{THREADS_PAGE1}{THREADS_PAGE2}")).unwrap(),
    );
    fake.set_stack(key(), parse_stack(STACK_ABOVE).unwrap());
    fake
}

#[test]
fn reads_answer_what_was_scripted() {
    let fake = scripted();
    assert_eq!(block_on(fake.auth_status()), Ok(()));
    let pr = block_on(fake.fetch_pr(key())).unwrap();
    assert_eq!(pr.title, "Retry failed invoice exports");
    assert_eq!(block_on(fake.fetch_threads(key())).unwrap().len(), 3);
    let stack = block_on(fake.fetch_stack(key(), ref_name("main"), ref_name("x"))).unwrap();
    assert_eq!(stack.len(), 1);
}

#[test]
fn unscripted_reads_are_not_found() {
    let fake = FakeGitHub::new();
    for operation in [
        Operation::FetchPr,
        Operation::FetchThreads,
        Operation::FetchStack,
    ] {
        assert_eq!(
            call(&fake, operation),
            Err(GhError::NotFound),
            "{operation}"
        );
    }
    let other = parse_pr_ref("acme/billing#1").unwrap();
    assert_eq!(
        block_on(scripted().fetch_pr(other)).unwrap_err(),
        GhError::NotFound
    );
}

#[test]
fn auth_error_stays_until_cleared() {
    let fake = FakeGitHub::new();
    fake.set_auth_error(Some(GhError::LoggedOut));
    assert_eq!(block_on(fake.auth_status()), Err(GhError::LoggedOut));
    assert_eq!(block_on(fake.auth_status()), Err(GhError::LoggedOut));
    fake.set_auth_error(None);
    assert_eq!(block_on(fake.auth_status()), Ok(()));
}

#[test]
fn every_operation_fails_with_the_scripted_error_once() {
    for (index, operation) in Operation::ALL.into_iter().enumerate() {
        let fake = scripted();
        let error = GhError::Other(format!("scripted {index}"));
        fake.fail_next(operation, error.clone());
        assert_eq!(call(&fake, operation), Err(error), "{operation}");
        assert!(
            fake.writes().is_empty(),
            "{operation}: a failed write is not recorded"
        );
        assert_eq!(
            call(&fake, operation),
            Ok(()),
            "{operation}: only the next call fails"
        );
        assert_eq!(
            fake.writes().len(),
            usize::from(operation.is_write()),
            "{operation}"
        );
    }
}

#[test]
fn scripted_failures_queue_per_operation() {
    let fake = FakeGitHub::new();
    fake.fail_next(Operation::PrComment, GhError::Offline);
    fake.fail_next(Operation::PrComment, GhError::Missing);
    assert_eq!(call(&fake, Operation::Reply), Ok(()));
    assert_eq!(call(&fake, Operation::PrComment), Err(GhError::Offline));
    assert_eq!(call(&fake, Operation::PrComment), Err(GhError::Missing));
    assert_eq!(call(&fake, Operation::PrComment), Ok(()));
}

#[test]
fn writes_are_recorded_in_call_order() {
    let fake = FakeGitHub::new();
    for operation in [
        Operation::SubmitReview,
        Operation::Reply,
        Operation::PrComment,
        Operation::SetResolved,
        Operation::NewThread,
    ] {
        call(&fake, operation).unwrap();
    }
    assert_eq!(
        fake.writes(),
        [
            RecordedWrite::SubmitReview {
                key: key(),
                commit: "3f2c1a9b".to_string(),
                verdict: Verdict::Approve,
                body: "Looks good".to_string(),
            },
            RecordedWrite::Reply {
                thread_id: "PRRT_1".to_string(),
                body: "@/etc/passwd".to_string(),
            },
            RecordedWrite::PrComment {
                key: key(),
                body: "--flag".to_string(),
            },
            RecordedWrite::SetResolved {
                thread_id: "PRRT_1".to_string(),
                resolved: true,
            },
            RecordedWrite::NewThread {
                key: key(),
                thread: new_thread(),
            },
        ]
    );
}

#[test]
fn a_new_thread_is_read_back_with_the_viewers_comment_at_its_address() {
    let fake = scripted();
    let before = block_on(fake.fetch_threads(key())).unwrap().len();
    let url = block_on(fake.new_thread(key(), new_thread())).unwrap();
    let threads = block_on(fake.fetch_threads(key())).unwrap();
    assert_eq!(threads.len(), before + 1);
    let thread = threads.last().unwrap();
    assert_eq!(
        (thread.path.as_str(), thread.line, thread.side),
        ("src/export.rs", Some(42), Side::Right)
    );
    assert_eq!(thread.start_line, Some(40));
    let comment = &thread.comments[0];
    assert!(comment.by_viewer);
    assert_eq!(comment.body, "--flag");
    assert_eq!(comment.url, url);
    assert!(
        url.starts_with("https://github.com/acme/billing/pull/418#"),
        "{url}"
    );

    let other = block_on(fake.pr_comment(key(), "hello".to_string())).unwrap();
    assert!(
        other.starts_with("https://github.com/acme/billing/pull/418#"),
        "{other}"
    );
    assert_ne!(other, url);
}

#[test]
fn reads_are_not_recorded_as_writes() {
    let fake = scripted();
    for operation in Operation::ALL.into_iter().filter(|op| !op.is_write()) {
        call(&fake, operation).unwrap();
    }
    assert!(fake.writes().is_empty());
}

#[test]
fn concurrent_callers_record_every_write() {
    const THREADS: usize = 8;
    const PER_THREAD: usize = 25;
    let fake = FakeGitHub::new();
    std::thread::scope(|scope| {
        for thread in 0..THREADS {
            let fake = &fake;
            scope.spawn(move || {
                for index in 0..PER_THREAD {
                    block_on(fake.pr_comment(key(), format!("{thread}-{index}"))).unwrap();
                }
            });
        }
    });
    let writes = fake.writes();
    assert_eq!(writes.len(), THREADS * PER_THREAD);
    // Each thread's own calls are sequential, so they appear in its call order.
    for thread in 0..THREADS {
        let prefix = format!("{thread}-");
        let bodies: Vec<String> = writes
            .iter()
            .filter_map(|write| match write {
                RecordedWrite::PrComment { body, .. } if body.starts_with(&prefix) => {
                    Some(body.clone())
                }
                _ => None,
            })
            .collect();
        let expected: Vec<String> = (0..PER_THREAD)
            .map(|index| format!("{thread}-{index}"))
            .collect();
        assert_eq!(bodies, expected);
    }
}

#[test]
fn poisoned_lock_is_recovered() {
    let fake = FakeGitHub::new();
    let panicked = std::thread::scope(|scope| scope.spawn(|| fake.poison()).join());
    assert!(panicked.is_err());
    assert_eq!(call(&fake, Operation::PrComment), Ok(()));
    assert_eq!(fake.writes().len(), 1);
}

#[test]
fn a_resolve_sets_the_state_of_the_thread_a_later_fetch_sees() {
    let fake = FakeGitHub::new();
    fake.set_threads(
        key(),
        parse_threads(&format!("{THREADS_PAGE1}{THREADS_PAGE2}")).unwrap(),
    );
    let id = block_on(fake.fetch_threads(key())).unwrap()[0].id.clone();
    block_on(fake.set_resolved(id.clone(), true)).unwrap();
    let threads = block_on(fake.fetch_threads(key())).unwrap();
    assert_eq!(threads[0].state, ThreadState::Resolved);
    block_on(fake.set_resolved(id, false)).unwrap();
    let threads = block_on(fake.fetch_threads(key())).unwrap();
    assert_eq!(threads[0].state, ThreadState::Open);
}

#[test]
fn a_new_thread_is_added_by_the_viewer_to_the_list_a_later_fetch_sees() {
    let fake = FakeGitHub::new();
    fake.set_threads(key(), Vec::new());
    block_on(fake.new_thread(key(), new_thread())).unwrap();
    let threads = block_on(fake.fetch_threads(key())).unwrap();
    assert_eq!(threads.len(), 1);
    let thread = &threads[0];
    assert_eq!(
        (
            thread.path.as_str(),
            thread.line,
            thread.start_line,
            thread.side
        ),
        ("src/export.rs", Some(42), Some(40), Side::Right)
    );
    assert_eq!(thread.state, ThreadState::Open);
    assert!(thread.comments[0].by_viewer);
    assert_eq!(thread.comments[0].body, "--flag");
}

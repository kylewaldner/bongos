use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bongos_git::gh::classify;
use bongos_project_repo::{
    AuthoritySystem as _, ChangeState, CheckInput, CheckOutcome, CheckPhase, HistoryKind,
    LandingCheck, LandingResult, ProjectRepo, SENT_AS_PULL_REQUEST, StateError,
};
use bongos_project_repo_model::authority::LandingPath;
use futures::future::BoxFuture;
use gpui::TestAppContext;
use parking_lot::Mutex;

use crate::landing_tests::{Engine, Remote, TestTimer, new_task};
use crate::pull_request::{
    GhPullRequests, NewPullRequest, PullRequests, RequestState, create_arguments, gh_failure,
    list_arguments, parse_request_state, repository_of, view_arguments,
};

/// The forge, in memory: it numbers the requests it opens, and answers each request's state
/// from `states` (open when not set).
#[derive(Default)]
struct FakePullRequests {
    opened: Mutex<Vec<NewPullRequest>>,
    next: AtomicU64,
    states: Mutex<std::collections::BTreeMap<u64, RequestState>>,
    asked: Mutex<Vec<u64>>,
}

impl PullRequests for FakePullRequests {
    fn open(&self, request: NewPullRequest) -> BoxFuture<'static, Result<u64, StateError>> {
        let number = 7 + self.next.fetch_add(1, Ordering::SeqCst);
        self.opened.lock().push(request);
        Box::pin(futures::future::ready(Ok(number)))
    }

    fn find_open(&self, branch: &str) -> BoxFuture<'static, Result<Option<u64>, StateError>> {
        let found = self
            .opened
            .lock()
            .iter()
            .position(|request| request.head == branch)
            .map(|index| 7 + index as u64);
        Box::pin(futures::future::ready(Ok(found)))
    }

    fn state(&self, number: u64) -> BoxFuture<'static, Result<RequestState, StateError>> {
        self.asked.lock().push(number);
        let state = self
            .states
            .lock()
            .get(&number)
            .cloned()
            .unwrap_or(RequestState::Open);
        Box::pin(futures::future::ready(Ok(state)))
    }
}

/// The commit of the `landings` record of `change_id`, if it has one.
fn landing_record(repo: &ProjectRepo, change_id: &str) -> Option<String> {
    repo.history()
        .unwrap()
        .into_iter()
        .find_map(|row| match row.kind {
            HistoryKind::Landing {
                change_id: landed, ..
            } if landed == change_id => Some(row.commit),
            _ => None,
        })
}

/// An in-queue check that fails.
struct Refuses;

impl LandingCheck for Refuses {
    fn name(&self) -> &str {
        "refuses"
    }

    fn phase(&self) -> CheckPhase {
        CheckPhase::InQueue
    }

    fn run(&self, _input: CheckInput) -> BoxFuture<'static, CheckOutcome> {
        Box::pin(futures::future::ready(CheckOutcome::fail("not today")))
    }
}

async fn open(remote: &Remote, forge: &Arc<FakePullRequests>, cx: &TestAppContext) -> Engine {
    let engine = Engine::open_unsettled_with(
        remote,
        "engine-a",
        TestTimer::new(cx.executor(), false),
        cx,
        LandingPath::PullRequest,
        Some(forge.clone()),
    )
    .await;
    engine.system.adoption_settled().await;
    engine
}

fn sent_number(result: LandingResult) -> u64 {
    match result {
        LandingResult::NoVerdict { reason } => reason
            .to_string()
            .strip_prefix(&format!("{SENT_AS_PULL_REQUEST} #"))
            .unwrap_or_else(|| panic!("not sent as a pull request: {reason}"))
            .parse()
            .unwrap(),
        other => panic!("expected a sent request, got {other:?}"),
    }
}

#[gpui::test]
async fn a_refused_change_pushes_no_branch_and_opens_no_request(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let forge = Arc::new(FakePullRequests::default());
    let engine = open(&remote, &forge, cx).await;
    engine.repo.add_landing_check(Arc::new(Refuses));

    let copy = engine
        .change("amber-otter-0001", &[new_task("alpha", "a1")])
        .await;
    match engine.land(&copy).await {
        LandingResult::Refused { reasons } => {
            assert!(
                reasons
                    .iter()
                    .any(|reason| reason.to_string().contains("not today"))
            )
        }
        other => panic!("expected a refusal, got {other:?}"),
    }

    assert_eq!(remote.value(&format!("refs/heads/{}", copy.branch)), None);
    assert_eq!(remote.main().as_deref(), Some(remote.initial.as_str()));
    assert!(forge.opened.lock().is_empty());
    assert_eq!(engine.state_of(&copy), ChangeState::Requested);
    assert_eq!(landing_record(&engine.repo, &copy.change_id), None);
}

#[gpui::test]
async fn a_second_landing_of_the_same_change_reuses_the_open_request(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let forge = Arc::new(FakePullRequests::default());
    let engine = open(&remote, &forge, cx).await;

    let copy = engine
        .change("amber-otter-0001", &[new_task("alpha", "a1")])
        .await;
    let first = sent_number(engine.land(&copy).await);
    let second = sent_number(engine.land(&copy).await);

    assert_eq!(first, second);
    assert_eq!(forge.opened.lock().len(), 1, "the request is opened once");
    let opened = forge.opened.lock()[0].clone();
    assert_eq!(opened.base, "main");
    assert_eq!(opened.head, copy.branch);
    assert_eq!(remote.landing_lock(), None, "the lock is released");
    assert_eq!(engine.state_of(&copy), ChangeState::Requested);
    assert_eq!(landing_record(&engine.repo, &copy.change_id), None);
}

#[gpui::test]
async fn a_sent_change_is_landed_once_a_refresh_finds_its_commit_on_the_main(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let forge = Arc::new(FakePullRequests::default());
    let engine = open(&remote, &forge, cx).await;

    let copy = engine
        .change("amber-otter-0001", &[new_task("alpha", "a1")])
        .await;
    let number = sent_number(engine.land(&copy).await);
    assert_eq!(number, 7);
    let sent = remote
        .value(&format!("refs/heads/{}", copy.branch))
        .expect("the branch is pushed");
    assert_eq!(remote.main().as_deref(), Some(remote.initial.as_str()));
    assert_eq!(engine.state_of(&copy), ChangeState::Requested);
    assert!(engine.repo.waits_for_request(&copy.change_id).unwrap());

    // A refresh before the merge changes nothing.
    engine.system.refresh().await.unwrap();
    engine.system.adoption_settled().await;
    assert_eq!(engine.state_of(&copy), ChangeState::Requested);

    assert_eq!(landing_record(&engine.repo, &copy.change_id), None);

    // Someone merges the request: the remote main holds the sent commit.
    remote.run_in_remote(&["update-ref", "refs/heads/main", &sent]);
    engine.system.refresh().await.unwrap();
    engine.system.adoption_settled().await;

    assert_eq!(engine.state_of(&copy), ChangeState::Landed);
    assert!(!engine.repo.waits_for_request(&copy.change_id).unwrap());
    let row = engine.repo.change(&copy.change_id).unwrap().unwrap();
    assert_eq!(row.commit.as_deref(), Some(sent.as_str()));
    assert_eq!(engine.main().await, sent);
    assert_eq!(
        landing_record(&engine.repo, &copy.change_id).as_deref(),
        Some(sent.as_str()),
        "the landing is recorded as one made here is"
    );
}

#[gpui::test]
async fn a_sent_change_stays_requested_while_the_adopted_main_lacks_its_commit(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let forge = Arc::new(FakePullRequests::default());
    let engine = open(&remote, &forge, cx).await;

    let copy = engine
        .change("amber-otter-0001", &[new_task("alpha", "a1")])
        .await;
    sent_number(engine.land(&copy).await);

    // The remote main moves on without the request: the adoption goes through, but the sent
    // commit is not on the adopted main.
    let other = remote.commit(&[("documents/other.md", "other\n")], "another change");
    remote.push_main(&other);
    engine.system.refresh().await.unwrap();
    engine.system.adoption_settled().await;

    assert_eq!(engine.main().await, other, "the remote main is adopted");
    assert_eq!(engine.state_of(&copy), ChangeState::Requested);
    assert_eq!(landing_record(&engine.repo, &copy.change_id), None);
    assert!(
        forge.asked.lock().contains(&7),
        "the forge is asked about the request"
    );
}

#[gpui::test]
async fn a_squash_merged_request_is_landed_when_the_forge_says_it_merged(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let forge = Arc::new(FakePullRequests::default());
    let engine = open(&remote, &forge, cx).await;

    let copy = engine
        .change("amber-otter-0001", &[new_task("alpha", "a1")])
        .await;
    let number = sent_number(engine.land(&copy).await);

    // The request is squash merged: the main gets a new commit, never the sent one.
    let squashed = remote.commit(&[("documents/squashed.md", "squashed\n")], "squashed");
    remote.push_main(&squashed);
    forge.states.lock().insert(
        number,
        RequestState::Merged {
            commit: Some(squashed.clone()),
        },
    );
    engine.system.refresh().await.unwrap();
    engine.system.adoption_settled().await;

    assert_eq!(engine.main().await, squashed);
    assert_eq!(engine.state_of(&copy), ChangeState::Landed);
    assert!(landing_record(&engine.repo, &copy.change_id).is_some());
}

#[gpui::test]
async fn a_merged_request_stays_requested_until_the_verified_main_holds_its_merge_commit(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let forge = Arc::new(FakePullRequests::default());
    let engine = open(&remote, &forge, cx).await;

    let copy = engine
        .change("amber-otter-0001", &[new_task("alpha", "a1")])
        .await;
    let number = sent_number(engine.land(&copy).await);

    // The forge says the request merged as a squashed commit, but the main the refresh adopts
    // does not hold it yet.
    let other = remote.commit(&[("documents/other.md", "other\n")], "another change");
    let squashed = remote.commit(&[("documents/squashed.md", "squashed\n")], "squashed");
    remote.push_main(&other);
    forge.states.lock().insert(
        number,
        RequestState::Merged {
            commit: Some(squashed.clone()),
        },
    );
    engine.system.refresh().await.unwrap();
    engine.system.adoption_settled().await;

    assert_eq!(engine.main().await, other, "the remote main is adopted");
    assert!(forge.asked.lock().contains(&number), "the forge is asked");
    assert_eq!(engine.state_of(&copy), ChangeState::Requested);
    assert_eq!(landing_record(&engine.repo, &copy.change_id), None);

    // Once the main holds the merge commit, the change lands.
    remote.push_main(&squashed);
    engine.system.refresh().await.unwrap();
    engine.system.adoption_settled().await;

    assert_eq!(engine.main().await, squashed);
    assert_eq!(engine.state_of(&copy), ChangeState::Landed);
    assert!(landing_record(&engine.repo, &copy.change_id).is_some());
}

#[gpui::test]
async fn a_request_closed_unmerged_stays_requested(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let forge = Arc::new(FakePullRequests::default());
    let engine = open(&remote, &forge, cx).await;

    let copy = engine
        .change("amber-otter-0001", &[new_task("alpha", "a1")])
        .await;
    let number = sent_number(engine.land(&copy).await);
    forge.states.lock().insert(number, RequestState::Closed);
    engine.system.refresh().await.unwrap();
    engine.system.adoption_settled().await;

    assert_eq!(engine.state_of(&copy), ChangeState::Requested);
    assert_eq!(landing_record(&engine.repo, &copy.change_id), None);
}

#[gpui::test]
async fn a_branch_moved_by_someone_else_is_not_pushed_over(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let forge = Arc::new(FakePullRequests::default());
    let engine = open(&remote, &forge, cx).await;

    let copy = engine
        .change("amber-otter-0001", &[new_task("alpha", "a1")])
        .await;
    sent_number(engine.land(&copy).await);
    let reference = format!("refs/heads/{}", copy.branch);
    let foreign = remote.commit(&[("documents/other.md", "other\n")], "someone else's work");
    remote.run_in_seed(&[
        "push",
        "-q",
        "-f",
        &remote.url(),
        &format!("{foreign}:{reference}"),
    ]);

    match engine.land(&copy).await {
        LandingResult::NoVerdict { reason } => assert!(
            reason
                .to_string()
                .contains("holds commits this change does not contain")
                && reason.to_string().contains(&copy.branch),
            "unexpected reason: {reason}"
        ),
        other => panic!("expected no verdict, got {other:?}"),
    }
    assert_eq!(remote.value(&reference).as_deref(), Some(foreign.as_str()));
    assert_eq!(forge.opened.lock().len(), 1);
}

#[gpui::test]
async fn a_branch_that_exists_on_the_remote_below_the_change_is_moved(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let forge = Arc::new(FakePullRequests::default());
    let engine = open(&remote, &forge, cx).await;

    let copy = engine
        .change("amber-otter-0001", &[new_task("alpha", "a1")])
        .await;
    // The person pushed the branch earlier, at a commit the change contains.
    let reference = format!("refs/heads/{}", copy.branch);
    remote.run_in_remote(&["update-ref", &reference, &remote.initial]);

    sent_number(engine.land(&copy).await);
    let pushed = remote.value(&reference).expect("the branch is pushed");
    assert_ne!(pushed, remote.initial);
    assert_eq!(forge.opened.lock().len(), 1);
}

#[gpui::test]
async fn a_landing_whose_record_was_lost_after_the_push_lands_again(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let forge = Arc::new(FakePullRequests::default());
    let engine = open(&remote, &forge, cx).await;

    let copy = engine
        .change("amber-otter-0001", &[new_task("alpha", "a1")])
        .await;
    let first = sent_number(engine.land(&copy).await);
    let reference = format!("refs/heads/{}", copy.branch);
    let pushed = remote.value(&reference).expect("the branch is pushed");
    engine.repo.forget_sent_request(&copy.change_id).unwrap();
    assert!(!engine.repo.waits_for_request(&copy.change_id).unwrap());

    let second = sent_number(engine.land(&copy).await);
    assert_eq!(first, second);
    // The change is built again (maybe with a new time): the branch holds the same tree.
    let held = remote.value(&reference).expect("the branch is kept");
    assert_eq!(
        remote.run_in_remote(&["rev-parse", &format!("{held}^{{tree}}")]),
        remote.run_in_remote(&["rev-parse", &format!("{pushed}^{{tree}}")]),
    );
    assert_eq!(forge.opened.lock().len(), 1, "the request is reused");
}

#[test]
fn the_create_command_passes_user_text_joined_to_its_flags() {
    let arguments = create_arguments(
        "github.com/owner/name",
        &NewPullRequest {
            base: "main".to_string(),
            head: "work/x".to_string(),
            title: "--web".to_string(),
            body: "-R other/repo".to_string(),
        },
    );
    assert_eq!(
        arguments,
        [
            "pr",
            "create",
            "--repo=github.com/owner/name",
            "--base=main",
            "--head=work/x",
            "--title=--web",
            "--body=-R other/repo"
        ]
    );
}

#[test]
fn the_list_command_names_the_repository() {
    assert_eq!(
        list_arguments("github.com/owner/name", "work/x"),
        [
            "pr",
            "list",
            "--repo=github.com/owner/name",
            "--state=open",
            "--json=number",
            "--jq=.[0].number",
            "--head=work/x"
        ]
    );
}

#[test]
fn the_repository_is_read_from_the_remote_url() {
    for (url, repository) in [
        (
            "https://github.com/owner/name.git",
            Some("github.com/owner/name"),
        ),
        (
            "https://user@github.com/owner/name",
            Some("github.com/owner/name"),
        ),
        (
            "ssh://git@github.com:22/owner/name.git",
            Some("github.com/owner/name"),
        ),
        (
            "git@github.com:owner/name.git",
            Some("github.com/owner/name"),
        ),
        ("origin", None),
        ("/srv/git/name.git", None),
        ("file:///srv/git/owner/name", None),
        ("https://github.com/owner/name/extra", None),
        ("https://github.com/-owner/name", None),
    ] {
        assert_eq!(repository_of(url).as_deref(), repository, "{url}");
    }
}

#[test]
fn a_network_failure_of_gh_is_an_unreachable_remote() {
    let failure = |stderr: &str| gh_failure(&classify(Some(1), stderr));
    assert!(matches!(
        failure("error connecting to api.github.com: could not resolve host"),
        StateError::RemoteUnreachable(_)
    ));
    assert!(matches!(
        failure("Post https://api.github.com/graphql: dial tcp: i/o timeout"),
        StateError::RemoteUnreachable(_)
    ));
    assert!(matches!(
        failure("GraphQL: Resource not accessible by integration"),
        StateError::Denied(_)
    ));
}

#[test]
fn every_gh_failure_maps_offline_to_unreachable_and_the_rest_to_denied() {
    // (exit, error output, unreachable)
    let rows: &[(Option<i32>, &str, bool)] = &[
        // Every offline phrase.
        (Some(1), "Could not resolve host: api.github.com", true),
        (Some(1), "dial tcp 140.82.112.6:443: connect", true),
        (Some(1), "request timeout", true),
        (Some(1), "operation timed out", true),
        (Some(1), "connect: connection refused", true),
        (Some(1), "connect: network is unreachable", true),
        (Some(1), "connect: no route to host", true),
        (Some(1), "net/http: TLS handshake failure", true),
        (Some(1), "read: connection reset by peer", true),
        (Some(1), "Temporary failure in name resolution", true),
        (Some(1), "error connecting to api.github.com", true),
        (Some(1), "lookup api.github.com: no such host", true),
        (Some(1), "read tcp: i/o timeout", true),
        // A run stopped by a signal, with no network phrase, is a refusal.
        (None, "", false),
        (
            None,
            "GraphQL: Resource not accessible by integration",
            false,
        ),
        // Every other class, and no class at all.
        (Some(4), "HTTP 401: Bad credentials", false),
        (
            Some(1),
            "To get started with GitHub CLI, run: gh auth login",
            false,
        ),
        (
            Some(1),
            "HTTP 403: Resource not accessible by integration",
            false,
        ),
        (Some(1), "API rate limit exceeded for user", false),
        (Some(1), "HTTP 404: Not Found", false),
        (Some(1), "GraphQL: Could not resolve to a Repository", false),
        (Some(1), "could not assign user: 'someone' not found", false),
        (Some(127), "", false),
        (Some(127), "gh: command not found", false),
        (
            Some(1),
            "a pull request for branch \"x\" already exists",
            false,
        ),
        (Some(1), "", false),
        // A server error is a refusal, not an unreachable remote.
        (Some(1), "HTTP 503: Service Unavailable", false),
        // Mixed texts: an offline phrase wins over any other class.
        (Some(1), "HTTP 403 after dial tcp: i/o timeout", true),
        (
            Some(1),
            "HTTP 404: Not Found (error connecting to api.github.com)",
            true,
        ),
        (
            Some(4),
            "bad credentials; then connection reset by peer",
            true,
        ),
        (Some(1), "API rate limit exceeded; request timed out", true),
        (
            Some(127),
            "gh: no such file or directory; no route to host",
            true,
        ),
    ];
    for (exit, stderr, unreachable) in rows {
        let error = gh_failure(&classify(*exit, stderr));
        match (&error, unreachable) {
            (StateError::RemoteUnreachable(text), true) | (StateError::Denied(text), false) => {
                assert_eq!(text, stderr.trim(), "{exit:?} {stderr:?}");
            }
            _ => panic!("{exit:?} {stderr:?} gave {error:?}"),
        }
    }
}

#[test]
fn the_view_command_reads_the_merged_state() {
    assert_eq!(
        view_arguments("github.com/owner/name", 12),
        [
            "pr",
            "view",
            "12",
            "--repo=github.com/owner/name",
            "--json=state,mergedAt,mergeCommit"
        ]
    );
}

#[test]
fn a_request_merged_by_any_method_reads_as_merged() {
    // A merge commit, a squash and a rebase all answer `MERGED` with the commit on the base.
    assert_eq!(
        parse_request_state(
            r#"{"mergeCommit":{"oid":"abc123"},"mergedAt":"2026-01-01T00:00:00Z","state":"MERGED"}"#
        )
        .unwrap(),
        RequestState::Merged {
            commit: Some("abc123".to_string())
        }
    );
    // A merge time alone is a merge.
    assert_eq!(
        parse_request_state(r#"{"mergeCommit":null,"mergedAt":"2026-01-01T00:00:00Z"}"#).unwrap(),
        RequestState::Merged { commit: None }
    );
    assert_eq!(
        parse_request_state(r#"{"mergeCommit":null,"mergedAt":null,"state":"OPEN"}"#).unwrap(),
        RequestState::Open
    );
    assert_eq!(
        parse_request_state(r#"{"mergeCommit":null,"mergedAt":null,"state":"CLOSED"}"#).unwrap(),
        RequestState::Closed
    );
    assert!(matches!(
        parse_request_state("not json"),
        Err(StateError::Denied(_))
    ));
}

/// A fake `gh` in its own temporary directory: it writes its arguments, one per line, to
/// `args` beside it, and prints `reply` (or prints `reply` on stderr and fails when `fails`).
#[cfg(unix)]
fn fake_gh(reply: &str, fails: bool) -> (tempfile::TempDir, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt as _;

    let directory = tempfile::tempdir().unwrap();
    let reply_path = directory.path().join("reply");
    std::fs::write(&reply_path, reply).unwrap();
    let program = directory.path().join("gh");
    let (stream, status) = if fails { (" >&2", 1) } else { ("", 0) };
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\nhere=$(dirname \"$0\")\nprintf '%s\\n' \"$@\" > \"$here/args\"\ncat \"$here/reply\"{stream}\nexit {status}\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    (directory, program)
}

#[cfg(unix)]
fn gh_requests(directory: &tempfile::TempDir, program: std::path::PathBuf) -> GhPullRequests {
    GhPullRequests::new(
        directory.path().to_path_buf(),
        "https://github.com/owner/name.git".to_string(),
    )
    .with_program(program)
}

#[cfg(unix)]
fn recorded_arguments(directory: &tempfile::TempDir) -> Vec<String> {
    std::fs::read_to_string(directory.path().join("args"))
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

// A squash-merged request: the real `gh` path builds the view command and reads it as merged.
#[cfg(unix)]
#[test]
fn gh_reads_a_squash_merged_request_as_merged() {
    let (directory, program) = fake_gh(
        r#"{"mergeCommit":{"oid":"5a5a5a"},"mergedAt":"2026-01-01T00:00:00Z","state":"MERGED"}"#,
        false,
    );
    let requests = gh_requests(&directory, program);
    let state = futures::executor::block_on(requests.state(42)).unwrap();
    assert_eq!(
        state,
        RequestState::Merged {
            commit: Some("5a5a5a".to_string())
        }
    );
    assert_eq!(
        recorded_arguments(&directory),
        view_arguments("github.com/owner/name", 42)
    );
}

#[cfg(unix)]
#[test]
fn gh_reads_an_open_request_and_a_failure() {
    let (directory, program) = fake_gh(
        r#"{"mergeCommit":null,"mergedAt":null,"state":"OPEN"}"#,
        false,
    );
    let requests = gh_requests(&directory, program);
    assert_eq!(
        futures::executor::block_on(requests.state(3)).unwrap(),
        RequestState::Open
    );

    let (directory, program) = fake_gh("could not resolve host: api.github.com", true);
    let requests = gh_requests(&directory, program);
    assert!(matches!(
        futures::executor::block_on(requests.state(3)),
        Err(StateError::RemoteUnreachable(_))
    ));
}

// A document write is judged against main when the request is sent, and the forge merges it
// later with no second look, so two writes from one base could both land: it is refused here.
#[gpui::test]
async fn a_document_write_is_refused_on_an_authority_that_lands_by_pull_request(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let forge = Arc::new(FakePullRequests::default());
    let engine = open(&remote, &forge, cx).await;

    let copy = engine
        .change("amber-otter-0001", &[new_task("alpha", "a1")])
        .await;
    let folder = bongos_project_repo_model::documents::TaskFolder::new("tasks/alpha").unwrap();
    engine
        .repo
        .record_document_write(
            &copy.change_id,
            &folder,
            &bongos_project_repo::CommitId(remote.initial.clone()),
        )
        .unwrap();
    match engine.land(&copy).await {
        LandingResult::Refused { reasons } => assert_eq!(
            reasons,
            vec![bongos_project_repo::LandingRefusal::DocumentByPullRequest]
        ),
        other => panic!("expected a refusal, got {other:?}"),
    }

    assert_eq!(remote.value(&format!("refs/heads/{}", copy.branch)), None);
    assert!(forge.opened.lock().is_empty());
    assert_eq!(remote.main().as_deref(), Some(remote.initial.as_str()));
}

// The remote's address is read from the named directory's repository, whatever git variables the
// process inherited.
#[cfg(unix)]
#[test]
fn the_remote_url_is_the_named_directorys_whatever_git_variables_are_inherited() {
    let test = "pull_request_tests::the_remote_url_is_the_named_directorys_whatever_git_variables_are_inherited";
    if bongos_git::testing::in_hostile_child() {
        let work = std::path::PathBuf::from(
            std::env::var_os(bongos_git::testing::WORK_VARIABLE).expect("the work directory"),
        );
        let (directory, program) = fake_gh(r#"{"mergedAt":null,"state":"OPEN"}"#, false);
        let requests = GhPullRequests::new(work, "origin".to_string()).with_program(program);
        futures::executor::block_on(requests.state(42)).unwrap();
        assert_eq!(
            recorded_arguments(&directory),
            view_arguments("github.com/owner/work", 42)
        );
        return;
    }
    let decoy = bongos_test_support::git::TempRepo::new();
    decoy.commit_all("decoy");
    decoy.git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/owner/decoy.git",
    ]);
    let work = bongos_test_support::git::TempRepo::new();
    work.commit_all("work");
    work.git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/owner/work.git",
    ]);
    let output = bongos_git::testing::hostile_child(test, decoy.path(), work.path());
    assert!(
        bongos_git::testing::passed(&output),
        "the child run failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

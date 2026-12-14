use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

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
    NewPullRequest, PullRequests, create_arguments, gh_failure, list_arguments, repository_of,
};

/// The forge, in memory: it numbers the requests it opens.
#[derive(Default)]
struct FakePullRequests {
    opened: Mutex<Vec<NewPullRequest>>,
    next: AtomicU64,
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
            assert!(reasons.iter().any(|reason| reason.contains("not today")))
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
            reason.contains("holds commits this change does not contain")
                && reason.contains(&copy.branch),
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
    assert!(matches!(
        gh_failure("error connecting to api.github.com: could not resolve host"),
        StateError::RemoteUnreachable(_)
    ));
    assert!(matches!(
        gh_failure("Post https://api.github.com/graphql: dial tcp: i/o timeout"),
        StateError::RemoteUnreachable(_)
    ));
    assert!(matches!(
        gh_failure("GraphQL: Resource not accessible by integration"),
        StateError::Denied(_)
    ));
}

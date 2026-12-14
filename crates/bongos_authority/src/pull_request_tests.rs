use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bongos_project_repo::{
    AuthoritySystem as _, ChangeState, CheckInput, CheckOutcome, CheckPhase, LandingCheck,
    LandingResult, SENT_AS_PULL_REQUEST, StateError,
};
use bongos_project_repo_model::authority::LandingPath;
use futures::future::BoxFuture;
use gpui::TestAppContext;
use parking_lot::Mutex;

use crate::landing_tests::{Engine, Remote, TestTimer, new_task};
use crate::pull_request::{NewPullRequest, PullRequests, create_arguments};

/// The forge, in memory: it numbers the requests it opens and knows which commits were merged.
#[derive(Default)]
struct FakePullRequests {
    opened: Mutex<Vec<NewPullRequest>>,
    merged: Mutex<BTreeSet<String>>,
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

    fn on_main(&self, commit: &str) -> BoxFuture<'static, Result<bool, StateError>> {
        let merged = self.merged.lock().contains(commit);
        Box::pin(futures::future::ready(Ok(merged)))
    }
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

    // Someone merges the request: the remote main holds the sent commit.
    remote.run_in_remote(&["update-ref", "refs/heads/main", &sent]);
    forge.merged.lock().insert(sent.clone());
    engine.system.refresh().await.unwrap();
    engine.system.adoption_settled().await;

    assert_eq!(engine.state_of(&copy), ChangeState::Landed);
    let row = engine.repo.change(&copy.change_id).unwrap().unwrap();
    assert_eq!(row.commit.as_deref(), Some(sent.as_str()));
    assert_eq!(engine.main().await, sent);
}

#[test]
fn the_create_command_passes_user_text_joined_to_its_flags() {
    let arguments = create_arguments(&NewPullRequest {
        base: "main".to_string(),
        head: "work/x".to_string(),
        title: "--web".to_string(),
        body: "-R other/repo".to_string(),
    });
    assert_eq!(
        arguments,
        [
            "pr",
            "create",
            "--base=main",
            "--head=work/x",
            "--title=--web",
            "--body=-R other/repo"
        ]
    );
}

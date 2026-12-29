//! Tests of the review store against the fake GitHub, real git in a temporary directory standing
//! in for GitHub, and a fake clock.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use bongos_review_model::{
    Checks, Clock, Comment, FakeClock, FakeGitHub, GhError, GhStatus, GitHub, NewThread, Operation,
    PrKey, PrState, PullRequest, RefName, Side, StackEntry, Thread, ThreadState, Verdict,
};
use futures::channel::{mpsc, oneshot};
use futures::future::{BoxFuture, Shared};
use futures::{FutureExt as _, StreamExt as _};
use gpui::{AppContext as _, Entity, TestAppContext};
use tempfile::TempDir;

use crate::gh::{GhStatusModel, set_gh_client};
use crate::objects::{DiffBase, ReviewRef, review_ref};
use crate::objects_tests::{Fixture, PR, pr};
use crate::refresh::BannerKind;
use crate::state::ViewStateStore;
use crate::store::{
    Fetch, HeadMoved, PrData, PrSession, PrSessionEvent, RefreshError, RefreshProblem, Refreshed,
    ReviewStore, ReviewStoreEvent,
};
use crate::view::ReviewView;
use settings::SettingsStore;

pub(crate) const TASK: &str = "l1";
const START: u64 = 1_700_000_000;

/// Holds `fetch_threads` once: says when the call arrived and answers only when released.
struct Gate {
    arrived: Option<oneshot::Sender<()>>,
    release: Shared<oneshot::Receiver<()>>,
}

/// The fake GitHub, counting the calls of each operation, with an optional [`Gate`].
pub(crate) struct Counted {
    inner: Arc<FakeGitHub>,
    calls: Mutex<HashMap<Operation, usize>>,
    gate: Mutex<Option<Gate>>,
}

impl Counted {
    fn count(&self, operation: Operation) {
        *self.calls.lock().unwrap().entry(operation).or_default() += 1;
    }

    pub(crate) fn calls(&self, operation: Operation) -> usize {
        self.calls
            .lock()
            .unwrap()
            .get(&operation)
            .copied()
            .unwrap_or_default()
    }
}

impl GitHub for Counted {
    fn auth_status(&self) -> BoxFuture<'static, Result<(), GhError>> {
        self.count(Operation::AuthStatus);
        self.inner.auth_status()
    }

    fn fetch_pr(&self, key: PrKey) -> BoxFuture<'static, Result<PullRequest, GhError>> {
        self.count(Operation::FetchPr);
        self.inner.fetch_pr(key)
    }

    fn fetch_threads(&self, key: PrKey) -> BoxFuture<'static, Result<Vec<Thread>, GhError>> {
        self.count(Operation::FetchThreads);
        // The fake reads its state now, so a held call answers what GitHub said before a write.
        let answer = self.inner.fetch_threads(key);
        match self.gate.lock().unwrap().take() {
            Some(mut gate) => {
                if let Some(arrived) = gate.arrived.take() {
                    arrived.send(()).unwrap();
                }
                async move {
                    gate.release.await.unwrap();
                    answer.await
                }
                .boxed()
            }
            None => answer,
        }
    }

    fn fetch_stack(
        &self,
        key: PrKey,
        base_ref: RefName,
        head_ref: RefName,
    ) -> BoxFuture<'static, Result<Vec<StackEntry>, GhError>> {
        self.count(Operation::FetchStack);
        self.inner.fetch_stack(key, base_ref, head_ref)
    }

    fn reply(
        &self,
        thread_id: String,
        body: String,
    ) -> BoxFuture<'static, Result<Comment, GhError>> {
        self.inner.reply(thread_id, body)
    }

    fn set_resolved(
        &self,
        thread_id: String,
        resolved: bool,
    ) -> BoxFuture<'static, Result<(), GhError>> {
        self.inner.set_resolved(thread_id, resolved)
    }

    fn new_thread(
        &self,
        key: PrKey,
        thread: NewThread,
    ) -> BoxFuture<'static, Result<String, GhError>> {
        self.inner.new_thread(key, thread)
    }

    fn pr_comment(&self, key: PrKey, body: String) -> BoxFuture<'static, Result<String, GhError>> {
        self.inner.pr_comment(key, body)
    }

    fn submit_review(
        &self,
        key: PrKey,
        commit: String,
        verdict: Verdict,
        body: String,
    ) -> BoxFuture<'static, Result<String, GhError>> {
        self.inner.submit_review(key, commit, verdict, body)
    }
}

pub(crate) fn pull_request(head: &str, base: &str) -> PullRequest {
    PullRequest {
        key: pr(),
        title: "Round invoices half-up".into(),
        state: PrState::Open,
        is_draft: false,
        author: "alice".into(),
        body: "Rounds totals.".into(),
        base_ref: RefName::new(base).unwrap(),
        head_ref: RefName::new("feature").unwrap(),
        head_oid: head.into(),
        is_cross_repository: false,
        labels: Vec::new(),
        reviewers: Vec::new(),
        linked_issues: Vec::new(),
        checks: Checks::default(),
    }
}

pub(crate) fn thread(body: &str) -> Thread {
    Thread {
        id: "T1".into(),
        path: "a.txt".into(),
        line: Some(1),
        start_line: None,
        original_line: Some(1),
        side: Side::Right,
        state: ThreadState::Open,
        outdated: false,
        diff_hunk: "@@ -0,0 +1 @@".into(),
        comments: vec![Comment {
            id: format!("C-{body}"),
            author: "bob".into(),
            body: body.into(),
            created_at: "2020-01-01T10:00:00Z".into(),
            url: "https://github.com/acme/widgets/pull/2#discussion_r1".into(),
            by_viewer: false,
        }],
    }
}

/// `main` with `base.txt`, and the pull request on `feature` adding `a.txt`. Returns its head.
pub(crate) fn simple_pr(fixture: &Fixture) -> String {
    let main = fixture.commit(&[("base.txt", b"base\n")], "base");
    fixture.push(&main, "refs/heads/main");
    fixture.git(&fixture.seed(), &["checkout", "-b", "feature"]);
    let head = fixture.commit(&[("a.txt", b"a\n")], "add a");
    fixture.push(&head, &format!("refs/pull/{PR}/head"));
    head
}

pub(crate) struct Setup {
    pub(crate) fixture: Fixture,
    pub(crate) fake: Arc<FakeGitHub>,
    pub(crate) client: Arc<Counted>,
    git_fetches: Arc<AtomicUsize>,
    clock: Arc<FakeClock>,
    cache: TempDir,
    pub(crate) store: Entity<ReviewStore>,
}

impl Setup {
    pub(crate) fn new(fixture: Fixture, cx: &mut TestAppContext) -> Self {
        cx.executor().allow_parking();
        let fake = Arc::new(FakeGitHub::new());
        fake.set_threads(pr(), vec![thread("first")]);
        fake.set_stack(pr(), Vec::new());
        let client = Arc::new(Counted {
            inner: fake.clone(),
            calls: Mutex::default(),
            gate: Mutex::default(),
        });
        cx.update(|cx| set_gh_client(Some(client.clone()), cx));
        let clock = Arc::new(FakeClock::at_unix_seconds(START));
        let cache = tempfile::tempdir().unwrap();
        let git_fetches = Arc::new(AtomicUsize::new(0));
        let store = new_store(&fixture, &cache, clock.clone(), git_fetches.clone(), cx);
        Self {
            fixture,
            fake,
            client,
            git_fetches,
            clock,
            cache,
            store,
        }
    }

    pub(crate) fn session(&self, cx: &mut TestAppContext) -> Entity<PrSession> {
        session_of(&self.store, cx)
    }

    fn cache_dir(&self) -> PathBuf {
        self.cache
            .path()
            .join(TASK)
            .join("acme")
            .join("widgets")
            .join("2")
    }

    fn review_refs(&self) -> String {
        self.fixture.git(
            &self.fixture.mirror_path(),
            &[
                "for-each-ref",
                "--format=%(refname)",
                &format!("refs/bongos/review/{PR}/"),
            ],
        )
    }
}

fn new_store(
    fixture: &Fixture,
    cache: &TempDir,
    clock: Arc<FakeClock>,
    git_fetches: Arc<AtomicUsize>,
    cx: &mut TestAppContext,
) -> Entity<ReviewStore> {
    let objects = fixture.store().with_before_fetch(move |_| {
        git_fetches.fetch_add(1, Ordering::SeqCst);
    });
    let clock: Arc<dyn Clock> = clock;
    cx.new(|_| ReviewStore::new(objects, cache.path().to_path_buf(), clock))
}

fn session_of(store: &Entity<ReviewStore>, cx: &mut TestAppContext) -> Entity<PrSession> {
    store.update(cx, |store, cx| store.session(TASK, pr(), None, cx).unwrap())
}

pub(crate) async fn refresh(session: &Entity<PrSession>, cx: &mut TestAppContext) -> Refreshed {
    let task = session.update(cx, |session, cx| session.refresh(cx));
    task.await
}

pub(crate) fn fresh(refreshed: Refreshed) -> Arc<PrData> {
    match refreshed {
        Refreshed::Fresh(data) => data,
        other => panic!("expected a fresh copy, got {other:?}"),
    }
}

fn record_head_moves(
    session: &Entity<PrSession>,
    cx: &mut TestAppContext,
) -> mpsc::UnboundedReceiver<HeadMoved> {
    let (sender, receiver) = mpsc::unbounded();
    cx.update(|cx| {
        cx.subscribe(session, move |_, event: &PrSessionEvent, _| {
            if let PrSessionEvent::HeadMoved(moved) = event {
                sender.unbounded_send(moved.clone()).unwrap();
            }
        })
        .detach();
    });
    receiver
}

fn paths(data: &PrData) -> Vec<&str> {
    data.files.iter().map(|file| file.path.as_str()).collect()
}

#[gpui::test]
async fn two_refreshes_at_once_make_one_fetch_of_each_kind(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let head = simple_pr(&fixture);
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&head, "main"));
    let session = setup.session(cx);

    let (first, second) =
        session.update(cx, |session, cx| (session.refresh(cx), session.refresh(cx)));
    let first = fresh(first.await);
    let second = fresh(second.await);

    assert!(Arc::ptr_eq(&first, &second), "one result for both");
    assert_eq!(setup.client.calls(Operation::FetchPr), 1);
    assert_eq!(setup.client.calls(Operation::FetchThreads), 1);
    assert_eq!(setup.client.calls(Operation::FetchStack), 1);
    assert_eq!(setup.git_fetches.load(Ordering::SeqCst), 1);
    assert_eq!(first.pr.head_oid, head);
    assert_eq!(paths(&first), ["a.txt"]);
    assert_eq!(first.threads, vec![thread("first")]);
    assert_eq!(
        first.fetched_at,
        SystemTime::UNIX_EPOCH + Duration::from_secs(START)
    );
    assert_eq!(
        cx.update(|cx| GhStatusModel::global(cx).read(cx).status()),
        Some(GhStatus::Ready)
    );
}

#[gpui::test]
async fn offline_returns_the_cache_with_its_time(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let head = simple_pr(&fixture);
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&head, "main"));
    let session = setup.session(cx);
    let good = fresh(refresh(&session, cx).await);

    setup.clock.advance(Duration::from_secs(600));
    setup.fake.fail_next(Operation::FetchPr, GhError::Offline);
    let offline = refresh(&session, cx).await;

    let Refreshed::Offline {
        cached: Some(cached),
    } = &offline
    else {
        panic!("expected the cached copy offline, got {offline:?}");
    };
    assert!(Arc::ptr_eq(cached, &good));
    assert_eq!(
        offline.as_of(),
        Some(SystemTime::UNIX_EPOCH + Duration::from_secs(START))
    );
    assert_eq!(
        offline.message().as_deref(),
        Some("GitHub is unreachable; showing the cached copy")
    );
    assert_eq!(
        session.read_with(cx, |session, _| session.data()),
        Some(good)
    );
    assert_eq!(
        cx.update(|cx| GhStatusModel::global(cx).read(cx).status()),
        Some(GhStatus::Offline)
    );
}

#[gpui::test]
async fn first_use_offline_with_no_cache_says_nothing_fetched_yet(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let setup = Setup::new(fixture, cx);
    setup.fake.fail_next(Operation::FetchPr, GhError::Offline);
    let session = setup.session(cx);

    let offline = refresh(&session, cx).await;

    assert!(matches!(offline, Refreshed::Offline { cached: None }));
    assert_eq!(offline.as_of(), None);
    assert_eq!(
        offline.message().as_deref(),
        Some("GitHub is unreachable; nothing fetched yet")
    );
    assert_eq!(session.read_with(cx, |session, _| session.data()), None);
    assert_eq!(setup.git_fetches.load(Ordering::SeqCst), 0);
    assert!(!setup.cache_dir().exists());
}

#[gpui::test]
async fn a_moved_head_emits_old_and_new_sha_and_the_changed_files(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let old = simple_pr(&fixture);
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&old, "main"));
    let session = setup.session(cx);
    let mut moves = record_head_moves(&session, cx);
    fresh(refresh(&session, cx).await);

    let new = setup
        .fixture
        .commit(&[("a.txt", b"a, changed\n"), ("b.txt", b"b\n")], "more");
    setup.fixture.push(&new, &format!("refs/pull/{PR}/head"));
    setup.fake.set_pr(pull_request(&new, "main"));
    let data = fresh(refresh(&session, cx).await);

    assert_eq!(
        moves.next().await,
        Some(HeadMoved {
            old,
            new: new.clone(),
            changed_files: vec!["a.txt".into(), "b.txt".into()],
        })
    );
    assert_eq!(data.pr.head_oid, new);
    assert_eq!(paths(&data), ["a.txt", "b.txt"]);

    // A refresh that finds the same head says nothing about it.
    fresh(refresh(&session, cx).await);
    assert!(moves.try_recv().is_err(), "no second head move");
}

#[gpui::test]
async fn a_force_pushed_head_still_lists_changed_files_from_prev_head(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let old = simple_pr(&fixture);
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&old, "main"));
    let session = setup.session(cx);
    let mut moves = record_head_moves(&session, cx);
    fresh(refresh(&session, cx).await);

    // The branch is rewritten: the old head is no longer in the pull request's history.
    setup
        .fixture
        .git(&setup.fixture.seed(), &["reset", "--hard", "main"]);
    let new = setup.fixture.commit(&[("c.txt", b"c\n")], "start over");
    setup.fixture.push(&new, &format!("refs/pull/{PR}/head"));
    setup.fake.set_pr(pull_request(&new, "main"));
    let data = fresh(refresh(&session, cx).await);

    let moved = moves.next().await.unwrap();
    assert_eq!(
        (moved.old.as_str(), moved.new.as_str()),
        (old.as_str(), new.as_str())
    );
    assert_eq!(moved.changed_files, ["a.txt", "c.txt"]);
    assert_eq!(paths(&data), ["c.txt"]);
    let prev_head = setup.fixture.git(
        &setup.fixture.mirror_path(),
        &["rev-parse", &review_ref(PR, ReviewRef::PrevHead)],
    );
    assert_eq!(prev_head, old);
}

#[gpui::test]
async fn a_retargeted_base_is_followed(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let head = fixture.stack();
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&head, "parent"));
    let session = setup.session(cx);
    let stacked = fresh(refresh(&session, cx).await);
    assert_eq!(paths(&stacked), ["child.txt"]);

    // The parent merged and GitHub retargeted the pull request to main.
    setup.fake.set_pr(pull_request(&head, "main"));
    let retargeted = fresh(refresh(&session, cx).await);

    assert_eq!(retargeted.pr.base_ref.as_str(), "main");
    assert_eq!(paths(&retargeted), ["child.txt", "parent.txt"]);
}

#[gpui::test]
async fn a_cache_from_a_previous_store_loads(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let head = simple_pr(&fixture);
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&head, "main"));
    let session = setup.session(cx);
    let good = fresh(refresh(&session, cx).await);
    let fetches_before = setup.client.calls(Operation::FetchPr);

    let later = new_store(
        &setup.fixture,
        &setup.cache,
        setup.clock.clone(),
        setup.git_fetches.clone(),
        cx,
    );
    let reopened = session_of(&later, cx);
    let loaded = reopened.read_with(cx, |session, _| session.cache_loaded());
    loaded.await;

    assert_eq!(
        reopened
            .read_with(cx, |session, _| session.data())
            .as_deref(),
        Some(good.as_ref())
    );
    assert_eq!(setup.client.calls(Operation::FetchPr), fetches_before);
}

#[gpui::test]
async fn a_failed_fetch_keeps_the_cache_and_names_the_fetch(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let head = simple_pr(&fixture);
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&head, "main"));
    let session = setup.session(cx);
    let good = fresh(refresh(&session, cx).await);
    let fetched_at_file = setup.cache_dir().join("fetched_at");
    let written = std::fs::read_to_string(&fetched_at_file).unwrap();
    setup.clock.advance(Duration::from_secs(60));

    for (operation, fetch) in [
        (Operation::FetchPr, Fetch::PullRequest),
        (Operation::FetchThreads, Fetch::Threads),
        (Operation::FetchStack, Fetch::Stack),
    ] {
        setup
            .fake
            .fail_next(operation, GhError::Other("HTTP 502".into()));
        let failed = refresh(&session, cx).await;
        let Refreshed::Failed {
            cached: Some(cached),
            error,
        } = &failed
        else {
            panic!("expected a failure for {fetch}, got {failed:?}");
        };
        assert!(Arc::ptr_eq(cached, &good));
        assert_eq!(
            error,
            &RefreshError::Fetch {
                fetch,
                message: "The GitHub CLI failed: HTTP 502".into(),
            }
        );
        assert!(
            failed
                .message()
                .unwrap()
                .starts_with(&format!("could not fetch {fetch}"))
        );
    }

    // GitHub reports a head that the git fetch never finds.
    setup.fake.set_pr(pull_request(&"0".repeat(40), "main"));
    let failed = refresh(&session, cx).await;
    let Refreshed::Failed { cached, error } = &failed else {
        panic!("expected a failure of the commits, got {failed:?}");
    };
    assert!(Arc::ptr_eq(cached.as_ref().unwrap(), &good));
    assert!(matches!(
        error,
        RefreshError::Fetch {
            fetch: Fetch::Commits,
            ..
        }
    ));

    assert_eq!(
        session.read_with(cx, |session, _| session.data()),
        Some(good)
    );
    assert_eq!(std::fs::read_to_string(&fetched_at_file).unwrap(), written);
}

#[gpui::test]
async fn an_interrupted_cache_write_is_refetched(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let head = simple_pr(&fixture);
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&head, "main"));
    let session = setup.session(cx);
    fresh(refresh(&session, cx).await);
    let dir = setup.cache_dir();
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "fetched_at",
            "files.json",
            "pr.json",
            "stack.json",
            "threads.json"
        ],
        "every file in place and no temporary file left"
    );

    // A write killed after `fetched_at` was removed and while a part was being written.
    std::fs::remove_file(dir.join("fetched_at")).unwrap();
    std::fs::write(dir.join(".threads.json.tmp"), "[{\"id\":").unwrap();
    setup.fake.set_threads(pr(), vec![thread("second")]);

    let later = new_store(
        &setup.fixture,
        &setup.cache,
        setup.clock.clone(),
        setup.git_fetches.clone(),
        cx,
    );
    let reopened = session_of(&later, cx);
    let loaded = reopened.read_with(cx, |session, _| session.cache_loaded());
    loaded.await;
    assert_eq!(reopened.read_with(cx, |session, _| session.data()), None);

    let data = fresh(refresh(&reopened, cx).await);
    assert_eq!(data.threads, vec![thread("second")]);
    assert_eq!(setup.client.calls(Operation::FetchPr), 2);
    assert!(dir.join("fetched_at").exists());
    let leftovers = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.ends_with(".tmp") && name != ".threads.json.tmp")
        .collect::<Vec<_>>();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    let again = new_store(
        &setup.fixture,
        &setup.cache,
        setup.clock.clone(),
        setup.git_fetches.clone(),
        cx,
    );
    let third = session_of(&again, cx);
    let loaded = third.read_with(cx, |session, _| session.cache_loaded());
    loaded.await;
    assert_eq!(
        third.read_with(cx, |session, _| session.data()).as_deref(),
        Some(data.as_ref())
    );
}

#[gpui::test]
async fn a_refetch_after_a_write_wins_over_the_refresh_in_flight(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let head = simple_pr(&fixture);
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&head, "main"));
    let (arrived, has_arrived) = oneshot::channel();
    let (release, released) = oneshot::channel();
    *setup.client.gate.lock().unwrap() = Some(Gate {
        arrived: Some(arrived),
        release: released.shared(),
    });
    let session = setup.session(cx);

    let in_flight = session.update(cx, |session, cx| session.refresh(cx));
    has_arrived.await.unwrap();
    // The write lands on GitHub while the refresh's threads answer is already on its way.
    setup
        .fake
        .set_threads(pr(), vec![thread("first"), thread("reply")]);
    let (after_write, joined, second_refetch) = session.update(cx, |session, cx| {
        (
            session.refetch_after_write(cx),
            session.refresh(cx),
            session.refetch_after_write(cx),
        )
    });
    release.send(()).unwrap();

    let early = fresh(in_flight.await);
    let joined = fresh(joined.await);
    let late = fresh(after_write.await);
    let second_refetch = fresh(second_refetch.await);

    assert_eq!(early.threads, vec![thread("first")]);
    assert!(
        Arc::ptr_eq(&early, &joined),
        "a plain refresh joins the one running"
    );
    assert_eq!(late.threads, vec![thread("first"), thread("reply")]);
    assert!(
        Arc::ptr_eq(&late, &second_refetch),
        "refetches waiting together share one"
    );
    assert_eq!(setup.client.calls(Operation::FetchThreads), 2);
    assert_eq!(
        session
            .read_with(cx, |session, _| session.data())
            .map(|data| data.threads.clone()),
        Some(vec![thread("first"), thread("reply")])
    );
    assert!(!session.read_with(cx, |session, _| session.is_refreshing()));
}

#[gpui::test]
async fn a_session_started_while_a_task_ends_keeps_the_refs(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let head = simple_pr(&fixture);
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&head, "main"));
    let (arrived, has_arrived) = oneshot::channel();
    let (release, released) = oneshot::channel();
    *setup.client.gate.lock().unwrap() = Some(Gate {
        arrived: Some(arrived),
        release: released.shared(),
    });
    let session = setup.session(cx);
    let in_flight = session.update(cx, |session, cx| session.refresh(cx));
    has_arrived.await.unwrap();

    let ending = setup.store.update(cx, |store, cx| store.end_task(TASK, cx));
    // A new session for the same pull request starts before the cleanup runs.
    let replacement = setup.session(cx);
    assert_ne!(replacement.entity_id(), session.entity_id());
    release.send(()).unwrap();
    in_flight.await;
    ending.await;

    assert!(
        setup
            .review_refs()
            .contains(&review_ref(PR, ReviewRef::Head)),
        "the new session's refs stay"
    );
}

pub(crate) mod work {
    use bongos_work::{WorkDirs, WorkSettings, WorkStore};
    use bongos_work_model::layout;
    use fs::RealFs;
    use gpui::UpdateGlobal as _;
    use settings::{Settings as _, SettingsStore};

    use super::*;

    pub(crate) fn task_toml(status: &str) -> String {
        format!(
            "schema = 1\nid = \"{TASK}\"\ngoal = \"Review the rounding\"\nkind = \"review\"\n\
             status = \"{status}\"\ncreated = 2020-01-01T10:00:00Z\n"
        )
    }

    pub(crate) fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// A project with one review leaf `l1`; returns the leaf's task file.
    pub(crate) fn seed(root: &Path) -> PathBuf {
        let project = layout::project_dir(root, "invoicing");
        write(
            &layout::project_file(&project),
            "schema = 1\ntitle = \"Invoicing\"\nrepositories = [\"invoicing\"]\n",
        );
        write(
            &layout::task_file(&project),
            "schema = 1\nid = \"g1\"\ngoal = \"Invoicing\"\nkind = \"pr-ship\"\n\
             status = \"open\"\ncreated = 2020-01-01T10:00:00Z\n",
        );
        let leaf = layout::task_file(&layout::child_dir(&project, "review-rounding"));
        write(&leaf, &task_toml("open"));
        leaf
    }

    pub(crate) fn work_store(root: &Path, cx: &mut TestAppContext) -> Entity<WorkStore> {
        cx.update(|cx| {
            let settings = SettingsStore::test(cx);
            cx.set_global(settings);
            WorkSettings::register(cx);
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    content.work.get_or_insert_default().enabled = Some(true);
                    content.project_repository.get_or_insert_default().enabled = Some(false);
                });
            });
        });
        let fs = Arc::new(RealFs::new(None, cx.executor()));
        let dirs = WorkDirs::for_test(root.to_path_buf());
        cx.new(|cx| WorkStore::new(fs, dirs, cx))
    }

    /// Waits until the work store has read the leaf with `status`.
    pub(crate) async fn wait_for_status(
        work: &Entity<WorkStore>,
        status: bongos_work_model::Status,
        cx: &mut TestAppContext,
    ) {
        let (sender, mut changed) = mpsc::unbounded();
        let _subscription = cx.update(|cx| {
            cx.subscribe(work, move |_, _: &bongos_work::WorkStoreEvent, _| {
                sender.unbounded_send(()).ok();
            })
        });
        loop {
            let read = work.read_with(cx, |work, _| {
                work.snapshot().and_then(|tree| {
                    tree.task_by_id(TASK)
                        .and_then(|task| task.file.as_ref())
                        .map(|file| file.status)
                })
            });
            if read == Some(status) {
                return;
            }
            changed.next().await.unwrap();
        }
    }

    #[gpui::test]
    async fn marking_the_task_done_leaves_no_review_ref(cx: &mut TestAppContext) {
        let fixture = Fixture::new();
        let head = simple_pr(&fixture);
        let setup = Setup::new(fixture, cx);
        setup.fake.set_pr(pull_request(&head, "main"));
        let work_root = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(work_root.path())
            .unwrap()
            .join("bongos");
        let leaf = seed(&root);
        let work = work_store(&root, cx);
        wait_for_status(&work, bongos_work_model::Status::Open, cx).await;

        let (sender, mut ended) = mpsc::unbounded();
        cx.update(|cx| {
            setup
                .store
                .update(cx, |store, cx| store.observe_work_store(&work, cx));
            cx.subscribe(&setup.store, move |_, event: &ReviewStoreEvent, _| {
                sender.unbounded_send(event.clone()).unwrap();
            })
            .detach();
        });
        let session = setup.session(cx);
        fresh(refresh(&session, cx).await);
        assert!(
            setup
                .review_refs()
                .contains(&review_ref(PR, ReviewRef::Head))
        );
        // The first refresh's background snapshot write emits an event; consume it so it cannot race `TaskEnded`.
        assert!(matches!(
            ended.next().await,
            Some(ReviewStoreEvent::SnapshotsWritten { error: None, .. })
        ));

        write(&leaf, &task_toml("done"));
        wait_for_status(&work, bongos_work_model::Status::Done, cx).await;

        assert_eq!(
            ended.next().await,
            Some(ReviewStoreEvent::TaskEnded {
                task_id: TASK.into(),
                errors: Vec::new(),
            })
        );
        assert_eq!(setup.review_refs(), "");
        let after = refresh(&session, cx).await;
        assert!(matches!(
            after,
            Refreshed::Failed {
                error: RefreshError::Ended,
                ..
            }
        ));
    }
}

/// A Review tab on `session`, with the settings' defaults and the clock of the setup.
fn tab_of(
    setup: &Setup,
    session: &Entity<PrSession>,
    cx: &mut TestAppContext,
) -> (Entity<ReviewView>, TempDir) {
    cx.update(|cx| {
        if !cx.has_global::<SettingsStore>() {
            let store = SettingsStore::new(cx, &settings::default_settings());
            cx.set_global(store);
        }
    });
    let state = tempfile::tempdir().unwrap();
    let clock: Arc<dyn Clock> = setup.clock.clone();
    let store = ViewStateStore::new(state.path().to_path_buf());
    let view = cx.new(|cx| ReviewView::new(session.clone(), store, clock, cx));
    (view, state)
}

#[gpui::test]
async fn a_focus_refresh_fetches_at_61_seconds_and_not_at_59(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let head = simple_pr(&fixture);
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&head, "main"));
    let session = setup.session(cx);
    let (view, _state) = tab_of(&setup, &session, cx);
    fresh(refresh(&session, cx).await);
    assert_eq!(setup.client.calls(Operation::FetchPr), 1);

    setup.clock.advance(Duration::from_secs(59));
    let none = view.update(cx, |view, cx| view.focus_refresh(cx));
    assert!(none.is_none(), "59 seconds is recent enough");
    assert_eq!(setup.client.calls(Operation::FetchPr), 1);
    assert!(!session.read_with(cx, |session, _| session.is_refreshing()));

    setup.clock.advance(Duration::from_secs(2));
    let task = view
        .update(cx, |view, cx| view.focus_refresh(cx))
        .expect("61 seconds is old");
    let data = fresh(task.await);
    assert_eq!(setup.client.calls(Operation::FetchPr), 2);
    assert_eq!(
        data.fetched_at,
        SystemTime::UNIX_EPOCH + Duration::from_secs(START + 61)
    );

    // The fresh copy is recent again.
    assert!(view.update(cx, |view, cx| view.focus_refresh(cx)).is_none());
}

#[gpui::test]
async fn the_window_focusing_the_tab_refreshes_an_old_copy(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let head = simple_pr(&fixture);
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&head, "main"));
    let session = setup.session(cx);
    fresh(refresh(&session, cx).await);
    assert_eq!(setup.client.calls(Operation::FetchPr), 1);

    cx.update(|cx| {
        if !cx.has_global::<SettingsStore>() {
            let store = SettingsStore::new(cx, &settings::default_settings());
            cx.set_global(store);
        }
        theme_settings::init(theme::LoadThemes::JustBase, cx);
    });
    let state = tempfile::tempdir().unwrap();
    let clock: Arc<dyn Clock> = setup.clock.clone();
    let store = ViewStateStore::new(state.path().to_path_buf());
    let window = cx.add_window(|window, cx| {
        let mut view = ReviewView::new(session.clone(), store, clock, cx);
        view.watch_focus(window, cx);
        view
    });
    let view = window.root(cx).unwrap();
    let handle = view.read_with(cx, |view, cx| gpui::Focusable::focus_handle(view, cx));
    let cx = &mut gpui::VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();

    // Focus given while the copy is old: the focus event itself fetches.
    setup.clock.advance(Duration::from_secs(61));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.update(|window, _| window.blur());
    cx.run_until_parked();
    cx.update(|window, cx| window.focus(&handle, cx));
    cx.update(|window, cx| window.draw(cx).clear());
    cx.run_until_parked();
    assert_eq!(setup.client.calls(Operation::FetchPr), 2);
}

#[gpui::test]
async fn a_focus_refresh_during_a_manual_refresh_joins_it(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let head = simple_pr(&fixture);
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&head, "main"));
    let (arrived, has_arrived) = oneshot::channel();
    let (release, released) = oneshot::channel();
    *setup.client.gate.lock().unwrap() = Some(Gate {
        arrived: Some(arrived),
        release: released.shared(),
    });
    let session = setup.session(cx);
    let (view, _state) = tab_of(&setup, &session, cx);

    let manual = view.update(cx, |view, cx| view.refresh(cx));
    has_arrived.await.unwrap();
    // Long past the limit, so only the running refresh keeps the focus from fetching.
    setup.clock.advance(Duration::from_secs(3600));
    let focus = view
        .update(cx, |view, cx| view.focus_refresh(cx))
        .expect("the focus joins the running refresh");
    release.send(()).unwrap();

    let manual = fresh(manual.await);
    let focus = fresh(focus.await);
    assert!(Arc::ptr_eq(&manual, &focus), "one result for both");
    assert_eq!(setup.client.calls(Operation::FetchPr), 1);
    assert_eq!(setup.client.calls(Operation::FetchThreads), 1);
    assert_eq!(setup.git_fetches.load(Ordering::SeqCst), 1);
}

#[gpui::test]
async fn a_transient_failure_keeps_the_cache_and_the_banner_names_the_part(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::new();
    let head = simple_pr(&fixture);
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&head, "main"));
    let session = setup.session(cx);
    let (view, _state) = tab_of(&setup, &session, cx);
    let good = fresh(refresh(&session, cx).await);
    assert!(view.read_with(cx, |view, cx| view.banners(cx)).is_empty());

    setup
        .fake
        .fail_next(Operation::FetchThreads, GhError::Other("HTTP 502".into()));
    setup.clock.advance(Duration::from_secs(120));
    let failed = refresh(&session, cx).await;

    assert!(matches!(failed, Refreshed::Failed { .. }));
    assert_eq!(
        session.read_with(cx, |session, _| session.data()),
        Some(good),
        "the copy is kept"
    );
    let problem = session.read_with(cx, |session, _| session.problem().cloned());
    assert_eq!(
        problem,
        Some(RefreshProblem::Failed(RefreshError::Fetch {
            fetch: Fetch::Threads,
            message: "The GitHub CLI failed: HTTP 502".into(),
        }))
    );
    let banners = view.read_with(cx, |view, cx| view.banners(cx));
    assert_eq!(banners.len(), 1);
    assert_eq!(banners[0].kind, BannerKind::Failed);
    assert!(
        banners[0]
            .text
            .contains("could not fetch the review threads"),
        "{}",
        banners[0].text
    );
    assert!(banners[0].text.contains("as of"), "{}", banners[0].text);

    // The next refresh that works takes the banner away.
    fresh(refresh(&session, cx).await);
    assert!(session.read_with(cx, |session, _| session.problem().is_none()));
    assert!(view.read_with(cx, |view, cx| view.banners(cx)).is_empty());
}

#[gpui::test]
async fn the_diff_against_trunk_lists_the_files_against_the_default_branch(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::new();
    let head = fixture.stack();
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&head, "parent"));
    let session = setup.session(cx);
    let (view, _state) = tab_of(&setup, &session, cx);
    let own = fresh(refresh(&session, cx).await);
    assert_eq!(paths(&own), ["child.txt"]);

    let reload = view.update(cx, |view, cx| {
        view.toggle_trunk_diff(cx);
        view.refresh(cx)
    });
    assert_eq!(
        session.read_with(cx, |session, _| session.diff_base()),
        DiffBase::Trunk
    );
    let trunk = fresh(reload.await);
    assert_eq!(paths(&trunk), ["child.txt", "parent.txt"]);
    assert_eq!(
        view.read_with(cx, |view, cx| view.pr_files(cx).len()),
        2,
        "the file list reads the trunk list"
    );

    // Swapping back lists the pull request's own files again.
    let back = view.update(cx, |view, cx| {
        view.toggle_trunk_diff(cx);
        view.refresh(cx)
    });
    assert_eq!(paths(&fresh(back.await)), ["child.txt"]);
    assert!(
        session
            .update(cx, |session, cx| session.set_diff_base(DiffBase::Own, cx))
            .is_none(),
        "the same base asks for nothing"
    );
}

#[cfg(unix)]
#[test]
fn a_store_write_gives_a_new_file_the_mode_file_create_gives() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = TempDir::new().unwrap();
    let mode_of = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode();
    let reference = dir.path().join("reference");
    std::fs::File::create(&reference).unwrap();
    crate::store::write_atomic(dir.path(), "data.json", b"{}").unwrap();
    assert_eq!(mode_of(&dir.path().join("data.json")), mode_of(&reference));
}

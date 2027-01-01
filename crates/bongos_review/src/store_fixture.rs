//! The fixtures of the store tests: the fake GitHub with counted calls, the setup of a store and
//! the work store of a task. Shared with the tests of `bongos_review_ui`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bongos_review_model::{
    Checks, Clock, Comment, FakeClock, FakeGitHub, GhError, GitHub, NewThread, Operation, PrKey,
    PrState, PullRequest, RefName, Side, StackEntry, Thread, ThreadState, Verdict,
};
use futures::channel::{mpsc, oneshot};
use futures::future::{BoxFuture, Shared};
use futures::{FutureExt as _, StreamExt as _};
use gpui::{AppContext as _, Entity, TestAppContext};
use tempfile::TempDir;

use crate::gh::set_gh_client;
use crate::objects_fixture::{Fixture, PR, pr};
use crate::store::{HeadMoved, PrData, PrSession, PrSessionEvent, Refreshed, ReviewStore};

pub const TASK: &str = "l1";
pub const START: u64 = 1_700_000_000;

/// Holds `fetch_threads` once: says when the call arrived and answers only when released.
pub struct Gate {
    pub arrived: Option<oneshot::Sender<()>>,
    pub release: Shared<oneshot::Receiver<()>>,
}

/// The fake GitHub, counting the calls of each operation, with an optional [`Gate`].
pub struct Counted {
    inner: Arc<FakeGitHub>,
    calls: Mutex<HashMap<Operation, usize>>,
    pub gate: Mutex<Option<Gate>>,
}

impl Counted {
    pub fn count(&self, operation: Operation) {
        *self.calls.lock().unwrap().entry(operation).or_default() += 1;
    }

    pub fn calls(&self, operation: Operation) -> usize {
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

pub fn pull_request(head: &str, base: &str) -> PullRequest {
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

pub fn thread(body: &str) -> Thread {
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
pub fn simple_pr(fixture: &Fixture) -> String {
    let main = fixture.commit(&[("base.txt", b"base\n")], "base");
    fixture.push(&main, "refs/heads/main");
    fixture.git(&fixture.seed(), &["checkout", "-b", "feature"]);
    let head = fixture.commit(&[("a.txt", b"a\n")], "add a");
    fixture.push(&head, &format!("refs/pull/{PR}/head"));
    head
}

pub struct Setup {
    pub fixture: Fixture,
    pub fake: Arc<FakeGitHub>,
    pub client: Arc<Counted>,
    pub git_fetches: Arc<AtomicUsize>,
    pub clock: Arc<FakeClock>,
    pub cache: TempDir,
    pub store: Entity<ReviewStore>,
}

impl Setup {
    pub fn new(fixture: Fixture, cx: &mut TestAppContext) -> Self {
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

    pub fn session(&self, cx: &mut TestAppContext) -> Entity<PrSession> {
        session_of(&self.store, cx)
    }

    pub fn cache_dir(&self) -> PathBuf {
        self.cache
            .path()
            .join(TASK)
            .join("acme")
            .join("widgets")
            .join("2")
    }

    pub fn review_refs(&self) -> String {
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

pub fn new_store(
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

pub fn session_of(store: &Entity<ReviewStore>, cx: &mut TestAppContext) -> Entity<PrSession> {
    store.update(cx, |store, cx| store.session(TASK, pr(), None, cx).unwrap())
}

pub async fn refresh(session: &Entity<PrSession>, cx: &mut TestAppContext) -> Refreshed {
    let task = session.update(cx, |session, cx| session.refresh(cx));
    task.await
}

pub fn fresh(refreshed: Refreshed) -> Arc<PrData> {
    match refreshed {
        Refreshed::Fresh(data) => data,
        other => panic!("expected a fresh copy, got {other:?}"),
    }
}

pub fn record_head_moves(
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

pub fn paths(data: &PrData) -> Vec<&str> {
    data.files.iter().map(|file| file.path.as_str()).collect()
}

pub mod work {
    use bongos_work::{WorkDirs, WorkSettings, WorkStore};
    use bongos_work_model::layout;
    use fs::RealFs;
    use gpui::UpdateGlobal as _;
    use settings::{Settings as _, SettingsStore};

    use super::*;

    pub fn task_toml(status: &str) -> String {
        format!(
            "schema = 1\nid = \"{TASK}\"\ngoal = \"Review the rounding\"\nkind = \"review\"\n\
             status = \"{status}\"\ncreated = 2020-01-01T10:00:00Z\n"
        )
    }

    pub fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// A project with one review leaf `l1`; returns the leaf's task file.
    pub fn seed(root: &Path) -> PathBuf {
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

    pub fn work_store(root: &Path, cx: &mut TestAppContext) -> Entity<WorkStore> {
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
    pub async fn wait_for_status(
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
}

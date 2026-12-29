use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use bongos_project_repo::{
    Adoption, ApprovalHook, ApprovalInput, ApprovalOpinion, AuthorityOpen, AuthoritySettings,
    AuthoritySystem as _, AutomaticRule, ChangeState, CheckInput, CheckOutcome, CheckPhase,
    FetchedMain, Git, Identity, LANDED_ON_REMOTE, LANDING_LOCK_HELD_BY, LandMode, LandOptions,
    LandRequest, LandingCheck, LandingResult, LandingRoute, Location, MAIN_DIVERGED, MasterStatus,
    ProjectRepo, ProjectValueOverrides, RefSwap, RemoteLock, RemoteMain, RetryWaiter,
    StateApplyHooks, StateError, StateHandle, StateStore, StateWriter, UNAPPROVED_OUTSIDE_CHANGE,
    UNCONFIRMED_AUTHORITY_CHANGE, WorkingCopy,
};
use bongos_project_repo_model::authority::{
    AuthorityRecord, EngineId, GITHUB, LandingPath, LockRecord, RecordKey, RetryPolicy, UnixSeconds,
};
use bongos_project_repo_model::{Author, ChangeMeta};
use chrono::{DateTime, Utc};
use futures::StreamExt as _;
use futures::future::{BoxFuture, pending};
use gpui::{BackgroundExecutor, Task, TestAppContext};
use parking_lot::Mutex;
use tempfile::TempDir;

use crate::cache::CacheClock;
use crate::connection::BudgetWaiter;
use crate::github::{GithubAuthority, GithubOptions};
use crate::landing::{LANDING_LOCK, LandingTimer, RemoteTasks};
use crate::store::{RecordFile, write_record_commit};

const HANDOFF: u64 = 1;
const START: UnixSeconds = 1_000_000;
const QUEUE_LIMIT: Duration = Duration::from_secs(45);

pub(crate) struct NoWait;

impl RetryWaiter for NoWait {
    fn jitter(&self) -> f64 {
        0.0
    }
    fn wait(&self, _delay: Duration) -> Task<()> {
        Task::ready(())
    }
}

impl BudgetWaiter for NoWait {
    fn wait(&self, _duration: Duration) -> Task<()> {
        Task::ready(())
    }
}

pub(crate) struct FixedClock(pub(crate) AtomicU64);

impl CacheClock for FixedClock {
    fn now(&self) -> UnixSeconds {
        self.0.load(Ordering::SeqCst)
    }
}

impl bongos_core::time::Clock for FixedClock {
    fn now(&self) -> bongos_core::time::Timestamp {
        bongos_core::time::Timestamp::from_unix_seconds(self.0.load(Ordering::SeqCst) as i64)
    }

    fn monotonic(&self) -> std::time::Instant {
        std::time::Instant::now()
    }

    fn sleep(&self, _duration: Duration) {}
}

/// The waits for the shared lock: either the queue limit runs out at once (`expired`), or it
/// never does and a held lock is looked at again at once. It records each limit it was given.
pub(crate) struct TestTimer {
    executor: BackgroundExecutor,
    expired: bool,
    limits: Mutex<Vec<Duration>>,
}

impl TestTimer {
    pub(crate) fn new(executor: BackgroundExecutor, expired: bool) -> Arc<Self> {
        Arc::new(TestTimer {
            executor,
            expired,
            limits: Mutex::new(Vec::new()),
        })
    }

    fn never(&self) -> Task<()> {
        self.executor.spawn(pending())
    }
}

impl LandingTimer for TestTimer {
    fn deadline(&self, limit: Duration) -> Task<()> {
        self.limits.lock().push(limit);
        if self.expired {
            Task::ready(())
        } else {
            self.never()
        }
    }

    fn poll(&self) -> Task<()> {
        if self.expired {
            self.never()
        } else {
            Task::ready(())
        }
    }
}

/// Approves every change it is asked about, for the rule it implements.
pub(crate) struct ApproveAll(pub(crate) AutomaticRule);

impl ApprovalHook for ApproveAll {
    fn name(&self) -> &str {
        "approve all"
    }

    fn rule(&self) -> Option<AutomaticRule> {
        Some(self.0)
    }

    fn judge(&self, _input: &ApprovalInput) -> ApprovalOpinion {
        ApprovalOpinion::Approve("approved for the test".to_string())
    }
}

/// An in-queue check that passes and records the master of each run.
#[derive(Default)]
struct MasterRecorder {
    masters: Mutex<Vec<String>>,
}

impl LandingCheck for MasterRecorder {
    fn name(&self) -> &str {
        "master-recorder"
    }

    fn phase(&self) -> CheckPhase {
        CheckPhase::InQueue
    }

    fn run(&self, input: CheckInput) -> BoxFuture<'static, CheckOutcome> {
        self.masters.lock().push(input.master.0);
        Box::pin(futures::future::ready(CheckOutcome::Pass))
    }
}

pub(crate) fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_772_000_000, 0).unwrap()
}

fn author() -> Author {
    Author::agent("chat 1")
}

fn definition_toml(id: &str, goal: &str, extra: &str) -> String {
    format!(
        "schema = 1\nid = \"{id}\"\ngoal = \"{goal}\"\nkind = \"other\"\n{extra}\
         created = 2026-01-01T10:00:00Z\n"
    )
}

/// The definitions of the project: the top group `g1` with the leaves `backfill` (`l1`) and
/// `report` (`l2`).
pub(crate) fn fixture_definitions() -> Vec<(&'static str, String)> {
    vec![
        (
            "project.toml",
            "schema = 1\nid = \"project-1\"\ntitle = \"Invoicing\"\n".to_string(),
        ),
        ("task.toml", definition_toml("g1", "Invoicing", "")),
        ("plan.md", String::new()),
        (
            "tasks/backfill/task.toml",
            definition_toml("l1", "Backfill", ""),
        ),
        (
            "tasks/report/task.toml",
            definition_toml("l2", "Report", ""),
        ),
    ]
}

/// A bare remote holding the project's main and the shared state's meta record, and a seeding
/// repository, all in one fresh temporary folder.
pub(crate) struct Remote {
    pub(crate) root: TempDir,
    git: Git,
    pub(crate) bare: PathBuf,
    seed: PathBuf,
    pub(crate) initial: String,
}

impl Remote {
    pub(crate) fn new() -> Self {
        let root = TempDir::new().unwrap();
        let git = Git::locate().expect("git is installed").isolated();
        let bare = root.path().join("remote.git");
        std::fs::create_dir(&bare).unwrap();
        futures::executor::block_on(git.run(&bare, &["init", "--bare", "-q", "."])).unwrap();
        let seed = root.path().join("seed");
        std::fs::create_dir(&seed).unwrap();
        for (path, text) in fixture_definitions() {
            let path = seed.join("definitions").join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let initial = futures::executor::block_on(async {
            git.init_repo(&seed, "main").await.unwrap();
            git.commit_all(&seed, "create", &Identity::default())
                .await
                .unwrap();
            git.rev_parse(&seed, "HEAD").await.unwrap()
        });
        let remote = Remote {
            root,
            git,
            bare,
            seed,
            initial,
        };
        remote.run_in_seed(&["push", "-q", &remote.url(), "main:refs/heads/main"]);
        remote.put(&RecordKey::Meta, "meta");
        remote
    }

    pub(crate) fn url(&self) -> String {
        self.bare.to_string_lossy().to_string()
    }

    pub(crate) fn run_in_seed(&self, args: &[&str]) -> String {
        futures::executor::block_on(self.git.run(&self.seed, args)).unwrap()
    }

    pub(crate) fn run_in_remote(&self, args: &[&str]) -> String {
        futures::executor::block_on(self.git.run(&self.bare, args)).unwrap()
    }

    pub(crate) fn value(&self, reference: &str) -> Option<String> {
        futures::executor::block_on(self.git.list_remote_refs(
            &self.seed,
            &self.url(),
            &[reference],
            pending(),
        ))
        .unwrap()
        .into_iter()
        .find(|(name, _)| name == reference)
        .map(|(_, oid)| oid)
    }

    pub(crate) fn main(&self) -> Option<String> {
        self.value("refs/heads/main")
    }

    pub(crate) fn parent(&self, commit: &str) -> String {
        self.run_in_remote(&["rev-parse", &format!("{commit}^")])
    }

    pub(crate) fn landing_lock(&self) -> Option<String> {
        self.value(&RecordKey::Lock(LANDING_LOCK.to_string()).ref_name())
    }

    /// Sets `key` on the remote to `body` at this handoff, whatever it held.
    pub(crate) fn put(&self, key: &RecordKey, body: &str) -> String {
        let commit = futures::executor::block_on(write_record_commit(
            &self.git,
            &self.seed,
            &Identity::default(),
            &RecordFile::new(HANDOFF, body),
            &[],
            &format!("seed {}", key.ref_name()),
        ))
        .unwrap();
        let swap = RefSwap {
            reference: key.ref_name(),
            new: Some(commit.clone()),
            expected: self.value(&key.ref_name()),
        };
        futures::executor::block_on(
            self.git
                .push_cas(&self.seed, &self.url(), &[swap], pending()),
        )
        .unwrap();
        commit
    }

    /// A commit on the initial main adding a document, made in the seeding repository and not
    /// pushed anywhere yet.
    fn outside_commit(&self) -> String {
        let path = self.seed.join("definitions/documents/outside.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "an edit pushed by someone else\n").unwrap();
        futures::executor::block_on(self.git.commit_all(
            &self.seed,
            "outside edit",
            &Identity::default(),
        ))
        .unwrap();
        self.run_in_seed(&["rev-parse", "HEAD"])
    }
}

/// One engine's project on the remote: its own clone, state store and github system.
pub(crate) struct Engine {
    pub(crate) repo: ProjectRepo,
    pub(crate) system: Arc<GithubAuthority>,
    writer: Arc<StateWriter>,
}

impl Engine {
    /// Opens the engine `name` on `remote` and refreshes once, without waiting for the adoption
    /// of the remote main that refresh starts.
    pub(crate) async fn open_unsettled(
        remote: &Remote,
        name: &str,
        timer: Arc<dyn LandingTimer>,
        cx: &TestAppContext,
    ) -> Self {
        Self::open_unsettled_with(remote, name, timer, cx, LandingPath::Lock, None).await
    }

    /// [`Self::open_unsettled`] with the landing path and the forge's pull requests given.
    pub(crate) async fn open_unsettled_with(
        remote: &Remote,
        name: &str,
        timer: Arc<dyn LandingTimer>,
        cx: &TestAppContext,
        landing: LandingPath,
        pull_requests: Option<Arc<dyn crate::pull_request::PullRequests>>,
    ) -> Self {
        let folder = remote.root.path().join(name);
        let state = folder.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let location = Location {
            id: "project-1".to_string(),
            repository: folder.join("repository"),
            working_copies: folder.join("working-copies"),
            files: folder.join("files"),
            state,
            folder: folder.clone(),
            remote: None,
            converted_from: None,
        };
        std::fs::create_dir_all(&location.files).unwrap();
        // An engine opened again on its folder keeps its clone.
        if !location.repository.exists() {
            remote
                .git
                .clone_repo(&remote.url(), &location.repository, "main", pending())
                .await
                .unwrap();
        }
        let writer = Arc::new(
            StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap(),
        );
        let repo = ProjectRepo::new(location, remote.git.clone())
            .with_state(StateHandle::Writer(writer.clone()));
        repo.use_exporters(Vec::new());
        repo.use_value_overrides(Arc::new(ProjectValueOverrides::new()));
        repo.use_activity_sources(Vec::new());
        for rule in [
            AutomaticRule::OwnSubtree,
            AutomaticRule::DeclaredScope,
            AutomaticRule::IndependentReview,
        ] {
            repo.add_approval_hook(Arc::new(ApproveAll(rule)));
        }
        repo.set_land_options(LandOptions {
            queue_limit: QUEUE_LIMIT,
            ..LandOptions::default()
        });
        let clock = Arc::new(FixedClock(AtomicU64::new(START)));
        let engine = EngineId::new(name).unwrap();
        let system = GithubAuthority::open(
            AuthorityOpen {
                repo: repo.clone(),
                engine,
                record: AuthorityRecord {
                    system: GITHUB.to_string(),
                    handoff: HANDOFF,
                    remote: Some(remote.url()),
                    landing,
                    extra: toml::Table::new(),
                },
                settings: AuthoritySettings {
                    enabled: true,
                    retry_default: RetryPolicy::default(),
                    fresh_seconds: 10,
                    refresh_interval_seconds: 60,
                    max_writes_per_minute: 1_000,
                },
                retry: RetryPolicy::default(),
            },
            GithubOptions {
                executor: cx.executor(),
                clock: clock.clone(),
                lock_clock: clock,
                retry_waiter: Arc::new(NoWait),
                budget_waiter: Arc::new(NoWait),
                exporters: Some(Vec::new()),
                network_timeout: Duration::from_secs(60),
                landing_timer: timer,
                pull_requests,
            },
        )
        .unwrap();
        let system = Arc::new(system);
        repo.use_authority(system.clone());
        // The connection takes writes after its first good fetch and the adoption it starts.
        system.refresh().await.unwrap();
        Engine {
            repo,
            system,
            writer,
        }
    }

    /// [`Self::open_unsettled`], and the adoption its first good fetch started has ended.
    pub(crate) async fn open(
        remote: &Remote,
        name: &str,
        timer: Arc<dyn LandingTimer>,
        cx: &TestAppContext,
    ) -> Self {
        let engine = Self::open_unsettled(remote, name, timer, cx).await;
        engine.system.adoption_settled().await;
        engine
    }

    pub(crate) async fn change(&self, name: &str, files: &[(String, String)]) -> WorkingCopy {
        let copy = self
            .repo
            .create_working_copy(name, "work/", &author(), now())
            .await
            .unwrap();
        for (relative, text) in files {
            let path = copy.path.join("definitions").join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        copy
    }

    pub(crate) async fn land(&self, copy: &WorkingCopy) -> LandingResult {
        self.repo
            .land_now(
                &copy.change_id,
                LandRequest {
                    meta: ChangeMeta::new("land it", author()),
                    mode: LandMode::Land,
                },
                now(),
            )
            .await
            .unwrap()
    }

    pub(crate) async fn main(&self) -> String {
        self.repo
            .git()
            .rev_parse(&self.repo.location().repository, "main")
            .await
            .unwrap()
    }

    pub(crate) fn verified(&self) -> Option<String> {
        self.repo.verified_commit().unwrap().map(|commit| commit.0)
    }

    pub(crate) fn state_of(&self, copy: &WorkingCopy) -> ChangeState {
        self.repo.change(&copy.change_id).unwrap().unwrap().state
    }
}

pub(crate) fn new_task(slug: &str, id: &str) -> (String, String) {
    (
        format!("tasks/{slug}/task.toml"),
        definition_toml(id, slug, ""),
    )
}

pub(crate) fn landed(result: LandingResult) -> String {
    match result {
        LandingResult::Landed { commit } => commit,
        other => panic!("expected a landing, got {other:?}"),
    }
}

#[gpui::test]
async fn a_change_lands_under_the_lock_as_a_fast_forward_of_the_remote_main(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = Engine::open(
        &remote,
        "engine-a",
        TestTimer::new(cx.executor(), false),
        cx,
    )
    .await;
    // First use: the remote main is this engine's main.
    assert_eq!(engine.main().await, remote.initial);
    assert_eq!(remote.main().as_deref(), Some(remote.initial.as_str()));

    let copy = engine
        .change("amber-otter-0001", &[new_task("alpha", "a1")])
        .await;
    let commit = landed(engine.land(&copy).await);

    assert_eq!(remote.main().as_deref(), Some(commit.as_str()));
    assert_eq!(remote.parent(&commit), remote.initial);
    assert_eq!(engine.main().await, commit);
    assert_eq!(engine.verified().as_deref(), Some(commit.as_str()));
    assert_eq!(engine.state_of(&copy), ChangeState::Landed);
    assert_eq!(remote.landing_lock(), None, "the lock is released");
    assert!(
        engine.repo.landing_holder().is_none(),
        "the local queue is not used"
    );
}

#[gpui::test]
async fn a_moved_remote_main_runs_the_landing_again_from_the_fetch(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Arc::new(Remote::new());
    let engine = Engine::open(
        &remote,
        "engine-a",
        TestTimer::new(cx.executor(), false),
        cx,
    )
    .await;
    let recorder = Arc::new(MasterRecorder::default());
    engine.repo.add_landing_check(recorder.clone());
    let outside = remote.outside_commit();
    // Someone else moves the remote main between the first fetch and its push.
    let moved = Arc::new(AtomicBool::new(false));
    engine.system.lock_landing().before_push(Arc::new({
        let remote = remote.clone();
        let outside = outside.clone();
        move || {
            if !moved.swap(true, Ordering::SeqCst) {
                remote.run_in_seed(&[
                    "push",
                    "-q",
                    &remote.url(),
                    &format!("{outside}:refs/heads/main"),
                ]);
            }
        }
    }));

    let copy = engine
        .change("amber-otter-0001", &[new_task("alpha", "a1")])
        .await;
    let commit = landed(engine.land(&copy).await);

    assert_eq!(remote.main().as_deref(), Some(commit.as_str()));
    assert_eq!(
        remote.parent(&commit),
        outside,
        "the outside commit is kept"
    );
    assert_eq!(
        *recorder.masters.lock(),
        [remote.initial.clone(), outside.clone()],
        "the checks ran again against the moved main"
    );
    assert_eq!(engine.main().await, commit);
    assert_eq!(remote.landing_lock(), None);
}

#[gpui::test]
async fn a_retag_of_a_task_started_on_the_remote_is_refused(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = Engine::open(
        &remote,
        "engine-a",
        TestTimer::new(cx.executor(), false),
        cx,
    )
    .await;
    // A lane of another engine claimed `backfill` (`l1`); this engine's own state has no row.
    remote.put(
        &RecordKey::Task("l1".to_string()),
        "engine = \"engine-b\"\nlane = \"lane-1\"\n",
    );

    let copy = engine
        .change(
            "amber-otter-0001",
            &[(
                "tasks/backfill/task.toml".to_string(),
                definition_toml("l1", "Backfill", "areas = [\"billing\"]\n"),
            )],
        )
        .await;
    let reasons = match engine.land(&copy).await {
        LandingResult::Refused { reasons } => reasons,
        other => panic!("expected a refusal, got {other:?}"),
    };

    assert!(
        reasons
            .iter()
            .any(|reason| reason.starts_with("started-unchanged:") && reason.contains("backfill")),
        "{reasons:?}"
    );
    assert_eq!(remote.main().as_deref(), Some(remote.initial.as_str()));
    assert_eq!(engine.main().await, remote.initial);
    assert_eq!(remote.landing_lock(), None);
}

#[gpui::test]
async fn an_unreachable_push_leaves_the_change_unlanded_and_the_lock_released(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = Engine::open(
        &remote,
        "engine-a",
        TestTimer::new(cx.executor(), false),
        cx,
    )
    .await;
    engine
        .system
        .lock_landing()
        .fail_next_push(StateError::RemoteUnreachable("injected".to_string()));

    let copy = engine
        .change("amber-otter-0001", &[new_task("alpha", "a1")])
        .await;
    match engine.land(&copy).await {
        LandingResult::NoVerdict { reason } => {
            assert!(reason.contains("could not be written"), "{reason}")
        }
        other => panic!("expected no verdict, got {other:?}"),
    }
    assert_eq!(remote.main().as_deref(), Some(remote.initial.as_str()));
    assert_eq!(engine.main().await, remote.initial);
    assert_eq!(engine.verified(), None);
    assert_eq!(engine.state_of(&copy), ChangeState::Requested);
    assert!(copy.path.is_dir(), "the working copy is kept");
    assert_eq!(remote.landing_lock(), None, "the lock is released");

    // Once the remote answers again, the change lands.
    engine.system.refresh().await.unwrap();
    let commit = landed(engine.land(&copy).await);
    assert_eq!(remote.main().as_deref(), Some(commit.as_str()));
    assert_eq!(engine.main().await, commit);
    assert_eq!(remote.landing_lock(), None);
}

#[gpui::test]
async fn a_held_landing_lock_waits_the_queue_limit_then_names_its_holder(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    // Held by another engine, and long expired: only a break removes it.
    let held = LockRecord {
        holder: EngineId::new("engine-z").unwrap(),
        purpose: "landing".to_string(),
        taken_at: START - 10_000,
        expiry_seconds: 1,
    };
    let lock = remote.put(
        &RecordKey::Lock(LANDING_LOCK.to_string()),
        &held.to_toml_string(),
    );
    let timer = TestTimer::new(cx.executor(), true);
    let engine = Engine::open(&remote, "engine-a", timer.clone(), cx).await;

    let copy = engine
        .change("amber-otter-0001", &[new_task("alpha", "a1")])
        .await;
    assert_eq!(
        engine.land(&copy).await,
        LandingResult::NoVerdict {
            reason: format!("{LANDING_LOCK_HELD_BY} engine-z")
        }
    );
    assert_eq!(*timer.limits.lock(), [QUEUE_LIMIT]);
    assert_eq!(
        remote.landing_lock(),
        Some(lock),
        "another engine's lock is kept"
    );
    assert_eq!(remote.main().as_deref(), Some(remote.initial.as_str()));
    assert_eq!(engine.state_of(&copy), ChangeState::Requested);
}

#[gpui::test]
async fn two_engines_landing_at_once_lose_no_commit(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let first = Engine::open(
        &remote,
        "engine-a",
        TestTimer::new(cx.executor(), false),
        cx,
    )
    .await;
    let second = Engine::open(
        &remote,
        "engine-b",
        TestTimer::new(cx.executor(), false),
        cx,
    )
    .await;
    let first_copy = first
        .change("amber-otter-0001", &[new_task("alpha", "a1")])
        .await;
    let second_copy = second
        .change("brown-heron-0002", &[new_task("beta", "b1")])
        .await;

    let (first_result, second_result) =
        futures::join!(first.land(&first_copy), second.land(&second_copy));
    let first_commit = landed(first_result);
    let second_commit = landed(second_result);

    // Each engine's main follows its own landing.
    assert_eq!(first.main().await, first_commit);
    assert_eq!(second.main().await, second_commit);
    // One landed on the other: the remote main holds both, in some order.
    let main = remote.main().unwrap();
    let (top, below) = if main == first_commit {
        (first_commit, second_commit)
    } else {
        (second_commit, first_commit)
    };
    assert_eq!(main, top);
    assert_eq!(remote.parent(&top), below);
    assert_eq!(remote.parent(&below), remote.initial);
    assert_eq!(remote.landing_lock(), None);
}

/// An in-queue check that runs `action` and passes.
struct ActingCheck(Box<dyn Fn() + Send + Sync>);

impl LandingCheck for ActingCheck {
    fn name(&self) -> &str {
        "acting-check"
    }

    fn phase(&self) -> CheckPhase {
        CheckPhase::InQueue
    }

    fn run(&self, _input: CheckInput) -> BoxFuture<'static, CheckOutcome> {
        (self.0)();
        Box::pin(futures::future::ready(CheckOutcome::Pass))
    }
}

#[gpui::test]
async fn a_failed_release_of_the_lock_is_tried_again(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = Engine::open(
        &remote,
        "engine-a",
        TestTimer::new(cx.executor(), false),
        cx,
    )
    .await;
    let landing = engine.system.lock_landing();
    landing.fail_next_release(StateError::RemoteUnreachable("injected".to_string()));

    let copy = engine
        .change("amber-otter-0001", &[new_task("alpha", "a1")])
        .await;
    let commit = landed(engine.land(&copy).await);

    assert_eq!(remote.main().as_deref(), Some(commit.as_str()));
    assert_eq!(
        landing.release_failures_left(),
        0,
        "the failed release was made"
    );
    assert_eq!(
        remote.landing_lock(),
        None,
        "the second try released the lock"
    );
}

#[gpui::test]
async fn a_lock_whose_release_keeps_failing_is_let_go_by_the_next_landing(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = Engine::open(
        &remote,
        "engine-a",
        TestTimer::new(cx.executor(), false),
        cx,
    )
    .await;
    let landing = engine.system.lock_landing();
    // The first try and every retry the policy allows.
    let tries = RetryPolicy::default().max + 1;
    for _ in 0..tries {
        landing.fail_next_release(StateError::RemoteUnreachable("injected".to_string()));
    }

    let first = engine
        .change("amber-otter-0001", &[new_task("alpha", "a1")])
        .await;
    landed(engine.land(&first).await);
    assert_eq!(landing.release_failures_left(), 0);
    assert!(
        remote.landing_lock().is_some(),
        "the lock stays held after the last try"
    );

    let second = engine
        .change("brown-heron-0002", &[new_task("beta", "b1")])
        .await;
    let commit = landed(engine.land(&second).await);
    assert_eq!(remote.main().as_deref(), Some(commit.as_str()));
    assert_eq!(remote.landing_lock(), None, "the next landing let it go");
}

#[gpui::test]
async fn a_remote_main_that_does_not_hold_the_local_main_is_refused(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = Engine::open(
        &remote,
        "engine-a",
        TestTimer::new(cx.executor(), false),
        cx,
    )
    .await;
    // The remote main is rewritten to a history without this machine's main.
    let rewritten = remote.run_in_seed(&[
        "-c",
        "user.name=someone",
        "-c",
        "user.email=someone@example.com",
        "commit-tree",
        &format!("{}^{{tree}}", remote.initial),
        "-m",
        "rewritten",
    ]);
    remote.run_in_seed(&[
        "push",
        "-q",
        &remote.url(),
        &format!("+{rewritten}:refs/heads/main"),
    ]);

    let copy = engine
        .change("amber-otter-0001", &[new_task("alpha", "a1")])
        .await;
    let reasons = match engine.land(&copy).await {
        LandingResult::Refused { reasons } => reasons,
        other => panic!("expected a refusal, got {other:?}"),
    };

    assert!(
        reasons
            .iter()
            .any(|reason| reason.starts_with(MAIN_DIVERGED)),
        "{reasons:?}"
    );
    assert_eq!(remote.main().as_deref(), Some(rewritten.as_str()));
    assert_eq!(
        engine.main().await,
        remote.initial,
        "no local commit is dropped"
    );
    assert_eq!(remote.landing_lock(), None);
}

#[gpui::test]
async fn a_local_failure_after_the_push_reports_the_remote_landing(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = Engine::open(
        &remote,
        "engine-a",
        TestTimer::new(cx.executor(), false),
        cx,
    )
    .await;
    let copy = engine
        .change("amber-otter-0001", &[new_task("alpha", "a1")])
        .await;
    // The change is abandoned here while its push is on its way, so this machine's state does
    // not follow the remote main.
    engine.system.lock_landing().before_push(Arc::new({
        let writer = engine.writer.clone();
        let change_id = copy.change_id.clone();
        move || {
            writer
                .transact(|tx| {
                    let mut row = tx.change(&change_id)?.unwrap();
                    row.state = ChangeState::Abandoned;
                    tx.set_change(&row)
                })
                .unwrap();
        }
    }));

    let reason = match engine.land(&copy).await {
        LandingResult::NoVerdict { reason } => reason,
        other => panic!("expected no verdict, got {other:?}"),
    };

    let main = remote.main().unwrap();
    assert_ne!(main, remote.initial, "the remote main holds the change");
    assert!(
        reason.starts_with(&format!("{LANDED_ON_REMOTE} {main}")),
        "{reason}"
    );
    assert!(reason.contains("main followed it"), "{reason}");
    // The remote main moved and this machine's state did not record the landing, so the
    // adoption after the push brings local main and the verified commit along.
    assert_eq!(engine.main().await, main);
    assert_eq!(engine.verified().as_deref(), Some(main.as_str()));
    assert_eq!(engine.repo.outside_change().unwrap(), None);
    assert_eq!(remote.landing_lock(), None);
}

/// The fetched remote main as a landing or a refresh hands it to the adoption.
fn fetched(main: Option<String>) -> FetchedMain {
    FetchedMain {
        main,
        live: Arc::new(RemoteTasks(BTreeSet::new())),
    }
}

fn token(engine: &Engine) -> RemoteMain {
    LandingRoute::Remote(Arc::new(engine.system.lock_landing().clone()))
        .remote_main()
        .unwrap()
}

impl Engine {
    /// A refresh of the cache, and the adoption it started.
    pub(crate) async fn refresh(&self) -> anyhow::Result<()> {
        let refreshed = self.system.refresh().await.map(|_| ());
        self.system.adoption_settled().await;
        refreshed
    }
}

impl Remote {
    /// Commits `files` (under `definitions/`) on the seeding repository's main, not pushed.
    pub(crate) fn commit(&self, files: &[(&str, &str)], message: &str) -> String {
        for (relative, text) in files {
            let path = self.seed.join("definitions").join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        futures::executor::block_on(
            self.git
                .commit_all(&self.seed, message, &Identity::default()),
        )
        .unwrap();
        self.run_in_seed(&["rev-parse", "HEAD"])
    }

    /// Moves the remote main to `commit`, as a push of another engine (or one of this engine
    /// whose local half never ran) would.
    pub(crate) fn push_main(&self, commit: &str) {
        self.run_in_seed(&[
            "push",
            "-q",
            &self.url(),
            &format!("{commit}:refs/heads/main"),
        ]);
    }
}

#[gpui::test]
async fn a_remote_main_equal_to_local_main_adopts_as_a_fast_forward(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = Engine::open(
        &remote,
        "engine-a",
        TestTimer::new(cx.executor(), false),
        cx,
    )
    .await;
    engine.refresh().await.unwrap();
    assert_eq!(engine.main().await, remote.initial);

    let adoption = engine
        .repo
        .adopt_remote_main(&fetched(Some(remote.initial.clone())), &token(&engine))
        .await
        .unwrap();
    assert_eq!(adoption, Adoption::Unchanged);
    assert_eq!(engine.main().await, remote.initial);
    assert_eq!(
        engine.repo.check_master().await.unwrap(),
        MasterStatus::Clean
    );
    // A remote with no main yet adopts nothing either.
    let adoption = engine
        .repo
        .adopt_remote_main(&fetched(None), &token(&engine))
        .await
        .unwrap();
    assert_eq!(adoption, Adoption::Unchanged);
}

#[gpui::test]
async fn another_engines_landing_is_adopted_on_refresh_and_the_next_landing_goes_on(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let first = Engine::open(
        &remote,
        "engine-a",
        TestTimer::new(cx.executor(), false),
        cx,
    )
    .await;
    let second = Engine::open(
        &remote,
        "engine-b",
        TestTimer::new(cx.executor(), false),
        cx,
    )
    .await;
    let theirs = landed(
        first
            .land(
                &first
                    .change("amber-otter-0001", &[new_task("alpha", "a1")])
                    .await,
            )
            .await,
    );

    second.refresh().await.unwrap();
    assert_eq!(second.main().await, theirs);
    assert_eq!(second.verified().as_deref(), Some(theirs.as_str()));
    assert_eq!(
        second.repo.check_master().await.unwrap(),
        MasterStatus::Clean,
        "another engine's landing is not an outside change"
    );
    assert_eq!(second.repo.outside_change().unwrap(), None);
    assert!(
        second.writer.definitions().node("a1").is_some(),
        "the verified definitions are the adopted commit's"
    );

    let copy = second
        .change("brown-heron-0002", &[new_task("beta", "b1")])
        .await;
    let ours = match second.land(&copy).await {
        LandingResult::Landed { commit } => commit,
        LandingResult::Refused { reasons } => {
            assert!(
                !reasons
                    .iter()
                    .any(|reason| reason == UNAPPROVED_OUTSIDE_CHANGE),
                "{reasons:?}"
            );
            panic!("expected a landing, got a refusal: {reasons:?}");
        }
        other => panic!("expected a landing, got {other:?}"),
    };
    assert_eq!(remote.parent(&ours), theirs);
    assert_eq!(second.main().await, ours);
    assert_eq!(remote.main().as_deref(), Some(ours.as_str()));
}

#[gpui::test]
async fn a_failed_refresh_adopts_nothing_until_the_next_good_one(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = Engine::open(
        &remote,
        "engine-a",
        TestTimer::new(cx.executor(), false),
        cx,
    )
    .await;
    let theirs = remote.outside_commit();
    remote.push_main(&theirs);
    // The remote cannot be reached.
    let away = remote.root.path().join("remote-away.git");
    std::fs::rename(&remote.bare, &away).unwrap();

    assert!(engine.refresh().await.is_err());
    assert_eq!(engine.main().await, remote.initial);
    assert_eq!(engine.verified(), None);

    std::fs::rename(&away, &remote.bare).unwrap();
    engine.refresh().await.unwrap();
    assert_eq!(engine.main().await, theirs);
    assert_eq!(engine.verified().as_deref(), Some(theirs.as_str()));
}

#[gpui::test]
async fn a_remote_main_that_moved_without_local_main_is_fast_forwarded_by_the_next_refresh(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = Engine::open(
        &remote,
        "engine-a",
        TestTimer::new(cx.executor(), false),
        cx,
    )
    .await;
    // This engine's push reached the remote main, and the process stopped before its state and
    // local main followed.
    let pushed = remote.outside_commit();
    remote.push_main(&pushed);
    assert_eq!(engine.main().await, remote.initial);

    engine.refresh().await.unwrap();
    assert_eq!(engine.main().await, pushed);
    assert_eq!(engine.verified().as_deref(), Some(pushed.as_str()));
    assert_eq!(engine.repo.outside_change().unwrap(), None);
    assert_eq!(
        engine.repo.check_master().await.unwrap(),
        MasterStatus::Clean
    );
}

#[gpui::test]
async fn a_remote_main_that_moved_without_local_main_is_fast_forwarded_by_the_next_landing(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = Engine::open(
        &remote,
        "engine-a",
        TestTimer::new(cx.executor(), false),
        cx,
    )
    .await;
    let pushed = remote.outside_commit();
    remote.push_main(&pushed);

    let copy = engine
        .change("amber-otter-0001", &[new_task("alpha", "a1")])
        .await;
    let commit = landed(engine.land(&copy).await);
    assert_eq!(remote.parent(&commit), pushed);
    assert_eq!(engine.main().await, commit);
    assert_eq!(engine.verified().as_deref(), Some(commit.as_str()));
    assert_eq!(engine.repo.outside_change().unwrap(), None);
}

#[gpui::test]
async fn an_authority_change_without_a_handoff_ref_holds_the_adoption_at_its_parent(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = Engine::open(
        &remote,
        "engine-a",
        TestTimer::new(cx.executor(), false),
        cx,
    )
    .await;
    let before = remote.commit(&[("documents/before.md", "before\n")], "before the flip");
    let project = format!(
        "schema = 1\nid = \"project-1\"\ntitle = \"Invoicing\"\n\n[authority]\n\
         system = \"github\"\nhandoff = 2\nremote = \"{}\"\nlanding = \"lock\"\n",
        remote.url()
    );
    let flip = remote.commit(&[("project.toml", &project)], "hand the authority over");
    let after = remote.commit(&[("documents/after.md", "after\n")], "after the flip");
    remote.push_main(&after);

    engine.refresh().await.unwrap();
    assert_eq!(engine.main().await, before, "held at the flip's parent");
    assert_eq!(engine.verified().as_deref(), Some(before.as_str()));
    assert_eq!(
        engine
            .repo
            .adopt_remote_main(&fetched(Some(after.clone())), &token(&engine))
            .await
            .unwrap(),
        Adoption::Held {
            at: before.clone(),
            commit: flip.clone()
        }
    );
    let copy = engine
        .change("amber-otter-0001", &[new_task("alpha", "a1")])
        .await;
    // The refresh found the forged flip, which stops the connection: the lock cannot be taken.
    match engine.land(&copy).await {
        LandingResult::NoVerdict { reason } => assert!(
            reason.contains(&format!("stopped at commit {flip}")),
            "{reason}"
        ),
        other => panic!("expected no verdict, got {other:?}"),
    }
    // Without that stop, the landing's own adoption holds it before the flip.
    engine.system.connection().set_forged_flip(None);
    match engine.land(&copy).await {
        LandingResult::NoVerdict { reason } => assert!(
            reason.starts_with(&format!("{UNCONFIRMED_AUTHORITY_CHANGE} {flip}")),
            "{reason}"
        ),
        other => panic!("expected no verdict, got {other:?}"),
    }
    assert_eq!(remote.main().as_deref(), Some(after.as_str()));

    // Once the handoff ref of handoff 2 is recorded, the adoption goes on past the flip.
    remote.put(&RecordKey::Handoff(2), "handoff 2");
    engine.refresh().await.unwrap();
    assert_eq!(engine.main().await, after);
    assert_eq!(engine.verified().as_deref(), Some(after.as_str()));
}

#[gpui::test]
async fn a_landing_whose_adoption_is_deferred_lands_nothing(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = Engine::open(
        &remote,
        "engine-a",
        TestTimer::new(cx.executor(), false),
        cx,
    )
    .await;
    remote.commit(&[("documents/before.md", "before\n")], "before the flip");
    let project = format!(
        "schema = 1\nid = \"project-1\"\ntitle = \"Invoicing\"\n\n[authority]\n\
         system = \"github\"\nhandoff = 2\nremote = \"{}\"\nlanding = \"lock\"\n",
        remote.url()
    );
    remote.commit(&[("project.toml", &project)], "hand the authority over");
    let after = remote.commit(&[("documents/after.md", "after\n")], "after the flip");
    remote.push_main(&after);
    let copy = engine
        .change("amber-otter-0001", &[new_task("alpha", "a1")])
        .await;

    // Another process holds this machine's landing lock, so the adoption is deferred.
    let lock = std::fs::File::create(
        engine
            .repo
            .location()
            .state
            .join(bongos_project_repo_model::layout::LANDING_LOCK_FILE),
    )
    .unwrap();
    lock.try_lock().unwrap();

    match engine.land(&copy).await {
        LandingResult::NoVerdict { reason } => {
            assert!(reason.contains("could not be adopted now"), "{reason}")
        }
        other => panic!("expected no verdict, got {other:?}"),
    }
    assert_eq!(remote.main().as_deref(), Some(after.as_str()));
    assert_eq!(engine.main().await, remote.initial);
    assert_eq!(engine.verified(), None);
    drop(lock);
}

#[gpui::test]
async fn a_landing_that_errors_releases_the_lock(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = Engine::open(
        &remote,
        "engine-a",
        TestTimer::new(cx.executor(), false),
        cx,
    )
    .await;
    // The local main disappears during the checks, so the landing ends in an error.
    let repository = engine.repo.location().repository.clone();
    let git = remote.git.clone();
    engine
        .repo
        .add_landing_check(Arc::new(ActingCheck(Box::new(move || {
            futures::executor::block_on(
                git.run(&repository, &["update-ref", "-d", "refs/heads/main"]),
            )
            .unwrap();
        }))));

    let copy = engine
        .change("amber-otter-0001", &[new_task("alpha", "a1")])
        .await;
    let result = engine
        .repo
        .land_now(
            &copy.change_id,
            LandRequest {
                meta: ChangeMeta::new("land it", author()),
                mode: LandMode::Land,
            },
            now(),
        )
        .await;

    assert!(result.is_err(), "{result:?}");
    assert_eq!(remote.main().as_deref(), Some(remote.initial.as_str()));
    assert_eq!(remote.landing_lock(), None, "the lock is released");
}

#[gpui::test]
async fn a_dropped_lock_guard_releases_the_lock(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = Engine::open(
        &remote,
        "engine-a",
        TestTimer::new(cx.executor(), false),
        cx,
    )
    .await;
    let landing = engine.system.lock_landing().clone();
    let token = LandingRoute::Remote(Arc::new(landing.clone()))
        .remote_main()
        .unwrap();
    let mut released = landing.releases();

    let guard = match bongos_project_repo::RemoteLanding::lock(&landing, &token, QUEUE_LIMIT)
        .await
        .unwrap()
    {
        RemoteLock::Taken(guard) => guard,
        RemoteLock::HeldBy(engine) => panic!("held by {engine}"),
    };
    assert!(remote.landing_lock().is_some());

    drop(guard);
    released.next().await.unwrap();
    assert_eq!(remote.landing_lock(), None);
}

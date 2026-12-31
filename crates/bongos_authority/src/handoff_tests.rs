use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bongos_approvals_model::{
    ApprovalGrant, ApprovalSigner, ApprovalStatement, FixedApprovers, FixedKey, Method, SignError,
    SignedApproval, SignedGrant, generate_pkcs8, public_key, sign_grant_with, sign_with,
};
use bongos_project_repo::{
    ActivitySource, AutomaticRule, Git, Identity, LandMode, LandOptions, LandRequest,
    LandingResult, Location, ProjectRepo, ProjectValueOverrides, PushFailure, StateApplyHooks,
    StateHandle, StateStore,
};
use bongos_project_repo_model::authority::{
    AuthorityRecord, EngineId, GITHUB, LOCAL, LockRecord, RecordKey, RetryPolicy,
};
use bongos_project_repo_model::{Author, ChangeMeta, PersonAtKeyboard};
use bongos_work_model::commands::Context as WorkContext;
use futures::future::{BoxFuture, pending};
use gpui::TestAppContext;
use parking_lot::Mutex;
use tempfile::TempDir;

use bongos_core::time::{FakeClock, Timestamp};
use bongos_project_repo::{StateExporter, StateRead, StateTx};
use util::rel_path::{RelPath, RelPathBuf};

use crate::handoff::{
    ActivityProbe, ExporterState, HANDOFF_LOCK, HANDOFF_SUBJECT, HandoffConfig, HandoffFaults,
    HandoffOutcome, HandoffRefused, HandoffRequest, HandoffStep, InFlight, LocalState,
    LocalStateSource, hand_over_to_github, handoff_message, with_authority,
};
use crate::landing_tests::{ApproveAll, NoWait, fixture_definitions, now};
use crate::store::{RecordFile, write_record_commit};

/// Fixture time, in seconds since the epoch; tests move the lock clock by offsets from it.
const START: u64 = 1_000_000;

/// A bare remote, empty until a test pushes to it, in a fresh temporary folder.
pub(crate) struct Remote {
    pub(crate) root: TempDir,
    pub(crate) git: Git,
    pub(crate) bare: PathBuf,
}

impl Remote {
    pub(crate) fn new() -> Self {
        let root = TempDir::new().unwrap();
        let git = Git::locate().expect("git is installed").isolated();
        let bare = root.path().join("remote.git");
        std::fs::create_dir(&bare).unwrap();
        futures::executor::block_on(git.run(&bare, &["init", "--bare", "-q", "."])).unwrap();
        Remote { root, git, bare }
    }

    pub(crate) fn url(&self) -> String {
        self.bare.to_string_lossy().to_string()
    }

    pub(crate) fn run(&self, args: &[&str]) -> String {
        futures::executor::block_on(self.git.run(&self.bare, args)).unwrap()
    }

    /// Every ref of the remote with its commit.
    pub(crate) fn refs(&self) -> Vec<(String, String)> {
        self.run(&["for-each-ref", "--format=%(refname) %(objectname)"])
            .lines()
            .filter_map(|line| {
                let (name, commit) = line.split_once(' ')?;
                Some((name.to_string(), commit.to_string()))
            })
            .collect()
    }

    pub(crate) fn value(&self, reference: &str) -> Option<String> {
        self.refs()
            .into_iter()
            .find(|(name, _)| name == reference)
            .map(|(_, commit)| commit)
    }

    /// The record `key` holds on the remote.
    pub(crate) fn record(&self, key: &RecordKey) -> Option<RecordFile> {
        let commit = self.value(&key.ref_name())?;
        let text = self.run(&["show", &format!("{commit}:record.toml")]);
        Some(RecordFile::parse(&text).unwrap())
    }

    pub(crate) fn bongos_refs(&self) -> Vec<String> {
        self.refs()
            .into_iter()
            .map(|(name, _)| name)
            .filter(|name| name.starts_with("refs/bongos/"))
            .collect()
    }

    pub(crate) fn main(&self) -> Option<String> {
        self.value("refs/heads/main")
    }

    /// Sets the `handoff` lock to a record held by `holder` at handoff `handoff`.
    pub(crate) fn put_lock(&self, holder: &str, handoff: u64) {
        self.put_named_lock(HANDOFF_LOCK, holder, handoff);
    }

    /// Sets the lock `name` to a record held by `holder` at handoff `handoff`.
    pub(crate) fn put_named_lock(&self, name: &str, holder: &str, handoff: u64) {
        let lock = LockRecord {
            holder: EngineId::new(holder).unwrap(),
            purpose: format!("the {name} lock"),
            taken_at: START,
            expiry_seconds: 300,
        };
        let commit = futures::executor::block_on(write_record_commit(
            &self.git,
            &self.bare,
            &Identity::default(),
            &RecordFile::new(handoff, lock.to_toml_string()),
            &[],
            "seed a lock",
        ))
        .unwrap();
        let reference = RecordKey::Lock(name.to_string()).ref_name();
        self.run(&["update-ref", &reference, &commit]);
    }

    pub(crate) fn lock_holder(&self) -> Option<EngineId> {
        let record = self.record(&RecordKey::Lock(HANDOFF_LOCK.to_string()))?;
        Some(LockRecord::parse(&record.body).unwrap().holder)
    }
}

/// Signs with one fixed key and claims the keyring, as a window's signer does.
struct FakeSigner(Vec<u8>);

impl ApprovalSigner for FakeSigner {
    fn sign(
        &self,
        mut statement: ApprovalStatement,
    ) -> BoxFuture<'static, Result<SignedApproval, SignError>> {
        statement.method = Method::Keyring;
        Box::pin(futures::future::ready(sign_with(&self.0, statement)))
    }

    fn sign_grant(
        &self,
        grant: ApprovalGrant,
    ) -> BoxFuture<'static, Result<SignedGrant, SignError>> {
        Box::pin(futures::future::ready(sign_grant_with(&self.0, grant)))
    }
}

/// Makes `repo` sign the person's approvals with a fresh fake key and trust that key.
fn trust_the_person(repo: &ProjectRepo) {
    let key = generate_pkcs8().unwrap();
    let name = WorkContext::at_keyboard(PersonAtKeyboard::for_test())
        .author
        .name;
    repo.set_approval_verifiers(Arc::new(FixedApprovers::new(vec![FixedKey::trusted(
        name,
        public_key(&key).unwrap(),
    )])));
    repo.set_approval_signer(Some(Arc::new(FakeSigner(key))));
}

/// An activity source that counts the holds and releases it is told of.
#[derive(Default)]
pub(crate) struct CountingSource {
    holds: AtomicUsize,
    releases: AtomicUsize,
}

impl CountingSource {
    pub(crate) fn counts(&self) -> (usize, usize) {
        (
            self.holds.load(Ordering::SeqCst),
            self.releases.load(Ordering::SeqCst),
        )
    }
}

impl ActivitySource for CountingSource {
    fn name(&self) -> &str {
        "counting"
    }

    fn activity(&self, _project_id: &str) -> Vec<String> {
        Vec::new()
    }

    fn hold_new_work(&self, _project_id: &str) {
        self.holds.fetch_add(1, Ordering::SeqCst);
    }

    fn release_new_work(&self, _project_id: &str) {
        self.releases.fetch_add(1, Ordering::SeqCst);
    }
}

#[derive(Default)]
pub(crate) struct FakeActivity(pub(crate) Mutex<Vec<String>>);

impl ActivityProbe for FakeActivity {
    fn running(&self) -> Vec<String> {
        self.0.lock().clone()
    }
}

/// The local state a read answers, and the state that replaces it after the next read.
#[derive(Default)]
struct FakeState(Mutex<LocalState>, Mutex<Option<LocalState>>);

impl LocalStateSource for FakeState {
    fn read(&self) -> anyhow::Result<LocalState> {
        let read = self.0.lock().clone();
        if let Some(next) = self.1.lock().take() {
            *self.0.lock() = next;
        }
        Ok(read)
    }
}

/// A state exporter of the namespace `namespace` that writes `files`, as one of the app's
/// exporters of that namespace would.
struct FilesExporter {
    namespace: &'static str,
    files: Vec<(&'static str, &'static str)>,
}

impl StateExporter for FilesExporter {
    fn namespace(&self) -> &str {
        self.namespace
    }

    fn export(&self, _read: &StateRead) -> anyhow::Result<Vec<(RelPathBuf, String)>> {
        self.files
            .iter()
            .map(|(path, text)| Ok((RelPath::unix(path)?.to_rel_path_buf(), text.to_string())))
            .collect()
    }

    fn import(&self, _tx: &mut StateTx, _files: &[(RelPathBuf, String)]) -> anyhow::Result<()> {
        Ok(())
    }
}

fn exporter(
    namespace: &'static str,
    files: Vec<(&'static str, &'static str)>,
) -> Arc<dyn StateExporter> {
    Arc::new(FilesExporter { namespace, files })
}

/// The app's exporters, by their real namespaces and file layouts: a queue with a claimed item,
/// a trigger with a firing in flight, a lane owning a task, two ledger files, and check results.
fn real_exporters() -> Vec<Arc<dyn StateExporter>> {
    vec![
        exporter(
            "queues",
            vec![(
                "queues/nightly.toml",
                "seq = 2\n\n\
                 [[item]]\nid = \"a\"\nqueue = \"nightly\"\nseq = 1\nstate = \"claimed\"\n\
                 attempts = 1\n\
                 [item.claim]\nby = { lane = \"build-1\" }\nrun = \"run-1\"\nsince = \"s\"\n\
                 [item.pushed]\nby = \"kyle\"\nat = \"t\"\n\n\
                 [[item]]\nid = \"b\"\nqueue = \"nightly\"\nseq = 2\nstate = \"open\"\n\
                 [item.pushed]\nby = \"kyle\"\nat = \"t\"\n",
            )],
        ),
        exporter(
            "triggers.toml",
            vec![(
                "triggers.toml",
                "[trigger.nightly-build]\nlast_slot = \"slot-3\"\n\
                 [trigger.nightly-build.firing]\nrun = \"run-9\"\n",
            )],
        ),
        exporter(
            "lanes.toml",
            vec![(
                "lanes.toml",
                "[owners.t1]\nlane = \"build-1\"\n\n[lanes.build-1]\ntask = \"t1\"\n",
            )],
        ),
        exporter(
            "ledger",
            vec![
                ("ledger/jobs-2026-01.tsv", "job\t1\n"),
                ("ledger/waits.tsv", "wait\t1\n"),
            ],
        ),
        exporter("checks", vec![("checks/results.toml", "x = 1\n")]),
        exporter("inbox", vec![("inbox/note.toml", "text = \"hi\"\n")]),
    ]
}

/// One engine's local project: a repository under the local authority, its state store, and the
/// fakes its handoff reads.
pub(crate) struct Local {
    pub(crate) repo: ProjectRepo,
    pub(crate) engine: EngineId,
    pub(crate) activity: Arc<FakeActivity>,
    state: Arc<FakeState>,
    source: Arc<CountingSource>,
    reopened: Arc<AtomicUsize>,
    pub(crate) clock: Arc<FakeClock>,
}

impl Local {
    /// The engine `name`'s project: a clone of the remote's main when it has one, otherwise a
    /// new repository of the fixture definitions.
    pub(crate) async fn open(remote: &Remote, name: &str) -> Local {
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
        if remote.main().is_some() {
            remote
                .git
                .clone_repo(&remote.url(), &location.repository, "main", pending())
                .await
                .unwrap();
        } else {
            create_repository(&remote.git, &location.repository).await;
        }
        let writer = Arc::new(
            StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap(),
        );
        let repo =
            ProjectRepo::new(location, remote.git.clone()).with_state(StateHandle::Writer(writer));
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
        repo.set_land_options(LandOptions::default());
        trust_the_person(&repo);
        Local {
            repo,
            engine: EngineId::new(name).unwrap(),
            activity: Arc::default(),
            state: Arc::default(),
            source: Arc::default(),
            reopened: Arc::default(),
            clock: Arc::new(FakeClock::starting_at(Timestamp::from_unix_seconds(
                START as i64,
            ))),
        }
    }

    pub(crate) fn config(&self, remote: &Remote, cx: &TestAppContext) -> HandoffConfig {
        let reopened = self.reopened.clone();
        HandoffConfig {
            repo: self.repo.clone(),
            engine: self.engine.clone(),
            remote: remote.url(),
            executor: cx.executor(),
            retry: RetryPolicy::default(),
            retry_waiter: Arc::new(NoWait),
            lock_clock: self.clock.clone(),
            lock_expiry_seconds: 300,
            network_timeout: Duration::from_secs(60),
            activity: self.activity.clone(),
            source: self.state.clone(),
            hold_sources: vec![self.source.clone()],
            reopen: Arc::new(move |_repo: &ProjectRepo| {
                reopened.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }),
            faults: HandoffFaults::default(),
        }
    }

    pub(crate) async fn hand_over(&self, config: HandoffConfig) -> anyhow::Result<HandoffOutcome> {
        hand_over_to_github(config, person(false)).await
    }

    pub(crate) fn authority(&self) -> AuthorityRecord {
        self.repo.authority_record().unwrap()
    }

    fn assert_local_in_force(&self) {
        let record = self.authority();
        assert_eq!(record.system, LOCAL);
        assert_eq!(record.handoff, 0);
        assert_eq!(self.reopened.load(Ordering::SeqCst), 0);
    }

    /// The hold was taken once and released once.
    fn assert_work_released(&self) {
        assert_eq!(self.source.counts(), (1, 1));
    }
}

async fn create_repository(git: &Git, repository: &Path) {
    for (path, text) in fixture_definitions() {
        let path = repository.join("definitions").join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    git.init_repo(repository, "main").await.unwrap();
    git.commit_all(repository, "create", &Identity::default())
        .await
        .unwrap();
}

/// Pushes a project's first main to the remote, as an engine sharing it would have.
pub(crate) async fn seed_main(remote: &Remote) {
    let seed = remote.root.path().join("seed");
    create_repository(&remote.git, &seed).await;
    remote
        .git
        .run(
            &seed,
            &["push", "-q", &remote.url(), "main:refs/heads/main"],
        )
        .await
        .unwrap();
}

pub(crate) fn person(dry_run: bool) -> HandoffRequest {
    HandoffRequest {
        ctx: WorkContext::at_keyboard(PersonAtKeyboard::for_test()),
        now: now(),
        dry_run,
        proof_line: None,
    }
}

pub(crate) fn handed_over(outcome: HandoffOutcome) -> String {
    match outcome {
        HandoffOutcome::HandedOver { landed, .. } => landed,
        other => panic!("expected a handoff, got {other:?}"),
    }
}

pub(crate) fn refusal(error: anyhow::Error) -> HandoffRefused {
    match error.downcast::<HandoffRefused>() {
        Ok(refused) => refused,
        Err(error) => panic!("expected a refusal, got {error:#}"),
    }
}

fn local_state() -> LocalState {
    LocalState {
        records: vec![
            (
                RecordKey::Queue("nightly".to_string()),
                "items = 2\n".to_string(),
            ),
            (
                RecordKey::Inbox("note-1".to_string()),
                "text = \"hi\"\n".to_string(),
            ),
            (
                RecordKey::Pool("gpu".to_string()),
                "holds = []\n".to_string(),
            ),
        ],
        ledger: vec!["first entry".to_string(), "second entry".to_string()],
        not_exported: Vec::new(),
    }
}

fn body(remote: &Remote, key: &RecordKey, handoff: u64) -> Option<String> {
    let record = remote.record(key)?;
    assert_eq!(
        record.handoff,
        handoff,
        "{} is at handoff {handoff}",
        key.ref_name()
    );
    Some(record.body)
}

// Retained (D13 first use): a remote with no state and no main receives every record at
// handoff 1, the main with the definitions change, and the handoff ref of that commit.
#[gpui::test]
async fn first_use_exports_into_empty_remote(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let local = Local::open(&remote, "engine-a").await;
    *local.state.0.lock() = local_state();
    assert!(remote.refs().is_empty(), "the remote starts empty");

    let landed = handed_over(local.hand_over(local.config(&remote, cx)).await.unwrap());

    for (key, text) in local_state().records {
        assert_eq!(body(&remote, &key, 1).as_deref(), Some(text.as_str()));
    }
    let meta = remote.record(&RecordKey::Meta).unwrap();
    assert_eq!((meta.schema, meta.handoff), (1, 1));
    let ledger = RecordKey::Ledger(local.engine.clone()).ref_name();
    assert_eq!(
        remote.run(&["rev-list", "--first-parent", "--count", &ledger]),
        "2",
        "the ledger is a chain of its entries"
    );
    assert_eq!(remote.main().as_deref(), Some(landed.as_str()));
    assert_eq!(
        body(&remote, &RecordKey::Handoff(1), 1),
        Some(format!("confirms main commit {landed}"))
    );
    let authority = local.authority();
    assert_eq!(authority.system, GITHUB);
    assert_eq!(authority.handoff, 1);
    assert_eq!(authority.remote, Some(remote.url()));
    assert_eq!(local.reopened.load(Ordering::SeqCst), 1);
    assert_eq!(remote.lock_holder(), None, "the handoff lock is released");
    local.assert_work_released();
}

// Edge (D13 failure semantics): the remote is unreachable during the export; nothing is
// written, local authority stays in force at handoff 0, and the hold and the lock are released.
#[gpui::test]
async fn transient_failure_aborts_with_local_in_force_and_work_released(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let local = Local::open(&remote, "engine-a").await;
    *local.state.0.lock() = local_state();
    let main = remote.main();
    let mut config = local.config(&remote, cx);
    config.faults.export = Some(PushFailure::Unreachable);

    let error = local.hand_over(config).await.unwrap_err();
    assert!(
        format!("{error:#}").contains("cannot be reached"),
        "{error:#}"
    );

    assert!(
        remote.bongos_refs().is_empty(),
        "{:?}",
        remote.bongos_refs()
    );
    assert_eq!(remote.main(), main);
    local.assert_local_in_force();
    local.assert_work_released();
}

// Edge (D13 failure semantics): a crash between the export and the definitions landing leaves
// local in force with the N+1 records and the lock behind; the rerun retakes the lock and
// replaces the N+1 records, a record the local state dropped included.
#[gpui::test]
async fn crash_between_export_and_definitions_reruns_and_replaces_n_plus_one_records(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let local = Local::open(&remote, "engine-a").await;
    let first = RecordKey::Queue("nightly".to_string());
    let dropped = RecordKey::Queue("weekly".to_string());
    local.state.0.lock().records = vec![
        (first.clone(), "items = 1\n".to_string()),
        (dropped.clone(), "items = 7\n".to_string()),
    ];
    let mut config = local.config(&remote, cx);
    config.faults.crash_after_export = true;

    assert!(local.hand_over(config).await.is_err());
    assert_eq!(body(&remote, &first, 1).as_deref(), Some("items = 1\n"));
    assert_eq!(remote.lock_holder(), Some(local.engine.clone()));
    assert_eq!(remote.value(&RecordKey::Handoff(1).ref_name()), None);
    local.assert_local_in_force();

    local.state.0.lock().records = vec![(first.clone(), "items = 2\n".to_string())];
    let landed = handed_over(local.hand_over(local.config(&remote, cx)).await.unwrap());

    assert_eq!(body(&remote, &first, 1).as_deref(), Some("items = 2\n"));
    assert_eq!(
        remote.record(&dropped),
        None,
        "the leftover N+1 record is gone"
    );
    assert_eq!(remote.main().as_deref(), Some(landed.as_str()));
    assert_eq!(remote.lock_holder(), None);
    assert_eq!(local.authority().handoff, 1);
}

// Retained (D13 lock): this engine's own leftover handoff lock is taken again.
#[gpui::test]
async fn leftover_handoff_lock_of_this_engine_is_retaken(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let local = Local::open(&remote, "engine-a").await;
    remote.put_lock("engine-a", 1);

    let landed = handed_over(local.hand_over(local.config(&remote, cx)).await.unwrap());

    assert_eq!(remote.main().as_deref(), Some(landed.as_str()));
    assert_eq!(remote.lock_holder(), None);
    assert_eq!(local.authority().system, GITHUB);
}

// Edge (D13 lock): another engine's handoff lock is refused, naming that engine and the lock's
// age as this engine sees it; nothing is exported and the work is released.
#[gpui::test]
async fn another_engines_lock_is_refused_showing_holder(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let local = Local::open(&remote, "engine-a").await;
    remote.put_lock("engine-b", 1);

    let refused = refusal(
        local
            .hand_over(local.config(&remote, cx))
            .await
            .unwrap_err(),
    );
    assert_eq!(
        refused,
        HandoffRefused::LockHeld {
            holder: EngineId::new("engine-b").unwrap(),
            age_seconds: 0,
        }
    );
    // Seen again 90 s later by this engine's clock.
    local.clock.advance(Duration::from_secs(90));
    let refused = refusal(
        local
            .hand_over(local.config(&remote, cx))
            .await
            .unwrap_err(),
    );
    assert_eq!(
        refused,
        HandoffRefused::LockHeld {
            holder: EngineId::new("engine-b").unwrap(),
            age_seconds: 90,
        }
    );
    assert!(refused.to_string().contains("engine engine-b"), "{refused}");
    assert_eq!(remote.lock_holder(), EngineId::new("engine-b").ok());
    assert_eq!(remote.record(&RecordKey::Meta), None);
    local.assert_local_in_force();
    assert_eq!(local.source.counts(), (2, 2));
}

// Edge (D13 concurrency): two engines hand the same project over at once; the lock and the
// handoff ref let exactly one land, the other is refused and writes nothing of its own.
#[gpui::test]
async fn concurrent_handoffs_let_one_land(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let first = Local::open(&remote, "engine-a").await;
    let second = Local::open(&remote, "engine-b").await;
    *first.state.0.lock() = local_state();
    *second.state.0.lock() = local_state();

    let (a, b) = futures::join!(
        first.hand_over(first.config(&remote, cx)),
        second.hand_over(second.config(&remote, cx)),
    );

    let (winner, loser, landed, error) = match (a, b) {
        (Ok(outcome), Err(error)) => (&first, &second, handed_over(outcome), error),
        (Err(error), Ok(outcome)) => (&second, &first, handed_over(outcome), error),
        (a, b) => panic!("expected exactly one handoff, got {a:?} and {b:?}"),
    };
    assert!(
        error.downcast_ref::<HandoffRefused>().is_some(),
        "the other is refused: {error:#}"
    );
    assert_eq!(remote.main().as_deref(), Some(landed.as_str()));
    assert_eq!(
        body(&remote, &RecordKey::Handoff(1), 1),
        Some(format!("confirms main commit {landed}"))
    );
    assert_eq!(
        remote.run(&[
            "rev-list",
            "--count",
            &RecordKey::Ledger(winner.engine.clone()).ref_name()
        ]),
        "2"
    );
    assert_eq!(
        remote.value(&RecordKey::Ledger(loser.engine.clone()).ref_name()),
        None
    );
    assert_eq!(winner.authority().handoff, 1);
    loser.assert_local_in_force();
    assert_eq!(remote.lock_holder(), None);
}

// Edge (D13 refusal): a lane in the middle of a job refuses the handoff, naming the lane and
// where it runs; no lock is taken and the work is released.
#[gpui::test]
async fn refusal_while_a_lane_is_mid_job_names_the_lane_and_where_it_runs(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let local = Local::open(&remote, "engine-a").await;
    let line = "lanes: lane-2 runs job build-14 on engine host-b".to_string();
    local.activity.0.lock().push(line.clone());

    let error = local
        .hand_over(local.config(&remote, cx))
        .await
        .unwrap_err();
    let message = error.to_string();
    assert_eq!(
        refusal(error),
        HandoffRefused::WorkRunning {
            activity: vec![line]
        }
    );
    assert!(
        message.contains("lane-2") && message.contains("host-b"),
        "{message}"
    );
    assert!(remote.bongos_refs().is_empty());
    local.assert_local_in_force();
    local.assert_work_released();
}

// Retained (D13 plan): a dry run answers the plan and writes nothing, takes no lock and holds
// nothing.
#[gpui::test]
async fn dry_run_writes_nothing(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let local = Local::open(&remote, "engine-a").await;
    *local.state.0.lock() = local_state();
    let refs = remote.refs();

    let outcome = hand_over_to_github(local.config(&remote, cx), person(true))
        .await
        .unwrap();
    let HandoffOutcome::Planned(plan) = outcome else {
        panic!("expected a plan, got {outcome:?}");
    };
    assert_eq!((plan.current, plan.target), (0, 1));
    assert_eq!(plan.remote, remote.url());
    assert_eq!(plan.records, local_state().records);
    assert!(plan.steps.contains(&HandoffStep::Export {
        records: 3,
        ledger_entries: 2
    }));
    assert_eq!(plan.steps.first(), Some(&HandoffStep::RefuseWhileWorkRuns));
    assert_eq!(remote.refs(), refs);
    assert_eq!(local.source.counts(), (0, 0));
    local.assert_local_in_force();
}

// Retained (D13 export): claims are ceded: no task or lane record carries a lane owner to the
// new authority.
#[gpui::test]
async fn ceded_claims_carry_no_lane_owner(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let local = Local::open(&remote, "engine-a").await;
    let task = RecordKey::Task("l1".to_string());
    let lane = RecordKey::Lane {
        engine: local.engine.clone(),
        lane: "lane-1".to_string(),
    };
    let queue = RecordKey::Queue("nightly".to_string());
    local.state.0.lock().records = vec![
        (
            task.clone(),
            "engine = \"engine-a\"\nlane = \"lane-1\"\n".to_string(),
        ),
        (lane.clone(), "task = \"l1\"\n".to_string()),
        (queue.clone(), "items = 1\n".to_string()),
    ];

    let outcome = local.hand_over(local.config(&remote, cx)).await.unwrap();
    let HandoffOutcome::HandedOver { plan, .. } = outcome else {
        panic!("expected a handoff, got {outcome:?}");
    };
    assert_eq!(plan.ceded, vec![task.clone(), lane.clone()]);
    assert_eq!(remote.record(&task), None);
    assert_eq!(remote.record(&lane), None);
    assert!(
        !remote
            .bongos_refs()
            .iter()
            .any(|name| name.contains("/lane/") || name.contains("/task/")),
        "{:?}",
        remote.bongos_refs()
    );
    assert_eq!(body(&remote, &queue, 1).as_deref(), Some("items = 1\n"));
}

// Retained (D13 protected-changes): the handoff's own landing passes the check (handoff 0 to 1
// with the trailer, by a person), while the same change authored by a job is refused.
#[gpui::test]
async fn the_landed_handoff_passes_protected_changes_while_a_jobs_would_not(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let job_side = Local::open(&remote, "engine-b").await;
    let local = Local::open(&remote, "engine-a").await;

    let landed = handed_over(local.hand_over(local.config(&remote, cx)).await.unwrap());
    let message = local
        .repo
        .git()
        .run(
            &local.repo.location().repository,
            &["log", "-1", "--format=%B", &landed],
        )
        .await
        .unwrap();
    assert!(
        !message.contains("Bongos-Handoff"),
        "the landed message is stripped of trailers: {message}"
    );
    assert_eq!(local.authority().handoff, 1);

    // The same change, with the same trailer, by a job.
    let job = Author::agent("chat 1");
    let copy = job_side
        .repo
        .create_working_copy("amber-otter-0001", "work/", &job, now())
        .await
        .unwrap();
    let project_file = copy.path.join("definitions/project.toml");
    let text = std::fs::read_to_string(&project_file).unwrap();
    let authority = local.authority();
    std::fs::write(&project_file, with_authority(&text, &authority).unwrap()).unwrap();
    job_side
        .repo
        .git()
        .commit_all(&copy.path, &handoff_message(1), &Identity::default())
        .await
        .unwrap();
    let result = job_side
        .repo
        .land_now(
            &copy.change_id,
            LandRequest {
                meta: ChangeMeta::new("hand over", job),
                mode: LandMode::Land,
            },
            now(),
        )
        .await
        .unwrap();
    let LandingResult::Refused { reasons } = result else {
        panic!("expected a refusal, got {result:?}");
    };
    assert!(
        reasons
            .iter()
            .any(|reason| reason.to_string().contains("only a person")),
        "{reasons:?}"
    );
    job_side.assert_local_in_force();
}

/// A table read from a record body.
fn table(body: &str) -> toml::Table {
    body.parse().unwrap()
}

// Retained (D13 export): the app's exporters, by their real namespaces, are all accounted for:
// queues and triggers become records, the ledger a chain, the lanes' owners and lanes are ceded,
// check results stay here, and queue items lose their claims.
#[gpui::test]
async fn real_exporters_are_exported_ceded_or_kept_and_items_lose_their_claims(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let local = Local::open(&remote, "engine-a").await;
    local.repo.use_exporters(real_exporters());
    let mut config = local.config(&remote, cx);
    config.source = Arc::new(ExporterState::new(local.repo.clone(), local.engine.clone()));

    let outcome = local.hand_over(config).await.unwrap();
    let HandoffOutcome::HandedOver { plan, .. } = outcome else {
        panic!("expected a handoff, got {outcome:?}");
    };

    let queue = table(&body(&remote, &RecordKey::Queue("nightly".to_string()), 1).unwrap());
    assert_eq!(queue["seq"].as_integer(), Some(2));
    let items = queue["item"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    for item in items {
        let item = item.as_table().unwrap();
        assert!(!item.contains_key("claim"), "{item:?}");
        assert_eq!(item["state"].as_str(), Some("open"), "{item:?}");
    }
    assert_eq!(items[0]["attempts"].as_integer(), Some(1));

    // `slot-3` is no due time and the trigger has no tip: no mark is written for it.
    assert!(
        remote
            .record(&RecordKey::Trigger("nightly-build".to_string()))
            .is_none()
    );

    let ledger = RecordKey::Ledger(local.engine.clone()).ref_name();
    assert_eq!(
        remote.run(&["rev-list", "--first-parent", "--count", &ledger]),
        "2"
    );
    let tip = table(
        &remote
            .record(&RecordKey::Ledger(local.engine.clone()))
            .unwrap()
            .body,
    );
    assert_eq!(tip["file"].as_str(), Some("ledger/waits.tsv"));
    assert_eq!(tip["text"].as_str(), Some("wait\t1\n"));

    assert_eq!(
        plan.ceded,
        vec![
            RecordKey::Task("t1".to_string()),
            RecordKey::Lane {
                engine: local.engine.clone(),
                lane: "build-1".to_string(),
            },
        ]
    );
    assert!(
        !remote
            .bongos_refs()
            .iter()
            .any(|name| name.contains("/lane/") || name.contains("/task/")),
        "{:?}",
        remote.bongos_refs()
    );
    for kept in ["checks:", "inbox:", "pool records:", "inbox records:"] {
        assert!(
            plan.not_exported.iter().any(|line| line.starts_with(kept)),
            "{kept} {:?}",
            plan.not_exported
        );
    }
    assert_eq!(local.authority().system, GITHUB);
}

// The group run records go to the remote as each group's own record, their bodies as they are,
// so a design that ran here is not run again under github.
#[gpui::test]
async fn group_records_are_exported_as_group_records(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let local = Local::open(&remote, "engine-a").await;
    let mut exporters = real_exporters();
    let design = "finish_requested = false\n\n[design]\nstate = \"done\"\ncreated = 3\n\n\
                  [finish]\nstate = \"not-run\"\n";
    exporters.push(exporter("groups", vec![("groups/strip.toml", design)]));
    local.repo.use_exporters(exporters);
    let mut config = local.config(&remote, cx);
    config.source = Arc::new(ExporterState::new(local.repo.clone(), local.engine.clone()));

    let outcome = local.hand_over(config).await.unwrap();
    assert!(
        matches!(outcome, HandoffOutcome::HandedOver { .. }),
        "{outcome:?}"
    );

    let record = body(&remote, &RecordKey::Group("strip".to_string()), 1).unwrap();
    assert_eq!(record, design);
    assert_eq!(local.authority().system, GITHUB);
}

#[test]
fn a_groups_file_outside_its_layout_is_refused() {
    use crate::handoff::group_record;

    assert!(group_record("groups/a/b.toml", "x = 1\n").is_err());
    assert!(group_record("groups/.toml", "x = 1\n").is_err());
    assert!(group_record("other/a.toml", "x = 1\n").is_err());
    assert!(group_record("groups/a.toml", "not toml [").is_err());
    let (key, body) = group_record("groups/a.toml", "x = 1\n").unwrap();
    assert_eq!(key, RecordKey::Group("a".to_string()));
    assert_eq!(body, "x = 1\n");
}

// The command's dry run leaves the person at the keyboard for the confirmed run after it.
#[gpui::test]
async fn the_commands_dry_run_keeps_the_person_for_the_real_run(cx: &mut TestAppContext) {
    use crate::commands::{Handoffs as _, RealHandoffs};

    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let local = Local::open(&remote, "engine-a").await;
    let handoffs = RealHandoffs::new(
        local.config(&remote, cx),
        LOCAL.to_string(),
        now(),
        Some(PersonAtKeyboard::for_test()),
    );

    let planned = handoffs.hand_over(true).await.unwrap();
    assert!(planned.landed.is_none());
    local.assert_local_in_force();
    let done = handoffs.hand_over(true).await.unwrap();
    assert!(done.landed.is_none());
    let done = handoffs.hand_over(false).await.unwrap();
    assert!(done.landed.is_some());
    assert_eq!(local.authority().system, GITHUB);
}

// Edge (D13 export): an exporter the handoff does not know fails it, naming the exporter, before
// anything is written; the dry run says so too.
#[gpui::test]
async fn an_unknown_exporter_fails_the_handoff_naming_it(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let local = Local::open(&remote, "engine-a").await;
    let mut exporters = real_exporters();
    exporters.push(exporter("mystery", vec![("mystery/a.toml", "x = 1\n")]));
    local.repo.use_exporters(exporters);
    let config = || {
        let mut config = local.config(&remote, cx);
        config.source = Arc::new(ExporterState::new(local.repo.clone(), local.engine.clone()));
        config
    };

    let planned = hand_over_to_github(config(), person(true))
        .await
        .unwrap_err();
    assert!(format!("{planned:#}").contains("`mystery`"), "{planned:#}");
    let error = local.hand_over(config()).await.unwrap_err();
    assert!(format!("{error:#}").contains("`mystery`"), "{error:#}");

    assert!(
        remote.bongos_refs().is_empty(),
        "{:?}",
        remote.bongos_refs()
    );
    local.assert_local_in_force();
}

// Edge (D13 export): the state is read again under the hold and the lock, so a change made
// after the first read is what the remote receives.
#[gpui::test]
async fn the_export_reads_the_state_again_under_the_lock(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let local = Local::open(&remote, "engine-a").await;
    let queue = RecordKey::Queue("nightly".to_string());
    let late = RecordKey::Inbox("late".to_string());
    local.state.0.lock().records = vec![(queue.clone(), "items = 1\n".to_string())];
    let changed = vec![
        (queue.clone(), "items = 2\n".to_string()),
        (late.clone(), "text = \"new\"\n".to_string()),
    ];
    *local.state.1.lock() = Some(LocalState {
        records: changed.clone(),
        ..LocalState::default()
    });

    let outcome = local.hand_over(local.config(&remote, cx)).await.unwrap();
    let HandoffOutcome::HandedOver { plan, .. } = outcome else {
        panic!("expected a handoff, got {outcome:?}");
    };

    assert_eq!(plan.records, changed);
    assert_eq!(body(&remote, &queue, 1).as_deref(), Some("items = 2\n"));
    assert_eq!(body(&remote, &late, 1).as_deref(), Some("text = \"new\"\n"));
}

// Edge (D13 failure semantics): main fails to reach the remote after the definitions landed;
// the error says to run the handoff again, and the rerun resumes: it pushes main, records the
// handoff ref and reopens.
#[gpui::test]
async fn a_failed_main_push_is_resumed_by_a_rerun(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let local = Local::open(&remote, "engine-a").await;
    *local.state.0.lock() = local_state();
    let seeded = remote.main();
    let mut config = local.config(&remote, cx);
    config.faults.push_main = Some(PushFailure::Unreachable);

    let error = local.hand_over(config).await.unwrap_err();
    let message = format!("{error:#}");
    assert!(message.contains("run the handoff again"), "{message}");
    assert_eq!(remote.main(), seeded);
    assert_eq!(remote.value(&RecordKey::Handoff(1).ref_name()), None);
    assert_eq!(remote.lock_holder(), None);
    assert_eq!(local.authority().system, GITHUB);
    assert_eq!(local.reopened.load(Ordering::SeqCst), 0);
    let tip = local
        .repo
        .git()
        .rev_parse(&local.repo.location().repository, "main")
        .await
        .unwrap();

    let outcome = local.hand_over(local.config(&remote, cx)).await.unwrap();
    let HandoffOutcome::HandedOver { plan, landed } = outcome else {
        panic!("expected a handoff, got {outcome:?}");
    };

    assert_eq!(landed, tip);
    assert_eq!(plan.resume.as_deref(), Some(tip.as_str()));
    assert!(plan.records.is_empty());
    assert_eq!(remote.main().as_deref(), Some(tip.as_str()));
    assert_eq!(
        body(&remote, &RecordKey::Handoff(1), 1),
        Some(format!("confirms main commit {tip}"))
    );
    for (key, text) in local_state().records {
        assert_eq!(body(&remote, &key, 1).as_deref(), Some(text.as_str()));
    }
    assert_eq!(local.authority().handoff, 1);
    assert_eq!(local.reopened.load(Ordering::SeqCst), 1);
    assert_eq!(remote.lock_holder(), None);
    assert_eq!(local.source.counts(), (2, 2));
}

/// Deletes every shared state ref of the remote, as a person emptying it would.
fn wipe_state(remote: &Remote) {
    for reference in remote.bongos_refs() {
        remote.run(&["update-ref", "-d", &reference]);
    }
}

/// Lands a handoff to `remote` at handoff 1 by hand: the person lands a change with the
/// handoff's subject and trailer naming github, which no export preceded.
async fn land_handoff_by_hand(local: &Local, remote: &Remote) -> String {
    let request = person(false);
    let author = request.ctx.author.clone();
    let copy = local
        .repo
        .create_working_copy("handoff-by-hand", "work/", &author, request.now)
        .await
        .unwrap();
    let project_file = copy.path.join("definitions/project.toml");
    let text = std::fs::read_to_string(&project_file).unwrap();
    let authority = AuthorityRecord {
        system: GITHUB.to_string(),
        handoff: 1,
        remote: Some(remote.url()),
        ..local.authority()
    };
    std::fs::write(&project_file, with_authority(&text, &authority).unwrap()).unwrap();
    local
        .repo
        .git()
        .commit_all(&copy.path, &handoff_message(1), &Identity::default())
        .await
        .unwrap();
    let result = local
        .repo
        .land_as_person(
            &copy.change_id,
            LandRequest {
                meta: ChangeMeta::new(HANDOFF_SUBJECT, author),
                mode: LandMode::Land,
            },
            request.ctx,
            request.now,
        )
        .await
        .unwrap();
    match result {
        LandingResult::Landed { commit } => commit,
        other => panic!("expected a landing, got {other:?}"),
    }
}

// Edge (resume): a tip with the handoff's subject and trailer that no export of this engine
// preceded is not confirmed while the export fails; the next rerun exports the local state
// first and only then pushes main and records the handoff ref.
#[gpui::test]
async fn a_landed_handoff_without_its_export_is_not_confirmed_until_exported(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let local = Local::open(&remote, "engine-a").await;
    *local.state.0.lock() = local_state();
    let seeded = remote.main();
    let tip = land_handoff_by_hand(&local, &remote).await;
    assert_eq!(local.authority().system, GITHUB);
    let mut config = local.config(&remote, cx);
    config.faults.export = Some(PushFailure::Unreachable);

    assert!(local.hand_over(config).await.is_err());
    assert_eq!(remote.main(), seeded, "main is not pushed");
    assert_eq!(remote.value(&RecordKey::Handoff(1).ref_name()), None);
    assert_eq!(remote.record(&RecordKey::Meta), None);
    assert_eq!(local.reopened.load(Ordering::SeqCst), 0);
    assert_eq!(remote.lock_holder(), None);

    let outcome = local.hand_over(local.config(&remote, cx)).await.unwrap();
    let HandoffOutcome::HandedOver { plan, landed } = outcome else {
        panic!("expected a handoff, got {outcome:?}");
    };
    assert_eq!(landed, tip);
    assert!(plan.steps.contains(&HandoffStep::Export {
        records: 3,
        ledger_entries: 2
    }));
    for (key, text) in local_state().records {
        assert_eq!(body(&remote, &key, 1).as_deref(), Some(text.as_str()));
    }
    assert_eq!(remote.record(&RecordKey::Meta).unwrap().handoff, 1);
    assert_eq!(remote.main().as_deref(), Some(tip.as_str()));
    assert_eq!(
        body(&remote, &RecordKey::Handoff(1), 1),
        Some(format!("confirms main commit {tip}"))
    );
    assert_eq!(local.reopened.load(Ordering::SeqCst), 1);
}

// Edge (resume): the remote state was emptied after the export and before main reached the
// remote; the rerun exports the local state again before it confirms the handoff.
#[gpui::test]
async fn a_resume_after_the_remote_state_was_emptied_exports_again(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let local = Local::open(&remote, "engine-a").await;
    *local.state.0.lock() = local_state();
    let mut config = local.config(&remote, cx);
    config.faults.push_main = Some(PushFailure::Unreachable);
    assert!(local.hand_over(config).await.is_err());
    wipe_state(&remote);
    assert!(remote.bongos_refs().is_empty());

    let landed = handed_over(local.hand_over(local.config(&remote, cx)).await.unwrap());

    for (key, text) in local_state().records {
        assert_eq!(body(&remote, &key, 1).as_deref(), Some(text.as_str()));
    }
    assert_eq!(remote.main().as_deref(), Some(landed.as_str()));
    assert_eq!(
        body(&remote, &RecordKey::Handoff(1), 1),
        Some(format!("confirms main commit {landed}"))
    );
}

// Edge (resume): a remote main that moved to a commit this machine's main does not contain is
// refused on resume; nothing is confirmed.
#[gpui::test]
async fn a_resume_over_a_diverged_remote_main_is_refused(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let local = Local::open(&remote, "engine-a").await;
    let mut config = local.config(&remote, cx);
    config.faults.push_main = Some(PushFailure::Unreachable);
    assert!(local.hand_over(config).await.is_err());

    let seed = remote.root.path().join("seed");
    std::fs::write(seed.join("other.txt"), "other\n").unwrap();
    remote
        .git
        .commit_all(&seed, "another change", &Identity::default())
        .await
        .unwrap();
    remote
        .git
        .run(
            &seed,
            &["push", "-q", &remote.url(), "main:refs/heads/main"],
        )
        .await
        .unwrap();
    let moved = remote.main().unwrap();

    let refused = refusal(
        local
            .hand_over(local.config(&remote, cx))
            .await
            .unwrap_err(),
    );
    assert!(
        matches!(&refused, HandoffRefused::MainDiverged { remote, .. } if *remote == moved),
        "{refused:?}"
    );
    assert_eq!(remote.main(), Some(moved));
    assert_eq!(remote.value(&RecordKey::Handoff(1).ref_name()), None);
    assert_eq!(local.reopened.load(Ordering::SeqCst), 0);
    assert_eq!(remote.lock_holder(), None);
}

// Edge (resume): recording the handoff ref failed after main reached the remote; the rerun
// records it and reopens.
#[gpui::test]
async fn a_failed_handoff_ref_is_recorded_by_a_rerun(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let local = Local::open(&remote, "engine-a").await;
    *local.state.0.lock() = local_state();
    let mut config = local.config(&remote, cx);
    config.faults.record_handoff = true;

    let error = local.hand_over(config).await.unwrap_err();
    assert!(
        format!("{error:#}").contains("run the handoff again"),
        "{error:#}"
    );
    let tip = local
        .repo
        .git()
        .rev_parse(&local.repo.location().repository, "main")
        .await
        .unwrap();
    assert_eq!(remote.main().as_deref(), Some(tip.as_str()));
    assert_eq!(remote.value(&RecordKey::Handoff(1).ref_name()), None);
    assert_eq!(local.reopened.load(Ordering::SeqCst), 0);

    let outcome = local.hand_over(local.config(&remote, cx)).await.unwrap();
    let HandoffOutcome::HandedOver { plan, landed } = outcome else {
        panic!("expected a handoff, got {outcome:?}");
    };
    assert_eq!(landed, tip);
    assert!(plan.records.is_empty(), "the export is not repeated");
    assert_eq!(
        body(&remote, &RecordKey::Handoff(1), 1),
        Some(format!("confirms main commit {tip}"))
    );
    assert_eq!(local.reopened.load(Ordering::SeqCst), 1);
    assert_eq!(remote.lock_holder(), None);
}

// Edge (concurrency): while this process hands a project over to a remote, a second handoff of
// it to that remote is refused before it holds work or takes the lock.
#[gpui::test]
async fn a_second_handoff_in_this_process_is_refused_while_one_runs(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let local = Local::open(&remote, "engine-a").await;
    let running = InFlight::start(&local.config(&remote, cx)).unwrap();

    let refused = refusal(
        local
            .hand_over(local.config(&remote, cx))
            .await
            .unwrap_err(),
    );
    assert_eq!(refused, HandoffRefused::InProgress);
    assert_eq!(local.source.counts(), (0, 0));
    assert!(remote.bongos_refs().is_empty());
    local.assert_local_in_force();

    drop(running);
    handed_over(local.hand_over(local.config(&remote, cx)).await.unwrap());
    assert_eq!(local.authority().system, GITHUB);
}

// A handoff cedes the task and lane claims and keeps the other records, a group's among them,
// untouched.
#[test]
fn ceding_claims_keeps_a_group_record_as_it_is() {
    let group = RecordKey::Group("group-1".into());
    let group_body = "design = \"done\"\n".to_string();
    let task = RecordKey::Task("task-1".into());
    let lane = RecordKey::Lane {
        engine: EngineId::new("engine-a").unwrap(),
        lane: "lane-1".into(),
    };
    let (kept, ceded) = crate::handoff::cede_claims(vec![
        (task.clone(), "state = \"started\"\n".into()),
        (group.clone(), group_body.clone()),
        (lane.clone(), "task = \"task-1\"\n".into()),
    ]);
    assert_eq!(kept, vec![(group, group_body)]);
    assert_eq!(ceded, vec![task, lane]);
}

/// What a hosted trigger record must hold to be read as a mark.
#[derive(serde::Deserialize)]
#[allow(dead_code)]
struct MarkShape {
    sequence: u64,
    last_slot: String,
    engine: String,
    marked_at: u64,
    tip: Option<String>,
}

#[gpui::test]
async fn a_handed_over_trigger_is_written_as_a_mark_without_its_local_record(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let local = Local::open(&remote, "engine-a").await;
    local.repo.use_exporters(vec![exporter(
        "triggers.toml",
        vec![(
            "triggers.toml",
            "[trigger.on-push]\nlast_slot = \"2026-01-02T03:04:05Z\"\nlast_tip = \"abc123\"\n\
             last_run = \"run-1\"\n\
             [[trigger.on-push.history]]\nslot = \"2026-01-02T03:04:05Z\"\nrun = \"run-1\"\n\
             [trigger.on-push.last_result]\nstatus = \"ok\"\n\
             [trigger.never-fired]\nlast_slot = \"slot-3\"\n",
        )],
    )]);
    let mut config = local.config(&remote, cx);
    config.source = Arc::new(ExporterState::new(local.repo.clone(), local.engine.clone()));
    local.hand_over(config).await.unwrap();

    let text = body(&remote, &RecordKey::Trigger("on-push".to_string()), 1).unwrap();
    let mark: MarkShape = toml::from_str(&text).unwrap();
    assert_eq!(mark.sequence, 1);
    assert_eq!(mark.last_slot, "2026-01-02T03:04:05Z");
    assert_eq!(mark.tip.as_deref(), Some("abc123"));
    let keys = table(&text);
    for key in ["history", "last_result", "last_run", "last_tip"] {
        assert!(!keys.contains_key(key), "{key} in {text}");
    }
    assert!(
        remote
            .record(&RecordKey::Trigger("never-fired".to_string()))
            .is_none()
    );
}

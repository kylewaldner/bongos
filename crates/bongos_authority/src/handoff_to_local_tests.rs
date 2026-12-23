use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bongos_project_repo::{
    AuthorityOpen, AuthoritySettings, AuthoritySystem as _, Git, Identity, RecordWrite,
    SharedWrites, StateError, StateExporter, StateRead, StateTx,
};
use bongos_project_repo_model::authority::{
    AuthorityRecord, EngineId, GITHUB, LOCAL, LandingPath, RecordKey, RetryPolicy,
};
use futures::StreamExt as _;
use futures::channel::mpsc;
use futures::future::pending;
use gpui::{BackgroundExecutor, Task, TestAppContext};
use parking_lot::Mutex;
use util::rel_path::{RelPath, RelPathBuf};

use crate::github::{GithubAuthority, GithubOptions};
use crate::handoff::{
    HandoffConfig, HandoffOutcome, HandoffRefused, HandoffStep, LocalHandoffOutcome,
    TO_LOCAL_SUBJECT, hand_over_to_local,
};
use crate::handoff_tests::{
    CountingSource, Local, Remote, handed_over, person, refusal, seed_main,
};
use crate::landing::{LANDING_LOCK, LandingTimer};
use crate::landing_tests::{NoWait, TestTimer};
use crate::store::{RecordFile, closed_marker, write_record_commit};

/// A state exporter that answers `export` and records the files of each import and of each
/// merge (`import_missing`); an import replaces what `export` answers, as a real exporter's
/// state would.
struct Recorder {
    namespace: &'static str,
    export: Mutex<Vec<(String, String)>>,
    imports: Mutex<Vec<Vec<(String, String)>>>,
    merges: Mutex<Vec<Vec<(String, String)>>>,
}

impl Recorder {
    fn new(namespace: &'static str) -> Arc<Self> {
        Arc::new(Recorder {
            namespace,
            export: Mutex::new(Vec::new()),
            imports: Mutex::new(Vec::new()),
            merges: Mutex::new(Vec::new()),
        })
    }

    fn last(&self) -> Option<Vec<(String, String)>> {
        self.imports.lock().last().cloned()
    }
}

impl StateExporter for Recorder {
    fn namespace(&self) -> &str {
        self.namespace
    }

    fn export(&self, _read: &StateRead) -> anyhow::Result<Vec<(RelPathBuf, String)>> {
        self.export
            .lock()
            .iter()
            .map(|(path, text)| Ok((RelPath::unix(path)?.to_rel_path_buf(), text.clone())))
            .collect()
    }

    fn import(&self, _tx: &mut StateTx, files: &[(RelPathBuf, String)]) -> anyhow::Result<()> {
        let files: Vec<(String, String)> = files
            .iter()
            .map(|(path, text)| (path.as_unix_str().to_string(), text.clone()))
            .collect();
        *self.export.lock() = files.clone();
        self.imports.lock().push(files);
        Ok(())
    }

    fn import_missing(
        &self,
        _tx: &mut StateTx,
        files: &[(RelPathBuf, String)],
    ) -> anyhow::Result<()> {
        self.merges.lock().push(
            files
                .iter()
                .map(|(path, text)| (path.as_unix_str().to_string(), text.clone()))
                .collect(),
        );
        Ok(())
    }
}

/// The waits of a landing for the shared lock, driven by the test: the queue limit never runs
/// out, and each look again at a held lock first tells `waiting`, then waits for a `go`.
struct SignalTimer {
    executor: BackgroundExecutor,
    waiting: mpsc::UnboundedSender<()>,
    go: Arc<futures::lock::Mutex<mpsc::UnboundedReceiver<()>>>,
}

impl SignalTimer {
    /// The timer, the receiver told each time a landing waits, and the sender that ends a wait.
    fn new(
        executor: BackgroundExecutor,
    ) -> (
        Arc<Self>,
        mpsc::UnboundedReceiver<()>,
        mpsc::UnboundedSender<()>,
    ) {
        let (waiting, waits) = mpsc::unbounded();
        let (go, gos) = mpsc::unbounded();
        let timer = Arc::new(SignalTimer {
            executor,
            waiting,
            go: Arc::new(futures::lock::Mutex::new(gos)),
        });
        (timer, waits, go)
    }
}

impl LandingTimer for SignalTimer {
    fn deadline(&self, _limit: Duration) -> Task<()> {
        self.executor.spawn(pending())
    }

    fn poll(&self) -> Task<()> {
        self.waiting.unbounded_send(()).ok();
        let go = self.go.clone();
        self.executor.spawn(async move {
            if go.lock().await.next().await.is_none() {
                pending::<()>().await;
            }
        })
    }
}

/// A project handed over to github at handoff 1 by engine `engine-a`, whose github authority is
/// open here, with recording exporters of the queues, triggers and lanes.
struct Project {
    remote: Remote,
    local: Local,
    system: Arc<GithubAuthority>,
    source: Arc<CountingSource>,
    reopened: Arc<AtomicUsize>,
    queues: Arc<Recorder>,
    triggers: Arc<Recorder>,
    lanes: Arc<Recorder>,
    /// The remote main once the project is under github.
    main: String,
}

/// Opens the github authority of `local`'s project on `remote`, its landings waiting for the
/// shared lock through `timer`, refreshed once and its adoption settled.
pub(crate) async fn open_github(
    local: &Local,
    remote: &Remote,
    timer: Arc<dyn LandingTimer>,
    cx: &TestAppContext,
) -> Arc<GithubAuthority> {
    let system = GithubAuthority::open(
        AuthorityOpen {
            repo: local.repo.clone(),
            engine: local.engine.clone(),
            // Read from the remote's main: a fresh clone has no verified definitions yet.
            record: AuthorityRecord {
                system: GITHUB.to_string(),
                handoff: 1,
                remote: Some(remote.url()),
                landing: LandingPath::Lock,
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
            clock: local.clock.clone(),
            lock_clock: local.clock.clone(),
            retry_waiter: Arc::new(NoWait),
            budget_waiter: Arc::new(NoWait),
            exporters: Some(Vec::new()),
            network_timeout: Duration::from_secs(60),
            landing_timer: timer,
            pull_requests: None,
        },
    )
    .unwrap();
    let system = Arc::new(system);
    local.repo.use_authority(system.clone());
    system.refresh().await.unwrap();
    system.adoption_settled().await;
    system
}

impl Project {
    async fn new(cx: &TestAppContext) -> Project {
        Self::with_landing_limit_expired(false, cx).await
    }

    /// A project whose landings wait for the shared lock until the queue limit (`expired`: the
    /// limit runs out at once).
    async fn with_landing_limit_expired(expired: bool, cx: &TestAppContext) -> Project {
        Self::with_timer(TestTimer::new(cx.executor(), expired), cx).await
    }

    async fn with_timer(timer: Arc<dyn LandingTimer>, cx: &TestAppContext) -> Project {
        let remote = Remote::new();
        seed_main(&remote).await;
        let local = Local::open(&remote, "engine-a").await;
        handed_over(local.hand_over(local.config(&remote, cx)).await.unwrap());
        assert_eq!(local.authority().system, GITHUB);
        let queues = Recorder::new("queues");
        let triggers = Recorder::new("triggers.toml");
        let lanes = Recorder::new("lanes.toml");
        local
            .repo
            .use_exporters(vec![queues.clone(), triggers.clone(), lanes.clone()]);
        let system = open_github(&local, &remote, timer, cx).await;
        let main = remote.main().unwrap();
        Project {
            remote,
            local,
            system,
            source: Arc::default(),
            reopened: Arc::default(),
            queues,
            triggers,
            lanes,
            main,
        }
    }

    fn config(&self, cx: &TestAppContext) -> HandoffConfig {
        let mut config = self.local.config(&self.remote, cx);
        config.hold_sources = vec![self.source.clone()];
        let reopened = self.reopened.clone();
        config.reopen = Arc::new(move |_repo| {
            reopened.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        config
    }

    async fn hand_over(&self, config: HandoffConfig) -> anyhow::Result<LocalHandoffOutcome> {
        hand_over_to_local(config, person(false)).await
    }

    /// Sets `key` on the remote to `body` at handoff `handoff`, whatever it held.
    fn put(&self, key: &RecordKey, handoff: u64, body: &str) {
        put_record(&self.remote, key, handoff, body);
    }

    /// The handoff number of the meta record and the handoff it is closed at.
    fn meta(&self) -> (u64, Option<u64>) {
        let meta = self.remote.record(&RecordKey::Meta).unwrap();
        (meta.handoff, closed_marker(&meta.body))
    }

    /// Github is still in force at handoff 1: the definitions name it, no handoff ref of 2,
    /// no close, the remote main unchanged, nothing reopened.
    fn assert_github_in_force(&self) {
        let authority = self.local.authority();
        assert_eq!((authority.system.as_str(), authority.handoff), (GITHUB, 1));
        assert_eq!(self.remote.value(&RecordKey::Handoff(2).ref_name()), None);
        assert_eq!(self.meta(), (1, None));
        assert_eq!(self.remote.main(), Some(self.main.clone()));
        assert_eq!(self.reopened.load(Ordering::SeqCst), 0);
    }

    /// The handoff is complete at handoff 2 from main commit `landed`.
    fn assert_handed_over(&self, landed: &str) {
        let authority = self.local.authority();
        assert_eq!((authority.system.as_str(), authority.handoff), (LOCAL, 2));
        assert_eq!(authority.remote, None);
        assert_eq!(self.remote.main().as_deref(), Some(landed));
        let handoff = self.remote.record(&RecordKey::Handoff(2)).unwrap();
        assert_eq!(handoff.handoff, 2);
        assert_eq!(handoff.body, format!("confirms main commit {landed}"));
        assert_eq!(self.meta(), (2, Some(2)));
        assert_eq!(
            self.remote.lock_holder(),
            None,
            "the handoff lock is released"
        );
    }

    fn assert_work_released(&self) {
        assert_eq!(self.source.counts(), (1, 1));
    }

    /// The lane of the owner record of `task` in this machine's lanes state as last imported,
    /// when it is an adopted claim (stopped, by the system).
    fn adopted_lane(&self, task: &str) -> Option<String> {
        let lanes = self.lanes.last()?;
        let file: toml::Table = lanes.first()?.1.parse().unwrap();
        let owner = file.get("owners")?.get(task)?;
        assert_eq!(owner["state"].as_str(), Some("stopped"), "{owner:?}");
        assert_eq!(owner["by"].as_str(), Some("system"), "{owner:?}");
        owner["lane"].as_str().map(str::to_string)
    }
}

fn put_record(remote: &Remote, key: &RecordKey, handoff: u64, body: &str) {
    put_at(&remote.git, &remote.bare, key, handoff, body);
}

/// Sets `key` on the bare remote at `bare` to `body` at handoff `handoff`.
fn put_at(git: &Git, bare: &Path, key: &RecordKey, handoff: u64, body: &str) {
    let commit = futures::executor::block_on(write_record_commit(
        git,
        bare,
        &Identity::default(),
        &RecordFile::new(handoff, body),
        &[],
        "seed a record",
    ))
    .unwrap();
    futures::executor::block_on(git.run(bare, &["update-ref", &key.ref_name(), &commit])).unwrap();
}

fn landed(outcome: LocalHandoffOutcome) -> String {
    match outcome {
        LocalHandoffOutcome::HandedOver { landed, .. } => landed,
        other => panic!("expected a handoff, got {other:?}"),
    }
}

fn lane(engine: &str, lane: &str) -> RecordKey {
    RecordKey::Lane {
        engine: EngineId::new(engine).unwrap(),
        lane: lane.to_string(),
    }
}

/// A queue write of a github engine at the handoff it opened.
async fn write_a_queue(system: &GithubAuthority) -> Result<(), StateError> {
    let SharedWrites::Remote(state) = system.shared() else {
        panic!("a github system writes to its remote");
    };
    state
        .swap(vec![RecordWrite {
            key: RecordKey::Queue("late".to_string()),
            expected: None,
            body: Some("seq = 1\n".to_string()),
        }])
        .await
        .map(|_| ())
}

// Retained (D13 close): once the handoff closes the github state at handoff 2, an engine that
// still writes at handoff 1 is refused, though its definitions never moved.
#[gpui::test]
async fn an_engine_writing_at_the_old_number_is_refused_after_the_close(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let project = Project::new(cx).await;
    let other = Local::open(&project.remote, "engine-b").await;
    let other_system = open_github(
        &other,
        &project.remote,
        TestTimer::new(cx.executor(), false),
        cx,
    )
    .await;
    write_a_queue(&other_system)
        .await
        .expect("writes go through before the handoff");

    let landed = landed(project.hand_over(project.config(cx)).await.unwrap());
    project.assert_handed_over(&landed);

    // The other engine has not fetched since: only the closed meta record refuses it.
    assert_eq!(other_system.connection().status_text(0), None);
    let refused = write_a_queue(&other_system).await.unwrap_err();
    assert_eq!(refused, StateError::HandedOver { ours: 1, theirs: 2 });
}

// Retained (D13 first use): a github state with no tasks, queues or triggers imports an empty
// state (the queues and triggers are cleared, no claim is adopted), and the handoff completes.
#[gpui::test]
async fn first_use_an_empty_remote_state_imports_an_empty_state(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let project = Project::new(cx).await;

    let outcome = project.hand_over(project.config(cx)).await.unwrap();
    let LocalHandoffOutcome::HandedOver { plan, landed } = outcome else {
        panic!("expected a handoff, got {outcome:?}");
    };

    assert_eq!((plan.current, plan.target), (1, 2));
    assert!(plan.records.is_empty() && plan.claims.is_empty());
    assert!(plan.steps.contains(&HandoffStep::Import {
        records: 0,
        claims: 0
    }));
    assert_eq!(project.queues.imports.lock().clone(), vec![Vec::new()]);
    assert!(
        project.triggers.imports.lock().is_empty() && project.triggers.merges.lock().is_empty(),
        "no remote trigger to add: this machine's triggers are left alone"
    );
    assert!(project.lanes.imports.lock().is_empty());
    let subject = project
        .local
        .repo
        .git()
        .run(
            &project.local.repo.location().repository,
            &["log", "-1", "--format=%s", &landed],
        )
        .await
        .unwrap();
    assert_eq!(subject.trim(), TO_LOCAL_SUBJECT);
    project.assert_handed_over(&landed);
    assert_eq!(project.reopened.load(Ordering::SeqCst), 1);
    project.assert_work_released();
}

// Edge (D13 failure semantics): the remote cannot be reached when the definitions change is
// pushed; github stays in force (no authority change landed, no handoff ref, no close), and the
// lock and the hold are released.
#[gpui::test]
async fn transient_failure_before_the_landing_keeps_github_in_force(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let project = Project::new(cx).await;
    project
        .system
        .lock_landing()
        .fail_next_push(StateError::RemoteUnreachable(
            "the network is down".to_string(),
        ));

    let error = project.hand_over(project.config(cx)).await.unwrap_err();
    assert!(format!("{error:#}").contains("did not land"), "{error:#}");

    project.assert_github_in_force();
    assert_eq!(project.remote.lock_holder(), None);
    assert_eq!(
        project
            .remote
            .value(&RecordKey::Lock(LANDING_LOCK.to_string()).ref_name()),
        None
    );
    project.assert_work_released();
}

// Edge (D13 crash between two writes): a crash after the import and before the landing leaves
// github in force with this engine's handoff lock behind; the rerun takes it again, imports the
// remote state again (as it reads now), replaces the owner record the crashed run adopted (the
// claim moved to another lane meanwhile) and hands over.
#[gpui::test]
async fn a_crash_after_the_import_keeps_github_in_force_and_a_rerun_imports_again(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let project = Project::new(cx).await;
    project.put(&RecordKey::Queue("q1".to_string()), 1, "seq = 1\n");
    let claim = RecordKey::Task("l1".to_string());
    project.put(&claim, 1, "engine = \"engine-b\"\nlane = \"build-1\"\n");
    let mut config = project.config(cx);
    config.faults.crash_after_import = true;

    assert!(project.hand_over(config).await.is_err());
    project.assert_github_in_force();
    assert_eq!(
        project.remote.lock_holder(),
        Some(project.local.engine.clone())
    );
    assert_eq!(
        project.queues.last(),
        Some(vec![(
            "queues/q1.toml".to_string(),
            "seq = 1\n".to_string()
        )])
    );

    assert_eq!(project.adopted_lane("l1").as_deref(), Some("build-1"));

    project.put(&RecordKey::Queue("q1".to_string()), 1, "seq = 2\n");
    project.put(&claim, 1, "engine = \"engine-b\"\nlane = \"build-5\"\n");
    let landed = landed(project.hand_over(project.config(cx)).await.unwrap());
    assert_eq!(
        project.adopted_lane("l1").as_deref(),
        Some("build-5"),
        "the crashed run's adoption is replaced"
    );

    assert_eq!(project.queues.imports.lock().len(), 2);
    assert_eq!(
        project.queues.last(),
        Some(vec![(
            "queues/q1.toml".to_string(),
            "seq = 2\n".to_string()
        )])
    );
    project.assert_handed_over(&landed);
}

// Edge (D13 crash between two writes): the landing and the handoff ref are done but not the
// close; an engine that adopts the remote main reads handoff 2 in the definitions and stops
// writing, and a rerun resumes, writing the close marker without importing again.
#[gpui::test]
async fn a_crash_before_the_close_stops_engines_on_the_higher_number_and_a_rerun_closes(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let project = Project::new(cx).await;
    let other = Local::open(&project.remote, "engine-b").await;
    let other_system = open_github(
        &other,
        &project.remote,
        TestTimer::new(cx.executor(), false),
        cx,
    )
    .await;
    let mut config = project.config(cx);
    config.faults.crash_before_close = true;

    assert!(project.hand_over(config).await.is_err());
    let tip = project.remote.main().unwrap();
    assert_ne!(tip, project.main);
    assert_eq!(project.local.authority().system, LOCAL);
    assert!(
        project
            .remote
            .value(&RecordKey::Handoff(2).ref_name())
            .is_some()
    );
    assert_eq!(project.meta(), (1, None), "not closed yet");

    // The other engine adopts the landed change and stops on the higher number.
    other_system.refresh().await.unwrap();
    other_system.adoption_settled().await;
    other_system.refresh().await.unwrap();
    assert_eq!(other.authority().handoff, 2);
    let status = other_system.connection().status_text(0).unwrap();
    assert_eq!(
        status,
        "this project was handed over (handoff 2); this machine now follows it"
    );
    assert_eq!(
        write_a_queue(&other_system).await.unwrap_err(),
        StateError::HandedOver { ours: 1, theirs: 2 }
    );

    let imports = project.queues.imports.lock().len();
    let outcome = project.hand_over(project.config(cx)).await.unwrap();
    let LocalHandoffOutcome::HandedOver { plan, landed } = outcome else {
        panic!("expected a handoff, got {outcome:?}");
    };
    assert_eq!(landed, tip);
    assert_eq!(plan.resume.as_deref(), Some(tip.as_str()));
    assert_eq!(
        project.queues.imports.lock().len(),
        imports,
        "no import again"
    );
    project.assert_handed_over(&landed);
    assert_eq!(project.reopened.load(Ordering::SeqCst), 1);
}

// Edge (D13 retained marker): a remote `landing` lock another engine holds delays the
// landing until the queue limit, which then names its holder; github stays in force, and once
// the lock is gone the rerun hands over.
#[gpui::test]
async fn a_held_landing_lock_delays_the_landing_and_github_stays_in_force(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let project = Project::with_landing_limit_expired(true, cx).await;
    project.remote.put_named_lock(LANDING_LOCK, "engine-b", 1);

    let error = project.hand_over(project.config(cx)).await.unwrap_err();
    assert!(format!("{error:#}").contains("engine-b"), "{error:#}");
    project.assert_github_in_force();
    assert_eq!(project.remote.lock_holder(), None);
    project.assert_work_released();

    project.remote.run(&[
        "update-ref",
        "-d",
        &RecordKey::Lock(LANDING_LOCK.to_string()).ref_name(),
    ]);
    let landed = landed(project.hand_over(project.config(cx)).await.unwrap());
    project.assert_handed_over(&landed);
}

// Retained (D13 lock): this engine's own leftover handoff lock is taken again.
#[gpui::test]
async fn a_leftover_handoff_lock_of_this_engine_is_retaken(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let project = Project::new(cx).await;
    project.remote.put_lock("engine-a", 2);

    let landed = landed(project.hand_over(project.config(cx)).await.unwrap());
    project.assert_handed_over(&landed);
}

// Edge (D13 lock): another engine's handoff lock is refused naming that engine; nothing is
// imported, github stays in force and the work is released.
#[gpui::test]
async fn another_engines_handoff_lock_is_refused_naming_its_holder(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let project = Project::new(cx).await;
    project.remote.put_lock("engine-b", 2);

    let refused = refusal(project.hand_over(project.config(cx)).await.unwrap_err());
    assert_eq!(
        refused,
        HandoffRefused::LockHeld {
            holder: EngineId::new("engine-b").unwrap(),
            age_seconds: 0,
        }
    );
    assert!(refused.to_string().contains("engine engine-b"), "{refused}");
    assert_eq!(project.remote.lock_holder(), EngineId::new("engine-b").ok());
    assert!(project.queues.imports.lock().is_empty());
    project.assert_github_in_force();
    project.assert_work_released();
}

// Edge (D13 refusal): a lane record of another engine that holds a task, or runs a job, refuses
// the handoff (the dry run too), naming the lane and where it runs; nothing is held or written.
#[gpui::test]
async fn a_lane_record_with_a_job_refuses_naming_the_lane_and_where_it_runs(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let project = Project::new(cx).await;
    project.put(
        &lane("engine-b", "build-2"),
        1,
        "task = \"l1\"\nruns_on = \"runner-7\"\n",
    );
    project.put(
        &lane("engine-c", "build-3"),
        1,
        "kind = \"build\"\nindex = 3\nstate = \"running\"\n\n[job]\nrun_id = \"run-5\"\n",
    );
    // An idle lane record names no task and no job.
    project.put(&lane("engine-d", "build-4"), 1, "kind = \"build\"\n");

    for dry_run in [true, false] {
        let error = hand_over_to_local(project.config(cx), person(dry_run))
            .await
            .unwrap_err();
        let message = error.to_string();
        assert_eq!(
            refusal(error),
            HandoffRefused::WorkRunning {
                activity: vec![
                    "lane build-2 of engine engine-b holds task l1, running on runner-7"
                        .to_string(),
                    "lane build-3 of engine engine-c runs job run-5, running on engine engine-c"
                        .to_string(),
                ]
            }
        );
        assert!(
            message.contains("build-2") && message.contains("runner-7"),
            "{message}"
        );
    }
    assert_eq!(project.source.counts(), (0, 0));
    assert_eq!(project.remote.lock_holder(), None);
    assert!(project.queues.imports.lock().is_empty());
    project.assert_github_in_force();
}

// Edge (D13 concurrency): a hosted lane that takes a task (and starts its job) after the first
// plan is caught by the lane check made again under the hold and the lock, before anything is
// imported or landed.
#[gpui::test]
async fn a_hosted_lane_starting_a_job_during_the_plan_is_caught_before_the_landing(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let project = Project::new(cx).await;
    let mut config = project.config(cx);
    let (git, bare) = (project.remote.git.clone(), project.remote.bare.clone());
    config.faults.after_plan = Some(Arc::new(move || {
        put_at(
            &git,
            &bare,
            &lane("engine-b", "build-2"),
            1,
            "task = \"l2\"\nruns_on = \"hosted-runner\"\n",
        );
    }));

    let refused = refusal(project.hand_over(config).await.unwrap_err());
    let HandoffRefused::WorkRunning { activity } = refused else {
        panic!("expected a refusal for work running, got {refused:?}");
    };
    assert_eq!(
        activity,
        ["lane build-2 of engine engine-b holds task l2, running on hosted-runner"]
    );
    assert!(project.queues.imports.lock().is_empty());
    assert_eq!(project.remote.lock_holder(), None);
    project.assert_github_in_force();
    project.assert_work_released();
}

// Retained (D13 import): the remote queues are imported in their exporter's file layout, the
// remote triggers this machine lacks are added to its triggers state without replacing it (its
// own record of a trigger is kept, one only the remote has is added without a firing in flight),
// and each task claim is adopted by this
// machine's lanes: a claim another engine's lane left behind becomes an owner record of that
// lane here, and one this machine's lanes state owns already stays as it is.
#[gpui::test]
async fn the_remote_state_is_imported_and_its_claims_adopted_by_this_machines_lanes(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let project = Project::new(cx).await;
    project.put(&RecordKey::Queue("q1".to_string()), 1, "seq = 3\n");
    project.put(
        &RecordKey::Trigger("nightly".to_string()),
        1,
        "last_slot = \"slot-4\"\n",
    );
    project.put(
        &RecordKey::Trigger("weekly".to_string()),
        1,
        "last_slot = \"slot-1\"\n\n[firing]\nrun = \"run-2\"\n",
    );
    *project.triggers.export.lock() = vec![(
        "triggers.toml".to_string(),
        "[trigger.nightly]\nlast_slot = \"slot-9\"\n".to_string(),
    )];
    project.put(
        &RecordKey::Task("l1".to_string()),
        1,
        "engine = \"engine-b\"\nlane = \"build-1\"\nruns_on = \"engine-b\"\n",
    );
    project.put(
        &RecordKey::Task("l2".to_string()),
        1,
        "engine = \"engine-a\"\nlane = \"build-2\"\n",
    );
    project.put(&lane("engine-a", "build-2"), 1, "task = \"l2\"\n");
    // A record of another handoff is not this state.
    project.put(&RecordKey::Queue("old".to_string()), 0, "seq = 9\n");
    *project.lanes.export.lock() = vec![(
        "lanes.toml".to_string(),
        "[owners.l2]\nlane = \"build-2\"\nstate = \"active\"\n".to_string(),
    )];

    let outcome = project.hand_over(project.config(cx)).await.unwrap();
    let LocalHandoffOutcome::HandedOver { plan, landed } = outcome else {
        panic!("expected a handoff, got {outcome:?}");
    };

    assert_eq!(
        plan.claims,
        [
            RecordKey::Task("l1".to_string()),
            RecordKey::Task("l2".to_string())
        ]
    );
    assert!(
        plan.not_imported
            .iter()
            .any(|line| line.starts_with("ledgers:")),
        "{:?}",
        plan.not_imported
    );
    assert_eq!(
        project.queues.last(),
        Some(vec![(
            "queues/q1.toml".to_string(),
            "seq = 3\n".to_string()
        )])
    );
    assert!(
        project.triggers.imports.lock().is_empty(),
        "the triggers state is never replaced"
    );
    let merges = project.triggers.merges.lock().clone();
    assert_eq!(merges.len(), 1, "{merges:?}");
    let triggers = &merges[0];
    assert_eq!(triggers.len(), 1);
    assert_eq!(triggers[0].0, "triggers.toml");
    let file: toml::Table = triggers[0].1.parse().unwrap();
    assert!(
        !file["trigger"].as_table().unwrap().contains_key("nightly"),
        "this machine's record is kept: {file:?}"
    );
    let weekly = file["trigger"]["weekly"].as_table().unwrap();
    assert_eq!(weekly["last_slot"].as_str(), Some("slot-1"));
    assert!(!weekly.contains_key("firing"));

    let lanes = project.lanes.last().unwrap();
    assert_eq!(lanes.len(), 1);
    assert_eq!(lanes[0].0, "lanes.toml");
    let file: toml::Table = lanes[0].1.parse().unwrap();
    let owners = file["owners"].as_table().unwrap();
    let adopted = owners["l1"].as_table().unwrap();
    assert_eq!(adopted["lane"].as_str(), Some("build-1"));
    assert_eq!(adopted["state"].as_str(), Some("stopped"));
    assert_eq!(adopted["by"].as_str(), Some("system"));
    assert!(
        adopted["reason"].as_str().unwrap().contains("engine-b"),
        "{adopted:?}"
    );
    assert_eq!(
        owners["l2"]["state"].as_str(),
        Some("active"),
        "kept as it was"
    );
    project.assert_handed_over(&landed);
}

#[gpui::test]
async fn released_claims_keep_their_prepared_work_and_adopt_no_lane(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let project = Project::new(cx).await;
    // Claims their engines released: no owner, the task's state kept.
    project.put(
        &RecordKey::Task("l1".to_string()),
        1,
        "state = \"prepared\"\nprepared_commit = \"c9\"\n",
    );
    project.put(
        &RecordKey::Task("l2".to_string()),
        1,
        "state = \"stopped\"\n",
    );
    *project.lanes.export.lock() = vec![("lanes.toml".to_string(), String::new())];

    let outcome = project.hand_over(project.config(cx)).await.unwrap();
    let LocalHandoffOutcome::HandedOver { landed, .. } = outcome else {
        panic!("expected a handoff, got {outcome:?}");
    };

    let lanes = project.lanes.last().unwrap();
    let file: toml::Table = lanes[0].1.parse().unwrap();
    let owners = file["owners"].as_table().unwrap();
    let prepared = owners["l1"].as_table().unwrap();
    assert_eq!(prepared["state"].as_str(), Some("prepared"));
    assert_eq!(prepared["prepared_commit"].as_str(), Some("c9"));
    assert!(!prepared.contains_key("lane"), "{prepared:?}");
    assert!(!owners.contains_key("l2"), "{owners:?}");
    project.assert_handed_over(&landed);
}

// A released claim that was stopped or halted at a prepared commit is kept with its commit, and
// the dispatcher's takeover of it (an adopt by a lane of this machine) goes on from that commit.
#[gpui::test]
async fn released_stopped_work_keeps_its_prepared_commit_through_a_takeover(
    cx: &mut TestAppContext,
) {
    use bongos_lanes_model::{
        AdoptRequest, Author, LaneId, LaneRecord, LaneState, LanesState, OwnerState, TaskId, adopt,
        owner_adoptable_by,
    };

    cx.executor().allow_parking();
    let project = Project::new(cx).await;
    project.put(
        &RecordKey::Task("l1".to_string()),
        1,
        "state = \"stopped\"\nprepared_commit = \"c5\"\n",
    );
    project.put(
        &RecordKey::Task("l2".to_string()),
        1,
        "state = \"halted\"\nprepared_commit = \"c6\"\n",
    );
    *project.lanes.export.lock() = vec![("lanes.toml".to_string(), String::new())];

    let outcome = project.hand_over(project.config(cx)).await.unwrap();
    let LocalHandoffOutcome::HandedOver { landed, .. } = outcome else {
        panic!("expected a handoff, got {outcome:?}");
    };

    let lanes = project.lanes.last().unwrap();
    let mut state: LanesState = toml::from_str(&lanes[0].1).unwrap();
    let lane = LaneId::new("build", 1);
    state
        .lanes
        .insert(lane.clone(), LaneRecord::new(&lane, LaneState::Idle));
    for (task, kept, commit) in [
        ("l1", OwnerState::Stopped, "c5"),
        ("l2", OwnerState::Halted, "c6"),
    ] {
        let owner = &state.owners[&TaskId::new(task)];
        assert_eq!(owner.state, kept, "{owner:?}");
        assert_eq!(owner.lane, None, "{owner:?}");
        assert_eq!(owner.prepared_commit.as_deref(), Some(commit), "{owner:?}");
        assert_eq!(
            owner_adoptable_by(owner, false, &lane),
            kept == OwnerState::Stopped,
            "a stopped owner with no lane is taken by any lane; a halted one waits for an adopt"
        );
        let taken = adopt(
            &state,
            &AdoptRequest {
                task: TaskId::new(task),
                lane: lane.clone(),
                reason: "taken over after the handoff".to_string(),
                by: Author::Person("someone".to_string()),
                since: "2026-01-02T00:00:00Z".to_string(),
                old_tree_readable: true,
                confirm_drop: false,
            },
            None,
        )
        .unwrap();
        assert_eq!(taken.owner.lane.as_ref(), Some(&lane));
        assert_eq!(taken.owner.state, OwnerState::Active);
        assert_eq!(taken.owner.prepared_commit.as_deref(), Some(commit));
    }
    project.assert_handed_over(&landed);
}

// Retained (D13 plan): a dry run answers the plan, reads the remote and writes nothing, takes
// no lock and holds nothing.
#[gpui::test]
async fn a_dry_run_writes_nothing(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let project = Project::new(cx).await;
    project.put(&RecordKey::Queue("q1".to_string()), 1, "seq = 3\n");
    let refs = project.remote.refs();

    let outcome = hand_over_to_local(project.config(cx), person(true))
        .await
        .unwrap();
    let LocalHandoffOutcome::Planned(plan) = outcome else {
        panic!("expected a plan, got {outcome:?}");
    };
    assert_eq!((plan.current, plan.target), (1, 2));
    assert_eq!(plan.authority.system, LOCAL);
    assert_eq!(plan.authority.handoff, 2);
    assert_eq!(plan.steps.first(), Some(&HandoffStep::RefuseWhileWorkRuns));
    assert!(plan.steps.contains(&HandoffStep::Close));
    assert_eq!(project.remote.refs(), refs);
    assert_eq!(project.source.counts(), (0, 0));
    assert!(project.queues.imports.lock().is_empty());
    project.assert_github_in_force();
}

// Edge: a project under the local authority is refused by the handoff to local, naming its
// authority.
#[gpui::test]
async fn a_project_under_the_local_authority_is_refused(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    seed_main(&remote).await;
    let local = Local::open(&remote, "engine-a").await;

    let refused = refusal(
        hand_over_to_local(local.config(&remote, cx), person(false))
            .await
            .unwrap_err(),
    );
    assert_eq!(
        refused,
        HandoffRefused::NotGithub {
            system: LOCAL.to_string()
        }
    );
    // The handoff to github still works from there.
    let outcome = local.hand_over(local.config(&remote, cx)).await.unwrap();
    assert!(matches!(outcome, HandoffOutcome::HandedOver { .. }));
}

/// Removes the shared `landing` lock from `remote`.
fn remove_landing_lock(remote: &Remote) {
    remote.run(&[
        "update-ref",
        "-d",
        &RecordKey::Lock(LANDING_LOCK.to_string()).ref_name(),
    ]);
}

// Edge (D13 concurrency, the landing lock): a hosted lane that takes a task while the landing
// waits for the shared `landing` lock is caught by the last lane check, made under that lock
// right before the push; nothing lands, github stays in force and the adopted claim is taken
// back out of this machine's lanes state.
#[gpui::test]
async fn a_hosted_lane_taking_a_task_while_the_landing_waits_for_the_lock_is_refused_under_it(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (timer, mut waits, go) = SignalTimer::new(cx.executor());
    let project = Project::with_timer(timer, cx).await;
    project.put(
        &RecordKey::Task("l1".to_string()),
        1,
        "engine = \"engine-b\"\nlane = \"build-1\"\n",
    );
    project.remote.put_named_lock(LANDING_LOCK, "engine-b", 1);
    let mut released = project.system.lock_landing().releases();
    let handoff = cx
        .executor()
        .spawn(hand_over_to_local(project.config(cx), person(false)));

    waits.next().await.unwrap();
    // The landing waits for the lock: imported, nothing landed.
    project.assert_github_in_force();
    assert_eq!(project.adopted_lane("l1").as_deref(), Some("build-1"));
    project.put(
        &lane("engine-c", "build-3"),
        1,
        "task = \"l3\"\nruns_on = \"hosted-runner\"\n",
    );
    remove_landing_lock(&project.remote);
    go.unbounded_send(()).unwrap();

    let refused = refusal(handoff.await.unwrap_err());
    assert_eq!(
        refused,
        HandoffRefused::WorkRunning {
            activity: vec![
                "lane build-3 of engine engine-c holds task l3, running on hosted-runner"
                    .to_string()
            ]
        }
    );
    released.next().await.unwrap();
    project.assert_github_in_force();
    assert_eq!(project.remote.lock_holder(), None);
    assert_eq!(
        project
            .remote
            .value(&RecordKey::Lock(LANDING_LOCK.to_string()).ref_name()),
        None
    );
    assert_eq!(project.lanes.imports.lock().len(), 2);
    assert_eq!(project.adopted_lane("l1"), None, "the adoption is undone");
    project.assert_work_released();
}

// Edge (D13 retained marker): a remote `landing` lock another engine holds delays the
// landing (github stays in force while it waits), and once the lock is let go the landing takes
// it and the handoff completes.
#[gpui::test]
async fn a_landing_lock_let_go_during_the_wait_lets_the_handoff_land(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (timer, mut waits, go) = SignalTimer::new(cx.executor());
    let project = Project::with_timer(timer, cx).await;
    project.remote.put_named_lock(LANDING_LOCK, "engine-b", 1);
    let handoff = cx
        .executor()
        .spawn(hand_over_to_local(project.config(cx), person(false)));

    waits.next().await.unwrap();
    project.assert_github_in_force();
    // Looked at again while still held: still waiting.
    go.unbounded_send(()).unwrap();
    waits.next().await.unwrap();
    project.assert_github_in_force();
    remove_landing_lock(&project.remote);
    go.unbounded_send(()).unwrap();

    let landed = landed(handoff.await.unwrap());
    project.assert_handed_over(&landed);
    assert_eq!(project.reopened.load(Ordering::SeqCst), 1);
    project.assert_work_released();
}

// Edge (D13 crash between two writes): the landing and the handoff ref are done but not the
// close, and another change lands on main after the flip; the rerun still finds the landed
// handoff in main's history, resumes and writes the close marker. Once closed, a further run is
// refused, the project being under the local authority.
#[gpui::test]
async fn a_rerun_after_another_change_landed_still_resumes_and_closes(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let project = Project::new(cx).await;
    let mut config = project.config(cx);
    config.faults.crash_before_close = true;
    assert!(project.hand_over(config).await.is_err());
    let flipped = project.remote.main().unwrap();
    assert_eq!(project.meta(), (1, None), "not closed yet");

    let git = project.local.repo.git().clone();
    let repository = project.local.repo.location().repository.clone();
    let tip = git.rev_parse(&repository, "main").await.unwrap();
    assert_eq!(tip, flipped);
    let next = git
        .run(
            &repository,
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.invalid",
                "commit-tree",
                &format!("{tip}^{{tree}}"),
                "-p",
                &tip,
                "-m",
                "another change",
            ],
        )
        .await
        .unwrap();
    git.run(&repository, &["update-ref", "refs/heads/main", &next])
        .await
        .unwrap();
    assert_ne!(git.rev_parse(&repository, "main").await.unwrap(), flipped);

    let outcome = project.hand_over(project.config(cx)).await.unwrap();
    let LocalHandoffOutcome::HandedOver { plan, landed } = outcome else {
        panic!("expected a handoff, got {outcome:?}");
    };
    assert_eq!(landed, flipped);
    assert_eq!(plan.resume.as_deref(), Some(flipped.as_str()));
    assert_eq!(project.meta(), (2, Some(2)));
    let handoff = project.remote.record(&RecordKey::Handoff(2)).unwrap();
    assert_eq!(handoff.body, format!("confirms main commit {flipped}"));
    assert_eq!(project.remote.lock_holder(), None);
    assert_eq!(project.reopened.load(Ordering::SeqCst), 1);

    let refused = refusal(project.hand_over(project.config(cx)).await.unwrap_err());
    assert_eq!(
        refused,
        HandoffRefused::NotGithub {
            system: LOCAL.to_string()
        }
    );
}

// Edge (D13 concurrency): a lane of another engine that runs a job by the time the import is
// done is caught by the lane check made after the import; nothing lands, the claim the import
// adopted is taken back out of the lanes state, and once the lane is idle the rerun adopts it
// again and hands over.
#[gpui::test]
async fn a_lane_running_a_job_after_the_import_refuses_and_the_adoption_is_undone(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let project = Project::new(cx).await;
    project.put(
        &RecordKey::Task("l1".to_string()),
        1,
        "engine = \"engine-b\"\nlane = \"build-1\"\n",
    );
    let mut config = project.config(cx);
    let (git, bare) = (project.remote.git.clone(), project.remote.bare.clone());
    config.faults.after_import = Some(Arc::new(move || {
        put_at(
            &git,
            &bare,
            &lane("engine-c", "build-3"),
            1,
            "kind = \"build\"\n\n[job]\nrun_id = \"run-8\"\n",
        );
    }));

    let refused = refusal(project.hand_over(config).await.unwrap_err());
    assert_eq!(
        refused,
        HandoffRefused::WorkRunning {
            activity: vec![
                "lane build-3 of engine engine-c runs job run-8, running on engine engine-c"
                    .to_string()
            ]
        }
    );
    project.assert_github_in_force();
    assert_eq!(project.remote.lock_holder(), None);
    project.assert_work_released();
    let imports = project.lanes.imports.lock().clone();
    assert_eq!(imports.len(), 2, "adopted, then taken back: {imports:?}");
    assert!(imports[0][0].1.contains("l1"), "{imports:?}");
    assert_eq!(project.adopted_lane("l1"), None);

    project.put(&lane("engine-c", "build-3"), 1, "kind = \"build\"\n");
    let landed = landed(project.hand_over(project.config(cx)).await.unwrap());
    assert_eq!(project.adopted_lane("l1").as_deref(), Some("build-1"));
    project.assert_handed_over(&landed);
}

// The group run records come back from github through the groups exporter, replacing this
// machine's, so a design that ran under github is not run again here.
#[gpui::test]
async fn group_records_are_imported_into_the_groups_state(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let project = Project::new(cx).await;
    let groups = Recorder::new("groups");
    project.local.repo.use_exporters(vec![
        project.queues.clone(),
        project.triggers.clone(),
        project.lanes.clone(),
        groups.clone(),
    ]);
    let design = "finish_requested = false\n\n[design]\nstate = \"done\"\ncreated = 2\n";
    project.put(&RecordKey::Group("strip".to_string()), 1, design);

    let landed = landed(project.hand_over(project.config(cx)).await.unwrap());

    assert_eq!(
        groups.last(),
        Some(vec![("groups/strip.toml".to_string(), design.to_string())])
    );
    project.assert_handed_over(&landed);
}

// Retained (D13 import, triggers): remote trigger records of triggers this machine already has
// leave its triggers state alone (no import, so its own records, a firing in flight and any
// pending condition stay), whatever the snapshot on the remote says.
#[gpui::test]
async fn triggers_this_machine_has_are_not_imported_over(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let project = Project::new(cx).await;
    project.put(
        &RecordKey::Trigger("nightly".to_string()),
        1,
        "last_slot = \"slot-1\"\n",
    );
    *project.triggers.export.lock() = vec![(
        "triggers.toml".to_string(),
        "[trigger.nightly]\nlast_slot = \"slot-9\"\n".to_string(),
    )];

    let landed = landed(project.hand_over(project.config(cx)).await.unwrap());
    assert!(project.triggers.imports.lock().is_empty());
    assert!(project.triggers.merges.lock().is_empty());
    project.assert_handed_over(&landed);
}

// Edge (D13 import, triggers): the remote adds trigger `weekly` while this machine's trigger
// `nightly` has a firing in flight and a pending condition; the import only adds `weekly`
// (through the exporter's merge, never its replacing import, which clears the namespace), so
// this machine's marker and pending condition survive. The triggers exporter's merge itself is
// tested in bongos_pools (`a_merge_adds_missing_triggers_and_keeps_markers_and_pending_conditions`).
#[gpui::test]
async fn a_remote_trigger_is_added_without_dropping_a_local_firing_or_pending_condition(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let project = Project::new(cx).await;
    project.put(
        &RecordKey::Trigger("nightly".to_string()),
        1,
        "last_slot = \"slot-1\"\n",
    );
    project.put(
        &RecordKey::Trigger("weekly".to_string()),
        1,
        "last_slot = \"slot-2\"\n\n[firing]\nrun = \"run-3\"\n",
    );
    // This machine's export (no marker, no pending row: neither is exported).
    *project.triggers.export.lock() = vec![(
        "triggers.toml".to_string(),
        "[trigger.nightly]\nlast_slot = \"slot-9\"\n".to_string(),
    )];

    let landed = landed(project.hand_over(project.config(cx)).await.unwrap());
    assert!(
        project.triggers.imports.lock().is_empty(),
        "the triggers namespace is never replaced, so nothing of it is cleared"
    );
    let merges = project.triggers.merges.lock().clone();
    assert_eq!(merges.len(), 1, "{merges:?}");
    let file: toml::Table = merges[0][0].1.parse().unwrap();
    let added = file["trigger"].as_table().unwrap();
    assert_eq!(added.keys().collect::<Vec<_>>(), ["weekly"]);
    assert_eq!(added["weekly"]["last_slot"].as_str(), Some("slot-2"));
    assert!(added["weekly"].get("firing").is_none());
    project.assert_handed_over(&landed);
}

// Edge (D13 crash between two writes): a crash after the import adopted claim l1, the claim then
// ends on the remote, and the rerun has no claim at all: the owner record the crashed run adopted
// is still taken out of the lanes state, so none outlives the claim it stood for.
#[gpui::test]
async fn a_rerun_with_no_claims_left_removes_the_crashed_runs_adoption(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let project = Project::new(cx).await;
    let claim = RecordKey::Task("l1".to_string());
    project.put(&claim, 1, "engine = \"engine-b\"\nlane = \"build-1\"\n");
    *project.lanes.export.lock() = vec![(
        "lanes.toml".to_string(),
        "[owners.l9]\nlane = \"build-9\"\nstate = \"active\"\n".to_string(),
    )];
    let mut config = project.config(cx);
    config.faults.crash_after_import = true;
    assert!(project.hand_over(config).await.is_err());
    assert_eq!(project.adopted_lane("l1").as_deref(), Some("build-1"));

    project.remote.run(&["update-ref", "-d", &claim.ref_name()]);
    let outcome = project.hand_over(project.config(cx)).await.unwrap();
    let LocalHandoffOutcome::HandedOver { plan, landed } = outcome else {
        panic!("expected a handoff, got {outcome:?}");
    };
    assert!(plan.claims.is_empty());
    assert_eq!(project.lanes.imports.lock().len(), 2);
    assert_eq!(project.adopted_lane("l1"), None, "no stale owner record");
    let lanes = project.lanes.last().unwrap();
    let file: toml::Table = lanes[0].1.parse().unwrap();
    assert_eq!(
        file["owners"]["l9"]["state"].as_str(),
        Some("active"),
        "this machine's own owner record stays"
    );
    project.assert_handed_over(&landed);
}

// Edge (D13 failure semantics): the landing's push reaches the remote main and then reports a
// failure (a timeout); the handoff finds its definitions change on the remote main, keeps the
// adopted claim and goes on to confirm it (handoff ref, close, reopen) instead of undoing it.
#[gpui::test]
async fn a_landing_that_reached_the_remote_though_it_failed_is_confirmed_with_the_adoption_kept(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let project = Project::new(cx).await;
    project.put(
        &RecordKey::Task("l1".to_string()),
        1,
        "engine = \"engine-b\"\nlane = \"build-1\"\n",
    );
    let mut config = project.config(cx);
    config.faults.fail_after_landing = true;

    let landed = landed(project.hand_over(config).await.unwrap());
    project.assert_handed_over(&landed);
    assert_eq!(project.reopened.load(Ordering::SeqCst), 1);
    assert_eq!(
        project.lanes.imports.lock().len(),
        1,
        "the adoption is not undone"
    );
    assert_eq!(project.adopted_lane("l1").as_deref(), Some("build-1"));
    project.assert_work_released();
}

// Edge (D13 plan): once the handoff to local is done, a remote that is gone (deleted, or not
// reachable) makes a further run (and its dry run) a refusal naming the local authority, not a
// network error.
#[gpui::test]
async fn a_gone_remote_after_the_handoff_is_refused_as_not_github(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let project = Project::new(cx).await;
    let landed = landed(project.hand_over(project.config(cx)).await.unwrap());
    project.assert_handed_over(&landed);
    std::fs::remove_dir_all(&project.remote.bare).unwrap();

    for dry_run in [true, false] {
        let refused = refusal(
            hand_over_to_local(project.config(cx), person(dry_run))
                .await
                .unwrap_err(),
        );
        assert_eq!(
            refused,
            HandoffRefused::NotGithub {
                system: LOCAL.to_string()
            }
        );
    }
}

impl Project {
    /// A config whose reopen records the `[authority]` (system, handoff) this machine's
    /// definitions name at that moment, and the list it records into.
    fn recording_config(
        &self,
        cx: &TestAppContext,
    ) -> (HandoffConfig, Arc<Mutex<Vec<(String, u64)>>>) {
        let mut config = self.config(cx);
        let seen: Arc<Mutex<Vec<(String, u64)>>> = Arc::default();
        let reopened = self.reopened.clone();
        config.reopen = Arc::new({
            let seen = seen.clone();
            move |repo| {
                reopened.fetch_add(1, Ordering::SeqCst);
                let record = repo.authority_record()?;
                seen.lock().push((record.system, record.handoff));
                Ok(())
            }
        });
        (config, seen)
    }

    /// This machine's main.
    async fn local_main(&self) -> String {
        let repo = &self.local.repo;
        repo.git()
            .rev_parse(&repo.location().repository, "main")
            .await
            .unwrap()
    }

    /// Before the first push of the remote main, makes a commit on this machine's main outside
    /// bongos, so main cannot follow the remote main.
    fn commit_on_main_before_the_push(&self) {
        let git = self.local.repo.git().clone();
        let repository = self.local.repo.location().repository.clone();
        let done = Arc::new(AtomicUsize::new(0));
        self.system.lock_landing().before_push(Arc::new({
            move || {
                if done.fetch_add(1, Ordering::SeqCst) > 0 {
                    return;
                }
                futures::executor::block_on(async {
                    let outside = git
                        .run(
                            &repository,
                            &[
                                "-c",
                                "user.name=outside",
                                "-c",
                                "user.email=outside@example.invalid",
                                "commit-tree",
                                "main^{tree}",
                                "-p",
                                "main",
                                "-m",
                                "outside",
                            ],
                        )
                        .await
                        .unwrap();
                    git.run(
                        &repository,
                        &["update-ref", "refs/heads/main", outside.trim()],
                    )
                    .await
                    .unwrap();
                });
            }
        }));
    }

    /// The answer of the next push of the remote main is lost though the push reached it.
    fn lose_the_landing_answer(&self) {
        self.system
            .lock_landing()
            .lose_next_push_answer(StateError::RemoteUnreachable(
                "the push timed out".to_string(),
            ));
    }
}

// Edge (D13 failure semantics): the landing's push reaches the remote main but its answer is
// lost, so this machine's main never moves to it; the handoff finds the change on the remote
// main and moves this machine's main to it before the close, so the reopen reads the local
// authority at handoff 2.
#[gpui::test]
async fn a_landing_whose_answer_is_lost_moves_this_machines_main_before_the_reopen(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let project = Project::new(cx).await;
    project.put(
        &RecordKey::Task("l1".to_string()),
        1,
        "engine = \"engine-b\"\nlane = \"build-1\"\n",
    );
    project.lose_the_landing_answer();
    let (config, seen) = project.recording_config(cx);

    let landed = landed(project.hand_over(config).await.unwrap());
    assert_ne!(landed, project.main);
    assert_eq!(project.local_main().await, landed);
    assert_eq!(seen.lock().clone(), vec![(LOCAL.to_string(), 2)]);
    project.assert_handed_over(&landed);
    assert_eq!(project.adopted_lane("l1").as_deref(), Some("build-1"));
    assert_eq!(project.lanes.imports.lock().len(), 1);
    project.assert_work_released();
}

// Edge (D13 crash between two writes): the landing reached the remote main with its answer lost
// and the process died before the close, this machine's main still short of it (its definitions
// name github at handoff 1). The rerun finds the change on the remote main, resumes without
// importing or landing again, and moves this machine's main to it before the close and reopen.
#[gpui::test]
async fn a_rerun_after_a_lost_landing_answer_and_a_crash_resumes_from_the_remote_main(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let project = Project::new(cx).await;
    project.lose_the_landing_answer();
    let mut config = project.config(cx);
    config.faults.crash_before_close = true;

    assert!(project.hand_over(config).await.is_err());
    let tip = project.remote.main().unwrap();
    assert_ne!(tip, project.main);
    assert_eq!(project.local_main().await, project.main);
    let authority = project.local.authority();
    assert_eq!((authority.system.as_str(), authority.handoff), (GITHUB, 1));
    assert!(
        project
            .remote
            .value(&RecordKey::Handoff(2).ref_name())
            .is_some()
    );
    assert_eq!(project.meta(), (1, None), "not closed yet");

    let imports = project.queues.imports.lock().len();
    let (config, seen) = project.recording_config(cx);
    let outcome = project.hand_over(config).await.unwrap();
    let LocalHandoffOutcome::HandedOver { plan, landed } = outcome else {
        panic!("expected a handoff, got {outcome:?}");
    };
    assert_eq!(landed, tip);
    assert_eq!(plan.resume.as_deref(), Some(tip.as_str()));
    assert_eq!(
        project.queues.imports.lock().len(),
        imports,
        "no import again"
    );
    assert_eq!(
        project.remote.main(),
        Some(tip.clone()),
        "nothing landed again"
    );
    assert_eq!(project.local_main().await, tip);
    assert_eq!(seen.lock().clone(), vec![(LOCAL.to_string(), 2)]);
    project.assert_handed_over(&landed);
}

// Edge (D13 failure semantics): the landing reached the remote main with its answer lost, and
// this machine's main cannot follow it (a commit made on it outside bongos); the handoff stops
// before the close and the reopen, asking for a rerun, which finishes once main can follow.
#[gpui::test]
async fn a_main_that_cannot_follow_the_landing_stops_before_the_close_and_a_rerun_finishes(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let project = Project::new(cx).await;
    project.lose_the_landing_answer();
    project.commit_on_main_before_the_push();
    let (config, seen) = project.recording_config(cx);

    let error = project.hand_over(config).await.unwrap_err();
    let outside = project.local_main().await;
    let text = format!("{error:#}");
    assert!(
        text.contains(&format!("this machine's main ({outside}) has commits"))
            && text.contains("run the handoff again"),
        "{text}"
    );
    assert_eq!(project.meta(), (1, None), "not closed");
    assert!(seen.lock().is_empty(), "not reopened");
    assert_eq!(project.remote.lock_holder(), None);
    let tip = project.remote.main().unwrap();
    assert_ne!(tip, project.main);

    project
        .local
        .repo
        .git()
        .run(
            &project.local.repo.location().repository,
            &["update-ref", "refs/heads/main", &project.main],
        )
        .await
        .unwrap();
    let (config, seen) = project.recording_config(cx);
    let landed = landed(project.hand_over(config).await.unwrap());
    assert_eq!(landed, tip);
    assert_eq!(project.local_main().await, tip);
    assert_eq!(seen.lock().clone(), vec![(LOCAL.to_string(), 2)]);
    project.assert_handed_over(&landed);
}

// Edge (D13 plan): a handoff that landed and stopped before the close is not reported as done
// while the remote cannot be reached: the error asks for a rerun, which closes it once the remote
// is back.
#[gpui::test]
async fn an_unreachable_remote_on_a_half_finished_handoff_asks_for_a_rerun(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let project = Project::new(cx).await;
    let mut config = project.config(cx);
    config.faults.crash_before_close = true;
    assert!(project.hand_over(config).await.is_err());
    assert_eq!(project.local.authority().system, LOCAL);

    let away = project.remote.bare.with_extension("away");
    std::fs::rename(&project.remote.bare, &away).unwrap();
    let error = project.hand_over(project.config(cx)).await.unwrap_err();
    assert!(
        error.downcast_ref::<HandoffRefused>().is_none(),
        "not a refusal: {error:#}"
    );
    assert!(
        format!("{error:#}").contains("run the handoff again once the remote can be reached"),
        "{error:#}"
    );
    std::fs::rename(&away, &project.remote.bare).unwrap();

    let landed = landed(project.hand_over(project.config(cx)).await.unwrap());
    project.assert_handed_over(&landed);
}

// Edge (D13 concurrency): engine-a's landing reached the remote main and its handoff stopped
// before the close (its lock released); engine-b, which never imported the remote state, finds
// the landing on the remote main, then in its own main once it adopted it, and is refused both
// times naming engine-a, changing nothing. Engine-a's rerun then finishes the handoff.
#[gpui::test]
async fn another_engine_finding_the_landing_is_refused_and_the_landing_engine_finishes(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let project = Project::new(cx).await;
    project.lose_the_landing_answer();
    project.commit_on_main_before_the_push();
    assert!(project.hand_over(project.config(cx)).await.is_err());
    let tip = project.remote.main().unwrap();
    assert_ne!(tip, project.main);
    assert_eq!(project.remote.lock_holder(), None);
    assert_eq!(project.meta(), (1, None));

    let other = Local::open(&project.remote, "engine-b").await;
    let other_system = open_github(
        &other,
        &project.remote,
        TestTimer::new(cx.executor(), false),
        cx,
    )
    .await;
    let expected = HandoffRefused::LandedByAnotherEngine {
        engine: project.local.engine.clone(),
        target: 2,
        commit: tip.clone(),
    };
    for dry_run in [true, false] {
        let refused = refusal(
            hand_over_to_local(other.config(&project.remote, cx), person(dry_run))
                .await
                .unwrap_err(),
        );
        assert_eq!(refused, expected);
    }
    other_system.refresh().await.unwrap();
    other_system.adoption_settled().await;
    assert_eq!(
        other.authority().system,
        LOCAL,
        "engine-b adopted the landing"
    );
    let refused = refusal(
        hand_over_to_local(other.config(&project.remote, cx), person(false))
            .await
            .unwrap_err(),
    );
    assert_eq!(refused, expected);
    assert_eq!(project.meta(), (1, None), "engine-b closed nothing");
    assert_eq!(project.remote.lock_holder(), None);

    project
        .local
        .repo
        .git()
        .run(
            &project.local.repo.location().repository,
            &["update-ref", "refs/heads/main", &project.main],
        )
        .await
        .unwrap();
    let (config, seen) = project.recording_config(cx);
    let landed = landed(project.hand_over(config).await.unwrap());
    assert_eq!(landed, tip);
    assert_eq!(seen.lock().clone(), vec![(LOCAL.to_string(), 2)]);
    project.assert_handed_over(&landed);
}

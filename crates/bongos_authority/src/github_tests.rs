use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::Result;
use bongos_project_repo::{
    AUTHORITY_NAMESPACE, ActivitySource, AuthorityOpen, AuthoritySettings, AuthoritySystem,
    AuthoritySystems, BackupMode, BackupOptions, EngineEnvironment, Git, Identity, LandOptions,
    LandingRoute, Location, ProjectHooks, ProjectRepo, ProjectValueOverrides, RecordWrite, RefSwap,
    RemoteRestore, RetryWaiter, SharedWrites, StateApplyHooks, StateError, StateExporter,
    StateHandle, StateRead, StateStore, StateTx, StateWriter,
};
use bongos_project_repo_model::DefinitionTree;
use bongos_project_repo_model::authority::{
    EngineId, LockRecord, Provenance, RecordKey, RetryPolicy, STATE_SCHEMA, UnixSeconds,
};
use bongos_work_model::ProjectFile;
use chrono::{DateTime, Utc};
use futures::future::pending;
use gpui::{BackgroundExecutor, Task, TestAppContext};
use parking_lot::Mutex;
use tempfile::TempDir;
use util::rel_path::RelPathBuf;

use crate::cache::CacheClock;
use crate::connection::{BudgetWaiter, Connection};
use crate::github::{
    AuthorityContext, BACKUP_OFF_SENTENCE, GITHUB, GithubAuthority, GithubOptions, OpenedSystems,
    sentence,
};
use crate::handoff::HandoffConfig;
use crate::locks::LockClock;
use crate::store::{RecordFile, write_record_commit};

const PROJECT: &str = "project-1";
const START: UnixSeconds = 1_000_000;
const NAMESPACES: [&str; 4] = ["queues", "pools", "triggers", "inbox"];

struct NoWait;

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

struct FixedClock(AtomicU64);

impl CacheClock for FixedClock {
    fn now(&self) -> UnixSeconds {
        self.0.load(Ordering::SeqCst)
    }
}

impl LockClock for FixedClock {
    fn now(&self) -> UnixSeconds {
        self.0.load(Ordering::SeqCst)
    }
}

/// Counts the holds and releases of new work, and reports the activity it is given.
#[derive(Default)]
struct CountingSource {
    calls: Mutex<HashMap<String, (u32, u32)>>,
    running: Mutex<Vec<String>>,
}

impl CountingSource {
    fn counts(&self) -> (u32, u32) {
        self.calls.lock().get(PROJECT).copied().unwrap_or_default()
    }

    fn held(&self) -> bool {
        let (holds, releases) = self.counts();
        holds > releases
    }
}

impl ActivitySource for CountingSource {
    fn name(&self) -> &str {
        "lanes"
    }

    fn activity(&self, _project_id: &str) -> Vec<String> {
        self.running.lock().clone()
    }

    fn hold_new_work(&self, project_id: &str) {
        self.calls
            .lock()
            .entry(project_id.to_string())
            .or_default()
            .0 += 1;
    }

    fn release_new_work(&self, project_id: &str) {
        self.calls
            .lock()
            .entry(project_id.to_string())
            .or_default()
            .1 += 1;
    }
}

/// Keeps each file of an import as a `kv` entry of its namespace (file path to body), after
/// clearing the namespace.
struct KvExporter(String);

impl StateExporter for KvExporter {
    fn namespace(&self) -> &str {
        &self.0
    }

    fn export(&self, _read: &StateRead) -> Result<Vec<(RelPathBuf, String)>> {
        Ok(Vec::new())
    }

    fn import(&self, tx: &mut StateTx, files: &[(RelPathBuf, String)]) -> Result<()> {
        tx.kv(&self.0).clear()?;
        for (path, body) in files {
            tx.kv(&self.0)
                .put(path.as_unix_str(), toml::Value::String(body.clone()))?;
        }
        Ok(())
    }
}

/// [`crate::github::sync_registration`] with a set of opened systems of its own.
fn sync_registration(
    systems: &AuthoritySystems,
    settings: &AuthoritySettings,
    executor: &BackgroundExecutor,
) -> bool {
    crate::github::sync_registration(systems, &Arc::new(OpenedSystems::new()), settings, executor)
}

fn settings(enabled: bool) -> AuthoritySettings {
    AuthoritySettings {
        enabled,
        retry_default: RetryPolicy::default(),
        fresh_seconds: 10,
        refresh_interval_seconds: 60,
        max_writes_per_minute: 6,
    }
}

fn engine() -> EngineId {
    EngineId::new("engine-a").unwrap()
}

/// Sets whether project authority is on in the land options of `repo`, as the app does.
fn authority_on(repo: &ProjectRepo, enabled: bool) {
    repo.set_land_options(LandOptions {
        authority_enabled: enabled,
        ..repo.land_options()
    });
}

/// Systems with `github` registered, as while project authority is on.
fn registered(cx: &TestAppContext) -> AuthoritySystems {
    let systems = AuthoritySystems::new();
    assert!(sync_registration(&systems, &settings(true), &cx.executor()));
    systems
}

/// The options of a system opened in a test: fixed clocks, no waits, the kv exporters.
fn test_options(executor: BackgroundExecutor) -> GithubOptions {
    let exporters: Vec<Arc<dyn StateExporter>> = NAMESPACES
        .iter()
        .map(|name| Arc::new(KvExporter(name.to_string())) as Arc<dyn StateExporter>)
        .collect();
    let clock = Arc::new(FixedClock(AtomicU64::new(START)));
    GithubOptions {
        landing_timer: Arc::new(crate::cache::ExecutorTimer(executor.clone())),
        pull_requests: None,
        executor,
        clock: clock.clone(),
        lock_clock: clock,
        retry_waiter: Arc::new(NoWait),
        budget_waiter: Arc::new(NoWait),
        exporters: Some(exporters),
        network_timeout: Duration::from_secs(60),
    }
}

/// Systems with `github` registered to open with [`test_options`], with no automatic refresh.
fn registered_for_tests(cx: &TestAppContext) -> AuthoritySystems {
    let systems = AuthoritySystems::new();
    let executor = cx.executor();
    systems.register(
        GITHUB,
        Arc::new(
            move |open: AuthorityOpen| -> Result<Arc<dyn AuthoritySystem>> {
                let options = test_options(executor.clone());
                Ok(Arc::new(GithubAuthority::open(open, options)?))
            },
        ),
    );
    systems
}

fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_772_000_000 + seconds, 0).unwrap()
}

/// A bare remote, a seeding repository and a project (its repository with one commit on main
/// and its state store), all in one fresh temporary folder.
struct Fixture {
    root: TempDir,
    git: Git,
    remote: PathBuf,
    seed: PathBuf,
    repo: ProjectRepo,
    writer: Arc<StateWriter>,
    source: Arc<CountingSource>,
}

impl Fixture {
    fn new() -> Self {
        let root = TempDir::new().unwrap();
        let git = Git::locate().expect("git is installed").isolated();
        let remote = root.path().join("remote.git");
        std::fs::create_dir(&remote).unwrap();
        futures::executor::block_on(git.run(&remote, &["init", "--bare", "-q", "."])).unwrap();
        let seed = root.path().join("seed");
        std::fs::create_dir(&seed).unwrap();
        futures::executor::block_on(git.init_repo(&seed, "main")).unwrap();

        let folder = root.path().join("project");
        let state = folder.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let location = Location {
            id: PROJECT.to_string(),
            repository: folder.join("repository"),
            working_copies: folder.join("working-copies"),
            files: folder.join("files"),
            state,
            folder: folder.clone(),
            remote: Some(remote.to_string_lossy().to_string()),
            converted_from: None,
        };
        std::fs::create_dir_all(&location.files).unwrap();
        std::fs::create_dir_all(&location.repository).unwrap();
        std::fs::write(location.repository.join("README"), "project\n").unwrap();
        futures::executor::block_on(async {
            git.init_repo(&location.repository, "main").await.unwrap();
            git.commit_all(&location.repository, "create", &Identity::default())
                .await
                .unwrap();
        });
        let writer = Arc::new(
            StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap(),
        );
        let repo =
            ProjectRepo::new(location, git.clone()).with_state(StateHandle::Writer(writer.clone()));
        let source = Arc::new(CountingSource::default());
        repo.set_backup_options(BackupOptions::default());
        repo.use_exporters(Vec::new());
        repo.use_value_overrides(Arc::new(ProjectValueOverrides::new()));
        repo.use_activity_sources(vec![source.clone()]);
        repo.set_push_timeout(Arc::new(|| Box::pin(pending())));
        Fixture {
            root,
            git,
            remote,
            seed,
            repo,
            writer,
            source,
        }
    }

    fn url(&self) -> String {
        self.remote.to_string_lossy().to_string()
    }

    /// Gives the project's definitions the `[authority]` table `table`.
    fn set_authority(&self, table: toml::Table) {
        let mut project = ProjectFile::new("Invoicing");
        project
            .extra
            .insert(AUTHORITY_NAMESPACE.to_string(), toml::Value::Table(table));
        self.writer.set_definitions(Arc::new(DefinitionTree {
            project: Some(project),
            ..DefinitionTree::default()
        }));
    }

    /// The github authority on the fixture's remote at handoff 1.
    fn github(&self) {
        self.set_authority(authority(Some(self.url()), None));
    }

    fn open(&self, cx: &TestAppContext) -> GithubAuthority {
        GithubAuthority::open(
            AuthorityOpen {
                repo: self.repo.clone(),
                engine: engine(),
                record: self.repo.authority_record().unwrap(),
                settings: settings(true),
                retry: RetryPolicy::default(),
            },
            test_options(cx.executor()),
        )
        .unwrap()
    }

    fn remote_value(&self, reference: &str) -> Option<String> {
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

    /// Sets `key` on the remote to `record`, whatever it held.
    fn put_record(&self, key: &RecordKey, record: RecordFile) -> String {
        let commit = futures::executor::block_on(write_record_commit(
            &self.git,
            &self.seed,
            &Identity::default(),
            &record,
            &[],
            &format!("seed {}", key.ref_name()),
        ))
        .unwrap();
        let swap = RefSwap {
            reference: key.ref_name(),
            new: Some(commit.clone()),
            expected: self.remote_value(&key.ref_name()),
        };
        futures::executor::block_on(
            self.git
                .push_cas(&self.seed, &self.url(), &[swap], pending()),
        )
        .unwrap();
        commit
    }

    fn put(&self, key: &RecordKey, body: &str) -> String {
        self.put_record(key, RecordFile::new(1, body))
    }

    fn kv(&self, namespace: &str) -> Vec<(String, String)> {
        self.writer
            .read(|read| read.kv(namespace).scan(""))
            .unwrap()
            .into_iter()
            .map(|(key, value)| (key, value.as_str().unwrap_or_default().to_string()))
            .collect()
    }

    /// A change of the state, so a timer snapshot is due.
    fn change_state(&self, value: &str) {
        self.writer
            .transact(|tx| {
                tx.kv("notes")
                    .put("note", toml::Value::String(value.to_string()))
            })
            .unwrap();
    }

    fn git_in_repository(&self, args: &[&str]) {
        futures::executor::block_on(self.git.run(&self.repo.location().repository, args)).unwrap();
    }
}

/// An `[authority]` table naming `system` at `handoff`, with the remote and landing given.
fn authority(remote: Option<String>, landing: Option<&str>) -> toml::Table {
    let mut table = toml::Table::new();
    table.insert("system".into(), toml::Value::String(GITHUB.to_string()));
    table.insert("handoff".into(), toml::Value::Integer(1));
    if let Some(remote) = remote {
        table.insert("remote".into(), toml::Value::String(remote));
    }
    if let Some(landing) = landing {
        table.insert("landing".into(), toml::Value::String(landing.to_string()));
    }
    table
}

fn whats(missing: &[bongos_project_repo::Missing]) -> Vec<String> {
    missing.iter().map(|missing| missing.what.clone()).collect()
}

#[gpui::test]
async fn open_hands_the_repository_hooks_to_the_connection_and_the_cache(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.github();
    let hooks = Arc::new(ProjectHooks::new());
    fixture.repo.use_hooks(hooks.clone());
    let github = fixture.open(cx);
    assert!(Arc::ptr_eq(&github.connection().config().hooks, &hooks));
    assert!(Arc::ptr_eq(github.cache().config().project_hooks(), &hooks));
}

#[gpui::test]
async fn readiness_lists_each_missing_thing(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    let job = EngineEnvironment {
        programs: vec!["git".to_string()],
        variables: vec!["GITHUB_TOKEN".to_string()],
        runner_label: None,
    };

    // No remote named, and a pull-request landing with only the job's own token.
    fixture.set_authority(authority(None, Some("pull-request")));
    let missing = fixture.open(cx).readiness(&job).await;
    assert_eq!(
        whats(&missing),
        [
            "the only credential is GITHUB_TOKEN, whose pull requests start no workflow runs, \
             so required checks never run",
            "no remote is named in the project's [authority] table",
        ]
    );
    assert!(missing.iter().all(|missing| !missing.fix.is_empty()));

    // A remote named that cannot be reached.
    let gone = fixture.root.path().join("gone.git");
    fixture.set_authority(authority(Some(gone.to_string_lossy().to_string()), None));
    let missing = fixture.open(cx).readiness(&job).await;
    assert_eq!(missing.len(), 1, "{missing:?}");
    assert!(
        missing[0].what.starts_with(&format!(
            "the remote `{}` cannot be reached",
            gone.display()
        )),
        "{missing:?}"
    );

    // A reachable remote whose state a newer bongos wrote, and that no credential here may
    // push to (its receive side refuses every push).
    fixture.put_record(
        &RecordKey::Meta,
        RecordFile {
            schema: STATE_SCHEMA + 1,
            handoff: 1,
            body: "meta".to_string(),
        },
    );
    fixture.git_in_repository(&["remote", "add", "origin", &fixture.url()]);
    fixture.git_in_repository(&["config", "remote.origin.receivepack", "false"]);
    fixture.set_authority(authority(Some("origin".to_string()), None));
    let missing = fixture.open(cx).readiness(&job).await;
    assert_eq!(
        whats(&missing),
        [
            format!(
                "the project's state was written by a newer bongos (schema {}; this bongos knows \
                 schema {STATE_SCHEMA}) on remote `origin`",
                STATE_SCHEMA + 1
            ),
            "no credential can write refs/bongos on remote `origin`".to_string(),
        ]
    );

    // A remote with no state at this handoff.
    let empty = fixture.root.path().join("empty.git");
    std::fs::create_dir(&empty).unwrap();
    futures::executor::block_on(fixture.git.run(&empty, &["init", "--bare", "-q", "."])).unwrap();
    fixture.set_authority(authority(Some(empty.to_string_lossy().to_string()), None));
    let missing = fixture.open(cx).readiness(&job).await;
    assert_eq!(
        whats(&missing),
        [format!(
            "the remote `{}` holds no state at handoff 1",
            empty.display()
        )]
    );

    // Everything in place: nothing is missing.
    fixture.put(&RecordKey::Meta, "meta");
    fixture.github();
    let missing = fixture.open(cx).readiness(&job).await;
    assert_eq!(missing, []);
}

#[gpui::test]
async fn a_disabled_setting_leaves_the_system_unregistered(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    fixture.github();
    let systems = AuthoritySystems::new();

    assert!(!sync_registration(
        &systems,
        &settings(false),
        &cx.executor()
    ));
    assert!(systems.names().is_empty());
    let refused = fixture
        .repo
        .authority_with(engine(), &settings(false), &systems)
        .err()
        .expect("an unregistered system is refused");
    assert_eq!(
        refused.to_string(),
        "this project's authority system `github` is not known to this bongos"
    );

    assert!(sync_registration(&systems, &settings(true), &cx.executor()));
    assert_eq!(systems.names(), [GITHUB]);

    assert!(!sync_registration(
        &systems,
        &settings(false),
        &cx.executor()
    ));
    assert!(systems.names().is_empty());
    assert!(systems.factory(GITHUB).is_none());
}

#[gpui::test]
async fn turning_authority_off_lets_go_of_the_opened_system(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put(&RecordKey::Meta, "meta");
    fixture.github();
    let off = BackupMode::Off {
        sentence: BACKUP_OFF_SENTENCE.to_string(),
    };
    let systems = registered(cx);
    authority_on(&fixture.repo, true);
    // Before the system is opened the backup status says what the opened system says.
    assert_eq!(fixture.repo.backup_mode_with(&systems), off);

    let opened = fixture
        .repo
        .authority_with(engine(), &settings(true), &systems)
        .unwrap();
    assert_eq!(fixture.repo.backup_mode_with(&systems), off);
    assert!(fixture.source.held());
    let again = fixture
        .repo
        .authority_with(engine(), &settings(true), &systems)
        .unwrap();
    assert!(Arc::ptr_eq(&opened, &again));
    drop(again);

    // Turned off (before the registry follows): refused, and the kept system is let go; once
    // nobody holds it any more (its automatic refresh ends a tick later) its hold ends.
    let refused = fixture
        .repo
        .authority_with(engine(), &settings(false), &systems)
        .err()
        .expect("authority is off");
    assert_eq!(
        refused.to_string(),
        "project authority is off (`project_authority.enabled`), so this project's authority \
         system `github` is not used"
    );
    assert!(fixture.repo.opened_authority().is_none());
    assert!(fixture.source.held());
    drop(opened);
    cx.run_until_parked();
    assert!(!fixture.source.held());
    assert_eq!(fixture.source.counts(), (1, 1));

    // Unregistered as well: still refused, and nothing is opened again.
    assert!(!sync_registration(
        &systems,
        &settings(false),
        &cx.executor()
    ));
    assert!(
        fixture
            .repo
            .authority_with(engine(), &settings(false), &systems)
            .is_err()
    );
    assert!(fixture.repo.opened_authority().is_none());
    assert_eq!(fixture.source.counts(), (1, 1));
}

#[gpui::test]
async fn a_replaced_system_never_ends_the_hold_of_its_successor(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put(&RecordKey::Meta, "meta");
    fixture.github();
    fixture.repo.use_authority(Arc::new(fixture.open(cx)));
    assert_eq!(fixture.source.counts(), (1, 0));

    // The successor (as after a handoff) replaces it; the old one is dropped while holding.
    let successor = Arc::new(fixture.open(cx));
    fixture.repo.use_authority(successor.clone());
    assert_eq!(fixture.source.counts(), (1, 0));

    // Only the successor's own good fetch (and the adoption it starts) ends the hold.
    AuthoritySystem::refresh(&*successor).await.unwrap();
    successor.adoption_settled().await;
    assert_eq!(fixture.source.counts(), (1, 1));
}

#[gpui::test]
async fn no_snapshot_push_is_scheduled_and_the_backup_status_says_why(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    let state_branch = "refs/heads/bongos/state";

    // Under the local system the timer snapshots and pushes.
    fixture.change_state("first");
    assert_eq!(fixture.repo.backup_mode(), BackupMode::Snapshots);
    fixture.repo.backup_tick(at(0)).await;
    let pushed = fixture
        .remote_value(state_branch)
        .expect("the local system pushes its snapshot");
    let snapshot = fixture.repo.last_snapshot().unwrap().unwrap();

    // Under github nothing is snapshotted or pushed by the timer, and no push starts.
    fixture.github();
    let system: Arc<dyn AuthoritySystem> = Arc::new(fixture.open(cx));
    fixture.repo.use_authority(system.clone());
    assert_eq!(
        fixture.repo.backup_mode(),
        BackupMode::Off {
            sentence: BACKUP_OFF_SENTENCE.to_string()
        }
    );
    fixture.change_state("second");
    fixture.repo.backup_tick(at(86_400)).await;
    assert_eq!(fixture.repo.last_snapshot().unwrap(), Some(snapshot));
    assert!(!fixture.repo.push_now(at(86_401)).await.unwrap());
    assert!(!fixture.repo.push_if_due(at(86_402)).await.unwrap());
    fixture.repo.backup_now(at(86_403)).await.unwrap();
    assert_eq!(fixture.remote_value(state_branch), Some(pushed));

    let status = fixture.repo.backup_status(at(86_404)).await.unwrap();
    assert_eq!(status.backup_off.as_deref(), Some(BACKUP_OFF_SENTENCE));
    assert_eq!(
        status.render(),
        "Backup status\n\nthe state is the remote refs; nothing to back up\n"
    );
    assert_eq!(
        BACKUP_OFF_SENTENCE,
        "the state is the remote refs; nothing to back up"
    );

    // A snapshot restore is refused: the remote refs are the state.
    let refused = fixture
        .repo
        .restore(&bongos_project_repo::RestoreSource::Newest, at(86_405))
        .await
        .err()
        .expect("a snapshot restore is refused under github");
    assert!(
        refused.to_string().starts_with(BACKUP_OFF_SENTENCE),
        "{refused}"
    );
}

#[gpui::test]
async fn a_project_whose_system_would_not_open_is_backed_up_by_snapshots(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    let state_branch = "refs/heads/bongos/state";
    fixture.github();
    let off = BackupMode::Off {
        sentence: BACKUP_OFF_SENTENCE.to_string(),
    };

    // Only a registered system, while project authority is on, keeps the state in its refs.
    let systems = registered(cx);
    let unregistered = AuthoritySystems::new();
    authority_on(&fixture.repo, true);
    assert_eq!(fixture.repo.backup_mode_with(&systems), off);
    assert_eq!(
        fixture.repo.backup_mode_with(&unregistered),
        BackupMode::Snapshots
    );
    authority_on(&fixture.repo, false);
    assert_eq!(
        fixture.repo.backup_mode_with(&systems),
        BackupMode::Snapshots
    );
    assert!(fixture.repo.opened_authority().is_none());

    // Project authority off: the timer snapshots and pushes, and the status is the usual one.
    assert_eq!(fixture.repo.backup_mode(), BackupMode::Snapshots);
    fixture.change_state("first");
    fixture.repo.backup_tick(at(0)).await;
    assert!(fixture.repo.last_snapshot().unwrap().is_some());
    assert!(
        fixture.remote_value(state_branch).is_some(),
        "the snapshot is pushed"
    );
    let status = fixture.repo.backup_status(at(1)).await.unwrap();
    assert_eq!(status.backup_off, None);
    assert!(
        !status.render().contains(BACKUP_OFF_SENTENCE),
        "{}",
        status.render()
    );

    // A restore from the remote refuses to open the system while authority is off.
    let refused = fixture
        .repo
        .restore_from_authority_with(engine(), &settings(false), &systems)
        .await
        .err()
        .expect("authority is off");
    assert!(
        refused.to_string().starts_with("project authority is off"),
        "{refused}"
    );
    assert!(fixture.repo.opened_authority().is_none());
}

#[gpui::test]
async fn restore_into_an_empty_state_db_imports_every_record(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put(&RecordKey::Meta, "meta");
    let cached = [
        (RecordKey::Queue("q1".to_string()), "queue one"),
        (RecordKey::Queue("q2".to_string()), "queue two"),
        (RecordKey::Pool("gpu".to_string()), "two holds"),
        (RecordKey::Trigger("nightly".to_string()), "fired"),
        (RecordKey::Inbox("i1".to_string()), "an item"),
    ];
    for (key, body) in &cached {
        fixture.put(key, body);
    }
    // A lane's claim is read fresh by the lanes, never cached.
    fixture.put(
        &RecordKey::Lane {
            engine: EngineId::new("engine-b").unwrap(),
            lane: "l1".to_string(),
        },
        "task = \"l1\"\n",
    );
    // A record of another handoff is not this state.
    fixture.put_record(
        &RecordKey::Queue("old".to_string()),
        RecordFile::new(0, "an older handoff"),
    );
    fixture.github();
    for namespace in NAMESPACES {
        assert_eq!(fixture.kv(namespace), [], "{namespace} starts empty");
    }

    // Nothing opened the system yet: the restore opens it.
    assert!(fixture.repo.opened_authority().is_none());
    let systems = registered_for_tests(cx);
    let restored = fixture
        .repo
        .restore_from_authority_with(engine(), &settings(true), &systems)
        .await
        .unwrap();
    let system = fixture
        .repo
        .opened_authority()
        .expect("the restore opened the system");
    let Some(RemoteRestore::Imported(report)) = restored else {
        panic!("expected an import, got {restored:?}");
    };
    let mut expected: Vec<RecordKey> = cached.iter().map(|(key, _)| key.clone()).collect();
    expected.sort_by_key(|key| key.ref_name());
    assert_eq!(report.changed, expected);
    assert_eq!(report.at, Some(START));
    assert_eq!(
        fixture.kv("queues"),
        [
            ("queues/q1.toml".to_string(), "queue one".to_string()),
            ("queues/q2.toml".to_string(), "queue two".to_string()),
        ]
    );
    assert_eq!(
        fixture.kv("pools"),
        [("pools/gpu.toml".to_string(), "two holds".to_string())]
    );
    assert_eq!(
        fixture.kv("triggers"),
        [("triggers/nightly.toml".to_string(), "fired".to_string())]
    );
    assert_eq!(
        fixture.kv("inbox"),
        [("inbox/i1.toml".to_string(), "an item".to_string())]
    );

    // A second restore imports every record again, not only the changed ones.
    let again = fixture
        .repo
        .restore_from_authority_with(engine(), &settings(true), &systems)
        .await
        .unwrap();
    assert!(Arc::ptr_eq(
        &system,
        &fixture.repo.opened_authority().unwrap()
    ));
    let Some(RemoteRestore::Imported(report)) = again else {
        panic!("expected an import, got {again:?}");
    };
    assert_eq!(report.changed, expected);

    // The first restore ran under the connection's hold (from open until the first good fetch),
    // and both ended together, once; the second, with the remote reachable, held new work on its
    // own while it imported.
    assert_eq!(fixture.source.counts(), (2, 2));
    assert_eq!(
        system.provenance("queues"),
        Provenance::Remote { at: START }
    );
}

#[gpui::test]
async fn a_restore_never_ends_the_connections_hold(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put(&RecordKey::Meta, "meta");
    fixture.github();
    let system = fixture.open(cx);
    assert!(fixture.source.held());

    // Work runs: refused, and the connection still holds.
    fixture
        .source
        .running
        .lock()
        .push("lane 1: task t1".to_string());
    let refused = system.restore_from_remote().unwrap().await.unwrap();
    assert_eq!(
        refused,
        RemoteRestore::Refused {
            activity: vec!["lanes: lane 1: task t1".to_string()]
        }
    );
    assert!(fixture.source.held());
    fixture.source.running.lock().clear();

    // The remote cannot be reached: the restore fails and the connection still holds.
    let moved = fixture.root.path().join("moved.git");
    std::fs::rename(&fixture.remote, &moved).unwrap();
    assert!(system.restore_from_remote().unwrap().await.is_err());
    assert!(fixture.source.held());
    assert!(matches!(
        system.connection().state(),
        Connection::Unreachable { .. }
    ));
    assert_eq!(fixture.source.counts(), (1, 0));

    // Reachable again: a restore succeeds and the one hold ends.
    std::fs::rename(&moved, &fixture.remote).unwrap();
    system.restore_from_remote().unwrap().await.unwrap();
    assert_eq!(fixture.source.counts(), (1, 1));
    assert_eq!(system.connection().state(), Connection::Reachable);
}

#[gpui::test]
async fn shared_writes_go_through_the_connection(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put(&RecordKey::Meta, "meta");
    fixture.github();
    let system = fixture.open(cx);

    assert_eq!(system.sentence(), sentence(Some(&fixture.url())));
    assert_eq!(
        sentence(Some("origin")),
        "Authority: github. Definitions, run state and claims live on the remote `origin`; \
         this machine keeps a cache and can be off without stopping work."
    );
    assert!(!system.approvals_here());
    // `landing = "lock"` (the default) lands on the remote main.
    assert!(matches!(system.landing(), LandingRoute::Remote(_)));
    assert!(system.landing().remote_main().is_some());
    assert_eq!(system.provenance("queues"), Provenance::Cache { at: None });
    let SharedWrites::Remote(state) = system.shared() else {
        panic!("github writes the remote");
    };
    let locks = system.locks().expect("github has remote locks");
    let queue = RecordKey::Queue("q1".to_string());
    let write = || RecordWrite {
        key: queue.clone(),
        expected: None,
        body: Some("item".to_string()),
    };

    // Before a good fetch the connection is unreachable: writes fail at once, nothing written.
    assert!(matches!(
        state.swap(vec![write()]).await,
        Err(StateError::RemoteUnreachable(_))
    ));
    assert!(matches!(
        locks.take("landing", "land").await,
        Err(StateError::RemoteUnreachable(_))
    ));
    assert_eq!(fixture.remote_value(&queue.ref_name()), None);
    assert_eq!(
        fixture.remote_value(&RecordKey::Lock("landing".to_string()).ref_name()),
        None
    );

    // After a refresh, and the adoption of the remote main it starts, they reach the remote.
    system.refresh().await.unwrap();
    system.adoption_settled().await;
    let swapped = state.swap(vec![write()]).await.unwrap();
    assert_eq!(
        fixture.remote_value(&queue.ref_name()),
        swapped.versions[0].1
    );
    let taken: LockRecord = locks.take("landing", "land").await.unwrap();
    assert_eq!(taken.holder, engine());
    locks.release("landing").await.unwrap();
}

#[gpui::test]
async fn a_changed_write_budget_reaches_an_opened_systems_connection(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put(&RecordKey::Meta, "meta");
    fixture.github();
    let system = Arc::new(fixture.open(cx));
    let opened = crate::github::OpenedSystems::new();
    let as_system: Arc<dyn AuthoritySystem> = system.clone();
    opened.add(&as_system);
    drop(as_system);
    assert_eq!(system.connection().max_writes_per_minute(), 6);

    opened.settings_changed(&AuthoritySettings {
        max_writes_per_minute: 9,
        ..settings(true)
    });
    assert_eq!(system.connection().max_writes_per_minute(), 9);

    // A system let go is no longer told.
    drop(system);
    opened.settings_changed(&settings(true));
}

#[gpui::test]
async fn the_github_factory_is_found_by_name_in_the_hooks_of_the_context(cx: &mut TestAppContext) {
    let hooks = Arc::new(ProjectHooks::new());
    let context = AuthorityContext::new(hooks.clone());
    assert!(Arc::ptr_eq(context.hooks(), &hooks));
    assert!(hooks.authority_systems.names().is_empty());
    assert!(hooks.authority_systems.factory(GITHUB).is_none());

    assert!(context.sync_registration(&settings(true), &cx.executor()));
    assert_eq!(hooks.authority_systems.names(), [GITHUB]);
    assert!(hooks.authority_systems.factory(GITHUB).is_some());
    // Registered once: a second sync keeps the entry and its place.
    assert!(context.sync_registration(&settings(true), &cx.executor()));
    assert_eq!(hooks.authority_systems.names(), [GITHUB]);

    assert!(!context.sync_registration(&settings(false), &cx.executor()));
    assert!(hooks.authority_systems.names().is_empty());
}

#[gpui::test]
async fn a_handoff_and_a_refresh_read_the_same_live_context(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.put(&RecordKey::Meta, "meta");
    fixture.github();
    authority_on(&fixture.repo, true);
    let hooks = Arc::new(ProjectHooks::new());
    let context = AuthorityContext::new(hooks.clone());
    fixture.repo.use_hooks(context.hooks().clone());
    assert!(Arc::ptr_eq(&fixture.repo.hooks(), context.hooks()));
    let config = HandoffConfig::new(
        fixture.repo.clone(),
        engine(),
        "origin",
        cx.executor(),
        settings(true),
    );
    let off = BackupMode::Off {
        sentence: BACKUP_OFF_SENTENCE.to_string(),
    };

    // Nothing is registered yet: the handoff's reopen refuses, as the static registry did.
    let refused = (config.reopen)(&fixture.repo)
        .err()
        .expect("an unregistered system is refused");
    assert_eq!(
        refused.to_string(),
        "this project's authority system `github` is not known to this bongos"
    );
    assert_eq!(fixture.repo.backup_mode(), BackupMode::Snapshots);

    // The refresh side registers it in the context; the handoff side, which holds nothing but
    // the repository, finds it there and opens it.
    assert!(context.sync_registration(&settings(true), &cx.executor()));
    assert_eq!(fixture.repo.backup_mode(), off);
    (config.reopen)(&fixture.repo).unwrap();
    let system = fixture
        .repo
        .opened_authority()
        .expect("the reopen kept the system");

    // The system the factory opened is told of the settings through the same context.
    assert_eq!(context.opened().len(), 1);
    context.settings_changed(
        &AuthoritySettings {
            max_writes_per_minute: 9,
            ..settings(true)
        },
        &cx.executor(),
    );
    assert_eq!(hooks.authority_systems.names(), [GITHUB]);

    // Turned off in the context, the handoff's reopen refuses again.
    context.settings_changed(&settings(false), &cx.executor());
    assert!(hooks.authority_systems.names().is_empty());
    assert!(
        (config.reopen)(&fixture.repo).is_err(),
        "a system turned off in the context is refused by the handoff"
    );
    drop(system);
}

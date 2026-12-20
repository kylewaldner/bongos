use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Result, anyhow};
use bongos_lanes::{LaneProfileSource as _, WriterParticipant};
use bongos_lanes_model::EnvEdit;
use bongos_project_profile_model::requirements::SecretSource;
use bongos_project_repo::{
    Location, RepositoryLocations, StateApplyHooks, StateExporter as _, StateStore, StateWriter,
};
use credentials_provider::CredentialsProvider;
use gpui::{AsyncApp, BorrowAppContext as _, TestAppContext};
use zeroize::Zeroizing;

use crate::exporter::ProfileExporter;
use crate::lane_source_tests::{Harness, PROJECT, desk, files, lane, set};
use crate::lane_values::GB;
use crate::machine_facts::{Job, MachineFacts};
use crate::profiles::ProjectProfiles;
use crate::secrets::{Resolved, SecretReader, SecretValue, keychain_url};
use crate::store::{STORE_DIR, Store};
use crate::verify::{CHECK_DEADLINE, NO_PROFILE, NOT_REVIEWED, Status, VerifyReport, VerifyScope};

/// The stored report, the commands and the environment facts, over the machine of these tests.
#[path = "facts_tests.rs"]
mod facts_tests;

/// The command line, over the same machine.
#[path = "command_line_tests.rs"]
mod command_line_tests;

/// The preflight, over the same machine.
#[path = "preflight_tests.rs"]
mod preflight_tests;

/// The machine as a test sets it: the mount table, devices and free space by path prefix,
/// drive labels, the host, the tools on `PATH` and the environment. A path under `hang` never
/// answers: its jobs run on a thread of their own that blocks until the test ends.
#[derive(Default)]
struct FakeFacts {
    mounts: Mutex<Vec<PathBuf>>,
    devices: Mutex<Vec<(PathBuf, u64)>>,
    free: Mutex<Vec<(PathBuf, u64)>>,
    labels_at: Mutex<Vec<(PathBuf, String)>>,
    labels: Mutex<Vec<String>>,
    host: Mutex<String>,
    tools: Mutex<BTreeSet<String>>,
    env: Mutex<BTreeMap<String, String>>,
    hang: Mutex<Option<PathBuf>>,
    /// What a hung call waits on; it ends once the sender is dropped.
    gate: Mutex<Option<Arc<Mutex<std::sync::mpsc::Receiver<()>>>>>,
}

fn longest<T: Clone>(entries: &[(PathBuf, T)], path: &Path) -> Option<T> {
    entries
        .iter()
        .filter(|(prefix, _)| path.starts_with(prefix))
        .max_by_key(|(prefix, _)| prefix.as_os_str().len())
        .map(|(_, value)| value.clone())
}

impl FakeFacts {
    fn hangs(&self, path: &Path) -> bool {
        self.hang
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|hang| !path.as_os_str().is_empty() && path.starts_with(hang))
    }

    /// Every call about `path` hangs until the returned sender is dropped.
    fn hang_at(&self, path: &Path) -> std::sync::mpsc::Sender<()> {
        let (sender, receiver) = std::sync::mpsc::channel();
        *self.hang.lock().unwrap() = Some(path.to_path_buf());
        *self.gate.lock().unwrap() = Some(Arc::new(Mutex::new(receiver)));
        sender
    }
}

impl MachineFacts for FakeFacts {
    fn run(&self, about: &Path, job: Job) {
        if self.hangs(about) {
            std::thread::spawn(job);
        } else {
            job();
        }
    }

    fn mount_points(&self) -> std::io::Result<Vec<PathBuf>> {
        Ok(self.mounts.lock().unwrap().clone())
    }

    fn device(&self, path: &Path) -> std::io::Result<u64> {
        if self.hangs(path) {
            let gate = self.gate.lock().unwrap().clone();
            if let Some(gate) = gate {
                gate.lock().unwrap().recv().ok();
            }
            return Err(std::io::Error::other("released"));
        }
        if !path.exists() {
            return Err(std::io::Error::from(std::io::ErrorKind::NotFound));
        }
        Ok(longest(&self.devices.lock().unwrap(), path).unwrap_or(1))
    }

    fn free_bytes(&self, path: &Path) -> std::io::Result<Option<u64>> {
        Ok(longest(&self.free.lock().unwrap(), path))
    }

    fn label_of(&self, mount: &Path) -> std::io::Result<Option<String>> {
        Ok(self
            .labels_at
            .lock()
            .unwrap()
            .iter()
            .find(|(at, _)| at == mount)
            .map(|(_, label)| label.clone()))
    }

    fn labels(&self) -> Vec<String> {
        self.labels.lock().unwrap().clone()
    }

    fn host_name(&self) -> String {
        self.host.lock().unwrap().clone()
    }

    fn os(&self) -> String {
        "linux".to_string()
    }

    fn which(&self, tool: &str) -> bool {
        self.tools.lock().unwrap().contains(tool)
    }

    fn env_var(&self, name: &str) -> Option<Zeroizing<Vec<u8>>> {
        self.env
            .lock()
            .unwrap()
            .get(name)
            .map(|value| Zeroizing::new(value.as_bytes().to_vec()))
    }
}

/// A keychain holding entries by URL, or one that is locked.
#[derive(Default)]
struct FakeKeychain {
    entries: Mutex<BTreeMap<String, Vec<u8>>>,
    locked: bool,
}

impl CredentialsProvider for FakeKeychain {
    fn read_credentials<'a>(
        &'a self,
        url: &'a str,
        _cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<Option<(String, Vec<u8>)>>> + 'a>> {
        let found = if self.locked {
            Err(anyhow!("the keychain is locked"))
        } else {
            Ok(self
                .entries
                .lock()
                .unwrap()
                .get(url)
                .map(|value| ("bongos".to_string(), value.clone())))
        };
        Box::pin(async move { found })
    }

    fn write_credentials<'a>(
        &'a self,
        _url: &'a str,
        _username: &'a str,
        _password: &'a [u8],
        _cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        Box::pin(async { Ok(()) })
    }

    fn delete_credentials<'a>(
        &'a self,
        _url: &'a str,
        _cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

/// A machine in a temporary folder: the profile `desk` of master is active and verify asks the
/// fake facts and keychain.
struct Machine {
    harness: Harness,
    facts: Arc<FakeFacts>,
    keychain: Arc<FakeKeychain>,
    root: PathBuf,
    _dir: tempfile::TempDir,
}

impl Machine {
    fn new(cx: &mut TestAppContext) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let harness = Harness::new(cx);
        let facts = Arc::new(FakeFacts::default());
        *facts.host.lock().unwrap() = "desk-1".to_string();
        let keychain = Arc::new(FakeKeychain::default());
        harness
            .source
            .set_machine(facts.clone(), Some(keychain.clone()));
        Self {
            harness,
            facts,
            keychain,
            root,
            _dir: dir,
        }
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    fn text(&self, relative: &str) -> String {
        self.path(relative).to_string_lossy().into_owned()
    }

    fn mkdir(&self, relative: &str) {
        std::fs::create_dir_all(self.path(relative)).unwrap();
    }

    /// `profile` is master's `desk` and active; `@` stands for the machine's folder.
    fn activate(&self, profile: &str) {
        let profile = profile.replace('@', &self.root.to_string_lossy());
        self.harness.repos.commit("c1", files(&profile));
        self.harness.repos.verify("c1");
        self.harness.point_at("desk");
    }

    /// `relative` is a mount point on a device of its own.
    fn mount(&self, relative: &str, device: u64) {
        self.mkdir(relative);
        self.facts.mounts.lock().unwrap().push(self.path(relative));
        self.facts
            .devices
            .lock()
            .unwrap()
            .push((self.path(relative), device));
    }

    fn verify(&self, scope: VerifyScope, cx: &mut TestAppContext) -> VerifyReport {
        let task = cx.update(|cx| self.harness.source.verify(PROJECT, scope, cx));
        cx.run_until_parked();
        futures::executor::block_on(task)
    }
}

fn failed(report: &VerifyReport, id: &str) -> String {
    match report.result(id) {
        Some(Status::Failed { message, .. }) => message.clone(),
        other => panic!("{id} did not fail: {other:?}\n{report:#?}"),
    }
}

fn skipped(report: &VerifyReport, id: &str) -> String {
    match report.result(id) {
        Some(Status::Skipped { because }) => because.clone(),
        other => panic!("{id} was not skipped: {other:?}\n{report:#?}"),
    }
}

fn is_ok(report: &VerifyReport, id: &str) -> bool {
    matches!(report.result(id), Some(Status::Ok { .. }))
}

/// A folder that exists and in which nobody, root included, can make a file.
fn unwritable() -> &'static str {
    if cfg!(target_os = "linux") {
        "/proc"
    } else {
        "/"
    }
}

/// Records in 46's record of this machine that the project's repository is at `repository`.
fn recorded(m: &Machine, repository: PathBuf) -> RepositoryLocations {
    let mut locations = RepositoryLocations::load(m.path("record/locations.toml")).unwrap();
    locations
        .record(Location {
            id: PROJECT.to_string(),
            folder: m.path("folder"),
            repository,
            working_copies: m.path("folder/working-copies"),
            state: m.path("folder/state"),
            files: m.path("folder/files"),
            remote: None,
            converted_from: None,
        })
        .unwrap();
    locations
}

const EVERY_KIND: &str = r#"schema = 1
name = "Desk"

[expects]
host = "studio-*"

[drives.fast]
mount = "@/fast"
label = "FAST"
floor_gb = 25

[drives.bulk]
mount = "@/bulk"
role = "builds"
hint = "unlock and mount it, then retry"

[links.ws]
path = "@/ws-link"
target = "@/target"

[locations]
repository = { path = "@/expected-repo" }
"repo.app" = { path = "@/app-expected" }
cache = { path = "@/elsewhere/cache", drive = "fast" }
ro = { path = "UNWRITABLE" }
short = { path = "@/a-long-name", max_bytes = 10 }
outer = { path = "@/sep" }
inner = { path = "@/sep/in" }
separate = [["outer", "inner"]]

[lanes.build]
count = 1
[[lanes.build.lane]]
match = "build-{lane_index}"
dirs = { target = { path = "@/lanes/{lane}/target" } }
floors_gb = { target = 20 }

[secrets.API_TOKEN]
from = ["env", "keychain"]
required = true

[tools.nothere]
hint = "install nothere"

[tools.git]
version = ["git", "--version"]
pattern = "^git version 2\\."

[[requirement]]
probe = "scripts/check-login.sh"
"#;

/// Every requirement kind verify checks fails with its own message.
#[gpui::test]
async fn each_requirement_kind_fails_with_its_own_message(cx: &mut TestAppContext) {
    use settings::{SettingsStore, WorkRepositoryContent};

    let m = Machine::new(cx);
    m.mount("fast", 2);
    m.mkdir("bulk");
    m.mkdir("a-long-name");
    m.mkdir("sep/in");
    m.mkdir("lanes/build-1/target");
    m.mkdir("actual-repo");
    std::os::unix::fs::symlink(m.path("other"), m.path("ws-link")).unwrap();
    m.facts
        .labels_at
        .lock()
        .unwrap()
        .push((m.path("fast"), "OTHER".to_string()));
    m.facts
        .free
        .lock()
        .unwrap()
        .extend([(m.path("fast"), 8 * GB), (m.path("lanes"), 8 * GB)]);
    m.facts.tools.lock().unwrap().insert("git".to_string());
    *m.facts.host.lock().unwrap() = "laptop-7".to_string();

    let locations = recorded(&m, m.path("actual-repo"));
    let app_actual = m.text("app-actual");
    cx.update(|cx| {
        cx.set_global(locations);
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.work.get_or_insert_default().repositories =
                    Some(vec![WorkRepositoryContent {
                        name: "app".to_string(),
                        path: app_actual.clone(),
                        setup_command: None,
                        merge_is_ship: None,
                        deployments: None,
                        branch_template: None,
                        worktree_root: None,
                    }]);
            });
        });
    });
    m.activate(&EVERY_KIND.replace("UNWRITABLE", unwritable()));

    let report = m.verify(VerifyScope::Fast, cx);
    let at = |relative: &str| m.text(relative);
    let expected = [
        (
            "machine",
            "project profile expects host studio-*; this is laptop-7".to_string(),
        ),
        (
            "drive:bulk",
            format!(
                "drive 'bulk' (role: builds) is not mounted at {}",
                at("bulk")
            ),
        ),
        (
            "drive-label:fast",
            format!("drive at {} has label OTHER, expected FAST", at("fast")),
        ),
        (
            "free:fast",
            "drive 'fast' has 8 GB free; floor is 25 GB".to_string(),
        ),
        (
            "link:ws",
            format!(
                "{} points to {}, expected {}",
                at("ws-link"),
                at("other"),
                at("target")
            ),
        ),
        (
            "on-drive:cache",
            format!("{} is not on drive 'fast'", at("elsewhere/cache")),
        ),
        (
            "exists:cache",
            format!("{} does not exist", at("elsewhere/cache")),
        ),
        ("writable:ro", format!("{} is not writable", unwritable())),
        (
            "length:short",
            format!(
                "{} is {} bytes; the limit is 10",
                at("a-long-name"),
                at("a-long-name").len()
            ),
        ),
        (
            "free:build-1:target",
            format!(
                "{} has 8 GB free; floor is 20 GB",
                at("lanes/build-1/target")
            ),
        ),
        (
            "separate:1",
            format!(
                "location 'inner' is inside location 'outer' at {}",
                at("sep")
            ),
        ),
        (
            "tool:nothere",
            "tool 'nothere' not found on PATH".to_string(),
        ),
        (
            "secret:API_TOKEN",
            "secret 'API_TOKEN' does not resolve (looked in: environment, keychain)".to_string(),
        ),
        (
            "repository",
            format!(
                "repository is at {}; the project profile expects {}",
                at("actual-repo"),
                at("expected-repo")
            ),
        ),
        (
            "repo:app",
            format!(
                "repository app is at {}; the project profile expects {}",
                at("app-actual"),
                at("app-expected")
            ),
        ),
        ("probe:1", NOT_REVIEWED.to_string()),
    ];
    for (id, message) in &expected {
        assert_eq!(&failed(&report, id), message, "{id}");
    }
    // Each kind has a message of its own. Before any confirmation a tool version check is
    // skipped "not reviewed" and runs nothing.
    let messages: BTreeSet<String> = expected.iter().map(|(id, _)| failed(&report, id)).collect();
    assert_eq!(messages.len(), expected.len());
    assert_eq!(
        report.result("tool-version:git"),
        Some(&Status::Skipped {
            because: NOT_REVIEWED.to_string()
        })
    );
    assert_eq!(
        report.result("drive:bulk"),
        Some(&Status::Failed {
            message: format!(
                "drive 'bulk' (role: builds) is not mounted at {}",
                at("bulk")
            ),
            hint: Some("unlock and mount it, then retry".to_string()),
        })
    );
    // What holds, passes.
    for id in [
        "drive:fast",
        "exists:ro",
        "tool:git",
        "exists:build-1:target",
        "writable:build-1:target",
    ] {
        assert!(is_ok(&report, id), "{id}: {:?}", report.result(id));
    }
    assert_eq!(skipped(&report, "writable:cache"), "exists:cache");
    assert!(!report.passed());
    assert_eq!(report.profile.as_deref(), Some("desk"));
    // Nothing was created where the cache is expected.
    assert!(!m.path("elsewhere").exists());
}

/// An unmounted drive fails with its hint, and the free space and the writability of what is
/// on it are skipped, naming the drive; nothing is created on the unmounted path.
#[gpui::test]
async fn an_unmounted_drive_skips_its_free_space_and_writability_naming_it(
    cx: &mut TestAppContext,
) {
    let m = Machine::new(cx);
    m.mkdir("bulk");
    m.activate(
        r#"schema = 1
name = "Desk"

[drives.bulk]
mount = "@/bulk"
role = "builds"
floor_gb = 25
hint = "unlock and mount it, then retry"

[lanes.build]
count = 2
[[lanes.build.lane]]
match = "build-{lane_index}"
drive = "bulk"
dirs = { target = { path = "@/bulk/lanes/{lane}/target" } }
"#,
    );
    let report = m.verify(VerifyScope::Fast, cx);
    assert_eq!(
        report.result("drive:bulk"),
        Some(&Status::Failed {
            message: format!(
                "drive 'bulk' (role: builds) is not mounted at {}",
                m.text("bulk")
            ),
            hint: Some("unlock and mount it, then retry".to_string()),
        })
    );
    for id in [
        "free:bulk",
        "on-drive:build-2:target",
        "exists:build-2:target",
        "writable:build-2:target",
        "free:build-2:target",
        "writable:build-1:target",
    ] {
        assert_eq!(skipped(&report, id), "drive:bulk", "{id}");
    }
    assert!(is_ok(&report, "machine"));
    assert!(!report.passed());
    assert_eq!(std::fs::read_dir(m.path("bulk")).unwrap().count(), 0);

    // A lane's verify runs what the lane uses and what that depends on.
    let lane_report = m.verify(VerifyScope::Lane(lane("build", 2)), cx);
    let ids: Vec<&str> = lane_report
        .results
        .iter()
        .map(|result| result.id.as_str())
        .collect();
    assert_eq!(
        ids,
        [
            "drive:bulk",
            "free:bulk",
            "on-drive:build-2:target",
            "exists:build-2:target",
            "writable:build-2:target",
            "free:build-2:target"
        ]
    );
}

/// The location-on-drive check compares the device of the nearest existing ancestor with the
/// drive's, before anything is created.
#[gpui::test]
async fn a_location_whose_device_differs_is_not_on_its_drive_before_anything_exists(
    cx: &mut TestAppContext,
) {
    let m = Machine::new(cx);
    m.mount("fast", 2);
    m.mkdir("other");
    m.activate(
        r#"schema = 1
name = "Desk"

[drives.fast]
mount = "@/fast"

[locations]
trees = { path = "@/other/trees/deep", drive = "fast" }
cache = { path = "@/fast/cache/new", drive = "fast" }
"#,
    );
    let report = m.verify(VerifyScope::Fast, cx);
    assert_eq!(
        failed(&report, "on-drive:trees"),
        format!("{} is not on drive 'fast'", m.text("other/trees/deep"))
    );
    assert!(is_ok(&report, "on-drive:cache"), "{report:#?}");
    assert!(!m.path("other/trees").exists());
    assert!(!m.path("fast/cache").exists());
}

/// Every entry under `root` with its kind and contents or link target, in order.
fn tree(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(folder) = stack.pop() {
        for entry in std::fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            let relative = path.strip_prefix(root).unwrap().display().to_string();
            let metadata = std::fs::symlink_metadata(&path).unwrap();
            if metadata.file_type().is_symlink() {
                let target = std::fs::read_link(&path).unwrap();
                out.push(format!("link {relative} -> {}", target.display()));
            } else if metadata.is_dir() {
                out.push(format!("dir {relative}"));
                stack.push(path);
            } else {
                let bytes = std::fs::read(&path).unwrap();
                out.push(format!("file {relative} {bytes:?}"));
            }
        }
    }
    out.sort();
    out
}

/// Verify changes nothing on the machine: the folder holds the same tree after it as before,
/// though it checked writability (its probe file is removed at once), missing places and links.
#[gpui::test]
async fn verify_creates_nothing(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    m.mount("fast", 2);
    m.mkdir("bulk");
    m.mkdir("ws");
    m.mkdir("lanes/build-1/target");
    std::fs::write(m.path("ws/note.txt"), "kept").unwrap();
    std::os::unix::fs::symlink(m.path("ws"), m.path("ws-link")).unwrap();
    m.facts
        .free
        .lock()
        .unwrap()
        .push((m.root.clone(), 100 * GB));
    m.activate(
        r#"schema = 1
name = "Desk"

[drives.fast]
mount = "@/fast"
floor_gb = 1

[drives.bulk]
mount = "@/bulk"

[links.ws]
path = "@/ws-link"
target = "@/ws"

[links.missing]
path = "@/missing-link"
target = "@/ws"

[locations]
ws = { path = "@/ws" }
cache = { path = "@/fast/cache", drive = "fast" }
gone = { path = "@/gone/deeper" }
on-bulk = { path = "@/bulk/data", drive = "bulk" }
separate = [["ws", "cache", "gone"]]

[lanes.build]
count = 2
[[lanes.build.lane]]
match = "build-{lane_index}"
dirs = { target = { path = "@/lanes/{lane}/target" } }
floors_gb = { target = 1 }

[secrets.TOKEN]
from = ["env", "keychain", "file:@/ws/token"]
"#,
    );
    let before = tree(&m.root);
    let report = m.verify(VerifyScope::Deep, cx);
    assert_eq!(tree(&m.root), before);
    assert!(is_ok(&report, "writable:ws"), "{report:#?}");
    assert!(is_ok(&report, "writable:build-1:target"), "{report:#?}");
    assert!(is_ok(&report, "link:ws"), "{report:#?}");
    assert_eq!(
        failed(&report, "exists:build-2:target"),
        format!("{} does not exist", m.text("lanes/build-2/target"))
    );
    assert_eq!(
        failed(&report, "link:missing"),
        format!("{} is missing", m.text("missing-link"))
    );
    assert_eq!(skipped(&report, "exists:on-bulk"), "drive:bulk");
}

/// A check that never answers (a hung mount) fails "no answer" once its deadline passes on the
/// executor's clock; verify does not wait for it, and the other checks answer.
#[gpui::test]
async fn a_hung_check_fails_no_answer_within_its_deadline(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    m.mount("slow", 2);
    m.mount("fast", 3);
    let release = m.facts.hang_at(&m.path("slow"));
    m.activate(
        r#"schema = 1
name = "Desk"

[drives.slow]
mount = "@/slow"

[drives.fast]
mount = "@/fast"
"#,
    );
    let started = cx.executor().now();
    let mut task = cx.update(|cx| m.harness.source.verify(PROJECT, VerifyScope::Fast, cx));
    cx.run_until_parked();
    // Just short of the deadline verify still waits for the hung check.
    cx.executor()
        .advance_clock(CHECK_DEADLINE - std::time::Duration::from_millis(1));
    cx.run_until_parked();
    assert!(futures::FutureExt::now_or_never(&mut task).is_none());
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(1));
    cx.run_until_parked();
    let report = futures::FutureExt::now_or_never(&mut task).expect("verify answered");
    let waited = cx.executor().now() - started;
    assert_eq!(waited, CHECK_DEADLINE);
    assert_eq!(
        failed(&report, "drive:slow"),
        format!("no answer from {} within 500 ms", m.text("slow"))
    );
    assert!(is_ok(&report, "drive:fast"), "{report:#?}");
    assert!(is_ok(&report, "machine"), "{report:#?}");
    drop(release);
}

/// The repository's place is compared by real path with 46's record of where it is.
#[gpui::test]
async fn the_repository_location_mismatch_names_both_places(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    m.mkdir("src/project");
    m.mkdir("elsewhere/project");
    std::os::unix::fs::symlink(m.path("src"), m.path("src-link")).unwrap();
    m.activate(
        r#"schema = 1
name = "Desk"

[locations]
repository = { path = "@/src/project" }
"#,
    );
    let locations = recorded(&m, m.path("elsewhere/project"));
    cx.update(|cx| cx.set_global(locations));
    let report = m.verify(VerifyScope::Fast, cx);
    assert_eq!(
        failed(&report, "repository"),
        format!(
            "repository is at {}; the project profile expects {}",
            m.text("elsewhere/project"),
            m.text("src/project")
        )
    );

    // The same place through a link is the same place.
    let locations = recorded(&m, m.path("src-link/project"));
    cx.update(|cx| cx.set_global(locations));
    let report = m.verify(VerifyScope::Fast, cx);
    assert!(is_ok(&report, "repository"), "{report:#?}");
    assert!(report.passed(), "{report:#?}");
}

/// With no active profile verify says so and passes.
#[gpui::test]
async fn with_no_active_profile_verify_says_so_and_passes(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    let report = m.verify(VerifyScope::Fast, cx);
    assert_eq!(report.note.as_deref(), Some(NO_PROFILE));
    assert!(report.results.is_empty());
    assert!(report.passed());

    // The app's entry point answers the same before any lane source exists.
    let home = tempfile::tempdir().unwrap();
    let profiles = ProjectProfiles::new(Store::new(home.path().join(STORE_DIR)), true);
    let task = cx.update(|cx| profiles.verify(PROJECT, VerifyScope::Deep, cx));
    let report = futures::executor::block_on(task);
    assert_eq!(report.note.as_deref(), Some(NO_PROFILE));
    assert!(report.passed());

    // A pointer naming a profile master lacks is no active profile either.
    m.harness.repos.commit("c1", files(&desk(1, "x", 1)));
    m.harness.repos.verify("c1");
    m.harness.point_at("laptop");
    let report = m.verify(VerifyScope::Fast, cx);
    assert_eq!(report.note.as_deref(), Some(NO_PROFILE));
    assert!(report.passed());
}

/// A secret source that fails passes to the next, and a secret that resolves nowhere names
/// every source tried; a value never shows in `Debug`.
#[gpui::test]
async fn a_failing_secret_source_passes_to_the_next(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;

    let m = Machine::new(cx);
    std::fs::write(m.path("token"), "from-the-file\n").unwrap();
    std::fs::write(m.path("open-token"), "readable").unwrap();
    std::fs::set_permissions(m.path("token"), std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::set_permissions(m.path("open-token"), std::fs::Permissions::from_mode(0o644)).unwrap();
    let locked = Arc::new(FakeKeychain {
        locked: true,
        ..FakeKeychain::default()
    });
    let facts = m.facts.clone();
    let reader = cx.update(|cx| SecretReader {
        project: PROJECT.to_string(),
        facts,
        credentials: locked,
        executor: cx.background_executor().clone(),
        deadline: CHECK_DEADLINE,
    });
    let sources = vec![
        SecretSource::Env,
        SecretSource::Keychain,
        SecretSource::File(m.text("open-token")),
        SecretSource::File(m.text("token")),
    ];
    let async_cx = cx.to_async();
    let resolved = futures::executor::block_on(reader.resolve("TOKEN", &sources, &async_cx));
    let Resolved::Found { value, source } = resolved else {
        panic!("not found: {resolved:?}");
    };
    assert_eq!(source, SecretSource::File(m.text("token")));
    assert_eq!(value.to_env_value(), "from-the-file");
    assert_eq!(format!("{value:?}"), "SecretValue(<redacted>)");

    let resolved = futures::executor::block_on(reader.resolve("TOKEN", &sources[..3], &async_cx));
    let Resolved::Missing { tried } = resolved else {
        panic!("found: {resolved:?}");
    };
    assert_eq!(
        tried,
        [
            "environment".to_string(),
            "keychain (unavailable)".to_string(),
            format!(
                "file {} (readable by group or others)",
                m.text("open-token")
            ),
        ]
    );

    // From the keychain, by the project's entry for the secret.
    m.keychain.entries.lock().unwrap().insert(
        keychain_url(PROJECT, "TOKEN"),
        b"from-the-keychain".to_vec(),
    );
    let reader = SecretReader {
        credentials: m.keychain,
        ..reader
    };
    let resolved = futures::executor::block_on(reader.resolve("TOKEN", &sources[..2], &async_cx));
    assert!(
        matches!(&resolved, Resolved::Found { source: SecretSource::Keychain, value }
            if value.to_env_value() == "from-the-keychain"),
        "{resolved:?}"
    );
    assert!(SecretValue::new(Zeroizing::new(Vec::new())).is_none());
}

/// Every log line of this process, kept for the test to search.
struct CapturedLogs(Mutex<Vec<String>>);

impl log::Log for CapturedLogs {
    fn enabled(&self, _metadata: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        self.0
            .lock()
            .unwrap()
            .push(format!("{} {}", record.target(), record.args()));
    }

    fn flush(&self) {}
}

fn captured_logs() -> &'static CapturedLogs {
    static LOGS: OnceLock<&'static CapturedLogs> = OnceLock::new();
    LOGS.get_or_init(|| {
        let logs: &'static CapturedLogs = Box::leak(Box::new(CapturedLogs(Mutex::new(Vec::new()))));
        log::set_logger(logs).expect("no other logger in this test process");
        log::set_max_level(log::LevelFilter::Trace);
        logs
    })
}

/// Every file under `root` that holds `needle`.
fn files_holding(root: &Path, needle: &[u8]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(folder) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.is_dir() {
                stack.push(path);
            } else if metadata.is_file()
                && std::fs::read(&path)
                    .is_ok_and(|bytes| bytes.windows(needle.len()).any(|window| window == needle))
            {
                found.push(path);
            }
        }
    }
    found
}

/// A secret that a live variable references reaches a lane's environment through the writer's
/// cache, and shows in no log, report, run-state row or export; the cache goes on `drain`.
#[gpui::test]
async fn a_planted_secret_reaches_env_through_the_cache_and_nowhere_else(cx: &mut TestAppContext) {
    const PLANTED: &str = "planted-5ec2e7-value";
    let logs = captured_logs();
    let m = Machine::new(cx);
    m.facts
        .env
        .lock()
        .unwrap()
        .insert("API_TOKEN".to_string(), PLANTED.to_string());

    // This process holds the project's writer.
    let state_root = tempfile::tempdir().unwrap();
    let folder = state_root.path().join("project");
    let state = folder.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let location = Location {
        id: PROJECT.to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state,
        folder,
        remote: None,
        converted_from: None,
    };
    let writer: Arc<StateWriter> =
        Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap());
    *m.harness.repos.writer.lock().unwrap() = Some(writer.clone());
    let participant: Rc<dyn WriterParticipant> = m.harness.source.participant();

    m.activate(
        r#"schema = 1
name = "Desk"

[lanes.build]
count = 1
[[lanes.build.lane]]
match = "build-{lane_index}"
dirs = { target = { path = "@/lanes/{lane}/target" } }

[[variable]]
scope = "all"
name = "API_TOKEN"
secret = "API_TOKEN"

[[variable]]
scope = "all"
name = "FLAG"
value = "1"

[secrets.API_TOKEN]
from = ["env"]
required = true
"#,
    );
    let build = lane("build", 1);

    // Not the writer yet: the variable sets nothing.
    assert!(m.harness.start_job(&build, cx));
    assert_eq!(m.harness.source.env(PROJECT, &build), [set("FLAG", "1")]);

    cx.update(|cx| participant.started(PROJECT, cx));
    cx.run_until_parked();
    assert_eq!(m.harness.source.cached_secret_names(PROJECT), ["API_TOKEN"]);
    assert_eq!(
        m.harness.source.env(PROJECT, &build),
        [
            EnvEdit::secret(
                "API_TOKEN".to_string(),
                "API_TOKEN".to_string(),
                PLANTED.to_string()
            ),
            set("FLAG", "1")
        ]
    );

    // A landed change resolves again, for the variables it now has.
    m.harness.repos.commit(
        "c2",
        files(
            r#"schema = 1
name = "Desk"

[[variable]]
scope = "kind:build"
name = "TOKEN_FOR_BUILDS"
secret = "API_TOKEN"
"#,
        ),
    );
    m.harness.repos.land("c2");
    cx.run_until_parked();
    assert_eq!(m.harness.source.cached_secret_names(PROJECT), ["API_TOKEN"]);
    assert!(m.harness.start_job(&build, cx));
    assert_eq!(
        m.harness.source.env(PROJECT, &build),
        [EnvEdit::secret(
            "TOKEN_FOR_BUILDS".to_string(),
            "API_TOKEN".to_string(),
            PLANTED.to_string()
        )]
    );

    let report = m.verify(VerifyScope::Deep, cx);
    assert!(is_ok(&report, "secret:API_TOKEN"), "{report:#?}");

    // Nowhere else: not in the report, any log line, the run state, the local store or the
    // export.
    assert!(!format!("{report:?}").contains(PLANTED));
    let lines = logs.0.lock().unwrap().clone();
    assert!(
        !lines.iter().any(|line| line.contains(PLANTED)),
        "{lines:#?}"
    );
    for root in [state_root.path(), m.root.as_path(), m.harness._home.path()] {
        assert_eq!(
            files_holding(root, PLANTED.as_bytes()),
            Vec::<PathBuf>::new()
        );
    }
    let exported = writer.read(|read| ProfileExporter.export(read)).unwrap();
    assert!(exported.iter().all(|(_, text)| !text.contains(PLANTED)));

    // Drained: the cache is dropped and the variable sets nothing again.
    let drained = cx.update(|cx| participant.drain(PROJECT, cx));
    futures::executor::block_on(drained);
    assert!(m.harness.source.cached_secret_names(PROJECT).is_empty());
    let env = m.harness.source.env(PROJECT, &build);
    assert!(
        !env.iter().any(
            |edit| matches!(edit, EnvEdit::SetSecret { value, .. } if value.get() == Some(PLANTED))
        ),
        "{env:?}"
    );
}

const INSTALLED: &str = r#"schema = 1
name = "Desk"
"#;

/// Writes the manifest of `desk` as an install would have left it.
fn write_manifest(m: &Machine, entries: Vec<bongos_project_profile_model::manifest::Entry>) {
    use bongos_project_profile_model::manifest::{MANIFEST_SCHEMA, Manifest};
    let manifest = Manifest {
        schema: MANIFEST_SCHEMA,
        project_id: PROJECT.to_string(),
        project_name: "Project".to_string(),
        profile: "desk".to_string(),
        commit: "c1".to_string(),
        installed_at: "2030-01-02T03:04:05Z".to_string(),
        entries,
        ..Manifest::default()
    };
    m.harness
        .profiles
        .store()
        .write_manifest(PROJECT, "desk", &manifest)
        .unwrap();
}

#[gpui::test]
async fn a_started_entry_left_by_a_killed_install_is_settled_by_the_next_verify(
    cx: &mut TestAppContext,
) {
    use bongos_project_profile_model::manifest::{ActionKind, Entry, EntryState, INTERRUPTED};
    let m = Machine::new(cx);
    m.activate(INSTALLED);
    // The install was killed right after it made `made` and before it moved it to `created`.
    m.mkdir("made");
    let mut entry = Entry::new(
        "dirs",
        ActionKind::MakeDirectory,
        EntryState::Started,
        "2030-01-02T03:04:05Z",
    );
    entry.pending = vec![m.text("made")];
    write_manifest(&m, vec![entry]);

    let report = m.verify(VerifyScope::Fast, cx);
    assert!(is_ok(&report, "manifest:dirs"), "{report:#?}");
    let manifest = m
        .harness
        .profiles
        .store()
        .read_manifest(PROJECT, "desk")
        .unwrap()
        .unwrap();
    let entry = manifest.entry("dirs").unwrap();
    assert_eq!(entry.state, EntryState::Failed);
    assert_eq!(entry.message.as_deref(), Some(INTERRUPTED));
    assert_eq!(entry.created, [m.text("made")]);
    assert!(entry.pending.is_empty());
    assert!(entry.ended.is_some());
}

#[gpui::test]
async fn a_recorded_directory_that_is_gone_and_a_missing_variable_fail_with_their_messages(
    cx: &mut TestAppContext,
) {
    use bongos_project_profile_model::manifest::{ActionKind, Entry, EntryState, EnvRecord};
    let m = Machine::new(cx);
    m.activate(INSTALLED);
    let mut dirs = Entry::new("dirs", ActionKind::MakeDirectory, EntryState::Done, "t");
    dirs.created = vec![m.text("gone")];
    let mut env = Entry::new("env", ActionKind::SetVariable, EntryState::Done, "t");
    env.env = Some(EnvRecord {
        scope: "all".to_string(),
        path: m.text("all.env"),
        names: vec!["FLAG".to_string(), "LOST".to_string()],
    });
    std::fs::write(m.path("all.env"), "FLAG='on'\n").unwrap();
    write_manifest(&m, vec![dirs, env]);

    let report = m.verify(VerifyScope::Fast, cx);
    assert_eq!(
        failed(&report, "manifest:dirs"),
        format!(
            "directory {} is recorded as installed and is gone",
            m.text("gone")
        )
    );
    assert_eq!(
        failed(&report, "variable:all:LOST"),
        "variable LOST is missing from the environment file for all"
    );
    assert!(is_ok(&report, "variable:all:FLAG"), "{report:#?}");
    assert!(!report.passed());
}

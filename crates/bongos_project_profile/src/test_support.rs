//! Fixtures the tests of this crate and of `bongos_project_profile_ui` share: a project's
//! repository side, a machine with nothing on it, a scheduler that starts nothing, and a state
//! writer.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow};
use bongos_lanes::LaneProfileSource as _;
use bongos_lanes_model::{EnvEdit, LaneId};
use bongos_project_profile_model::scheduler::{Adapter, parse_adapter};
use bongos_project_repo::{Location, RepoEvent, StateApplyHooks, StateStore, StateWriter};
use chrono::{TimeZone as _, Utc};
use futures::channel::{mpsc, oneshot};
use futures::future::BoxFuture;
use gpui::TestAppContext;

use crate::commits::{ProfileCommits, ProfileRepos, RepoMaster};
use crate::definition_files::DefinitionFiles;
use crate::lane_source::ProfileLaneSource;
use crate::lane_values::MachineTokens;
use crate::profiles::ProjectProfiles;
use crate::store::{STORE_DIR, Store};
use crate::timers::{Exec, SchedulerRunner};

pub const PROJECT: &str = "p1";

pub const LANES: &str = "schema = 1\n\n[[kind]]\nname = \"build\"\ncount = 4\n[kind.binding]\ndirs = [\"target\"]\n\
trees = [{ repo = \"app\", mode = \"persistent\" }]\n\n[[kind]]\nname = \"review\"\ncount = 1\n";

/// The profile `desk` with a build count, a flag every lane gets and a floor for the build
/// lanes' `target`.
pub fn desk(count: u32, flag: &str, floor_gb: u64) -> String {
    r#"schema = 1
name = "Desk"

[drives.fast]
mount = "{home}/fast"
floor_gb = 10

[values]
jobs = 4

[lanes.build]
count = @COUNT@
[[lanes.build.lane]]
match = "build-{lane_index}"
drive = "fast"
dirs = { target = { path = "{drive.fast}/lanes/{lane}/target" } }
trees = { app = { path = "{drive.fast}/lanes/{lane}/app" } }
floors_gb = { target = @FLOOR@ }
[lanes.build.lane.env]
BUILD_PARALLELISM = "{value.jobs}"

[[variable]]
scope = "all"
name = "FLAG"
value = "@FLAG@"
"#
    .replace("@COUNT@", &count.to_string())
    .replace("@FLAG@", flag)
    .replace("@FLOOR@", &floor_gb.to_string())
}

pub fn files(profile: &str) -> DefinitionFiles {
    DefinitionFiles::new([
        ("lanes/lanes.toml".to_string(), LANES.to_string()),
        (
            "profiles/desk/profile.toml".to_string(),
            profile.to_string(),
        ),
    ])
}

pub fn lane(kind: &str, index: u32) -> LaneId {
    LaneId::new(kind, index)
}

pub fn set(name: &str, value: &str) -> EnvEdit {
    EnvEdit::Set {
        name: name.to_string(),
        value: value.to_string(),
    }
}

pub fn machine() -> MachineTokens {
    MachineTokens {
        home: "/home/u".to_string(),
        host: "desk-1".to_string(),
    }
}

/// The repository side of one project: its commits' files, the verified commit, the lanes' jobs
/// and the dispatcher's lane-table commit, as a test sets them.
#[derive(Default)]
pub struct FakeRepos {
    pub verified: Mutex<Option<String>>,
    pub table: Mutex<Option<String>>,
    /// The table commit of an ended run's dispatcher record.
    pub recorded: Mutex<Option<String>>,
    pub jobs: Mutex<HashMap<LaneId, Option<String>>>,
    pub jobs_unreadable: Mutex<bool>,
    pub files: Arc<Mutex<HashMap<String, DefinitionFiles>>>,
    pub gates: Mutex<HashMap<String, oneshot::Receiver<()>>>,
    pub reads: Arc<Mutex<Vec<String>>>,
    pub events: Mutex<Vec<mpsc::UnboundedSender<RepoEvent>>>,
    pub writer: Mutex<Option<Arc<StateWriter>>>,
    /// The dispatcher hosts that are alive.
    pub live_hosts: Mutex<BTreeSet<String>>,
}

impl FakeRepos {
    pub fn commit(&self, commit: &str, files: DefinitionFiles) {
        self.files.lock().unwrap().insert(commit.to_string(), files);
    }

    pub fn verify(&self, commit: &str) {
        *self.verified.lock().unwrap() = Some(commit.to_string());
    }

    pub fn adopt(&self, commit: Option<&str>) {
        *self.table.lock().unwrap() = commit.map(str::to_string);
    }

    pub fn job(&self, lane: LaneId, commit: Option<&str>) {
        self.jobs
            .lock()
            .unwrap()
            .insert(lane, commit.map(str::to_string));
    }

    /// Holds the next read of `commit` until the sender is used or dropped.
    pub fn gate(&self, commit: &str) -> oneshot::Sender<()> {
        let (sender, receiver) = oneshot::channel();
        self.gates
            .lock()
            .unwrap()
            .insert(commit.to_string(), receiver);
        sender
    }

    pub fn reads_of(&self, commit: &str) -> usize {
        self.reads
            .lock()
            .unwrap()
            .iter()
            .filter(|read| *read == commit)
            .count()
    }

    pub fn land(&self, commit: &str) {
        self.verify(commit);
        for sender in self.events.lock().unwrap().iter() {
            sender
                .unbounded_send(RepoEvent::VerifiedCommitChanged {
                    commit: commit.to_string(),
                })
                .ok();
        }
    }
}

impl ProfileRepos for FakeRepos {
    fn verified_commit(&self, project: &str) -> Option<String> {
        (project == PROJECT)
            .then(|| self.verified.lock().unwrap().clone())
            .flatten()
    }

    fn job_commit(&self, project: &str, lane: &LaneId) -> Result<Option<String>> {
        if *self.jobs_unreadable.lock().unwrap() {
            return Err(anyhow!("the lanes' state cannot be read"));
        }
        if project != PROJECT {
            return Ok(None);
        }
        Ok(self.jobs.lock().unwrap().get(lane).cloned().flatten())
    }

    fn table_commit(&self, project: &str) -> Option<String> {
        (project == PROJECT)
            .then(|| self.table.lock().unwrap().clone())
            .flatten()
    }

    fn recorded_table_commit(&self, project: &str) -> Option<String> {
        self.table_commit(project).or_else(|| {
            (project == PROJECT)
                .then(|| self.recorded.lock().unwrap().clone())
                .flatten()
        })
    }

    fn read(&self, _project: &str, commit: &str) -> BoxFuture<'static, Result<DefinitionFiles>> {
        self.reads.lock().unwrap().push(commit.to_string());
        let gate = self.gates.lock().unwrap().remove(commit);
        let files = self.files.clone();
        let commit = commit.to_string();
        Box::pin(async move {
            if let Some(gate) = gate {
                gate.await.ok();
            }
            files
                .lock()
                .unwrap()
                .get(&commit)
                .cloned()
                .ok_or_else(|| anyhow!("commit {commit} cannot be read"))
        })
    }

    fn repo_events(&self, _project: &str) -> Option<mpsc::UnboundedReceiver<RepoEvent>> {
        let (sender, receiver) = mpsc::unbounded();
        self.events.lock().unwrap().push(sender);
        Some(receiver)
    }

    fn writer(&self, project: &str) -> Option<Arc<StateWriter>> {
        (project == PROJECT)
            .then(|| self.writer.lock().unwrap().clone())
            .flatten()
    }

    fn host_live(&self, _project: &str, host: &str) -> bool {
        self.live_hosts.lock().unwrap().contains(host)
    }
}

/// Whether a start's check got as far as the profile: these tests are about what is read from
/// the commits, and say nothing of the machine, which a profile of fixed paths does not match.
pub fn profile_was_read(outcome: Result<(), Vec<bongos_lanes::Problem>>) -> bool {
    match outcome {
        Ok(()) => true,
        Err(problems) => problems
            .iter()
            .all(|problem| problem.requirement != "project profile"),
    }
}

/// A machine with nothing on it whose jobs run at once, so a check ends before a test looks.
pub struct Bare;

impl crate::machine_facts::MachineFacts for Bare {
    fn run(&self, _about: &std::path::Path, job: crate::machine_facts::Job) {
        job();
    }
    fn mount_points(&self) -> std::io::Result<Vec<PathBuf>> {
        Ok(Vec::new())
    }
    fn device(&self, _path: &std::path::Path) -> std::io::Result<u64> {
        Ok(1)
    }
    fn free_bytes(&self, _path: &std::path::Path) -> std::io::Result<Option<u64>> {
        Ok(None)
    }
    fn label_of(&self, _mount: &std::path::Path) -> std::io::Result<Option<String>> {
        Ok(None)
    }
    fn labels(&self) -> Vec<String> {
        Vec::new()
    }
    fn host_name(&self) -> String {
        "desk-1".to_string()
    }
    fn os(&self) -> String {
        "linux".to_string()
    }
    fn which(&self, _tool: &str) -> bool {
        false
    }
    fn env_var(&self, _name: &str) -> Option<zeroize::Zeroizing<Vec<u8>>> {
        None
    }
}

pub struct Harness {
    pub repos: Arc<FakeRepos>,
    pub profiles: ProjectProfiles,
    pub source: ProfileLaneSource,
    pub _home: tempfile::TempDir,
}

impl Harness {
    pub fn new(cx: &mut TestAppContext) -> Self {
        let home = tempfile::tempdir().unwrap();
        let profiles = ProjectProfiles::new(Store::new(home.path().join(STORE_DIR)), true);
        let repos = Arc::new(FakeRepos::default());
        let commits = ProfileCommits::new(repos.clone());
        profiles.set_master(Arc::new(RepoMaster::new(commits.clone())));
        let source = ProfileLaneSource::new(profiles.clone(), commits, machine());
        source.set_machine(Arc::new(Bare), None);
        cx.update(|cx| source.register(cx));
        Self {
            repos,
            profiles,
            source,
            _home: home,
        }
    }

    pub fn point_at(&self, slug: &str) {
        let at = Utc.with_ymd_and_hms(2030, 1, 2, 3, 4, 5).unwrap();
        self.profiles
            .store()
            .write_pointer(PROJECT, slug, at)
            .unwrap();
    }

    pub fn start_dispatcher(&self, cx: &mut TestAppContext) -> bool {
        let verify = cx.update(|cx| self.source.verify_dispatcher(PROJECT, cx));
        cx.run_until_parked();
        profile_was_read(futures::executor::block_on(verify))
    }

    pub fn start_job(&self, lane: &LaneId, cx: &mut TestAppContext) -> bool {
        let verify = cx.update(|cx| self.source.verify_lane(PROJECT, lane, cx));
        cx.run_until_parked();
        profile_was_read(futures::executor::block_on(verify))
    }

    /// The job values of `lane` as 48 asks for them once its `verify_lane` resolved.
    pub fn job(&self, lane: &LaneId, cx: &mut TestAppContext) -> (Vec<EnvEdit>, Option<u64>) {
        assert!(self.start_job(lane, cx));
        (
            self.source.env(PROJECT, lane),
            self.source.floor(PROJECT, lane, "target"),
        )
    }
}

/// A scheduler that starts nothing: it records every command and answers from what a test set,
/// the latest answer whose prefix starts the command first; a command with no answer succeeds
/// with no output.
#[derive(Default)]
pub struct FakeScheduler {
    calls: Mutex<Vec<String>>,
    answers: Mutex<Vec<(String, Exec)>>,
}

impl FakeScheduler {
    pub fn answer(&self, prefix: &str, success: bool, output: &str) {
        self.answers.lock().unwrap().push((
            prefix.to_string(),
            Exec {
                success,
                output: output.to_string(),
            },
        ));
    }

    /// The commands run so far, the detection ones left out.
    pub fn calls(&self) -> Vec<String> {
        self.all_calls()
            .into_iter()
            .filter(|call| !call.starts_with("detect"))
            .collect()
    }

    pub fn all_calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl SchedulerRunner for FakeScheduler {
    fn run(&self, argv: &[String]) -> Exec {
        let call = argv.join(" ");
        self.calls.lock().unwrap().push(call.clone());
        self.answers
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|(prefix, _)| call.starts_with(prefix.as_str()))
            .map(|(_, exec)| exec.clone())
            .unwrap_or(Exec {
                success: true,
                output: String::new(),
            })
    }
}

pub const FAKE_ADAPTER: &str = r#"
schema = 1
name = "fake"
os = "linux"
detect = [["detect"]]
unit = "fake-{trigger}"
[[file]]
path = "{home}/units/{unit}.timer"
template = "{slots}\nCatchUp={catch_up}\nExec={exec_quoted}\n"
[slot]
at = "at {HH}:{MM}"
at_day = "on {Dow} at {HH}:{MM}"
every = "every {seconds}"
join = "\n"
[commands]
activate = [["activate", "{unit}", "{file}"]]
deactivate = [["deactivate", "{unit}"]]
status = ["status", "{unit}"]
enabled_pattern = "enabled=yes"
next_pattern = "next=(.+)"
[logged_out]
query = ["query", "{user}"]
on_pattern = "Linger=yes"
enable = ["enable", "{user}"]
disable = ["disable", "{user}"]
"#;

pub fn fake_adapter() -> Adapter {
    parse_adapter("fake.toml", FAKE_ADAPTER).unwrap()
}

pub fn writer(root: &Path) -> Arc<StateWriter> {
    let folder = root.join("project");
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
    Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap())
}

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow};
use bongos_lanes::{LaneProfileSource as _, LaneProfiles};
use bongos_lanes_model::{EnvEdit, LaneId};
use bongos_project_profile_model::parse_profile;
use bongos_project_repo::{RepoEvent, StateWriter};
use chrono::{TimeZone as _, Utc};
use futures::channel::{mpsc, oneshot};
use futures::future::BoxFuture;
use gpui::{App, BorrowAppContext as _, Subscription, TestAppContext};

use crate::commits::{CommitProfiles, ProfileCommits, ProfileRepos, RepoMaster};
use crate::definition_files::DefinitionFiles;
use crate::lane_source::ProfileLaneSource;
use crate::lane_values::{GB, MachineTokens, ProfileAt};
use crate::profiles::ProjectProfiles;
use crate::store::{STORE_DIR, Store};

pub(crate) const PROJECT: &str = "p1";

pub(crate) const LANES: &str = "schema = 1\n\n[[kind]]\nname = \"build\"\ncount = 4\n[kind.binding]\ndirs = [\"target\"]\n\
trees = [{ repo = \"app\", mode = \"persistent\" }]\n\n[[kind]]\nname = \"review\"\ncount = 1\n";

/// The profile `desk` with a build count, a flag every lane gets and a floor for the build
/// lanes' `target`.
pub(crate) fn desk(count: u32, flag: &str, floor_gb: u64) -> String {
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

pub(crate) fn files(profile: &str) -> DefinitionFiles {
    DefinitionFiles::new([
        ("lanes/lanes.toml".to_string(), LANES.to_string()),
        (
            "profiles/desk/profile.toml".to_string(),
            profile.to_string(),
        ),
    ])
}

pub(crate) fn lane(kind: &str, index: u32) -> LaneId {
    LaneId::new(kind, index)
}

pub(crate) fn set(name: &str, value: &str) -> EnvEdit {
    EnvEdit::Set {
        name: name.to_string(),
        value: value.to_string(),
    }
}

pub(crate) fn machine() -> MachineTokens {
    MachineTokens {
        home: "/home/u".to_string(),
        host: "desk-1".to_string(),
    }
}

/// The repository side of one project: its commits' files, the verified commit, the lanes' jobs
/// and the dispatcher's lane-table commit, as a test sets them.
#[derive(Default)]
pub(crate) struct FakeRepos {
    verified: Mutex<Option<String>>,
    table: Mutex<Option<String>>,
    /// The table commit of an ended run's dispatcher record.
    recorded: Mutex<Option<String>>,
    jobs: Mutex<HashMap<LaneId, Option<String>>>,
    jobs_unreadable: Mutex<bool>,
    files: Arc<Mutex<HashMap<String, DefinitionFiles>>>,
    gates: Mutex<HashMap<String, oneshot::Receiver<()>>>,
    pub(crate) reads: Arc<Mutex<Vec<String>>>,
    events: Mutex<Vec<mpsc::UnboundedSender<RepoEvent>>>,
    pub(crate) writer: Mutex<Option<Arc<StateWriter>>>,
    /// The dispatcher hosts that are alive.
    pub(crate) live_hosts: Mutex<BTreeSet<String>>,
}

impl FakeRepos {
    pub(crate) fn commit(&self, commit: &str, files: DefinitionFiles) {
        self.files.lock().unwrap().insert(commit.to_string(), files);
    }

    pub(crate) fn verify(&self, commit: &str) {
        *self.verified.lock().unwrap() = Some(commit.to_string());
    }

    pub(crate) fn adopt(&self, commit: Option<&str>) {
        *self.table.lock().unwrap() = commit.map(str::to_string);
    }

    pub(crate) fn job(&self, lane: LaneId, commit: Option<&str>) {
        self.jobs
            .lock()
            .unwrap()
            .insert(lane, commit.map(str::to_string));
    }

    /// Holds the next read of `commit` until the sender is used or dropped.
    pub(crate) fn gate(&self, commit: &str) -> oneshot::Sender<()> {
        let (sender, receiver) = oneshot::channel();
        self.gates
            .lock()
            .unwrap()
            .insert(commit.to_string(), receiver);
        sender
    }

    fn reads_of(&self, commit: &str) -> usize {
        self.reads
            .lock()
            .unwrap()
            .iter()
            .filter(|read| *read == commit)
            .count()
    }

    pub(crate) fn land(&self, commit: &str) {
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
fn profile_was_read(outcome: Result<(), Vec<bongos_lanes::Problem>>) -> bool {
    match outcome {
        Ok(()) => true,
        Err(problems) => problems
            .iter()
            .all(|problem| problem.requirement != "project profile"),
    }
}

/// A machine with nothing on it whose jobs run at once, so a check ends before a test looks.
struct Bare;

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

pub(crate) struct Harness {
    pub(crate) repos: Arc<FakeRepos>,
    pub(crate) profiles: ProjectProfiles,
    pub(crate) source: ProfileLaneSource,
    pub(crate) _home: tempfile::TempDir,
}

impl Harness {
    pub(crate) fn new(cx: &mut TestAppContext) -> Self {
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

    pub(crate) fn point_at(&self, slug: &str) {
        let at = Utc.with_ymd_and_hms(2030, 1, 2, 3, 4, 5).unwrap();
        self.profiles
            .store()
            .write_pointer(PROJECT, slug, at)
            .unwrap();
    }

    pub(crate) fn start_dispatcher(&self, cx: &mut TestAppContext) -> bool {
        let verify = cx.update(|cx| self.source.verify_dispatcher(PROJECT, cx));
        cx.run_until_parked();
        profile_was_read(futures::executor::block_on(verify))
    }

    pub(crate) fn start_job(&self, lane: &LaneId, cx: &mut TestAppContext) -> bool {
        let verify = cx.update(|cx| self.source.verify_lane(PROJECT, lane, cx));
        cx.run_until_parked();
        profile_was_read(futures::executor::block_on(verify))
    }

    /// The job values of `lane` as 48 asks for them once its `verify_lane` resolved.
    pub(crate) fn job(
        &self,
        lane: &LaneId,
        cx: &mut TestAppContext,
    ) -> (Vec<EnvEdit>, Option<u64>) {
        assert!(self.start_job(lane, cx));
        (
            self.source.env(PROJECT, lane),
            self.source.floor(PROJECT, lane, "target"),
        )
    }
}

/// A dispatcher as 48's keeps its counts: the profile's count of each kind of its table, else
/// the table's; told of a change, it applies the new counts at its next job boundary.
struct FakeDispatcher {
    table: BTreeMap<String, u32>,
    applied: RefCell<BTreeMap<String, u32>>,
    told: Rc<Cell<u32>>,
    _changed: Subscription,
}

impl FakeDispatcher {
    fn start(cx: &mut TestAppContext) -> Self {
        let told = Rc::new(Cell::new(0));
        let changed = cx.update(|cx| {
            let told = told.clone();
            cx.observe_global::<LaneProfiles>(move |_| told.set(told.get() + 1))
        });
        let table = BTreeMap::from([("build".to_string(), 4), ("review".to_string(), 1)]);
        let dispatcher = Self {
            table,
            applied: RefCell::default(),
            told,
            _changed: changed,
        };
        *dispatcher.applied.borrow_mut() = cx.update(|cx| dispatcher.effective(cx));
        dispatcher
    }

    fn effective(&self, cx: &App) -> BTreeMap<String, u32> {
        let source = LaneProfiles::source(cx);
        self.table
            .iter()
            .map(|(kind, count)| {
                let profile = source
                    .as_ref()
                    .and_then(|source| source.count(PROJECT, kind));
                (kind.clone(), profile.unwrap_or(*count))
            })
            .collect()
    }

    /// A lane finished its job: counts told of since are applied now.
    fn job_boundary(&self, cx: &mut TestAppContext) {
        if self.told.replace(0) > 0 {
            *self.applied.borrow_mut() = cx.update(|cx| self.effective(cx));
        }
    }

    fn build(&self) -> u32 {
        self.applied.borrow()["build"]
    }
}

#[gpui::test]
async fn with_no_pointer_every_method_answers_as_no_profile(cx: &mut TestAppContext) {
    let harness = Harness::new(cx);
    harness.repos.commit("c1", files(&desk(2, "on", 25)));
    harness.repos.verify("c1");
    harness.repos.job(lane("build", 1), Some("c1"));

    let check = |harness: &Harness, cx: &mut TestAppContext| {
        let source = &harness.source;
        let build = lane("build", 1);
        assert!(harness.start_dispatcher(cx));
        assert!(harness.start_job(&build, cx));
        assert_eq!(source.name(PROJECT), None);
        assert_eq!(source.count(PROJECT, "build"), None);
        assert_eq!(source.location(PROJECT, &build, "target"), None);
        assert_eq!(source.worktree_root(PROJECT, "app"), None);
        assert_eq!(source.env(PROJECT, &build), []);
        assert_eq!(source.floor(PROJECT, &build, "target"), None);
        // A dispatcher in a fresh home runs on the lane table's own counts and jobs.
        let dispatcher = FakeDispatcher::start(cx);
        dispatcher.job_boundary(cx);
        assert_eq!(dispatcher.build(), 4);
    };

    // A fresh home: no pointer. Nothing is read from the repository.
    check(&harness, cx);
    assert_eq!(harness.repos.reads.lock().unwrap().len(), 0);

    // A pointer naming a slug master lacks answers the same.
    harness.point_at("laptop");
    check(&harness, cx);
    assert_eq!(harness.profiles.active(PROJECT), None);
}

#[gpui::test]
async fn a_landed_count_reaches_count_at_once_and_the_dispatcher_at_its_next_job(
    cx: &mut TestAppContext,
) {
    let harness = Harness::new(cx);
    let repos = &harness.repos;
    let source = &harness.source;
    repos.commit("c1", files(&desk(2, "one", 25)));
    repos.verify("c1");
    harness.point_at("desk");
    assert!(harness.start_dispatcher(cx));
    repos.adopt(Some("c1"));
    let dispatcher = FakeDispatcher::start(cx);
    assert_eq!(dispatcher.build(), 2);
    assert_eq!(source.name(PROJECT).as_deref(), Some("Desk"));

    // A change of the count lands and the dispatcher adopts its lane table.
    repos.commit("c2", files(&desk(3, "two", 25)));
    repos.adopt(Some("c2"));
    repos.land("c2");
    cx.run_until_parked();
    assert_eq!(source.count(PROJECT, "build"), Some(3));
    assert_eq!(source.count(PROJECT, "review"), None);
    // The running dispatcher was told; it applies the count at its next job boundary, with no
    // restart.
    assert_eq!(dispatcher.build(), 2);
    dispatcher.job_boundary(cx);
    assert_eq!(dispatcher.build(), 3);
    // A lane with no job reads the new master.
    assert_eq!(
        source.env(PROJECT, &lane("build", 9))[0],
        set("FLAG", "two")
    );

    // A count lands but the dispatcher keeps its lane table: the count does not move, and the
    // dispatcher is not told.
    repos.commit("c3", files(&desk(5, "three", 25)));
    repos.land("c3");
    cx.run_until_parked();
    assert_eq!(source.count(PROJECT, "build"), Some(3));
    dispatcher.job_boundary(cx);
    assert_eq!(dispatcher.build(), 3);
    // It adopts it: the count moves with it.
    repos.adopt(Some("c3"));
    assert_eq!(source.count(PROJECT, "build"), Some(5));
    assert_eq!(repos.reads_of("c3"), 1);

    // While a newly adopted commit is still being read, counts keep the commit they were read
    // at, and move once it is read.
    repos.commit("c4", files(&desk(6, "four", 25)));
    let gate = repos.gate("c4");
    repos.adopt(Some("c4"));
    repos.land("c4");
    cx.run_until_parked();
    assert_eq!(source.count(PROJECT, "build"), Some(5));
    gate.send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(source.count(PROJECT, "build"), Some(6));
    dispatcher.job_boundary(cx);
    assert_eq!(dispatcher.build(), 6);

    // An adopted commit that cannot be read gives no count rather than another commit's.
    repos.adopt(Some("c5"));
    repos.land("c5");
    cx.run_until_parked();
    assert_eq!(source.count(PROJECT, "build"), None);
}

#[gpui::test]
async fn a_lane_pinned_to_an_older_commit_keeps_that_commits_values(cx: &mut TestAppContext) {
    let harness = Harness::new(cx);
    let repos = &harness.repos;
    repos.commit("c1", files(&desk(2, "old", 20)));
    repos.commit("c2", files(&desk(2, "new", 30)));
    repos.verify("c2");
    harness.point_at("desk");
    assert!(harness.start_dispatcher(cx));

    let held = lane("build", 1);
    let canary = lane("build", 2);
    let idle = lane("build", 3);
    repos.job(held.clone(), Some("c1"));
    repos.job(canary.clone(), Some("c2"));
    for _ in 0..3 {
        let (env, floor) = harness.job(&held, cx);
        assert_eq!(env[0], set("FLAG", "old"));
        assert_eq!(floor, Some(20 * GB));
        let (env, floor) = harness.job(&canary, cx);
        assert_eq!(env[0], set("FLAG", "new"));
        assert_eq!(floor, Some(30 * GB));
        let (env, floor) = harness.job(&idle, cx);
        assert_eq!(env[0], set("FLAG", "new"));
        assert_eq!(floor, Some(30 * GB));
    }
    // Each commit was read and parsed once.
    assert_eq!(repos.reads_of("c1"), 1);
    assert_eq!(repos.reads_of("c2"), 1);

    // When the lanes' state cannot be read no lane gets values.
    *repos.jobs_unreadable.lock().unwrap() = true;
    assert_eq!(harness.source.env(PROJECT, &canary), []);
    assert_eq!(harness.source.floor(PROJECT, &canary, "target"), None);
}

#[gpui::test]
async fn a_lane_waits_while_its_profile_cannot_be_read(cx: &mut TestAppContext) {
    let harness = Harness::new(cx);
    let repos = &harness.repos;
    let source = &harness.source;
    repos.commit("c1", files(&desk(2, "one", 20)));
    repos.verify("c1");
    harness.point_at("desk");
    assert!(harness.start_dispatcher(cx));

    // A job pinned to a commit that cannot be read: the lane's check fails, so the job is not
    // started with no values, and it never gets master's.
    let broken = lane("build", 4);
    repos.job(broken.clone(), Some("c9"));
    let verify = cx.update(|cx| source.verify_lane(PROJECT, &broken, cx));
    cx.run_until_parked();
    let problems = futures::executor::block_on(verify).unwrap_err();
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].requirement, "project profile");
    assert_eq!(
        problems[0].message,
        "the profile at commit c9 cannot be read"
    );
    assert!(problems[0].hint.is_some());
    assert_eq!(source.env(PROJECT, &broken), []);
    assert_eq!(source.floor(PROJECT, &broken, "target"), None);

    // The failure is not kept: once the commit can be read the next check passes and the job
    // gets its values.
    repos.commit("c9", files(&desk(2, "nine", 40)));
    let (env, floor) = harness.job(&broken, cx);
    assert_eq!(env[0], set("FLAG", "nine"));
    assert_eq!(floor, Some(40 * GB));
    assert_eq!(repos.reads_of("c9"), 2);

    // The lanes' state cannot be read: the check fails, and passes again once it can be read.
    *repos.jobs_unreadable.lock().unwrap() = true;
    let verify = cx.update(|cx| source.verify_lane(PROJECT, &broken, cx));
    cx.run_until_parked();
    let problems = futures::executor::block_on(verify).unwrap_err();
    assert_eq!(problems[0].requirement, "project profile");
    assert!(!harness.start_job(&broken, cx));
    *repos.jobs_unreadable.lock().unwrap() = false;
    assert!(harness.start_job(&broken, cx));

    // With no verified commit there is nothing to read: a lane with no job does not wait.
    *repos.verified.lock().unwrap() = None;
    assert!(harness.start_job(&lane("build", 7), cx));
}

#[gpui::test]
async fn eviction_keeps_the_commits_lanes_are_pinned_to(cx: &mut TestAppContext) {
    let harness = Harness::new(cx);
    let repos = &harness.repos;
    repos.commit("c0", files(&desk(2, "zero", 20)));
    repos.commit("master", files(&desk(2, "master", 30)));
    repos.verify("master");
    harness.point_at("desk");
    assert!(harness.start_dispatcher(cx));

    let held = lane("build", 1);
    let busy = lane("build", 2);
    repos.job(held.clone(), Some("c0"));
    assert!(harness.start_job(&held, cx));
    // Another lane runs more jobs, each on a new commit, than the cache keeps.
    let churn = crate::commits::KEPT_COMMITS + 8;
    for index in 0..churn {
        let commit = format!("n{index}");
        repos.commit(&commit, files(&desk(2, &commit, 25)));
        repos.job(busy.clone(), Some(&commit));
        assert!(harness.start_job(&busy, cx));
    }
    // The held lane's commit was kept: its values answer with no new read.
    assert_eq!(harness.source.env(PROJECT, &held)[0], set("FLAG", "zero"));
    assert!(harness.start_job(&held, cx));
    assert_eq!(repos.reads_of("c0"), 1);
    // A commit no lane is pinned to any more was dropped, and is read again when asked for.
    repos.job(busy.clone(), Some("n0"));
    assert!(harness.start_job(&busy, cx));
    assert_eq!(repos.reads_of("n0"), 2);
}

#[gpui::test]
async fn the_dispatcher_reads_an_ended_runs_table_commit(cx: &mut TestAppContext) {
    let harness = Harness::new(cx);
    let repos = &harness.repos;
    repos.commit("c1", files(&desk(2, "one", 20)));
    repos.commit("c0", files(&desk(7, "zero", 20)));
    repos.verify("c1");
    *repos.recorded.lock().unwrap() = Some("c0".to_string());
    harness.point_at("desk");
    assert!(harness.start_dispatcher(cx));
    assert_eq!(repos.reads_of("c0"), 1);
    // Counts of an ended run still come from master.
    assert_eq!(harness.source.count(PROJECT, "build"), Some(2));
    // A new run adopting that commit finds it read.
    repos.adopt(Some("c0"));
    assert_eq!(harness.source.count(PROJECT, "build"), Some(7));
    assert_eq!(repos.reads_of("c0"), 1);
}

fn parsed(text: &str) -> bongos_project_profile_model::Profile {
    parse_profile("profiles/desk/profile.toml", text).unwrap()
}

const MERGED: &str = r#"schema = 1
name = "Desk"

[values]
jobs = 4

[lanes.build]
[[lanes.build.lane]]
match = "build-{lane_index}"
[lanes.build.lane.env]
BUILD_PARALLELISM = "{value.jobs}"
C = "binding"

[[variable]]
scope = "all"
name = "A"
value = "all"

[[variable]]
scope = "all"
name = "B"
value = "all"

[[variable]]
scope = "all"
name = "PATH"
path_add = ["{home}/bin", "/opt/{profile}/bin"]

[[variable]]
scope = "all"
name = "GONE"
value = "x"

[[variable]]
scope = "kind:build"
name = "B"
value = "kind"

[[variable]]
scope = "kind:build"
name = "C"
value = "kind"

[[variable]]
scope = "kind:build"
name = "GONE"
unset = true

[[variable]]
scope = "kind:review"
name = "R"
value = "review"

[[variable]]
scope = "lane:build-1"
name = "D"
value = "exact"

[[variable]]
scope = "lane:build-{lane_index}"
name = "C"
value = "pattern"

[[variable]]
scope = "lane:build-{lane_index}"
name = "D"
value = "{lane} {lane_index} {project} {host}"

[[variable]]
scope = "lane:build-2"
name = "E"
value = "two"

[[variable]]
scope = "timer:nightly"
name = "T"
value = "timer"
"#;

#[test]
fn env_merges_all_kind_and_lane_scopes_by_name() {
    let profile = parsed(MERGED);
    let values = ProfileAt {
        profile: &profile,
        slug: "desk",
        kinds: None,
    };
    let project = "0123456789abcdef-rest";
    assert_eq!(
        values.env(project, &lane("build", 1), &machine()),
        [
            set("A", "all"),
            set("B", "kind"),
            EnvEdit::PrependPath {
                dirs: vec![PathBuf::from("/home/u/bin"), PathBuf::from("/opt/desk/bin")],
            },
            EnvEdit::Unset {
                name: "GONE".to_string()
            },
            set("C", "pattern"),
            set("BUILD_PARALLELISM", "4"),
            set("D", "exact"),
        ]
    );
    assert_eq!(
        values.env(project, &lane("build", 2), &machine())[6..],
        [set("D", "build-2 2 0123456789ab desk-1"), set("E", "two")]
    );
    // Another kind gets the all scope and its own kind's variables only.
    assert_eq!(
        values.env(project, &lane("review", 1), &machine()),
        [
            set("A", "all"),
            set("B", "all"),
            EnvEdit::PrependPath {
                dirs: vec![PathBuf::from("/home/u/bin"), PathBuf::from("/opt/desk/bin")],
            },
            set("GONE", "x"),
            set("R", "review"),
        ]
    );
}

#[test]
fn floors_are_bytes_from_the_lane_and_its_drive() {
    let profile = parsed(&desk(2, "on", 25));
    let values = ProfileAt {
        profile: &profile,
        slug: "desk",
        kinds: None,
    };
    let build = lane("build", 1);
    assert_eq!(values.floor(&build, "target"), Some(25_000_000_000));
    // A base location takes its dir's floor.
    assert_eq!(values.floor(&build, "target-base"), Some(25 * GB));
    // A tree on the lane's drive with no floor of its own keeps the drive's.
    assert_eq!(values.floor(&build, "tree:app"), Some(10 * GB));
    // A tree's floor is named by its repository, for the tree and its base.
    let trees = parsed(&desk(2, "on", 25).replace(
        "floors_gb = { target = 25 }",
        "floors_gb = { target = 25, app = 30 }",
    ));
    let tree_values = ProfileAt {
        profile: &trees,
        slug: "desk",
        kinds: None,
    };
    assert_eq!(tree_values.floor(&build, "tree:app"), Some(30 * GB));
    assert_eq!(tree_values.floor(&build, "tree:app:base"), Some(30 * GB));
    assert_eq!(values.floor(&build, "scratch"), None);
    assert_eq!(values.floor(&lane("review", 1), "target"), None);
    let low = parsed(&desk(2, "on", 5));
    let values = ProfileAt {
        profile: &low,
        slug: "desk",
        kinds: None,
    };
    assert_eq!(values.floor(&build, "target"), Some(10 * GB));
}

#[test]
fn a_stale_kind_is_ignored_and_a_secret_stays_unresolved() {
    let text = desk(2, "on", 25)
        + r#"
[lanes.old]
count = 3
[[lanes.old.lane]]
match = "old-{lane_index}"
floors_gb = { target = 50 }

[[variable]]
scope = "kind:old"
name = "OLD"
value = "1"

[[variable]]
scope = "all"
name = "API_TOKEN"
secret = "API_TOKEN"

[[variable]]
scope = "all"
name = "SHARED"
value = "plain"

[[variable]]
scope = "lane:build-1"
name = "SHARED"
secret = "API_TOKEN"

[secrets.API_TOKEN]
from = ["env"]
"#;
    let at = CommitProfiles::from_files(&files(&text));
    assert_eq!(
        at.kinds
            .as_ref()
            .map(|kinds| kinds.iter().cloned().collect::<Vec<_>>()),
        Some(vec!["build".to_string(), "review".to_string()])
    );
    let profile = at.profiles["desk"].clone();
    let values = ProfileAt {
        profile: &profile,
        slug: "desk",
        kinds: at.kinds.as_ref(),
    };
    // `old` is not in the lane table of the same commit: its entries are ignored.
    assert_eq!(values.count("old"), None);
    assert_eq!(values.count("build"), Some(2));
    let old = lane("old", 1);
    assert_eq!(values.floor(&old, "target"), None);
    assert_eq!(
        values.env("p", &old, &machine()),
        [set("FLAG", "on"), set("SHARED", "plain")]
    );
    // A secret-backed variable sets nothing, and hides what an earlier scope set.
    let env = values.env("p", &lane("build", 1), &machine());
    assert_eq!(env, [set("FLAG", "on"), set("BUILD_PARALLELISM", "4")]);
    let env = values.env("p", &lane("build", 2), &machine());
    assert_eq!(
        env,
        [
            set("FLAG", "on"),
            set("SHARED", "plain"),
            set("BUILD_PARALLELISM", "4")
        ]
    );
}

#[gpui::test]
async fn a_stale_kind_is_ignored_by_the_source(cx: &mut TestAppContext) {
    let harness = Harness::new(cx);
    let text = desk(2, "on", 25) + "\n[lanes.old]\ncount = 3\n";
    harness.repos.commit("c1", files(&text));
    harness.repos.verify("c1");
    harness.point_at("desk");
    assert!(harness.start_dispatcher(cx));
    assert_eq!(harness.source.count(PROJECT, "build"), Some(2));
    assert_eq!(harness.source.count(PROJECT, "old"), None);
    assert_eq!(
        harness.source.counts(PROJECT),
        BTreeMap::from([("build".to_string(), 2)])
    );
}

/// `desk` with worktree roots, a pool, a timer and settings, as master's commit gives them.
fn rooted(root: &str, size: u32, floor: u32, at: &str) -> String {
    let mut text = desk(2, "on", 25);
    text.push_str(
        r#"
[locations]
worktrees = { path = "@ROOT@" }
"worktrees.web" = { path = "{home}/web/{slug}" }

[pools.compile]
size = @SIZE@
guard = { free_memory_gb = @FLOOR@ }

[timers.nightly]
at = ["@AT@"]
catch_up = false

[settings]
"repository.snapshot_interval_minutes" = @SIZE@
"approval.required" = false
"#,
    );
    text.replace("@ROOT@", root)
        .replace("@SIZE@", &size.to_string())
        .replace("@FLOOR@", &floor.to_string())
        .replace("@AT@", at)
}

#[gpui::test]
async fn the_worktree_root_expands_every_token_but_repo_and_slug_and_follows_master(
    cx: &mut TestAppContext,
) {
    let harness = Harness::new(cx);
    let repos = &harness.repos;
    let source = &harness.source;
    repos.commit(
        "c1",
        files(&rooted("{drive.fast}/trees/{repo}/{slug}", 2, 3, "04:30")),
    );
    repos.verify("c1");
    harness.point_at("desk");
    assert!(harness.start_dispatcher(cx));
    assert_eq!(
        source.worktree_root(PROJECT, "app").as_deref(),
        Some("/home/u/fast/trees/{repo}/{slug}")
    );
    // A repository's own root wins over the default one.
    assert_eq!(
        source.worktree_root(PROJECT, "web").as_deref(),
        Some("/home/u/web/{slug}")
    );

    // A landed root answers at once, with no stop: a lane's old commit does not matter.
    repos.job(lane("build", 1), Some("c1"));
    repos.commit("c2", files(&rooted("{home}/other/{repo}", 2, 3, "04:30")));
    repos.land("c2");
    cx.run_until_parked();
    assert_eq!(
        source.worktree_root(PROJECT, "app").as_deref(),
        Some("/home/u/other/{repo}")
    );

    // A root with an unknown token is ignored.
    repos.commit("c3", files(&rooted("{nope}/{repo}", 2, 3, "04:30")));
    repos.land("c3");
    cx.run_until_parked();
    assert_eq!(source.worktree_root(PROJECT, "app"), None);
}

#[gpui::test]
async fn pool_sizes_guards_and_schedules_follow_masters_commit(cx: &mut TestAppContext) {
    let harness = Harness::new(cx);
    let repos = &harness.repos;
    repos.commit("c1", files(&rooted("/r/{repo}", 2, 3, "04:30")));
    repos.verify("c1");
    harness.point_at("desk");
    assert!(harness.start_dispatcher(cx));
    let pools = cx
        .update(|cx| bongos_pools::PoolsProfiles::get(cx))
        .expect("the pool source is registered");
    assert_eq!(pools.name(PROJECT).as_deref(), Some("Desk"));
    assert_eq!(pools.pool_size(PROJECT, "compile"), Some(2));
    assert_eq!(pools.pool_size(PROJECT, "other"), None);
    let guard = pools.guard(PROJECT, "compile").unwrap();
    assert_eq!((guard.figure, guard.path), (3.0, None));
    let schedule = pools.schedule(PROJECT, "nightly").unwrap();
    assert_eq!(schedule.catch_up, Some(false));
    assert!(pools.schedule(PROJECT, "missing").is_none());
    assert!(
        pools
            .hook_script(PROJECT, &lane("build", 1), "before_job")
            .is_none()
    );
    assert!(pools.trigger_env(PROJECT, "nightly").is_empty());

    repos.commit("c2", files(&rooted("/r/{repo}", 5, 8, "05:00")));
    repos.land("c2");
    cx.run_until_parked();
    assert_eq!(pools.pool_size(PROJECT, "compile"), Some(5));
    assert_eq!(pools.guard(PROJECT, "compile").unwrap().figure, 8.0);
    assert_ne!(pools.schedule(PROJECT, "nightly"), Some(schedule));
}

#[gpui::test]
async fn setting_overrides_answer_only_overridable_keys(cx: &mut TestAppContext) {
    use bongos_project_repo::ProjectValueOverride as _;

    let harness = Harness::new(cx);
    harness
        .repos
        .commit("c1", files(&rooted("/r/{repo}", 7, 3, "04:30")));
    harness.repos.verify("c1");
    let settings = crate::pool_source::ProfileSettings::new(harness.source.clone());
    let snapshot = "repository.snapshot_interval_minutes";

    // No pointer: nothing is answered.
    assert_eq!(settings.value(PROJECT, snapshot), None);
    harness.point_at("desk");
    assert!(harness.start_dispatcher(cx));
    assert_eq!(
        settings.value(PROJECT, snapshot),
        Some(toml::Value::Integer(7))
    );
    // The profile file names `[approval]`-like keys, which are never answered.
    assert_eq!(settings.value(PROJECT, "approval.required"), None);
    assert_eq!(settings.value(PROJECT, "approval"), None);
    assert_eq!(settings.value(PROJECT, "repository.unknown"), None);

    harness
        .repos
        .commit("c2", files(&rooted("/r/{repo}", 9, 3, "04:30")));
    harness.repos.land("c2");
    cx.run_until_parked();
    assert_eq!(
        settings.value(PROJECT, snapshot),
        Some(toml::Value::Integer(9))
    );
}

#[gpui::test]
async fn a_project_with_no_profile_answers_nothing_from_the_pool_and_value_seams(
    cx: &mut TestAppContext,
) {
    let harness = Harness::new(cx);
    harness
        .repos
        .commit("c1", files(&rooted("/r/{repo}", 2, 3, "04:30")));
    harness.repos.verify("c1");
    let pools = cx
        .update(|cx| bongos_pools::PoolsProfiles::get(cx))
        .unwrap();
    assert_eq!(pools.name(PROJECT), None);
    assert_eq!(pools.pool_size(PROJECT, "compile"), None);
    assert!(pools.guard(PROJECT, "compile").is_none());
    assert!(pools.schedule(PROJECT, "nightly").is_none());
    assert_eq!(harness.source.worktree_root(PROJECT, "app"), None);
    assert_eq!(harness.repos.reads_of("c1"), 0);
}

/// The profile's worktree root wins over 38's settings for a lane tree (reported as the
/// profile's layer) and for a hand-started tree through 48's registered resolver.
#[gpui::test]
async fn a_profile_worktree_root_wins_over_the_settings_and_reports_the_profile(
    cx: &mut TestAppContext,
) {
    use bongos_lanes::{LocationInputs, RepositoryPlace, binding_of, resolve_lane};
    use bongos_work::WorktreeRootResolvers;
    use bongos_work_model::worktree_path::{Source, TemplateLayer};
    use settings::SettingsStore;

    let harness = Harness::new(cx);
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        bongos_lanes::init(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.lanes.get_or_insert_default().enabled = Some(true);
            });
        });
    });
    let hand_start =
        |cx: &mut TestAppContext| cx.update(|cx| WorktreeRootResolvers::root(PROJECT, "app", cx));

    // No profile: nothing from the profile layer.
    assert_eq!(hand_start(cx), None);

    harness
        .repos
        .commit("c1", files(&rooted("/fast/{repo}/{slug}", 2, 3, "04:30")));
    harness.repos.verify("c1");
    harness.point_at("desk");
    assert!(harness.start_dispatcher(cx));
    assert_eq!(
        hand_start(cx),
        Some((
            "/fast/{repo}/{slug}".to_string(),
            Source::Profile {
                name: "Desk".to_string()
            }
        ))
    );

    // A lane tree: the profile's root beats the user's settings template.
    let table = bongos_lanes_model::parse(LANES).unwrap();
    let inputs = LocationInputs {
        project_id: PROJECT.to_string(),
        project_folder: PathBuf::from("/w/project"),
        project_repository: Some(PathBuf::from("/w/project/repository")),
        home: PathBuf::from("/w/home"),
        central: PathBuf::from("/w/data/worktrees"),
        repositories: vec![RepositoryPlace {
            name: "app".to_string(),
            path: PathBuf::from("/w/src/app"),
            template: Some(("/settings/{repo}/{slug}".to_string(), TemplateLayer::Own)),
        }],
    };
    let build = lane("build", 1);
    let locations = resolve_lane(
        &inputs,
        &table.locations,
        binding_of(&table, &build),
        &build,
        Some(&harness.source),
    )
    .unwrap();
    let tree = locations.get("tree:app").unwrap();
    assert!(tree.path.starts_with("/fast/app"), "{:?}", tree.path);
    assert_eq!(
        tree.layer.source(),
        Some(Source::Profile {
            name: "Desk".to_string()
        })
    );
}

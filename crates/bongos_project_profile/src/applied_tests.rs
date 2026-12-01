use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::Result;
use bongos_lanes::{
    DispatcherRecord, JobCommit, JobDefinitionPolicy, LANE_PREFIX, LANES_NAMESPACE,
    LaneProfileSource as _, WriterParticipant, put_dispatcher, put_lane, read_state,
};
use bongos_lanes_model::{Author, LaneId, LaneRecord, LaneState};
use bongos_project_repo::{
    Location, StateApplyHooks, StateEvent, StateExporter as _, StateStore, StateTx, StateWriter,
};
use gpui::TestAppContext;

use crate::applied::{AppliedRows, read_rows};
use crate::commits::{ProfileCommits, ProfileRepos as _, RepoMaster};
use crate::exporter::{KV_NAMESPACE, ProfileExporter};
use crate::lane_source::ProfileLaneSource;
use crate::lane_source_tests::{Harness, PROJECT, files, lane, machine, set};
use crate::lane_values::GB;
use crate::profiles::ProjectProfiles;
use crate::store::{STORE_DIR, Store};

/// A profile whose build lanes keep `target` at `target` and their `app` tree on the drive
/// `fast`, mounted at `mount`; `extra` is appended.
fn placed(mount: &str, target: &str, count: u32, extra: &str) -> String {
    r#"schema = 1
name = "Desk"

[drives.fast]
mount = "@MOUNT@"

[locations]
repository = { path = "{home}/src/project" }

[lanes.build]
count = @COUNT@
[[lanes.build.lane]]
match = "build-{lane_index}"
dirs = { target = { path = "@TARGET@" } }
trees = { app = { path = "{drive.fast}/lanes/{lane}/app" } }
floors_gb = { target = 20 }
[lanes.build.lane.env]
ROLE = "any"
@EXTRA@"#
        .replace("@MOUNT@", mount)
        .replace("@TARGET@", target)
        .replace("@COUNT@", &count.to_string())
        .replace("@EXTRA@", extra)
}

/// The lane source of a process that holds the project's writer, over a state store in a
/// temporary folder.
struct Writer {
    harness: Harness,
    writer: Arc<StateWriter>,
    participant: Rc<dyn WriterParticipant>,
    _root: tempfile::TempDir,
}

impl Writer {
    fn new(cx: &mut TestAppContext) -> Self {
        let harness = Harness::new(cx);
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("project");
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
        let writer = Arc::new(
            StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap(),
        );
        *harness.repos.writer.lock().unwrap() = Some(writer.clone());
        let participant = harness.source.participant();
        Self {
            harness,
            writer,
            participant,
            _root: root,
        }
    }

    fn source(&self) -> &ProfileLaneSource {
        &self.harness.source
    }

    /// This process becomes the project's writer.
    fn start(&self, cx: &mut TestAppContext) {
        cx.update(|cx| self.participant.started(PROJECT, cx));
        cx.run_until_parked();
    }

    fn transact(&self, cx: &mut TestAppContext, f: impl FnOnce(&mut StateTx) -> Result<()>) {
        self.writer.transact(f).unwrap();
        cx.run_until_parked();
    }

    fn set_lane(&self, lane: &LaneId, state: LaneState, cx: &mut TestAppContext) {
        self.transact(cx, |tx| put_lane(tx, &LaneRecord::new(lane, state)));
    }

    fn location(&self, lane: &LaneId, name: &str) -> Option<PathBuf> {
        self.source().location(PROJECT, lane, name)
    }

    fn stored(&self) -> AppliedRows {
        self.writer.read(read_rows).unwrap()
    }

    fn lanes(&self) -> Vec<LaneId> {
        self.writer
            .read(read_state)
            .unwrap()
            .lanes
            .into_keys()
            .collect()
    }
}

fn path(text: &str) -> Option<PathBuf> {
    Some(PathBuf::from(text))
}

fn dispatcher(host: &str) -> DispatcherRecord {
    DispatcherRecord {
        run_id: "run-dispatcher".to_string(),
        host: host.to_string(),
        started: "2030-01-02T03:04:05Z".to_string(),
        by: Author::Person("kim".to_string()),
        bound: None,
        unattended: None,
        definition_commit: None,
        table_commit: None,
        table_wait: None,
        stopped_by: None,
        ended: None,
    }
}

#[gpui::test]
async fn a_landed_target_moves_only_once_the_lane_is_stopped(cx: &mut TestAppContext) {
    let w = Writer::new(cx);
    let repos = &w.harness.repos;
    let source = w.source();
    repos.commit(
        "c1",
        files(&placed("{home}/fast", "/old/{lane}/target", 2, "")),
    );
    repos.verify("c1");
    w.harness.point_at("desk");
    let build = lane("build", 1);
    let spare = lane("build", 2);
    w.start(cx);
    assert_eq!(w.location(&build, "target"), path("/old/build-1/target"));
    assert_eq!(
        w.location(&build, "tree:app"),
        path("/home/u/fast/lanes/build-1/app")
    );
    // A name the row lacks uses 48's location.
    assert_eq!(w.location(&build, "scratch"), None);
    assert_eq!(
        source.waiting_for_stop(PROJECT, &build),
        Vec::<String>::new()
    );
    w.set_lane(&build, LaneState::Running, cx);

    repos.commit(
        "c2",
        files(&placed("{home}/fast", "/new/{lane}/target", 2, "")),
    );
    repos.land("c2");
    cx.run_until_parked();
    // The running lane keeps its target and says what moves when it stops.
    assert_eq!(w.location(&build, "target"), path("/old/build-1/target"));
    assert_eq!(
        source.waiting_for_stop(PROJECT, &build),
        ["waiting for stop: target moves to /new/build-1/target"]
    );
    // A lane with no record gets master's at once.
    assert_eq!(w.location(&spare, "target"), path("/new/build-2/target"));
    assert_eq!(w.stored().lanes[&spare].commit, "c2");
    assert_eq!(
        source.waiting_for_stop(PROJECT, &spare),
        Vec::<String>::new()
    );

    // Only a stop moves it: a lane between jobs keeps its tree too.
    w.set_lane(&build, LaneState::Idle, cx);
    assert_eq!(w.location(&build, "target"), path("/old/build-1/target"));
    w.set_lane(&build, LaneState::Stopped, cx);
    assert_eq!(w.location(&build, "target"), path("/new/build-1/target"));
    assert_eq!(w.stored().lanes[&build].commit, "c2");
    assert_eq!(
        source.waiting_for_stop(PROJECT, &build),
        Vec::<String>::new()
    );
}

#[gpui::test]
async fn a_drive_mount_change_waits_until_no_lane_runs_and_no_dispatcher_lives(
    cx: &mut TestAppContext,
) {
    let w = Writer::new(cx);
    let repos = &w.harness.repos;
    let source = w.source();
    repos.commit("c1", files(&placed("{home}/fast", "/t/{lane}", 2, "")));
    repos.verify("c1");
    w.harness.point_at("desk");
    let build = lane("build", 1);
    w.set_lane(&build, LaneState::Running, cx);
    w.start(cx);
    // Not even a first project row is written while a lane runs.
    assert_eq!(source.applied_project(PROJECT), None);
    w.set_lane(&build, LaneState::Stopped, cx);
    let applied = source.applied_project(PROJECT).unwrap();
    assert_eq!(applied.slug, "desk");
    assert_eq!(applied.drives["fast"], "/home/u/fast");
    assert_eq!(applied.repository.as_deref(), Some("/home/u/src/project"));

    w.set_lane(&build, LaneState::Running, cx);
    repos.commit("c2", files(&placed("{home}/faster", "/t/{lane}", 2, "")));
    repos.land("c2");
    cx.run_until_parked();
    let waiting = ["waiting for stop: drive fast moves to /home/u/faster"];
    for state in [LaneState::Running, LaneState::Paused, LaneState::Waiting] {
        w.set_lane(&build, state, cx);
        assert_eq!(
            source.applied_project(PROJECT).unwrap().drives["fast"],
            "/home/u/fast"
        );
        assert_eq!(source.project_waiting_for_stop(PROJECT), waiting);
    }

    // Every lane stopped, but a dispatcher still runs in a live host.
    repos
        .live_hosts
        .lock()
        .unwrap()
        .insert("window-7".to_string());
    w.transact(cx, |tx| put_dispatcher(tx, &dispatcher("window-7")));
    w.set_lane(&build, LaneState::Stopped, cx);
    assert_eq!(
        source.applied_project(PROJECT).unwrap().drives["fast"],
        "/home/u/fast"
    );
    // The stopped lane itself moved.
    assert_eq!(
        w.location(&build, "tree:app"),
        path("/home/u/faster/lanes/build-1/app")
    );

    // Its host is gone: the next change moves the project row.
    repos.live_hosts.lock().unwrap().clear();
    w.set_lane(&build, LaneState::Stopped, cx);
    let applied = source.applied_project(PROJECT).unwrap();
    assert_eq!(applied.drives["fast"], "/home/u/faster");
    assert_eq!(applied.commit, "c2");
    assert_eq!(
        source.project_waiting_for_stop(PROJECT),
        Vec::<String>::new()
    );
}

/// A rollout that keeps the dispatcher's lane table on `hold` while set.
#[derive(Default)]
struct Holding {
    hold: RefCell<Option<String>>,
}

impl JobDefinitionPolicy for Holding {
    fn commit_for_job(&self, lane: Option<&LaneId>, master: &str) -> JobCommit {
        match (lane, self.hold.borrow().as_ref()) {
            (None, Some(held)) => JobCommit::Use(held.clone()),
            _ => JobCommit::Use(master.to_string()),
        }
    }
}

/// One dispatcher pass: adopts the lane table the policy names and creates every lane its
/// count asks for that has no record yet. Answers the lanes it created.
fn pass(w: &Writer, policy: &Holding, cx: &mut TestAppContext) -> Vec<LaneId> {
    let master = w.harness.repos.verified_commit(PROJECT).unwrap();
    let JobCommit::Use(table) = policy.commit_for_job(None, &master) else {
        panic!("the policy holds the table on a commit");
    };
    w.harness.repos.adopt(Some(&table));
    assert!(w.harness.start_dispatcher(cx));
    let count = w.source().count(PROJECT, "build").unwrap();
    let existing = w.lanes();
    let mut created = Vec::new();
    for index in 1..=count {
        let id = lane("build", index);
        if !existing.contains(&id) {
            w.set_lane(&id, LaneState::Idle, cx);
            created.push(id);
        }
    }
    created
}

#[gpui::test]
async fn a_count_raise_and_its_binding_arrive_together_when_the_dispatcher_adopts_them(
    cx: &mut TestAppContext,
) {
    let w = Writer::new(cx);
    let repos = &w.harness.repos;
    let policy = Holding::default();
    repos.commit("c1", files(&placed("{home}/fast", "/t/{lane}", 2, "")));
    repos.verify("c1");
    w.harness.point_at("desk");
    w.start(cx);
    assert_eq!(pass(&w, &policy, cx), [lane("build", 1), lane("build", 2)]);

    let third = r#"
[[lanes.build.lane]]
match = "build-3"
dirs = { target = { path = "/three/target" } }
floors_gb = { target = 40 }
[lanes.build.lane.env]
ROLE = "three"
"#;
    repos.commit("c2", files(&placed("{home}/fast", "/t/{lane}", 3, third)));
    *policy.hold.borrow_mut() = Some("c1".to_string());
    repos.land("c2");
    cx.run_until_parked();
    // Held on the old table: no build-3.
    assert_eq!(pass(&w, &policy, cx), Vec::<LaneId>::new());
    assert_eq!(w.source().count(PROJECT, "build"), Some(2));
    assert!(!w.lanes().contains(&lane("build", 3)));

    // The dispatcher adopts the new commit: build-3 is created.
    *policy.hold.borrow_mut() = None;
    assert_eq!(pass(&w, &policy, cx), [lane("build", 3)]);
    let build3 = lane("build", 3);
    let JobCommit::Use(commit) = policy.commit_for_job(Some(&build3), "c2") else {
        panic!("the policy uses master");
    };
    repos.job(build3.clone(), Some(&commit));
    w.set_lane(&build3, LaneState::Running, cx);
    // Its first job gets the new binding's env, floor and locations.
    let (env, floor) = w.harness.job(&build3, cx);
    assert!(env.contains(&set("ROLE", "three")), "{env:?}");
    assert_eq!(floor, Some(40 * GB));
    assert_eq!(w.location(&build3, "target"), path("/three/target"));
    // The new binding names no tree: 48's tree location is used.
    assert_eq!(w.location(&build3, "tree:app"), None);
}

#[gpui::test]
async fn with_no_active_profile_no_location_is_answered(cx: &mut TestAppContext) {
    let w = Writer::new(cx);
    let repos = &w.harness.repos;
    repos.commit("c1", files(&placed("{home}/fast", "/t/{lane}", 2, "")));
    repos.verify("c1");
    let build = lane("build", 1);
    // Rows a profile once wrote are still in run state.
    w.transact(cx, |tx| {
        tx.kv(KV_NAMESPACE).put(
            "applied/build-1",
            toml::from_str("commit = \"c0\"\nlocations = { target = \"/kept\" }").unwrap(),
        )
    });
    w.start(cx);
    assert_eq!(w.location(&build, "target"), None);
    assert_eq!(w.source().applied_lane(PROJECT, &build), None);
    assert_eq!(
        w.source().waiting_for_stop(PROJECT, &build),
        Vec::<String>::new()
    );
    // Nothing was read, and nothing written.
    assert_eq!(repos.reads.lock().unwrap().len(), 0);
    assert_eq!(w.stored().lanes.len(), 1);
    assert_eq!(w.stored().project, None);
}

#[gpui::test]
async fn a_failed_rewrite_keeps_every_row_and_the_next_change_rewrites_them_together(
    cx: &mut TestAppContext,
) {
    let w = Writer::new(cx);
    let repos = &w.harness.repos;
    repos.commit("c1", files(&placed("{home}/fast", "/old/{lane}", 2, "")));
    repos.verify("c1");
    w.harness.point_at("desk");
    let build = lane("build", 1);
    w.set_lane(&build, LaneState::Stopped, cx);
    w.start(cx);
    let before = w.stored();
    assert_eq!(before.lanes[&build].commit, "c1");
    assert_eq!(before.project.as_ref().unwrap().commit, "c1");

    // A lane record that does not read makes every rewrite fail.
    let broken = format!("{LANE_PREFIX}build-9");
    w.transact(cx, |tx| {
        tx.kv(LANES_NAMESPACE)
            .put(&broken, toml::from_str("kind = \"build\"").unwrap())
    });
    repos.commit("c2", files(&placed("{home}/faster", "/new/{lane}", 2, "")));
    repos.land("c2");
    cx.run_until_parked();
    assert_eq!(w.stored(), before);
    assert_eq!(w.location(&build, "target"), path("/old/build-1"));

    // The next lane-state change rewrites the lane rows and the project row in one transaction.
    let mut events = w.writer.subscribe();
    w.transact(cx, |tx| tx.kv(LANES_NAMESPACE).delete(&broken));
    let after = w.stored();
    assert_eq!(after.lanes[&build].commit, "c2");
    assert_eq!(after.project.as_ref().unwrap().commit, "c2");
    assert_eq!(w.location(&build, "target"), path("/new/build-1"));
    let mut rewrites = 0;
    while let Ok(event) = events.try_recv() {
        let StateEvent::Changed { namespaces, .. } = event;
        if namespaces.iter().any(|namespace| namespace == KV_NAMESPACE) {
            rewrites += 1;
        }
    }
    assert_eq!(rewrites, 1);
}

#[gpui::test]
async fn the_rows_outlive_a_restart_and_stay_out_of_a_snapshot(cx: &mut TestAppContext) {
    let w = Writer::new(cx);
    let repos = &w.harness.repos;
    repos.commit("c1", files(&placed("{home}/fast", "/old/{lane}", 2, "")));
    repos.commit("c2", files(&placed("{home}/fast", "/new/{lane}", 2, "")));
    repos.verify("c1");
    w.harness.point_at("desk");
    let build = lane("build", 1);
    w.start(cx);
    w.set_lane(&build, LaneState::Running, cx);
    assert_eq!(w.location(&build, "target"), path("/old/build-1"));

    // The writer moves away: the rows leave memory but stay in run state.
    cx.update(|cx| w.participant.drain(PROJECT, cx)).await;
    assert_eq!(w.location(&build, "target"), None);
    assert_eq!(w.stored().lanes[&build].commit, "c1");

    // A new process becomes the writer after master moved, while the lane still runs.
    repos.verify("c2");
    let (restarted, participant) = restarted(&w);
    cx.update(|cx| participant.started(PROJECT, cx));
    cx.run_until_parked();
    assert_eq!(
        restarted.location(PROJECT, &build, "target"),
        path("/old/build-1")
    );
    w.set_lane(&build, LaneState::Stopped, cx);
    assert_eq!(
        restarted.location(PROJECT, &build, "target"),
        path("/new/build-1")
    );

    // A snapshot carries none of the rows.
    let exported = w.writer.read(|read| ProfileExporter.export(read)).unwrap();
    assert!(
        exported
            .iter()
            .all(|(_, text)| !text.contains("applied") && !text.contains("/new")),
        "{exported:?}"
    );
}

/// A new process over the same repositories and pointer store, with its own commit reads.
fn restarted(w: &Writer) -> (ProfileLaneSource, Rc<dyn WriterParticipant>) {
    let repos = &w.harness.repos;
    let profiles = ProjectProfiles::new(Store::new(w.harness._home.path().join(STORE_DIR)), true);
    let commits = ProfileCommits::new(repos.clone());
    profiles.set_master(Arc::new(RepoMaster::new(commits.clone())));
    let source = ProfileLaneSource::new(profiles, commits, machine());
    let participant = source.participant();
    (source, participant)
}

#[gpui::test]
async fn a_restart_before_master_is_read_answers_a_running_lanes_stored_locations(
    cx: &mut TestAppContext,
) {
    let w = Writer::new(cx);
    let repos = &w.harness.repos;
    repos.commit("c1", files(&placed("{home}/fast", "/old/{lane}", 2, "")));
    repos.verify("c1");
    w.harness.point_at("desk");
    let build = lane("build", 1);
    w.start(cx);
    w.set_lane(&build, LaneState::Running, cx);
    cx.update(|cx| w.participant.drain(PROJECT, cx)).await;
    let before = w.stored();
    assert_eq!(before.lanes[&build].commit, "c1");

    // The new writer's master cannot be read, so no profile is active yet.
    repos.verify("unreadable");
    let (source, participant) = restarted(&w);
    cx.update(|cx| participant.started(PROJECT, cx));
    cx.run_until_parked();
    let at = |name: &str| source.location(PROJECT, &build, name);
    assert_eq!(source.name(PROJECT), None);
    assert_eq!(at("target"), path("/old/build-1"));
    assert_eq!(at("tree:app"), path("/home/u/fast/lanes/build-1/app"));
    // Without master nothing is rewritten, even once the lane stops.
    w.set_lane(&build, LaneState::Stopped, cx);
    assert_eq!(w.stored(), before);
    assert_eq!(at("target"), path("/old/build-1"));

    // Master reads again: the stopped lane moves.
    repos.commit("c2", files(&placed("{home}/fast", "/new/{lane}", 2, "")));
    repos.land("c2");
    cx.run_until_parked();
    assert_eq!(at("target"), path("/new/build-1"));
    assert_eq!(w.stored().lanes[&build].commit, "c2");
}

#[gpui::test]
async fn a_master_once_read_without_the_profile_keeps_stale_rows_from_a_running_lane(
    cx: &mut TestAppContext,
) {
    let w = Writer::new(cx);
    let repos = &w.harness.repos;
    // Master names no profile `elsewhere`, which the pointer names.
    repos.commit("c1", files(&placed("{home}/fast", "/t/{lane}", 2, "")));
    repos.verify("c1");
    w.harness.point_at("elsewhere");
    let build = lane("build", 1);
    // A row an earlier profile wrote is still in run state.
    w.transact(cx, |tx| {
        tx.kv(KV_NAMESPACE).put(
            "applied/build-1",
            toml::from_str("commit = \"c0\"\nlocations = { target = \"/stale\" }").unwrap(),
        )
    });
    w.set_lane(&build, LaneState::Running, cx);
    w.start(cx);
    assert_eq!(w.source().name(PROJECT), None);
    assert_eq!(w.location(&build, "target"), None);

    // While the next master is being read, the stale row still answers nothing.
    repos.commit("c2", files(&placed("{home}/fast", "/t/{lane}", 2, "")));
    let gate = repos.gate("c2");
    repos.land("c2");
    cx.run_until_parked();
    assert_eq!(w.location(&build, "target"), None);
    assert_eq!(w.source().applied_lane(PROJECT, &build), None);
    drop(gate);
    cx.run_until_parked();
    assert_eq!(w.location(&build, "target"), None);

    // Nor once a later master's read fails.
    repos.land("unreadable");
    cx.run_until_parked();
    assert_eq!(w.location(&build, "target"), None);
    assert_eq!(w.source().applied_lane(PROJECT, &build), None);
    assert_eq!(w.stored().lanes[&build].commit, "c0");
}

#[gpui::test]
async fn a_writer_drained_before_it_began_follows_nothing(cx: &mut TestAppContext) {
    let w = Writer::new(cx);
    let repos = &w.harness.repos;
    repos.commit("c1", files(&placed("{home}/fast", "/t/{lane}", 2, "")));
    repos.verify("c1");
    w.harness.point_at("desk");
    let build = lane("build", 1);
    w.transact(cx, |tx| {
        tx.kv(KV_NAMESPACE).put(
            "applied/build-1",
            toml::from_str("commit = \"c0\"\nlocations = { target = \"/kept\" }").unwrap(),
        )
    });
    w.set_lane(&build, LaneState::Running, cx);

    // Started and drained in one update: the deferred start finds the drain and does nothing.
    cx.update(|cx| {
        w.participant.started(PROJECT, cx);
        w.participant.drain(PROJECT, cx).detach();
    });
    cx.run_until_parked();
    // Master was never read: nothing watches the repository.
    assert_eq!(repos.reads.lock().unwrap().len(), 0);
    assert_eq!(w.source().applied_lane(PROJECT, &build), None);
    assert_eq!(w.location(&build, "target"), None);

    // No subscription rewrites the row once the lane stops.
    w.set_lane(&build, LaneState::Stopped, cx);
    assert_eq!(w.stored().lanes[&build].commit, "c0");
    assert_eq!(w.location(&build, "target"), None);
}

#[gpui::test]
async fn a_writer_missing_at_start_is_followed_from_the_next_verified_commit(
    cx: &mut TestAppContext,
) {
    let w = Writer::new(cx);
    let repos = &w.harness.repos;
    repos.commit("c1", files(&placed("{home}/fast", "/old/{lane}", 2, "")));
    repos.verify("c1");
    w.harness.point_at("desk");
    let build = lane("build", 1);
    let writer = repos.writer.lock().unwrap().take();
    w.start(cx);
    assert_eq!(w.location(&build, "target"), None);
    assert_eq!(w.stored(), AppliedRows::default());

    // The writer is there by the next verified commit: the rows are written from it.
    *repos.writer.lock().unwrap() = writer;
    repos.commit("c2", files(&placed("{home}/fast", "/new/{lane}", 2, "")));
    repos.land("c2");
    cx.run_until_parked();
    assert_eq!(w.location(&build, "target"), path("/new/build-1"));

    // From then on every lane-state change rewrites them.
    w.set_lane(&build, LaneState::Running, cx);
    repos.commit("c3", files(&placed("{home}/fast", "/third/{lane}", 2, "")));
    repos.land("c3");
    cx.run_until_parked();
    assert_eq!(w.location(&build, "target"), path("/new/build-1"));
    w.set_lane(&build, LaneState::Stopped, cx);
    assert_eq!(w.location(&build, "target"), path("/third/build-1"));
}

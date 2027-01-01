//! The app's wiring of the writer participant over a real project repository holding its writer:
//! the participant is registered once, writes the project's watch snapshot while supervision is
//! on and nothing while it is off, and its router finds the project's store. No run or lane is
//! live, so no watcher host is started; each test writes only into its own `TempDir`.

use std::rc::Rc;
use std::sync::Arc;

use bongos_core::time::FakeClock;
use bongos_project_repo::{
    Git, LoadedProject, Location, ProjectRepo, StateApplyHooks, StateHandle, StateStore,
};
use bongos_supervision_model::alert::AlertLine;
use bongos_supervision_model::snapshot::{Attention, Lifecycle, Snapshot};
use bongos_supervision_model::watchers::Target;
use bongos_wait_graph::WaitGraph;
use bongos_wait_graph_model::{Edge, EdgeKind, Facts, ItemRef, Mode, Target as GraphTarget};
use bongos_work::OpenProjectRepos;
use bongos_workflow::RunStatus;
use bongos_workflow_model::record::Attention as RunAttention;
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::SupervisionSettings;
use crate::router::writer_wiring::{
    EngineSnapshotSource, SupervisionWriter, init_writer, lifecycle_of,
};
use crate::watch::watcher_host::HostPaths;

const PROJECT: &str = "project-1";

struct Project {
    location: Location,
    _temp: TempDir,
}

/// A project repository whose state writer this process holds, listed as open.
fn open_project(cx: &mut TestAppContext) -> Project {
    let temp = TempDir::new().unwrap();
    let folder = std::fs::canonicalize(temp.path()).unwrap().join("project");
    let location = Location {
        id: PROJECT.to_string(),
        folder: folder.clone(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        state: folder.join("state"),
        files: folder.join("files"),
        remote: None,
        converted_from: None,
    };
    std::fs::create_dir_all(&location.state).unwrap();
    std::fs::create_dir_all(&location.files).unwrap();
    std::fs::create_dir_all(&location.repository).unwrap();
    let writer =
        Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap());
    let git = Git::locate().expect("git is installed").isolated();
    let repo = ProjectRepo::new(location.clone(), git).with_state(StateHandle::Writer(writer));
    cx.update(|cx| OpenProjectRepos::list_for_test(LoadedProject::new(repo), cx));
    Project {
        location,
        _temp: temp,
    }
}

fn settings(enabled: bool, cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        SupervisionSettings::register(cx);
    });
    set_enabled(enabled, cx);
}

fn set_enabled(enabled: bool, cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.supervision.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
}

fn snapshot_of(project: &Project) -> Option<Snapshot> {
    let path = HostPaths::new(&project.location.state).snapshot();
    let text = std::fs::read_to_string(path).ok()?;
    Some(Snapshot::from_json(&text).expect("a snapshot"))
}

#[gpui::test]
fn the_app_registers_the_participant_once_and_it_writes_the_held_projects_snapshot(
    cx: &mut TestAppContext,
) {
    settings(true, cx);
    let project = open_project(cx);
    cx.update(|cx| {
        init_writer(true, Arc::new(FakeClock::new()), cx);
        init_writer(true, Arc::new(FakeClock::new()), cx);
    });
    cx.run_until_parked();

    let snapshot = snapshot_of(&project).expect("the snapshot was written");
    assert!(!snapshot.live, "no run or lane is live");
    assert_eq!(snapshot.writer.pid, std::process::id());
    assert_eq!(snapshot.writer.mode, "window");
    assert!(
        snapshot
            .locations
            .iter()
            .any(|location| location.name == "state"
                && location.path == project.location.state.to_string_lossy()),
        "{:?}",
        snapshot.locations
    );
    assert!(
        !HostPaths::new(&project.location.state).host_json().exists(),
        "no watcher host is started while nothing is live"
    );

    let projects = cx.update(|cx| SupervisionWriter::get(cx).unwrap().projects());
    assert_eq!(projects.len(), 1, "registered once, started once");
    assert_eq!(projects[0].project, PROJECT);
    assert!(projects[0].writing);
    assert!(projects[0].router, "the router is installed");
    assert!(projects[0].routing, "the router found the project's store");
}

#[gpui::test]
fn with_supervision_off_the_participant_writes_nothing_until_it_is_turned_on(
    cx: &mut TestAppContext,
) {
    settings(false, cx);
    let project = open_project(cx);
    cx.update(|cx| init_writer(false, Arc::new(FakeClock::new()), cx));
    cx.run_until_parked();
    assert!(
        snapshot_of(&project).is_none(),
        "nothing is written while off"
    );
    let projects = cx.update(|cx| SupervisionWriter::get(cx).unwrap().projects());
    assert_eq!(projects.len(), 1, "the project is remembered for later");
    assert!(!projects[0].writing && !projects[0].routing);

    set_enabled(true, cx);
    cx.run_until_parked();
    let snapshot = snapshot_of(&project).expect("turning it on writes the snapshot");
    assert_eq!(snapshot.writer.mode, "window");
    let projects = cx.update(|cx| SupervisionWriter::get(cx).unwrap().projects());
    assert!(projects[0].writing && projects[0].routing);

    set_enabled(false, cx);
    cx.run_until_parked();
    let projects = cx.update(|cx| SupervisionWriter::get(cx).unwrap().projects());
    assert!(
        !projects[0].writing && !projects[0].routing,
        "turning it off stops both timers"
    );
}

/// What an engine host without windows does: `init` and `init_writer` with `window` false in an
/// app that opened no window and links no UI crate serve the `supervision` host command and wire
/// the participant over the held project, which writes once supervision is on.
#[gpui::test]
fn an_engine_host_wires_the_writer_and_serves_the_host_command_without_a_window(
    cx: &mut TestAppContext,
) {
    use bongos_engine_host::HostCommands;

    use crate::heal::heal_command_engine::SUPERVISION_COMMAND_NAMESPACE;

    settings(false, cx);
    let project = open_project(cx);
    cx.update(|cx| {
        crate::init(cx);
        init_writer(false, Arc::new(FakeClock::new()), cx);
    });
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 0, "no window was opened");
    assert!(
        cx.update(|cx| HostCommands::handler(SUPERVISION_COMMAND_NAMESPACE, cx).is_some()),
        "the engine serves the supervision host command"
    );
    let projects = cx.update(|cx| SupervisionWriter::get(cx).unwrap().projects());
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].project, PROJECT);
    assert!(!projects[0].writing && !projects[0].routing);
    assert!(
        snapshot_of(&project).is_none(),
        "nothing is written while off"
    );

    set_enabled(true, cx);
    cx.run_until_parked();
    assert!(
        snapshot_of(&project).is_some(),
        "turning it on writes the snapshot"
    );
    let projects = cx.update(|cx| SupervisionWriter::get(cx).unwrap().projects());
    assert!(projects[0].writing && projects[0].routing);
}

#[test]
fn a_runs_status_maps_to_the_snapshots_lifecycle_and_attention() {
    let cases = [
        (RunStatus::Queued, None, Lifecycle::Queued, Attention::None),
        (
            RunStatus::Running,
            None,
            Lifecycle::Running,
            Attention::None,
        ),
        (
            RunStatus::Pausing,
            None,
            Lifecycle::Running,
            Attention::None,
        ),
        (
            RunStatus::Running,
            Some(RunAttention::WaitingOnEnvironment("disk".into())),
            Lifecycle::Running,
            Attention::Waiting,
        ),
        (
            RunStatus::Running,
            Some(RunAttention::WaitingOnWork("task t".into())),
            Lifecycle::Running,
            Attention::Prerequisite,
        ),
        (RunStatus::Paused, None, Lifecycle::Halted, Attention::None),
        (RunStatus::Halted, None, Lifecycle::Halted, Attention::None),
        (
            RunStatus::WaitingOnYou,
            Some(RunAttention::WaitingOnYou("gate".into())),
            Lifecycle::Halted,
            Attention::Waiting,
        ),
        (
            RunStatus::Failed,
            None,
            Lifecycle::Failed,
            Attention::Failure,
        ),
        (RunStatus::Succeeded, None, Lifecycle::Done, Attention::None),
        (RunStatus::Cancelled, None, Lifecycle::Done, Attention::None),
    ];
    for (status, attention, lifecycle, expected) in cases {
        assert_eq!(
            lifecycle_of(status, attention.as_ref()),
            (lifecycle, expected),
            "{status:?} {attention:?}"
        );
    }
}

fn environment_line(key: &str, target: Target) -> AlertLine {
    use bongos_supervision_model::watchers::{Severity, To};
    AlertLine {
        schema: bongos_supervision_model::alert::ALERT_SCHEMA.into(),
        seq: 1,
        at: 1_000,
        watcher: "low-disk".into(),
        kind: Severity::Alert,
        key: key.into(),
        target,
        severity: Severity::Alert,
        to: To::Environment,
        text: "under its floor".into(),
        late: false,
        again: false,
        notified: false,
    }
}

#[test]
fn environment_alerts_name_what_the_handler_checks() {
    use bongos_unattended::{AlertTarget, EnvAlert};
    use bongos_workflow_model::FailureReason;
    use std::path::PathBuf;

    use crate::router::writer_wiring::{environment_alert, environment_reason};

    assert_eq!(
        environment_reason("drive:media"),
        FailureReason::MountMissing
    );
    assert_eq!(
        environment_reason("disk:state"),
        FailureReason::DiskBelowFloor
    );
    let alert = |key: &str, target: Target| -> Option<EnvAlert> {
        let path_of = |name: &str| (name == "state").then(|| PathBuf::from("/srv/state"));
        environment_alert(&environment_line(key, target), path_of)
    };

    let location = alert("disk:state", Target::Location("state".into())).expect("a location");
    assert_eq!(
        location.target,
        AlertTarget::Location(PathBuf::from("/srv/state"))
    );
    assert_eq!(location.reason, FailureReason::DiskBelowFloor);
    let run = alert("wait:r1", Target::Run("r1".into())).unwrap();
    assert_eq!(run.target, AlertTarget::Run("r1".into()));
    let lane = alert("lane:l1", Target::Lane("l1".into())).unwrap();
    assert_eq!(lane.target, AlertTarget::Lane("l1".into()));

    assert!(alert("disk:gone", Target::Location("gone".into())).is_none());
    assert!(alert("disk:x", Target::Project).is_none());
}

#[test]
fn supervision_notices_reach_the_inbox_only_while_it_is_on() {
    use crate::router::router_seams::{INBOX_KIND, InboxAlert, InboxSink as _};
    use crate::router::writer_wiring::{MaildirInbox, inbox_item};

    let notice = InboxAlert {
        kind: INBOX_KIND,
        target: "run:r1".into(),
        summary: "run r1 halted".into(),
        body: "the body".into(),
        at: 1_000,
    };
    let item = inbox_item(PROJECT, &notice);
    assert_eq!(item.kind, INBOX_KIND);
    assert_eq!(item.group.as_deref(), Some("r1"));
    assert_eq!(item.target.as_deref(), Some("run:r1"));
    assert_eq!(item.summary, "run r1 halted");
    assert!(
        item.extra
            .contains(&("project".to_string(), PROJECT.to_string()))
    );

    let off = MaildirInbox {
        root: Arc::new(|| None),
    };
    assert_eq!(
        off.deliver(PROJECT, &notice)
            .map_err(|error| error.to_string()),
        Ok(())
    );

    let temp = TempDir::new().unwrap();
    let root = temp.path().join("inbox");
    let on_root = root.clone();
    let on = MaildirInbox {
        root: Arc::new(move || Some(on_root.clone())),
    };
    assert_eq!(
        on.deliver(PROJECT, &notice)
            .map_err(|error| error.to_string()),
        Ok(())
    );
    let delivered: Vec<String> = walk(&root)
        .into_iter()
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .collect();
    assert!(
        delivered.iter().any(|text| text.contains("run r1 halted")),
        "one item holds the notice: {delivered:?}"
    );
}

#[test]
fn a_notice_is_published_for_its_project_and_not_for_another() {
    use crate::router::router_seams::{INBOX_KIND, InboxAlert, InboxSink as _};
    use crate::router::writer_wiring::MaildirInbox;

    let notice = InboxAlert {
        kind: INBOX_KIND,
        target: "run:r1".into(),
        summary: "run r1 halted".into(),
        body: "the body".into(),
        at: 1_000,
    };
    let temp = TempDir::new().unwrap();
    let root = temp.path().join("inbox");
    let on_root = root.clone();
    let inbox = MaildirInbox {
        root: Arc::new(move || Some(on_root.clone())),
    };
    assert_eq!(
        inbox
            .deliver(PROJECT, &notice)
            .map_err(|error| error.to_string()),
        Ok(())
    );

    let own = bongos_inbox_model::remote::local_items(&root, PROJECT).unwrap();
    assert_eq!(own.len(), 1);
    let other = bongos_inbox_model::remote::local_items(&root, "another-project").unwrap();
    assert!(other.is_empty());
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}

#[test]
fn toasts_come_only_from_supervision_changes() {
    use bongos_supervision_model::router::{AlertRow, AlertState, RoutedTo};

    use crate::router::toast_tracker::ToastTracker;
    use crate::router::toast_wiring::toasts_of;

    let row = |text: &str| AlertRow {
        line: AlertLine {
            text: text.into(),
            ..environment_line("halt:r1", Target::Run("r1".into()))
        },
        state: AlertState::Woke,
        routed_to: RoutedTo::Person,
        at: 1_000,
    };
    let mut tracker = ToastTracker::attach(&[("supervision/alert/1".into(), row("old"))]);
    let rows = vec![
        ("supervision/alert/1".to_string(), row("old")),
        ("supervision/alert/2".to_string(), row("new")),
    ];
    let other = toasts_of(&mut tracker, &["lanes".to_string()], || {
        panic!("a change of another namespace reads no rows")
    });
    assert!(other.is_empty());
    let toasts = toasts_of(&mut tracker, &["supervision".to_string()], || {
        Some(rows.clone())
    });
    assert_eq!(toasts.len(), 1);
    assert_eq!(toasts[0].text, "new");
    let again = toasts_of(&mut tracker, &["supervision".to_string()], || {
        Some(rows.clone())
    });
    assert!(again.is_empty(), "a row toasts once");
}

#[test]
fn a_running_try_is_a_node_with_its_process_and_times() {
    use bongos_supervision_model::snapshot::NodeWaiting;
    use bongos_workflow_model::RunState;
    use bongos_workflow_model::record::RunningNode;

    use crate::router::writer_wiring::{WaitBounds, nodes_of};

    let attempt = TempDir::new().unwrap();
    let work: bongos_workflow_model::NodeKey = "work#1".parse().unwrap();
    let gate: bongos_workflow_model::NodeKey = "approve#1".parse().unwrap();
    let dir = bongos_workflow::run_view::try_dir(attempt.path(), &work, 2);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(bongos_workflow::runner_claude::STREAM_FILE),
        "{}\n",
    )
    .unwrap();
    let mut state = RunState::default();
    state.running.insert(
        work,
        RunningNode {
            try_number: 2,
            pid: 42,
            pid_start_time: 7,
        },
    );
    state.running.insert(
        gate.clone(),
        RunningNode {
            try_number: 1,
            pid: 43,
            pid_start_time: 8,
        },
    );
    state.open_gates.insert(gate, "ship it?".into());

    let nodes = nodes_of(&state, Some(attempt.path()), &WaitBounds::default());
    assert_eq!(nodes.len(), 2);
    let node = nodes.iter().find(|node| node.key == "work#1").unwrap();
    assert_eq!(node.attempt, Some(2));
    assert_eq!(node.pid, Some(42));
    assert_eq!(node.start_time, Some(7));
    assert!(
        node.try_started_at.is_some(),
        "the try folder tells its start"
    );
    assert!(
        node.last_output_at.is_some(),
        "the stream tells its last output"
    );
    assert_eq!(node.waiting, NodeWaiting::None);
    assert_eq!(node.uncounted_wait, None);
    let waiting = nodes.iter().find(|node| node.key == "approve#1").unwrap();
    assert_eq!(waiting.waiting, NodeWaiting::Gate);
    assert_eq!(waiting.try_started_at, None, "no folder, no time");

    let without_folder = nodes_of(&state, None, &WaitBounds::default());
    assert!(
        without_folder
            .iter()
            .all(|node| node.last_output_at.is_none())
    );
}

/// A wait graph source that answers one task waiting on a running build.
struct BuildSource;

impl bongos_wait_graph::EdgeSource for BuildSource {
    fn name(&self) -> String {
        "fake".into()
    }

    fn collect(&self, _project: &str, cx: &mut gpui::App) -> gpui::Task<anyhow::Result<Facts>> {
        let task = ItemRef::Task("a".into());
        let facts = Facts {
            items: vec![(task.clone(), "Task a".into())],
            edges: vec![Edge {
                from: task,
                to: GraphTarget::Running {
                    what: "build".into(),
                },
                kind: EdgeKind::Dependency,
                mode: Mode::All,
                why: String::new(),
            }],
        };
        cx.spawn(async move |_| Ok(facts))
    }
}

fn set_wait_graph(enabled: bool, cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.wait_graph.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
    cx.run_until_parked();
}

#[gpui::test]
fn observe_fills_arrivals_from_the_published_graph_and_leaves_them_empty_when_off(
    cx: &mut TestAppContext,
) {
    settings(true, cx);
    let _project = open_project(cx);
    cx.update(|cx| {
        WaitGraph::init_with_clock(Arc::new(|| 5_000), cx);
        WaitGraph::register_source(Rc::new(BuildSource), cx);
    });
    set_wait_graph(false, cx);
    cx.update(|cx| WaitGraph::poke(PROJECT, cx));
    cx.run_until_parked();
    let observed = cx.update(|cx| EngineSnapshotSource.observe(PROJECT, cx));
    assert!(observed.arrivals.is_empty() && observed.cycles.is_empty());

    set_wait_graph(true, cx);
    let observed = cx.update(|cx| EngineSnapshotSource.observe(PROJECT, cx));
    assert!(observed.arrivals.is_empty(), "nothing is published yet");

    cx.update(|cx| WaitGraph::poke(PROJECT, cx));
    cx.run_until_parked();
    let observed = cx.update(|cx| EngineSnapshotSource.observe(PROJECT, cx));
    assert!(observed.cycles.is_empty());
    assert_eq!(observed.arrivals.len(), 1, "{:?}", observed.arrivals);
    let arrival = &observed.arrivals[0];
    assert_eq!(arrival.item, "task:a");
    assert_eq!(arrival.label, "Task a");
    assert_eq!(arrival.value, "will-arrive");
    assert_eq!(arrival.tasks, vec!["a".to_string()]);

    set_wait_graph(false, cx);
    let observed = cx.update(|cx| EngineSnapshotSource.observe(PROJECT, cx));
    assert!(observed.arrivals.is_empty() && observed.cycles.is_empty());
}

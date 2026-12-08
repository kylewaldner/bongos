//! The app's wiring of the writer participant over a real project repository holding its writer:
//! the participant is registered once, writes the project's watch snapshot while supervision is
//! on and nothing while it is off, and its router finds the project's store. No run or lane is
//! live, so no watcher host is started; each test writes only into its own `TempDir`.

use std::sync::Arc;

use bongos_project_repo::{
    Git, LoadedProject, Location, ProjectRepo, StateApplyHooks, StateHandle, StateStore,
};
use bongos_supervision_model::snapshot::{Attention, Lifecycle, Snapshot};
use bongos_work::OpenProjectRepos;
use bongos_workflow::RunStatus;
use bongos_workflow_model::record::Attention as RunAttention;
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::SupervisionSettings;
use crate::supervision_dump::dump_text;
use crate::watcher_host::HostPaths;
use crate::writer_wiring::{SupervisionWriter, init_writer, lifecycle_of};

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
        init_writer(true, cx);
        init_writer(true, cx);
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

    let text = cx.update(|cx| dump_text(cx));
    assert!(text.starts_with("supervision: on\n"), "{text}");
    assert!(text.contains("writer: registered"), "{text}");
    assert!(
        text.contains("project project-1: snapshot timer on, router on, router timer on"),
        "{text}"
    );
    assert!(
        text.contains("snapshot present, watcher host absent"),
        "{text}"
    );
    assert!(text.contains("settings ("), "{text}");
}

#[gpui::test]
fn with_supervision_off_the_participant_writes_nothing_until_it_is_turned_on(
    cx: &mut TestAppContext,
) {
    settings(false, cx);
    let project = open_project(cx);
    cx.update(|cx| init_writer(false, cx));
    cx.run_until_parked();
    assert!(
        snapshot_of(&project).is_none(),
        "nothing is written while off"
    );
    let projects = cx.update(|cx| SupervisionWriter::get(cx).unwrap().projects());
    assert_eq!(projects.len(), 1, "the project is remembered for later");
    assert!(!projects[0].writing && !projects[0].routing);
    assert!(
        cx.update(|cx| dump_text(cx))
            .starts_with("supervision: off\n")
    );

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

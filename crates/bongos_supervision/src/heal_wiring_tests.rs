//! The app's heal wiring over a real project repository holding its writer: a failed run's halt
//! alert starts a heal through the production coordinator (bounds from the settings, a working
//! copy made by the repository, the brief written, the `heal` run asked of the main thread) when
//! `supervision.heal.enabled` is on, and does nothing while it is off. The run facts and the run
//! starts are the test's: no workflow engine runs here. Each test writes only into its own
//! `TempDir`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bongos_project_repo::{
    CreateRequest, Git, LayoutTemplates, LoadedProject, ProjectRepo, RepositoryLocations,
    StateApplyHooks, StateHandle, StateStore,
};
use bongos_supervision_model::heal::{HealLogRow, LOG_PREFIX};
use bongos_supervision_model::router::HALT_WATCHER;
use bongos_supervision_model::watchers::To;
use bongos_work::OpenProjectRepos;
use bongos_workflow::{RunStatus, RunTree, StartRequest};
use bongos_workflow_model::FailureClass;
use bongos_workflow_model::record::StartedBy;
use futures::executor::block_on;
use gpui::{App, BorrowAppContext as _, TestAppContext};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::SupervisionSettings;
use crate::heal_coordinator_tests::{Runs, alert};
use crate::heal_hub::HealHubGlobal;
use crate::heal_seams::RunFacts;
use crate::heal_starter::HEAL_WORKFLOW;
use crate::heal_store::{HEAL_NAMESPACE, HealStore, StateWriterHealStore, json_of};
use crate::heal_wiring::{RunStarts, install_with};
use crate::router_seams::{HealAlertSink as _, HealingPolicy as _};

const RUN: &str = "run-1";
const KEY: &str = "definition:program-exited-nonzero:work#1";

struct Project {
    id: String,
    repo: ProjectRepo,
    _temp: TempDir,
}

/// A project made by the repository (git, its first commit), whose state writer this process
/// holds, listed as open.
fn open_project(cx: &mut TestAppContext) -> Project {
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    let mut locations =
        RepositoryLocations::load(root.join("state").join("project-repositories.toml")).unwrap();
    let created = block_on(ProjectRepo::create_with(
        CreateRequest {
            title: "Healing".to_string(),
            folder: root.join("healing"),
            layout: LayoutTemplates::default(),
            repositories: Vec::new(),
            remote: None,
        },
        &mut locations,
        || Git::locate().map(Git::isolated),
    ))
    .unwrap();
    let location = created.location().clone();
    drop(created);
    let writer =
        Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap());
    let git = Git::locate().expect("git is installed").isolated();
    let repo = ProjectRepo::new(location.clone(), git).with_state(StateHandle::Writer(writer));
    cx.update(|cx| OpenProjectRepos::list_for_test(LoadedProject::new(repo.clone()), cx));
    Project {
        id: location.id,
        repo,
        _temp: temp,
    }
}

fn settings(heal_enabled: bool, cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        SupervisionSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let supervision = content.supervision.get_or_insert_default();
                supervision.enabled = Some(true);
                supervision.heal.get_or_insert_default().enabled = Some(heal_enabled);
            });
        });
    });
}

/// The run starts the main thread was asked for; refused with `refusal` when it is set.
#[derive(Default)]
struct Starts {
    requests: Mutex<Vec<StartRequest>>,
    refusal: Option<String>,
}

impl RunStarts for Starts {
    fn start(&self, request: StartRequest, _cx: &mut App) -> Result<String, String> {
        self.requests.lock().unwrap().push(request);
        match &self.refusal {
            Some(refusal) => Err(refusal.clone()),
            None => Ok("heal-run-1".to_string()),
        }
    }
}

fn failed_run() -> Arc<Runs> {
    let runs = Runs::default();
    runs.0.lock().unwrap().insert(
        RUN.to_string(),
        RunFacts {
            workflow: "build".into(),
            job: RUN.into(),
            failure_key: Some(KEY.into()),
            failure_class: Some(FailureClass::Definition),
            status: Some(RunStatus::Failed),
            ..RunFacts::default()
        },
    );
    Arc::new(runs)
}

/// Installs the wiring with the failed run and `starts`, then delivers the run's halt alert to
/// the hub as the router does.
fn alert_failed_run(project: &Project, starts: Arc<Starts>, cx: &mut TestAppContext) {
    cx.update(|cx| {
        install_with(Some(failed_run()), Some(starts), cx);
    });
    let hub = cx.update(HealHubGlobal::get);
    hub.alert(&project.id, &alert(1, HALT_WATCHER, KEY, RUN, To::Healer));
    cx.run_until_parked();
}

fn store_of(project: &Project) -> StateWriterHealStore {
    StateWriterHealStore(project.repo.state().unwrap().writer().unwrap().clone())
}

fn log_rows(project: &Project) -> Vec<HealLogRow> {
    store_of(project)
        .scan(HEAL_NAMESPACE, LOG_PREFIX)
        .unwrap()
        .iter()
        .filter_map(|(_, value)| HealLogRow::from_json(json_of(value)?).ok())
        .collect()
}

fn copy_of(project: &Project, heal_id: &str) -> PathBuf {
    project.repo.working_copy_path(heal_id)
}

#[gpui::test]
fn a_failed_runs_alert_starts_a_heal_run_in_a_new_working_copy_when_healing_is_on(
    cx: &mut TestAppContext,
) {
    settings(true, cx);
    let project = open_project(cx);
    let starts = Arc::new(Starts::default());
    alert_failed_run(&project, starts.clone(), cx);

    let hub = cx.update(HealHubGlobal::get);
    assert!(hub.healing_on(&project.id, RUN), "heal.enabled is on");
    let coordinator = hub
        .coordinator(&project.id)
        .expect("the project's coordinator");
    let heal = coordinator
        .active_heal("build")
        .unwrap()
        .expect("the heal of build is recorded");
    assert_eq!(heal.run, RUN);
    assert_eq!(heal.key, KEY);

    let requests = starts.requests.lock().unwrap();
    assert_eq!(
        requests.len(),
        1,
        "the heal run was asked of the main thread"
    );
    let request = &requests[0];
    assert_eq!(request.workflow.as_deref(), Some(HEAL_WORKFLOW));
    assert_eq!(request.started_by, StartedBy::Healer);
    let copy = copy_of(&project, &heal.heal_id);
    assert!(
        copy.is_dir(),
        "the working copy {} was made",
        copy.display()
    );
    match &request.tree {
        RunTree::Existing { path } => assert_eq!(path, &copy),
        other => panic!("the heal runs in its working copy, not {other:?}"),
    }
    let brief = project
        .repo
        .location()
        .files
        .join("heal")
        .join(&heal.heal_id)
        .join(bongos_supervision_model::brief::BRIEF_FILE);
    let text = std::fs::read_to_string(&brief).expect("the brief was written");
    assert!(text.contains(KEY), "{text}");
    let context = cx.update(crate::heal_wiring::HealContext::global);
    assert_eq!(
        context.heal_run(&heal.heal_id).as_deref(),
        Some("heal-run-1"),
        "the heal run is known by its heal"
    );
}

#[gpui::test]
fn with_healing_off_a_failed_runs_alert_starts_nothing(cx: &mut TestAppContext) {
    settings(false, cx);
    let project = open_project(cx);
    let starts = Arc::new(Starts::default());
    alert_failed_run(&project, starts.clone(), cx);

    let hub = cx.update(HealHubGlobal::get);
    assert!(!hub.healing_on(&project.id, RUN), "heal.enabled is off");
    let coordinator = hub
        .coordinator(&project.id)
        .expect("the project's coordinator");
    assert!(coordinator.active_heal("build").unwrap().is_none());
    assert!(starts.requests.lock().unwrap().is_empty());
    assert!(!copy_of(&project, "heal-1").exists(), "no working copy");
    assert!(log_rows(&project).is_empty(), "nothing logged");
}

#[gpui::test]
fn a_heal_run_the_engine_refuses_ends_the_heal_and_drops_its_working_copy(cx: &mut TestAppContext) {
    settings(true, cx);
    let project = open_project(cx);
    let starts = Arc::new(Starts {
        refusal: Some("the disk is full".into()),
        ..Starts::default()
    });
    alert_failed_run(&project, starts.clone(), cx);

    assert_eq!(starts.requests.lock().unwrap().len(), 1);
    let hub = cx.update(HealHubGlobal::get);
    let coordinator = hub.coordinator(&project.id).unwrap();
    assert!(
        coordinator.active_heal("build").unwrap().is_none(),
        "the refused heal ended"
    );
    let rows = log_rows(&project);
    let outcomes: BTreeMap<_, _> = rows
        .iter()
        .map(|row| (row.outcome.clone(), row.run.clone()))
        .collect();
    assert_eq!(
        outcomes.get("refused: the heal run did not start: the disk is full"),
        Some(&RUN.to_string()),
        "{rows:?}"
    );
    assert!(
        !copy_of(&project, "heal-1").exists(),
        "the working copy was abandoned"
    );
}

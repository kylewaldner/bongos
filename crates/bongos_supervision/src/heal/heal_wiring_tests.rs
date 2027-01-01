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
use bongos_workflow::{RunStatus, RunTree};
use bongos_workflow_model::FailureClass;
use bongos_workflow_model::RunState;
use bongos_workflow_model::record::{FinishedNode, StartedBy, Tokens};
use futures::executor::block_on;
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::SupervisionSettings;
use crate::core::heal_error::HealError;
use crate::core::heal_hub::HealHubGlobal;
use crate::core::heal_store::{HEAL_NAMESPACE, HealStore, StateWriterHealStore, json_of};
use crate::core::run_facts::RunFactsSource;
use crate::heal::heal_coordinator::Coordinator;
use crate::heal::heal_coordinator_tests::alert;
use crate::heal::heal_seams::RunFacts;
use crate::heal::heal_starter::HEAL_WORKFLOW;
use crate::heal::heal_wiring::install_with;
use crate::test_support::FakeEngine;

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

/// The run starts the main thread was asked for: the shared engine fake, which answers `run-1`.
fn starts() -> Arc<FakeEngine> {
    Arc::new(FakeEngine::default())
}

/// The run facts the wiring reads, for the roll's source of them (the heal coordinator reads them
/// through the engine port).
#[derive(Default)]
struct Runs(Mutex<BTreeMap<String, RunFacts>>);

impl RunFactsSource for Runs {
    fn facts(&self, _project: &str, run_id: &str) -> Option<RunFacts> {
        self.0.lock().unwrap().get(run_id).cloned()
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
fn alert_failed_run(project: &Project, starts: Arc<FakeEngine>, cx: &mut TestAppContext) {
    cx.update(|cx| {
        crate::install_roll_wiring(cx);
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
    let starts = starts();
    alert_failed_run(&project, starts.clone(), cx);

    let hub = cx.update(HealHubGlobal::get);
    assert!(hub.healing_on(&project.id, RUN), "heal.enabled is on");
    let coordinator = hub
        .coordinator_of::<Coordinator>(&project.id)
        .expect("the project's coordinator");
    let heal = coordinator
        .active_heal("build")
        .unwrap()
        .expect("the heal of build is recorded");
    assert_eq!(heal.run, RUN);
    assert_eq!(heal.key, KEY);

    let requests = starts.take_started();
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
    let context = cx.update(crate::heal::heal_wiring::HealContext::global);
    assert_eq!(
        context.heal_run(&heal.heal_id).as_deref(),
        Some("run-1"),
        "the heal run is known by its heal"
    );
}

/// The settings snapshot a refresh publishes holds each field the main thread read, as the one
/// shared record did field by field.
#[gpui::test]
fn the_published_settings_snapshot_holds_what_the_refresh_read(cx: &mut TestAppContext) {
    settings(true, cx);
    let project = open_project(cx);
    let context = cx.update(|cx| {
        let context = crate::heal::heal_wiring::HealContext::global(cx);
        context.refresh(cx);
        context
    });
    let read = cx.update(|cx| SupervisionSettings::get_global(cx).clone());
    let max_fix_rounds = cx.update(|cx| {
        bongos_workflow::WorkflowsSettings::try_get(cx)
            .map(|settings| settings.unattended_rules.max_fix_rounds)
    });
    let published = context.settings();
    assert!(published.supervision_on);
    assert_eq!(published.supervision_on, read.enabled);
    assert_eq!(
        published.app_heal,
        crate::heal::heal_wiring::app_heal(&read.heal)
    );
    assert_eq!(published.app_heal.bounds.enabled, Some(true));
    assert_eq!(published.watch_interval, Some(read.watch.interval));
    assert_eq!(
        published.thresholds,
        Some(read.watch.thresholds(crate::WatchContext::default()))
    );
    assert_eq!(
        published.estimate_params,
        Some(read.watch.estimate_params())
    );
    assert_eq!(published.roll, Some(read.roll.clone()));
    assert_eq!(published.max_fix_rounds, max_fix_rounds);
    let built = crate::heal::heal_wiring::settings_snapshot(Some(&read), max_fix_rounds);
    assert_eq!(built.supervision_on, published.supervision_on);
    assert_eq!(built.app_heal, published.app_heal);
    assert_eq!(built.watch_interval, published.watch_interval);
    assert_eq!(built.thresholds, published.thresholds);
    assert_eq!(built.estimate_params, published.estimate_params);
    assert_eq!(built.roll, published.roll);
    assert_eq!(built.max_fix_rounds, published.max_fix_rounds);
    let projects = context.projects();
    assert_eq!(
        projects.repos.keys().collect::<Vec<_>>(),
        vec![&project.id],
        "the held project is in the projects snapshot"
    );
}

/// A project profile that answers only the environment of a run with no lane.
struct EnvProfile(Vec<bongos_lanes_model::EnvEdit>);

impl bongos_lanes::LaneProfileSource for EnvProfile {
    fn project_env(&self, _project: &str) -> Vec<bongos_lanes_model::EnvEdit> {
        self.0.clone()
    }
}

#[gpui::test]
fn a_heal_run_starts_with_the_profiles_project_variables(cx: &mut TestAppContext) {
    settings(true, cx);
    let project = open_project(cx);
    let token = bongos_lanes_model::EnvEdit::Set {
        name: "CLAUDE_CODE_OAUTH_TOKEN".to_string(),
        value: "token".to_string(),
    };
    cx.update(|cx| {
        bongos_lanes::LaneProfiles::register(Arc::new(EnvProfile(vec![token.clone()])), cx)
    });
    let starts = starts();
    alert_failed_run(&project, starts.clone(), cx);

    let requests = starts.take_started();
    assert_eq!(requests.len(), 1, "the heal run was asked of the engine");
    assert_eq!(requests[0].env, [token]);
}

#[gpui::test]
fn with_healing_off_a_failed_runs_alert_starts_nothing(cx: &mut TestAppContext) {
    settings(false, cx);
    let project = open_project(cx);
    let starts = starts();
    alert_failed_run(&project, starts.clone(), cx);

    let hub = cx.update(HealHubGlobal::get);
    assert!(!hub.healing_on(&project.id, RUN), "heal.enabled is off");
    let coordinator = hub
        .coordinator_of::<Coordinator>(&project.id)
        .expect("the project's coordinator");
    assert!(coordinator.active_heal("build").unwrap().is_none());
    assert!(starts.take_started().is_empty());
    assert!(!copy_of(&project, "heal-1").exists(), "no working copy");
    assert!(log_rows(&project).is_empty(), "nothing logged");
}

#[gpui::test]
fn a_heal_run_the_engine_refuses_ends_the_heal_and_drops_its_working_copy(cx: &mut TestAppContext) {
    settings(true, cx);
    let project = open_project(cx);
    let starts = starts();
    starts.refuse("start_on_main", || {
        HealError::Failed(anyhow::anyhow!("the disk is full"))
    });
    alert_failed_run(&project, starts.clone(), cx);

    assert_eq!(starts.take_started().len(), 1);
    let hub = cx.update(HealHubGlobal::get);
    let coordinator = hub.coordinator_of::<Coordinator>(&project.id).unwrap();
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

fn finished(key: &str, try_number: u32, agent: bool, result: serde_json::Value) -> FinishedNode {
    FinishedNode {
        key: key.parse().unwrap(),
        try_number,
        result: Some(result),
        failure: None,
        cost_usd: 0.0,
        turns: None,
        elapsed_ms: 0,
        session_id: agent.then(|| "session".to_string()),
        tokens: agent.then(|| Tokens {
            input: 150_000,
            ..Tokens::default()
        }),
        stop: Default::default(),
        had_start: true,
    }
}

#[test]
fn each_agent_try_of_a_heal_run_is_told_once_with_its_tier_and_notes() {
    use bongos_unattended_model::routing::RoutingTable;
    use bongos_workflow_model::record::NodeTier;

    use crate::heal::heal_wiring::try_ends;

    let attempt = TempDir::new().unwrap();
    let fix_key: bongos_workflow_model::NodeKey = "fix#1".parse().unwrap();
    let try_dir = bongos_workflow::run_view::try_dir(attempt.path(), &fix_key, 1);
    std::fs::create_dir_all(&try_dir).unwrap();
    std::fs::write(
        try_dir.join(bongos_workflow::runner_claude::STREAM_FILE),
        "{\"type\":\"a\"}\n{\"type\":\"b\"}\n",
    )
    .unwrap();
    let mut record = crate::watch::snapshot_writer_tests::definition(RUN, false);
    record.node_tiers = vec![NodeTier {
        node: "fix".into(),
        tier: "standard".into(),
    }];
    let routing =
        RoutingTable::parse("[tiers.standard]\nrunner = \"r\"\ncontext_tokens = 200000\n").unwrap();
    let state = RunState {
        finished: vec![
            finished(
                "fix#1",
                1,
                true,
                serde_json::json!({ "summary": "tried a", "notes_so_far": "saw b" }),
            ),
            finished("check#1", 1, false, serde_json::json!({})),
        ],
        ..RunState::default()
    };
    let mut seen = std::collections::BTreeSet::new();
    let ends = try_ends(
        RUN,
        &state,
        &record,
        Some(attempt.path()),
        Some(&routing),
        true,
        &mut seen,
    );
    assert_eq!(ends.len(), 1, "the program node is not an agent try");
    let end = &ends[0];
    assert_eq!(end.node, "fix");
    assert_eq!(end.stream.len(), 2);
    assert_eq!(end.context_tokens, Some(200_000));
    assert_eq!(end.notes_so_far.as_deref(), Some("saw b"));
    assert_eq!(end.summary, "tried a");
    assert!(end.continues);
    let again = try_ends(RUN, &state, &record, None, None, true, &mut seen);
    assert!(again.is_empty(), "a try is told once");
}

#[test]
fn the_project_heal_layer_is_read_from_the_heal_table() {
    use crate::supervision_source::project_heal_of;

    assert_eq!(project_heal_of(None), Default::default());
    let table: toml::Value = toml::from_str(
        "max_per_job = 1\noverrun_cancel = true\nfix_tier = \"heavy\"\n\
         [review]\nrounds = 4\n\
         [workflow.build]\nenabled = true\nfix_rounds = 5\n",
    )
    .unwrap();
    let heal = project_heal_of(Some(&table));
    assert_eq!(heal.general.max_per_job, Some(1));
    assert_eq!(heal.general.review_rounds, Some(4));
    assert_eq!(heal.general.enabled, None);
    assert_eq!(heal.limits.overrun_cancel, Some(true));
    assert_eq!(heal.limits.fix_tier.as_deref(), Some("heavy"));
    let build = &heal.workflow["build"];
    assert_eq!(build.enabled, Some(true));
    assert_eq!(build.fix_rounds, Some(5));
}

#[test]
fn the_watcher_host_is_silent_only_while_work_is_live_and_it_stopped_passing() {
    use crate::supervision_source::host_silent_at;
    use crate::watch::watcher_host::HostRecord;

    let record = |last_pass| HostRecord {
        pid: 1,
        start_time: 1,
        last_pass,
        bongos_version: "test".into(),
    };
    let interval = 10_000;
    assert!(
        !host_silent_at(false, None, 100_000, interval),
        "no live work needs no host"
    );
    assert!(
        host_silent_at(true, None, 100_000, interval),
        "live work with no host"
    );
    assert!(
        !host_silent_at(true, Some(&record(None)), 100_000, interval),
        "a host starting"
    );
    assert!(!host_silent_at(
        true,
        Some(&record(Some(75_000))),
        100_000,
        interval
    ));
    assert!(host_silent_at(
        true,
        Some(&record(Some(60_000))),
        100_000,
        interval
    ));
}

// The timer's claim sweeps: one at a time, and each sweep that stays due doubles the passes
// skipped before the next, until a sweep does all its work or the settings change.
#[test]
fn a_claim_sweep_in_flight_blocks_the_next_pass() {
    let mut pacing = crate::heal::heal_wiring::SweepPacing::default();
    assert!(pacing.begin());
    assert!(!pacing.begin(), "still running");
    assert!(!pacing.begin(), "still running");
    pacing.finish(true);
    assert!(pacing.begin());
}

#[test]
fn a_claim_sweep_that_stays_due_backs_off_and_a_settings_change_resets_it() {
    let mut pacing = crate::heal::heal_wiring::SweepPacing::default();
    let mut gaps = Vec::new();
    for _ in 0..4 {
        let mut skipped = 0;
        while !pacing.begin() {
            skipped += 1;
        }
        pacing.finish(false);
        gaps.push(skipped);
    }
    assert!(
        gaps.windows(2).all(|pair| pair[1] > pair[0]),
        "each wait is longer: {gaps:?}"
    );

    pacing.reset();
    assert!(pacing.begin(), "the next pass sweeps");
    pacing.finish(true);
    assert!(pacing.begin(), "a done sweep starts the pace over");
    pacing.finish(false);
    assert!(!pacing.begin());
    assert!(pacing.begin(), "one pass skipped after the first failure");
}

#[test]
fn the_claim_sweep_backoff_is_bounded() {
    let mut pacing = crate::heal::heal_wiring::SweepPacing::default();
    for _ in 0..40 {
        while !pacing.begin() {}
        pacing.finish(false);
    }
    let mut skipped = 0;
    while !pacing.begin() {
        skipped += 1;
    }
    assert!(skipped <= 31, "{skipped}");
}

// The repository lookups of the adapters when the project is not held here: each keeps its own
// text.
const GHOST: &str = "ghost";

fn no_project_context(cx: &mut TestAppContext) -> Arc<crate::heal::heal_wiring::HealContext> {
    cx.update(crate::heal::heal_wiring::HealContext::global)
}

#[gpui::test]
fn the_ports_working_copies_say_the_project_is_not_open_here(cx: &mut TestAppContext) {
    use crate::core::ports::ProjectPort as _;
    let ports = crate::heal::heal_wiring::HealPorts::new(no_project_context(cx));
    let text = "project ghost is not open here";
    let abandon = ports.abandon_copy(GHOST, "heal-1").unwrap_err();
    assert!(
        matches!(&abandon, crate::core::heal_error::HealError::NotOpenHere { project } if project == GHOST),
        "{abandon:?}"
    );
    assert_eq!(abandon.to_string(), text);
    assert_eq!(
        ports
            .put_run_file(GHOST, "heal-1", "brief.md", "text")
            .unwrap_err()
            .to_string(),
        text
    );
}

#[gpui::test]
fn the_recovery_says_the_project_is_not_open_here(cx: &mut TestAppContext) {
    use crate::core::ports::ProjectPort as _;
    let recovery = crate::heal::heal_wiring::HealPorts::new(no_project_context(cx));
    let text = "project ghost is not open here";
    assert_eq!(
        recovery.open_healer_copies(GHOST).unwrap_err().to_string(),
        text
    );
    assert_eq!(
        recovery.healer_copy(GHOST, "c1").unwrap_err().to_string(),
        text
    );
    assert_eq!(
        recovery.change_copy(GHOST, "c1").unwrap_err().to_string(),
        text
    );
    assert_eq!(
        recovery
            .abandon_change(GHOST, "c1")
            .unwrap_err()
            .to_string(),
        text
    );
}

#[gpui::test]
fn the_landing_says_the_project_is_not_open_here(cx: &mut TestAppContext) {
    use crate::core::ports::ProjectPort as _;
    let landing = crate::heal::heal_wiring::HealPorts::new(no_project_context(cx));
    let text = "project ghost is not open here";
    let change = landing.heal_change(GHOST, "heal-1").unwrap_err();
    assert!(
        matches!(&change, crate::core::heal_error::HealError::NotOpenHere { project } if project == GHOST),
        "{change:?}"
    );
    assert_eq!(change.to_string(), text);
    let land = landing
        .land(
            GHOST,
            "c1",
            bongos_project_repo_model::ChangeMeta::new(
                "fix",
                bongos_work_model::Author::healer("healer"),
            ),
        )
        .unwrap_err();
    assert_eq!(land.to_string(), text);
    assert_eq!(landing.change_now(GHOST, "c1"), None);
    assert!(!landing.landing_stopped(GHOST, "c1"));
}

fn stop_facts() -> bongos_hosted_model::healing::StopFacts {
    bongos_hosted_model::healing::StopFacts {
        run: Some(RUN.into()),
        workflow: Some("build".into()),
        task: None,
        reason: "stalled".into(),
        class: "definition".into(),
        source: bongos_hosted_model::healing::StopSource::Halt,
        evidence: None,
        extra: Default::default(),
    }
}

#[gpui::test]
fn the_ports_look_the_repository_up_once_and_say_the_project_is_not_open_here(
    cx: &mut TestAppContext,
) {
    use crate::core::ports::{EnginePort as _, ProjectPort as _};
    let ports = crate::heal::heal_wiring::HealPorts::new(no_project_context(cx));
    let text = "project ghost is not open here";
    assert_eq!(ports.repo(GHOST).unwrap_err().to_string(), text);
    let author = bongos_work_model::Author::healer("healer");
    assert_eq!(
        ports
            .create_copy(GHOST, "heal-1", &author)
            .unwrap_err()
            .to_string(),
        text
    );
    assert_eq!(
        ports.open_healer_copies(GHOST).unwrap_err().to_string(),
        text
    );
    assert_eq!(
        ports.heal_change(GHOST, "heal-1").unwrap_err().to_string(),
        text
    );
    assert_eq!(
        ports
            .master_notes(GHOST, "notes.md")
            .unwrap_err()
            .to_string(),
        text
    );
    assert_eq!(ports.landings(GHOST).unwrap_err().to_string(), text);
    assert_eq!(ports.lane_count(GHOST).unwrap_err().to_string(), text);
    assert_eq!(ports.master(GHOST), None);
    assert_eq!(ports.table_commit(GHOST), None);
    assert!(!ports.has_job(GHOST, "build-1"));
    assert!(ports.live_hand_started(GHOST).is_empty());
    assert_eq!(
        ports.set_heals(GHOST, RUN, 1).unwrap_err().to_string(),
        text
    );
    assert!(matches!(
        ports.toggle_heal(GHOST, "build"),
        Err(crate::core::heal_error::HealError::DefinitionEditUnavailable)
    ));
    assert_eq!(ports.fix_queue(GHOST), None);
    assert_eq!(
        ports
            .file_stop(GHOST, &stop_facts())
            .unwrap_err()
            .to_string(),
        "self-healing is off for ghost"
    );
    assert!(
        ports
            .fire_triggers(GHOST, &stop_facts())
            .unwrap()
            .is_empty()
    );
    assert_eq!(ports.flaky_queue(GHOST), None);
}

#[gpui::test]
fn the_ports_file_stops_in_the_fix_queue_they_are_given(cx: &mut TestAppContext) {
    use crate::core::ports::ProjectPort as _;
    use crate::router::router_seams::FixQueueFiler;
    struct NoQueue;
    impl FixQueueFiler for NoQueue {
        fn fix_queue(&self, _project: &str) -> Option<String> {
            None
        }
        fn file(
            &self,
            _project: &str,
            _stop: &bongos_hosted_model::healing::StopFacts,
        ) -> Result<bongos_hosted_model::healing::Filed, crate::core::heal_error::HealError>
        {
            Err(crate::core::heal_error::HealError::SelfHealingOff)
        }
    }
    let ports = crate::heal::heal_wiring::HealPorts::new(no_project_context(cx))
        .with_fix_queue(Arc::new(NoQueue));
    assert_eq!(
        ports
            .file_stop(GHOST, &stop_facts())
            .unwrap_err()
            .to_string(),
        "self-healing is off"
    );
}

#[gpui::test]
fn the_ports_make_and_abandon_a_working_copy_of_a_held_project(cx: &mut TestAppContext) {
    use crate::core::ports::{EnginePort as _, ProjectPort as _};
    settings(true, cx);
    let project = open_project(cx);
    let context = no_project_context(cx);
    cx.update(|cx| context.refresh(cx));
    let ports = crate::heal::heal_wiring::HealPorts::new(context);
    assert!(ports.repo(&project.id).is_ok());

    let author = bongos_work_model::Author::healer("healer");
    let path = ports
        .create_copy(&project.id, "heal-ports", &author)
        .unwrap();
    assert!(path.is_dir(), "{}", path.display());
    let copies = ports.open_healer_copies(&project.id).unwrap();
    assert!(
        copies.iter().any(|copy| copy.name == "heal-ports"),
        "{copies:?}"
    );
    ports.abandon_copy(&project.id, "heal-ports").unwrap();
    let copies = ports.open_healer_copies(&project.id).unwrap();
    assert!(
        copies.iter().all(|copy| copy.name != "heal-ports"),
        "{copies:?}"
    );
    assert!(matches!(
        ports.abandon_copy(&project.id, "heal-none"),
        Err(crate::core::heal_error::HealError::NoWorkingCopy(_))
    ));
    assert_eq!(ports.lane_count(&project.id).unwrap(), 0);
    assert_eq!(ports.dispatcher(&project.id).unwrap(), None);
    assert!(ports.lanes_at_rest(&project.id).unwrap());
}

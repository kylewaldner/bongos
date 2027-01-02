//! Tests of the fan placement seam of a hosted lane job: with any condition missing no seam is
//! installed and a spread fan runs inside its run; with all present a spread is placed as one
//! request, its results come back to the run, a cancel ends its rounds and the worker stops with
//! the run's end, and the progress names each branch with its state and job link. The store,
//! the code repository, the clock and the forge are fakes in memory; nothing sleeps.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bongos_forge::{CallOptions, FakeForge, ForgeError, JobInfo, RepoRef, RunInfo};
use bongos_hosted::dispatch::{PassWrite, Records, Stored};
use bongos_hosted::fan::{CANCELLED, FanClock, FanGit, FanStore};
use bongos_hosted_model::dispatch::WorkClass;
use bongos_hosted_model::fan::{
    FAN_FILE, FanRequest, FanResult, FileReport, IndexState, branch_job_name, branch_ref,
    evidence_key, evidence_record, file_key, file_record, head_ref, mark_dispatched, request_id,
    request_id_with_nodes, request_id_with_sides, request_record, result_record, round_run_name,
};
use bongos_hosted_model::note::HostedRun;
use bongos_hosted_model::{HostedSettings, WaitPolicy};
use bongos_lanes_model::{BranchState, FanProgress, IndexProgress, Progress};
use bongos_project_repo_model::authority::RecordKey;
use bongos_workflow::fan_placement::{FanNews, FanPlacement, FanSpec, Placed};
use bongos_workflow::lifecycle::RUN_FILE;
use bongos_workflow::runtime::fake::FakeRunner;
use bongos_workflow::runtime::{RunBinding, RunSpec, Runtime};
use bongos_workflow::worktrees::{RunWorktree, TaskCheckout};
use bongos_workflow_model::record::{EndState, Lifecycle};
use bongos_workflow_model::{Event, FailureReason, Limits, NodeKey, parse};
use serde_json::json;
use tempfile::TempDir;

use crate::fan_seam::{
    Conditions, FanSeam, Installed, PartsFactory, SeamConfig, SeamGit, SeamParts, SeamSlot,
    failure_of,
};

/// `split` lists three items; `each` runs once per item as a spread, and `gather` joins them.
const SPREAD: &str = r#"
schema = 1
name = "spread"
start = "split"

[nodes.split]
kind = "agent"
output = { items = { type = "list", of = "text" } }
routes = [{ fan_out = { over = "items", to = "each", spread = true } }]

[nodes.each]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "gather" }]

[nodes.gather]
kind = "agent"
join = { wait = "all" }
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

const RUN: &str = "01890a5d-ac96-774b-bcce-b30200000001";
const NOW: u64 = 1_800_000_000;
const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const FAN_RUN: u64 = 7;
/// Generous: the worker answers in milliseconds.
const HANG_GUARD: Duration = Duration::from_secs(60);

/// The shared state, the code repository and the clock in memory, shared with the worker.
#[derive(Clone, Default)]
struct World {
    records: Arc<Mutex<Records>>,
    versions: Arc<AtomicU64>,
    refs: Arc<Mutex<BTreeMap<String, String>>>,
    now: Arc<AtomicU64>,
    forge: Arc<FakeForge>,
    /// A push of a head ref fails while set.
    push_fails: Arc<AtomicBool>,
    /// How many head pushes were tried.
    pushes: Arc<AtomicU64>,
    /// The seam's parts factory fails while set.
    parts_fail: Arc<AtomicBool>,
    /// The seam runs outside a hosted job (no driver) while set.
    no_driver: Arc<AtomicBool>,
    /// The seam's `github_lanes.job_budget` and its hosted settings; off and the defaults when
    /// `None`.
    budget: Arc<Mutex<Option<(bool, HostedSettings)>>>,
    /// Reading the run branch's tip hangs while set.
    tip_hang: Arc<TipHang>,
}

/// A worker hung in reading the run branch's tip: the read moves the clock on by `seconds` (the
/// time the hang lasts), says it was entered and blocks until released.
#[derive(Default)]
struct TipHang {
    on: AtomicBool,
    seconds: AtomicU64,
    reads: AtomicU64,
    entered: Mutex<Option<std::sync::mpsc::Sender<()>>>,
    released: Mutex<bool>,
    changed: std::sync::Condvar,
}

impl TipHang {
    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.changed.notify_all();
    }
}

impl World {
    fn new() -> Self {
        let world = Self::default();
        world.now.store(NOW, Ordering::SeqCst);
        world.forge.default_runs_list(Ok(Vec::new()));
        world.forge.default_run_jobs(Ok(Vec::new()));
        world.forge.default_run_cancel(Ok(()));
        world.forge.default_run_view(Err(ForgeError::NotFound));
        world
    }

    fn put(&self, key: RecordKey, body: String) {
        let version = format!("v{}", self.versions.fetch_add(1, Ordering::SeqCst) + 1);
        self.records
            .lock()
            .unwrap()
            .insert(key, Stored { version, body });
    }

    fn requests(&self) -> Vec<String> {
        self.records
            .lock()
            .unwrap()
            .keys()
            .filter_map(|key| match key {
                RecordKey::Hosted(name) => name.strip_prefix("fan-").map(str::to_string),
                _ => None,
            })
            .collect()
    }

    fn request(&self, id: &str) -> FanRequest {
        FanRequest::parse(&self.records.lock().unwrap()[&request_record(id)].body).unwrap()
    }

    /// Gives `indexes` of the request `id` to round 1.
    fn dispatch(&self, id: &str, indexes: &[u32]) {
        let next = mark_dispatched(&self.request(id), indexes, 1, NOW).unwrap();
        self.put(request_record(id), next.to_toml_string());
    }

    /// The round 1 run of `id` as the fan workflow's listing shows it.
    fn list_run(&self, id: &str, status: &str, conclusion: Option<&str>) {
        self.forge.default_runs_list(Ok(vec![RunInfo {
            id: FAN_RUN,
            status: status.to_string(),
            conclusion: conclusion.map(str::to_string),
            attempt: 1,
            workflow: FAN_FILE.to_string(),
            url: run_url(),
            created_at: String::new(),
            name: round_run_name(id, 1),
        }]));
    }

    /// The branch job of `index` wrote its result and pushed its ref.
    fn finish(&self, id: &str, index: u32) {
        let result = FanResult {
            request: id.to_string(),
            index,
            round: 1,
            result: Some(json!({ "summary": format!("did {index}") })),
            unavailable: None,
            branch_ref: Some(branch_ref(id, index, 1)),
            branch_sha: Some("b".repeat(40)),
            cost_usd: 0.25,
            elapsed_ms: 1200,
            failure: None,
            evidence: None,
            files: Default::default(),
        };
        self.refs
            .lock()
            .unwrap()
            .insert(branch_ref(id, index, 1), "b".repeat(40));
        self.put(result_record(id, index), result.to_toml_string());
    }

    fn advance(&self, seconds: u64) {
        self.now.fetch_add(seconds, Ordering::SeqCst);
    }

    fn canceled_runs(&self) -> Vec<String> {
        self.forge
            .calls()
            .into_iter()
            .filter(|call| call.method == "run_cancel")
            .map(|call| call.args[1].clone())
            .collect()
    }

    fn parts(&self) -> SeamParts {
        SeamParts {
            store: Box::new(self.clone()),
            git: Box::new(self.clone()),
            clock: Box::new(self.clone()),
            forge: self.forge.clone(),
            repo: RepoRef::parse("acme/workflows").unwrap(),
            call: CallOptions::default(),
        }
    }

    /// The seam under the world's `budget` (off and the default settings when unset).
    fn seam(&self) -> FanSeam {
        let (budget, settings) = self
            .budget
            .lock()
            .unwrap()
            .clone()
            .unwrap_or((false, HostedSettings::default()));
        self.seam_with(settings, budget)
    }

    /// The seam under `settings`, with the job budget `budget`.
    fn seam_with(&self, settings: HostedSettings, budget: bool) -> FanSeam {
        let world = self.clone();
        let parts: PartsFactory = Arc::new(move |repository: &str| {
            if world.parts_fail.load(Ordering::SeqCst) {
                return Err(format!("no code repository {repository} is declared"));
            }
            Ok(world.parts())
        });
        let driver = (!self.no_driver.load(Ordering::SeqCst)).then(driver_run);
        FanSeam::with_clock(
            SeamConfig {
                settings,
                label: "ubuntu-24.04".to_string(),
                driver,
                class: WorkClass::Step,
                // Only the tests' calls drive the worker.
                tick: Duration::from_secs(3600),
                budget,
            },
            parts,
            Arc::new(self.clone()),
        )
    }
}

fn driver_run() -> HostedRun {
    HostedRun {
        run_id: "4242".to_string(),
        attempt: 1,
        url: "https://example.invalid/runs/4242".to_string(),
    }
}

fn run_url() -> String {
    format!("https://example.invalid/runs/{FAN_RUN}")
}

fn job_url(index: u32) -> String {
    format!("https://example.invalid/runs/{FAN_RUN}/job/{index}")
}

impl FanStore for World {
    fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String> {
        let records = self.records.lock().unwrap();
        Ok(keys
            .iter()
            .filter_map(|key| Some((key.clone(), records.get(key)?.clone())))
            .collect())
    }

    fn swap(&self, writes: Vec<PassWrite>) -> Result<(), String> {
        {
            let records = self.records.lock().unwrap();
            for write in &writes {
                let current = records.get(&write.key).map(|stored| stored.version.clone());
                if current != write.expected {
                    return Err("contention".into());
                }
            }
        }
        for write in writes {
            self.put(write.key, write.body);
        }
        Ok(())
    }

    fn delete(&self, keys: Vec<(RecordKey, String)>) -> Result<(), String> {
        let mut records = self.records.lock().unwrap();
        for (key, version) in &keys {
            if records.get(key).map(|stored| &stored.version) != Some(version) {
                return Err("contention".into());
            }
        }
        for (key, _) in keys {
            records.remove(&key);
        }
        Ok(())
    }
}

impl FanGit for World {
    fn push_create(&self, ref_name: &str, commit: &str) -> Result<(), String> {
        self.pushes.fetch_add(1, Ordering::SeqCst);
        if self.push_fails.load(Ordering::SeqCst) {
            return Err("the remote hung up".into());
        }
        let mut refs = self.refs.lock().unwrap();
        if refs.get(ref_name).is_some_and(|at| at != commit) {
            return Err("stale info".into());
        }
        refs.insert(ref_name.to_string(), commit.to_string());
        Ok(())
    }

    fn fetch(&self, ref_name: &str, _branch: &str) -> Result<(), String> {
        if self.refs.lock().unwrap().contains_key(ref_name) {
            Ok(())
        } else {
            Err("couldn't find remote ref".into())
        }
    }

    fn list_refs(&self, prefix: &str) -> Result<Vec<String>, String> {
        Ok(self
            .refs
            .lock()
            .unwrap()
            .keys()
            .filter(|name| name.starts_with(prefix))
            .cloned()
            .collect())
    }

    fn delete_ref(&self, ref_name: &str) -> Result<(), String> {
        self.refs.lock().unwrap().remove(ref_name);
        Ok(())
    }
}

impl SeamGit for World {
    fn tip(&self, _branch: &str) -> Result<String, String> {
        let hang = &self.tip_hang;
        hang.reads.fetch_add(1, Ordering::SeqCst);
        if hang.on.load(Ordering::SeqCst) {
            self.advance(hang.seconds.load(Ordering::SeqCst));
            if let Some(entered) = hang.entered.lock().unwrap().as_ref() {
                entered.send(()).ok();
            }
            let released = hang.released.lock().unwrap();
            drop(
                hang.changed
                    .wait_while(released, |released| !*released)
                    .unwrap(),
            );
        }
        Ok(HEAD.to_string())
    }
}

impl FanClock for World {
    fn now(&self) -> u64 {
        self.now.load(Ordering::SeqCst)
    }
}

fn all_present() -> Conditions {
    Conditions {
        runner_label: Some("ubuntu-24.04".to_string()),
        remote: true,
        fan_out_setting: true,
        dispatch: true,
        fan_cap: 8,
    }
}

fn runner() -> FakeRunner {
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    runner
        .script("split", json!({ "items": ["a", "b", "c"] }))
        .script("each", json!({ "summary": "did it" }))
        .script("gather", json!({ "summary": "joined" }));
    runner
}

/// A runtime running [`SPREAD`] as run [`RUN`], with the seam of `world` installed into it under
/// `conditions` through `slot`.
fn runtime(
    root: &TempDir,
    slot: &mut SeamSlot,
    world: &World,
    conditions: &Conditions,
) -> (Runtime<FakeRunner>, Installed) {
    layered_runtime(root, slot, world, conditions, "shipped")
}

/// [`runtime`] for a run whose record names `layer` and no definition commit.
fn layered_runtime(
    root: &TempDir,
    slot: &mut SeamSlot,
    world: &World,
    conditions: &Conditions,
    layer: &str,
) -> (Runtime<FakeRunner>, Installed) {
    runtime_of(root, slot, conditions, layer, SPREAD, |_label| world.seam())
}

/// [`layered_runtime`] running the definition `text`, with the seam `seam` makes.
fn runtime_of(
    root: &TempDir,
    slot: &mut SeamSlot,
    conditions: &Conditions,
    layer: &str,
    text: &str,
    seam: impl FnOnce(&str) -> FanSeam,
) -> (Runtime<FakeRunner>, Installed) {
    let mut runtime = Runtime::new(Limits::default(), runner());
    let installed = slot.install(
        |placement| runtime.set_fan_placement(placement),
        conditions,
        seam,
    );
    let mut spec = run_spec(root);
    spec.definition = parse(text).unwrap();
    runtime.add(spec).unwrap();
    let binding = binding(root);
    std::fs::create_dir_all(&binding.run_dir).unwrap();
    std::fs::write(
        binding.run_dir.join(RUN_FILE),
        format!(
            "schema = 1\nid = \"{RUN}\"\nworkflow = \"spread\"\nlayer = \"{layer}\"\n\
             task_id = \"\"\ncreated = \"2026-01-01T00:00:00Z\"\nstarted_by = \"person\"\n"
        ),
    )
    .unwrap();
    runtime.bind(RUN, binding);
    (runtime, installed)
}

fn run_spec(root: &TempDir) -> RunSpec {
    RunSpec {
        id: RUN.to_string(),
        definition: parse(SPREAD).unwrap(),
        attempt_dir: root.path().join(format!("runs/{RUN}/attempts/1")),
        loop_bound: 5,
    }
}

/// The run's binding: its record is read from its run directory.
fn binding(root: &TempDir) -> RunBinding {
    let root = root.path();
    RunBinding {
        workflow: "spread".to_string(),
        task_id: "task".to_string(),
        task_dir: root.join("task"),
        run_dir: root.join(format!("runs/{RUN}")),
        attempt_dir: root.join(format!("runs/{RUN}/attempts/1")),
        worktree: RunWorktree {
            run_dir: root.join("wt"),
            path: root.join("wt/tree"),
            branch: "run-branch".to_string(),
            git_dir: root.join("wt/git"),
        },
        checkout: TaskCheckout {
            slug: "acme/app".to_string(),
            worktree: None,
            branch: None,
        },
        inputs: Vec::new(),
        setup: Default::default(),
    }
}

fn settle(runtime: &mut Runtime<FakeRunner>) {
    for _ in 0..8 {
        runtime.tick();
    }
}

fn events(runtime: &Runtime<FakeRunner>) -> Vec<Event> {
    runtime.events(RUN).unwrap().to_vec()
}

fn each(index: u32) -> NodeKey {
    NodeKey::new("each", 1).in_branch("split", index)
}

fn started_each(runtime: &Runtime<FakeRunner>) -> Vec<NodeKey> {
    runtime
        .runner()
        .started
        .iter()
        .map(|(_, key)| key.clone())
        .filter(|key| key.node == "each")
        .collect()
}

fn placed_requests(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::FanPlaced { request, .. } => Some(request.clone()),
            _ => None,
        })
        .collect()
}

fn succeeded(runtime: &Runtime<FakeRunner>) -> bool {
    runtime.state(RUN).unwrap().lifecycle() == Lifecycle::Ended(EndState::Succeeded)
}

/// With `conditions` no seam is installed, and the spread runs inside the run as a plain fan.
fn assert_runs_inside(conditions: Conditions, unmet: &str) {
    let root = TempDir::new().unwrap();
    let world = World::new();
    let mut slot = SeamSlot::default();
    let (mut runtime, installed) = runtime(&root, &mut slot, &world, &conditions);
    match installed {
        Installed::Unmet(why) => assert_eq!(why, unmet),
        other => panic!("installed: {other:?}"),
    }
    assert!(slot.seam().is_none());
    settle(&mut runtime);

    // With no seam the runtime places nothing: it keeps the fan here, naming why.
    let events = events(&runtime);
    assert!(placed_requests(&events).is_empty());
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::FanKept { .. }))
    );
    assert_eq!(started_each(&runtime), (0..3).map(each).collect::<Vec<_>>());
    assert!(succeeded(&runtime));
    assert!(world.requests().is_empty());
}

#[test]
fn without_a_runner_label_no_seam_is_installed() {
    assert_runs_inside(
        Conditions {
            runner_label: None,
            ..all_present()
        },
        "the engine has no runner label",
    );
}

#[test]
fn without_remote_shared_writes_no_seam_is_installed() {
    assert_runs_inside(
        Conditions {
            remote: false,
            ..all_present()
        },
        "the project's shared state is not written to a remote",
    );
}

#[test]
fn with_the_fan_out_setting_off_no_seam_is_installed() {
    assert_runs_inside(
        Conditions {
            fan_out_setting: false,
            ..all_present()
        },
        "github_lanes.fan_out is off",
    );
}

#[test]
fn with_dispatch_off_no_seam_is_installed() {
    assert_runs_inside(
        Conditions {
            dispatch: false,
            ..all_present()
        },
        "switches.dispatch is off",
    );
}

#[test]
fn with_no_fan_cap_no_seam_is_installed() {
    assert_runs_inside(
        Conditions {
            fan_cap: 0,
            ..all_present()
        },
        "caps.fan_out is 0",
    );
}

/// Places [`SPREAD`]'s fan through an installed seam; the request id.
fn placed(root: &TempDir, world: &World) -> (Runtime<FakeRunner>, SeamSlot, String) {
    let mut slot = SeamSlot::default();
    let (mut runtime, installed) = runtime(root, &mut slot, world, &all_present());
    assert_eq!(installed, Installed::New);
    settle(&mut runtime);
    let requests = placed_requests(&events(&runtime));
    assert_eq!(requests.len(), 1, "one FanPlaced");
    let id = requests[0].clone();
    (runtime, slot, id)
}

#[test]
fn with_every_condition_a_spread_places_one_request_and_its_results_finish_the_run() {
    let root = TempDir::new().unwrap();
    let world = World::new();
    let (mut runtime, mut slot, id) = placed(&root, &world);

    // One seam per engine: a second install keeps the first.
    assert_eq!(
        slot.install(
            |placement| runtime.set_fan_placement(placement),
            &all_present(),
            |_| world.seam()
        ),
        Installed::Already
    );
    assert_eq!(world.requests(), vec![id.clone()]);
    let request = world.request(&id);
    assert_eq!(request.indexes, vec![IndexState::Requested; 3]);
    assert_eq!(request.label, "ubuntu-24.04");
    assert_eq!(request.node, "each");
    assert_eq!(world.refs.lock().unwrap()[&head_ref(&id)], HEAD);
    assert!(started_each(&runtime).is_empty(), "no placed key runs here");

    world.dispatch(&id, &[0, 1, 2]);
    world.list_run(&id, "completed", Some("success"));
    for index in 0..3 {
        world.finish(&id, index);
    }
    let seam = slot.seam().unwrap().clone();
    seam.poll_now(RUN);
    settle(&mut runtime);

    assert!(succeeded(&runtime));
    assert!(
        started_each(&runtime).is_empty(),
        "every branch ran elsewhere"
    );
    let finished: Vec<NodeKey> = runtime
        .state(RUN)
        .unwrap()
        .finished
        .iter()
        .filter(|finished| finished.key.node == "each")
        .map(|finished| finished.key.clone())
        .collect();
    assert_eq!(finished, (0..3).map(each).collect::<Vec<_>>());
    // The run's end gives the fan up: its records and refs go, and the worker stops.
    assert!(seam.wait_stopped(RUN, HANG_GUARD));
    assert!(world.records.lock().unwrap().is_empty());
    assert!(world.refs.lock().unwrap().is_empty());
    assert!(seam.fans(RUN).is_empty());
}

#[test]
fn a_cancel_of_the_run_cancels_its_rounds_and_stops_the_worker() {
    let root = TempDir::new().unwrap();
    let world = World::new();
    let (mut runtime, slot, id) = placed(&root, &world);
    world.dispatch(&id, &[0, 1, 2]);
    world.list_run(&id, "in_progress", None);
    let seam = slot.seam().unwrap().clone();
    seam.poll_now(RUN);

    runtime.cancel(RUN).unwrap();
    assert!(seam.wait_stopped(RUN, HANG_GUARD));
    assert_eq!(world.canceled_runs(), vec![FAN_RUN.to_string()]);
    assert!(world.records.lock().unwrap().is_empty());
    assert!(world.refs.lock().unwrap().is_empty());
    assert!(seam.runs().is_empty());
}

#[test]
fn a_failed_run_cancel_keeps_the_request_canceled_and_a_second_cancel_ends_it() {
    let root = TempDir::new().unwrap();
    let world = World::new();
    let (_runtime, slot, id) = placed(&root, &world);
    world.dispatch(&id, &[0, 1, 2]);
    world.list_run(&id, "in_progress", None);
    world
        .forge
        .push_run_cancel(Err(ForgeError::Other("the host is down".to_string())));
    let seam = slot.seam().unwrap().clone();

    let problems = seam.cancel_now(RUN);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("not canceled"), "{problems:?}");
    assert_eq!(world.request(&id).indexes, vec![IndexState::Canceled; 3]);
    assert!(world.refs.lock().unwrap().contains_key(&head_ref(&id)));
    assert_eq!(
        seam.runs(),
        vec![RUN.to_string()],
        "the worker keeps trying"
    );

    assert_eq!(seam.cancel_now(RUN), Vec::<String>::new());
    assert!(seam.wait_stopped(RUN, HANG_GUARD));
    assert_eq!(
        world.canceled_runs(),
        vec![FAN_RUN.to_string(), FAN_RUN.to_string()]
    );
    assert!(world.records.lock().unwrap().is_empty());
    assert!(world.refs.lock().unwrap().is_empty());
}

#[test]
fn the_progress_names_the_request_with_each_index_state_and_job_link() {
    let root = TempDir::new().unwrap();
    let world = World::new();
    let (_runtime, slot, id) = placed(&root, &world);
    let seam = slot.seam().unwrap().clone();
    world.dispatch(&id, &[0, 1]);
    world.list_run(&id, "in_progress", None);
    world.forge.set_run_jobs(
        FAN_RUN,
        Ok(vec![JobInfo {
            name: branch_job_name(0),
            status: "in_progress".to_string(),
            conclusion: None,
            url: job_url(0),
            started_at: Some("2027-01-15T08:00:00Z".to_string()),
        }]),
    );
    world.advance(60);
    seam.poll_now(RUN);

    let started = chrono::DateTime::parse_from_rfc3339("2027-01-15T08:00:00Z")
        .unwrap()
        .timestamp_millis();
    let expected = vec![FanProgress {
        request: id.clone(),
        node: "each".to_string(),
        indexes: vec![
            IndexProgress {
                index: 0,
                item: "a".to_string(),
                state: BranchState::Running,
                round: Some(1),
                run_url: Some(run_url()),
                job_url: Some(job_url(0)),
                started_at: Some(started),
            },
            // Its job is not listed yet: the round's run link stands for it.
            IndexProgress {
                index: 1,
                item: "b".to_string(),
                state: BranchState::Running,
                round: Some(1),
                run_url: Some(run_url()),
                job_url: None,
                started_at: None,
            },
            IndexProgress {
                index: 2,
                item: "c".to_string(),
                state: BranchState::Requested,
                ..IndexProgress::default()
            },
        ],
    }];
    assert_eq!(seam.fans(RUN), expected);

    // The lane's progress record carries it.
    let progress = Progress {
        fans: seam.fans(RUN),
        ..Progress::default()
    };
    let text = toml::to_string(&progress).unwrap();
    assert!(text.contains(&id), "{text}");
    assert_eq!(toml::from_str::<Progress>(&text).unwrap(), progress);
}

#[test]
fn a_restarted_engine_takes_the_placed_fan_up_again_and_its_results_finish_the_run() {
    let root = TempDir::new().unwrap();
    let world = World::new();
    let (mut runtime, slot, id) = placed(&root, &world);
    // The engine quits: its seam goes, and the request stays for the next one.
    runtime.quit();
    drop(runtime);
    drop(slot);
    assert_eq!(world.requests(), vec![id.clone()]);

    let mut slot = SeamSlot::default();
    let mut reloaded = Runtime::new(Limits::default(), runner());
    assert_eq!(
        slot.install(
            |placement| reloaded.set_fan_placement(placement),
            &all_present(),
            |_| world.seam()
        ),
        Installed::New
    );
    reloaded.load(run_spec(&root)).unwrap();
    reloaded.bind(RUN, binding(&root));
    settle(&mut reloaded);
    let seam = slot.seam().unwrap().clone();
    assert_eq!(seam.runs(), vec![RUN.to_string()], "a worker follows it");
    assert_eq!(
        placed_requests(&events(&reloaded)),
        vec![id.clone()],
        "it is not placed again"
    );

    world.dispatch(&id, &[0, 1, 2]);
    world.list_run(&id, "completed", Some("success"));
    for index in 0..3 {
        world.finish(&id, index);
    }
    seam.poll_now(RUN);
    settle(&mut reloaded);

    assert!(succeeded(&reloaded));
    assert!(started_each(&reloaded).is_empty(), "no placed key ran here");
    assert!(seam.wait_stopped(RUN, HANG_GUARD));
    assert!(world.records.lock().unwrap().is_empty());
    assert!(world.refs.lock().unwrap().is_empty());
}

#[test]
fn a_restarted_engine_whose_request_is_gone_runs_the_keys_itself() {
    let root = TempDir::new().unwrap();
    let world = World::new();
    let (mut runtime, slot, _id) = placed(&root, &world);
    runtime.quit();
    drop(runtime);
    drop(slot);
    world.records.lock().unwrap().clear();

    let mut slot = SeamSlot::default();
    let mut reloaded = Runtime::new(Limits::default(), runner());
    slot.install(
        |placement| reloaded.set_fan_placement(placement),
        &all_present(),
        |_| world.seam(),
    );
    reloaded.load(run_spec(&root)).unwrap();
    reloaded.bind(RUN, binding(&root));
    settle(&mut reloaded);
    let seam = slot.seam().unwrap().clone();
    assert!(seam.wait_stopped(RUN, HANG_GUARD));
    settle(&mut reloaded);

    assert_eq!(
        started_each(&reloaded),
        (0..3).map(each).collect::<Vec<_>>()
    );
    assert!(succeeded(&reloaded));
    assert!(
        world.refs.lock().unwrap().is_empty(),
        "its head ref is deleted"
    );
}

#[test]
fn a_restarted_engine_whose_request_is_corrupt_runs_the_keys_itself_and_ends_it() {
    let root = TempDir::new().unwrap();
    let world = World::new();
    let (mut runtime, slot, id) = placed(&root, &world);
    runtime.quit();
    drop(runtime);
    drop(slot);
    world.finish(&id, 0);
    world.put(request_record(&id), "not = [toml".to_string());

    let mut slot = SeamSlot::default();
    let mut reloaded = Runtime::new(Limits::default(), runner());
    slot.install(
        |placement| reloaded.set_fan_placement(placement),
        &all_present(),
        |_| world.seam(),
    );
    reloaded.load(run_spec(&root)).unwrap();
    reloaded.bind(RUN, binding(&root));
    settle(&mut reloaded);
    let seam = slot.seam().unwrap().clone();
    assert!(seam.wait_stopped(RUN, HANG_GUARD), "the worker ends it");
    settle(&mut reloaded);

    assert_eq!(
        started_each(&reloaded),
        (0..3).map(each).collect::<Vec<_>>()
    );
    assert!(succeeded(&reloaded));
    assert!(world.records.lock().unwrap().is_empty());
    assert!(world.refs.lock().unwrap().is_empty());
}

#[test]
fn a_project_run_whose_record_names_no_definition_commit_keeps_its_fan() {
    let root = TempDir::new().unwrap();
    let world = World::new();
    let mut slot = SeamSlot::default();
    let (mut runtime, _) = layered_runtime(&root, &mut slot, &world, &all_present(), "project");
    settle(&mut runtime);

    let events = events(&runtime);
    let kept: Vec<&String> = events
        .iter()
        .filter_map(|event| match event {
            Event::FanKept { reason, .. } => Some(reason),
            _ => None,
        })
        .collect();
    assert_eq!(kept.len(), 1, "{events:?}");
    assert!(kept[0].contains("no definition commit"), "{}", kept[0]);
    assert_eq!(started_each(&runtime), (0..3).map(each).collect::<Vec<_>>());
    assert!(succeeded(&runtime));
    assert!(world.requests().is_empty());
}

/// A checks node's frozen flake-rate history, as the checks node freezes it.
const HISTORY: &str = "[history]\n\"unit::flaky\" = [\"pass\", \"fail\"]\n";

#[test]
fn a_mixed_list_fan_is_placed_carrying_its_nodes_identity_and_frozen_history() {
    let root = TempDir::new().unwrap();
    let world = World::new();
    let (_runtime, slot, _id) = placed(&root, &world);
    let mut seam = slot.seam().unwrap().clone();
    let nodes = vec!["lint".to_string(), "verify".to_string()];
    let mixed = seam.place(FanSpec {
        run: RUN.to_string(),
        attempt: 1,
        workflow: "spread".to_string(),
        layer: "shipped".to_string(),
        definition_commit: None,
        fan: NodeKey::new("split", 2),
        node: "lint".to_string(),
        nodes: nodes.clone(),
        sides: Vec::new(),
        items: vec![json!("lint"), json!("verify")],
        keys: vec![NodeKey::new("lint", 0), NodeKey::new("verify", 1)],
        inputs: BTreeMap::new(),
        upstream: BTreeMap::new(),
        results: BTreeMap::new(),
        branch: "run-branch".to_string(),
        task_id: "t-7".to_string(),
        task_branch: "task-branch".to_string(),
        repository: "acme/app".to_string(),
        base_branch: "main".to_string(),
        frozen: BTreeMap::from([("verify".to_string(), HISTORY.to_string())]),
        files: BTreeMap::new(),
        started_by: None,
    });
    let Placed::Request(id) = mixed else {
        panic!("kept: {mixed:?}");
    };
    assert_eq!(
        id,
        request_id_with_nodes(
            RUN,
            1,
            &NodeKey::new("split", 2).to_string(),
            "lint",
            HEAD,
            &nodes
        )
    );
    let request = world.request(&id);
    assert_eq!(request.nodes, nodes);
    assert_eq!(request.task.as_deref(), Some("t-7"));
    assert_eq!(request.branch, "task-branch");
    assert_eq!(request.run_branch, "run-branch");
    assert_eq!(request.base_branch, "main");
    assert_eq!(
        request.frozen,
        BTreeMap::from([("verify".to_string(), HISTORY.to_string())])
    );
}

#[test]
fn a_per_item_fan_request_names_no_nodes_so_its_id_is_unchanged() {
    let root = TempDir::new().unwrap();
    let world = World::new();
    let (_runtime, _slot, id) = placed(&root, &world);
    let request = world.request(&id);
    assert!(request.nodes.is_empty());
    assert_eq!(
        id,
        request_id(RUN, 1, &NodeKey::new("split", 1).to_string(), "each", HEAD)
    );
    // The run's binding: its run branch, and no task branch or base.
    assert_eq!(request.run_branch, "run-branch");
    assert_eq!(request.base_branch, "");
}

#[test]
fn a_fan_with_sides_is_placed_carrying_them_so_each_side_index_runs_on_a_job() {
    let root = TempDir::new().unwrap();
    let world = World::new();
    let (_runtime, slot, _id) = placed(&root, &world);
    let mut seam = slot.seam().unwrap().clone();
    let sides = vec!["lint".to_string()];
    let mut spec = spread_spec(vec![json!("a"), json!("b")]);
    spec.fan = NodeKey::new("split", 4);
    spec.sides = sides.clone();
    spec.keys = vec![each(0), each(1), NodeKey::new("lint", 2)];
    let placed = seam.place(spec);
    let Placed::Request(id) = placed else {
        panic!("kept: {placed:?}");
    };
    assert_eq!(
        id,
        request_id_with_sides(
            RUN,
            1,
            &NodeKey::new("split", 4).to_string(),
            "each",
            HEAD,
            &[],
            &sides
        )
    );
    assert_ne!(
        id,
        request_id(RUN, 1, &NodeKey::new("split", 4).to_string(), "each", HEAD)
    );
    let request = world.request(&id);
    assert_eq!(request.sides, sides);
    assert_eq!(request.items, vec![json!("a"), json!("b")]);
    // One index per item and one per side.
    assert_eq!(request.indexes.len(), 3);
}

#[test]
fn a_fan_of_sides_alone_is_placed_like_one_with_items() {
    let root = TempDir::new().unwrap();
    let world = World::new();
    let (_runtime, slot, _id) = placed(&root, &world);
    let mut seam = slot.seam().unwrap().clone();
    let mut spec = spread_spec(Vec::new());
    spec.fan = NodeKey::new("split", 5);
    spec.sides = vec!["lint".to_string(), "verify".to_string()];
    spec.keys = vec![NodeKey::new("lint", 0), NodeKey::new("verify", 1)];
    let placed = seam.place(spec);
    let Placed::Request(id) = placed else {
        panic!("kept: {placed:?}");
    };
    let request = world.request(&id);
    assert!(request.items.is_empty());
    assert_eq!(
        request.sides,
        vec!["lint".to_string(), "verify".to_string()]
    );
    assert_eq!(request.indexes.len(), 2);
}

#[test]
fn a_fan_without_sides_keeps_the_request_id_it_had_before_sides() {
    let root = TempDir::new().unwrap();
    let world = World::new();
    let (_runtime, slot, _id) = placed(&root, &world);
    let mut seam = slot.seam().unwrap().clone();
    let mut spec = spread_spec(vec![json!("a")]);
    spec.fan = NodeKey::new("split", 6);
    let placed = seam.place(spec);
    let Placed::Request(id) = placed else {
        panic!("kept: {placed:?}");
    };
    let fan = NodeKey::new("split", 6).to_string();
    assert_eq!(id, request_id(RUN, 1, &fan, "each", HEAD));
    assert_eq!(id, request_id_with_nodes(RUN, 1, &fan, "each", HEAD, &[]));
    assert!(world.request(&id).sides.is_empty());
}

#[test]
fn a_checks_result_passes_its_bundle_on_to_the_run() {
    let root = TempDir::new().unwrap();
    let world = World::new();
    let (_runtime, slot, id) = placed(&root, &world);
    world.dispatch(&id, &[0, 1, 2]);
    let bundle = "schema = 1\nresult = \"{}\"\n".to_string();
    world.put(evidence_record(&id, 1, 1), bundle.clone());
    world.finish(&id, 1);
    let mut result =
        FanResult::parse(&world.records.lock().unwrap()[&result_record(&id, 1)].body).unwrap();
    result.evidence = Some(evidence_key(&id, 1, 1));
    world.put(result_record(&id, 1), result.to_toml_string());
    let mut seam = slot.seam().unwrap().clone();
    seam.poll_now(RUN);
    let news = seam.news();
    let bundles: Vec<(NodeKey, Option<String>)> = news
        .iter()
        .filter_map(|news| match news {
            FanNews::Finished { key, bundle, .. } => Some((key.clone(), bundle.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(bundles, vec![(each(1), Some(bundle))]);
}

#[test]
fn a_request_still_being_ended_is_not_placed_again() {
    let root = TempDir::new().unwrap();
    let world = World::new();
    let (_runtime, slot, id) = placed(&root, &world);
    world.dispatch(&id, &[0, 1, 2]);
    world.list_run(&id, "in_progress", None);
    world
        .forge
        .push_run_cancel(Err(ForgeError::Other("the host is down".to_string())));
    let mut seam = slot.seam().unwrap().clone();
    assert_eq!(seam.cancel_now(RUN).len(), 1);

    let again = seam.place(FanSpec {
        run: RUN.to_string(),
        attempt: 1,
        workflow: "spread".to_string(),
        layer: "shipped".to_string(),
        definition_commit: None,
        fan: NodeKey::new("split", 1),
        node: "each".to_string(),
        nodes: vec!["each".to_string(); 3],
        sides: Vec::new(),
        items: vec![json!("a"), json!("b"), json!("c")],
        keys: (0..3).map(each).collect(),
        inputs: BTreeMap::new(),
        upstream: BTreeMap::new(),
        results: BTreeMap::new(),
        branch: "run-branch".to_string(),
        task_id: String::new(),
        task_branch: String::new(),
        repository: "acme/app".to_string(),
        base_branch: String::new(),
        frozen: BTreeMap::new(),
        files: BTreeMap::new(),
        started_by: None,
    });
    match again {
        Placed::Kept(reason) => assert!(reason.contains("still being ended"), "{reason}"),
        other => panic!("placed: {other:?}"),
    }

    // The end that was under way finishes as before.
    assert_eq!(seam.cancel_now(RUN), Vec::<String>::new());
    assert!(seam.wait_stopped(RUN, HANG_GUARD));
    assert!(world.records.lock().unwrap().is_empty());
    assert!(world.refs.lock().unwrap().is_empty());
}

#[test]
fn a_branch_failure_keeps_its_reason_by_label_or_by_name() {
    let key = each(0);
    let hosted = |reason: &str| bongos_hosted_model::fan::Failure {
        reason: reason.to_string(),
        detail: "why".to_string(),
    };
    for reason in FailureReason::ALL {
        let failure = failure_of(&hosted(reason.label()), &key);
        assert_eq!(failure.reason, reason, "label {}", reason.label());
        assert_eq!(failure.detail, "why");
        assert_eq!(failure.node, Some(key.clone()));
        let name = serde_json::to_value(reason).unwrap();
        let name = name.as_str().unwrap();
        assert_eq!(
            failure_of(&hosted(name), &key).reason,
            reason,
            "name {name}"
        );
    }
    let cancelled = failure_of(&hosted(CANCELLED), &key);
    assert_eq!(cancelled.reason, FailureReason::InterruptedNotResumed);
    assert_eq!(cancelled.detail, format!("{CANCELLED}: why"));
    let unknown = failure_of(&hosted("something new"), &key);
    assert_eq!(unknown.reason, FailureReason::AgentExitedNonzero);
}

/// The hosted settings with `fan.wait_policy` set to `policy` (and `allow_local` for `local`).
fn budget_settings(policy: WaitPolicy) -> HostedSettings {
    let mut settings = HostedSettings::default();
    settings.fan.wait_policy = policy;
    settings.fan.allow_local = policy == WaitPolicy::Local;
    settings
}

/// A world whose seam runs with `github_lanes.job_budget` `on` under `policy`.
fn budget_world(on: bool, policy: WaitPolicy) -> World {
    let world = World::new();
    *world.budget.lock().unwrap() = Some((on, budget_settings(policy)));
    world
}

fn kept_reasons(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::FanKept { reason, .. } => Some(reason.clone()),
            _ => None,
        })
        .collect()
}

/// A runtime of [`SPREAD`] with `world`'s seam installed whose head pushes fail.
fn failing_push(root: &TempDir, world: &World) -> (Runtime<FakeRunner>, SeamSlot) {
    world.push_fails.store(true, Ordering::SeqCst);
    let mut slot = SeamSlot::default();
    let (runtime, installed) = runtime(root, &mut slot, world, &all_present());
    assert_eq!(installed, Installed::New);
    (runtime, slot)
}

#[test]
fn with_the_budget_off_a_failed_placement_keeps_the_fan_as_before() {
    let root = TempDir::new().unwrap();
    // The policy is never read with the budget off.
    let world = budget_world(false, WaitPolicy::GiveBack);
    let (mut runtime, _slot) = failing_push(&root, &world);
    settle(&mut runtime);

    let kept = kept_reasons(&events(&runtime));
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert!(kept[0].contains("the head was not pushed"), "{}", kept[0]);
    assert_eq!(started_each(&runtime), (0..3).map(each).collect::<Vec<_>>());
    assert!(succeeded(&runtime));
    assert_eq!(runtime.given_back(RUN), None);
}

#[test]
fn under_the_local_policy_a_failed_placement_keeps_the_fan() {
    let root = TempDir::new().unwrap();
    let world = budget_world(true, WaitPolicy::Local);
    let (mut runtime, _slot) = failing_push(&root, &world);
    settle(&mut runtime);

    assert_eq!(kept_reasons(&events(&runtime)).len(), 1);
    assert_eq!(started_each(&runtime), (0..3).map(each).collect::<Vec<_>>());
    assert!(succeeded(&runtime));
}

fn poll_seconds() -> u64 {
    u64::from(budget_settings(WaitPolicy::Wait).fan.poll_seconds)
}

fn pushes(world: &World) -> u64 {
    world.pushes.load(Ordering::SeqCst)
}

#[test]
fn under_wait_a_failed_placement_is_tried_again_once_per_poll_interval() {
    let root = TempDir::new().unwrap();
    let world = budget_world(true, WaitPolicy::Wait);
    let (mut runtime, slot) = failing_push(&root, &world);
    settle(&mut runtime);

    let events_now = events(&runtime);
    assert!(kept_reasons(&events_now).is_empty(), "{events_now:?}");
    assert!(placed_requests(&events_now).is_empty());
    assert!(started_each(&runtime).is_empty(), "no branch runs here");
    assert!(world.requests().is_empty());
    // Every tick offered the spread, but the worker tried it once: its next try is not due.
    let tried = pushes(&world);
    assert_eq!(tried, 1);

    // The remote takes the push again, but nothing is tried before the poll interval is up.
    world.push_fails.store(false, Ordering::SeqCst);
    world.advance(poll_seconds() - 1);
    settle(&mut runtime);
    assert_eq!(pushes(&world), tried);
    assert!(placed_requests(&events(&runtime)).is_empty());

    // Once it is up, the next tick places the fan.
    world.advance(1);
    runtime.tick();
    let requests = placed_requests(&events(&runtime));
    assert_eq!(requests.len(), 1, "{:?}", events(&runtime));
    assert_eq!(world.requests(), requests);
    assert!(kept_reasons(&events(&runtime)).is_empty());
    assert!(started_each(&runtime).is_empty());
    runtime.cancel(RUN).unwrap();
    assert!(slot.seam().unwrap().wait_stopped(RUN, HANG_GUARD));
}

#[test]
fn under_wait_a_placement_failing_past_wait_minutes_keeps_waiting_and_tells_once() {
    let world = budget_world(true, WaitPolicy::Wait);
    world.push_fails.store(true, Ordering::SeqCst);
    let mut seam = world.seam();
    let wait_minutes = u64::from(budget_settings(WaitPolicy::Wait).fan.wait_minutes);
    let wait = wait_minutes * 60;
    let long_count = |told: &[FanNews]| {
        told.iter()
            .filter(|news| matches!(news, FanNews::WaitedLong { .. }))
            .count()
    };
    let mut told: Vec<FanNews> = Vec::new();

    assert!(matches!(
        seam.place(spread_spec(vec![json!("a")])),
        Placed::Wait(_)
    ));
    told.extend(seam.news());

    // Tried once per interval, still waiting and nothing told just before `fan.wait_minutes`.
    let mut waited = 0;
    while waited + poll_seconds() < wait {
        world.advance(poll_seconds());
        waited += poll_seconds();
        let answer = seam.place(spread_spec(vec![json!("a")]));
        assert!(
            matches!(answer, Placed::Wait(_)),
            "{answer:?} after {waited} s"
        );
        told.extend(seam.news());
        assert_eq!(long_count(&told), 0, "told too early, after {waited} s");
    }
    world.advance(wait - waited);
    let answer = seam.place(spread_spec(vec![json!("a")]));
    assert!(
        matches!(answer, Placed::Wait(_)),
        "{answer:?} at wait_minutes"
    );
    told.extend(seam.news());
    assert_eq!(long_count(&told), 1, "{told:?}");

    // Past the limit the seam keeps waiting, trying every interval, and never tells again.
    for _ in 0..5 {
        world.advance(poll_seconds());
        let answer = seam.place(spread_spec(vec![json!("a")]));
        assert!(
            matches!(answer, Placed::Wait(_)),
            "{answer:?} past wait_minutes"
        );
        told.extend(seam.news());
    }

    let long: Vec<&FanNews> = told
        .iter()
        .filter(|news| matches!(news, FanNews::WaitedLong { .. }))
        .collect();
    assert_eq!(long.len(), 1, "{told:?}");
    match long[0] {
        FanNews::WaitedLong {
            run,
            minutes,
            policy,
            ..
        } => {
            assert_eq!(run, RUN);
            assert_eq!(*minutes, wait_minutes);
            assert_eq!(policy, "wait");
        }
        other => panic!("{other:?}"),
    }
    seam.cancel(RUN);
    assert!(seam.wait_stopped(RUN, HANG_GUARD));
}

#[test]
fn a_worker_that_stopped_or_did_not_answer_follows_the_wait_policy() {
    let config = |budget: bool, policy: WaitPolicy| SeamConfig {
        settings: budget_settings(policy),
        budget,
        label: "ubuntu-24.04".to_string(),
        driver: Some(driver_run()),
        class: WorkClass::Step,
        tick: Duration::from_secs(3600),
    };
    let why = || "the placement worker did not answer".to_string();
    // Off the budget, and under `local` with `allow_local`, the fan runs inside the run.
    for (budget, policy) in [(false, WaitPolicy::GiveBack), (true, WaitPolicy::Local)] {
        assert_eq!(
            config(budget, policy).worker_failed(why()),
            Placed::Kept(why()),
            "{budget} {policy:?}"
        );
    }
    // Under `wait` it waits, to be tried again.
    assert_eq!(
        config(true, WaitPolicy::Wait).worker_failed(why()),
        Placed::Wait(why())
    );
    // Under `local` without `allow_local` it never falls back inside the run.
    let mut strict = config(true, WaitPolicy::Local);
    strict.settings.fan.allow_local = false;
    assert_eq!(strict.worker_failed(why()), Placed::Wait(why()));
    match config(true, WaitPolicy::GiveBack).worker_failed(why()) {
        Placed::GiveBack { class, reason } => {
            assert_eq!(class, "fan-waited");
            assert!(reason.contains(&why()), "{reason}");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn under_wait_a_worker_that_does_not_answer_is_not_asked_again_until_it_answers() {
    let world = budget_world(true, WaitPolicy::Wait);
    let hang = world.tip_hang.clone();
    hang.on.store(true, Ordering::SeqCst);
    // The hang lasts a whole poll interval of the seam's clock.
    hang.seconds.store(poll_seconds(), Ordering::SeqCst);
    let (entered, entered_now) = std::sync::mpsc::channel();
    *hang.entered.lock().unwrap() = Some(entered);
    let entered_now = Mutex::new(entered_now);
    // The seam waits for the answer until the worker is hung (the clock moved on), then gives up.
    let waits = Arc::new(AtomicU64::new(0));
    let waited = waits.clone();
    let mut seam = world.seam().with_answer_wait(Arc::new(
        move |answer: &std::sync::mpsc::Receiver<Placed>| {
            waited.fetch_add(1, Ordering::SeqCst);
            entered_now
                .lock()
                .unwrap()
                .recv_timeout(HANG_GUARD)
                .unwrap();
            answer.try_recv().ok()
        },
    ));
    let no_answer = Placed::Wait("the placement worker did not answer".to_string());
    let asked = || {
        (
            hang.reads.load(Ordering::SeqCst),
            waits.load(Ordering::SeqCst),
        )
    };

    assert_eq!(seam.place(spread_spec(vec![json!("a")])), no_answer);
    assert_eq!(asked(), (1, 1));

    // The next try is a full interval after the wait ended, not after it began.
    world.advance(poll_seconds() - 1);
    assert_eq!(seam.place(spread_spec(vec![json!("a")])), no_answer);
    assert_eq!(asked(), (1, 1));

    // Once due, the worker has not answered yet: the try waits again without asking it, so
    // the runtime's thread is not held and no second placement queues behind the first.
    world.advance(1);
    assert_eq!(seam.place(spread_spec(vec![json!("a")])), no_answer);
    assert_eq!(asked(), (1, 1));
    // Nor is another spread of the run sent to it.
    let mut other = spread_spec(vec![json!("b")]);
    other.fan = NodeKey::new("split", 2);
    assert_eq!(seam.place(other), no_answer);
    assert_eq!(asked(), (1, 1));
    // And the try after is again a full interval away.
    world.advance(poll_seconds() - 1);
    assert_eq!(seam.place(spread_spec(vec![json!("a")])), no_answer);
    assert_eq!(asked(), (1, 1));

    // The worker answers at last (a poll is taken only after the placement it was hung in); the
    // next due try takes that answer.
    hang.release();
    seam.poll_now(RUN);
    world.advance(1);
    let Placed::Request(id) = seam.place(spread_spec(vec![json!("a")])) else {
        panic!("the late answer was not taken");
    };
    assert_eq!(world.requests(), vec![id]);
    assert_eq!(asked(), (1, 1));
    seam.cancel(RUN);
    assert!(seam.wait_stopped(RUN, HANG_GUARD));
}

/// The spec of [`SPREAD`]'s spread as the runtime offers it, with `items`.
fn spread_spec(items: Vec<serde_json::Value>) -> FanSpec {
    FanSpec {
        run: RUN.to_string(),
        attempt: 1,
        workflow: "spread".to_string(),
        layer: "shipped".to_string(),
        definition_commit: None,
        fan: NodeKey::new("split", 1),
        node: "each".to_string(),
        nodes: Vec::new(),
        sides: Vec::new(),
        keys: (0..items.len() as u32).map(each).collect(),
        items,
        inputs: BTreeMap::new(),
        upstream: BTreeMap::new(),
        results: BTreeMap::new(),
        branch: "run-branch".to_string(),
        task_id: String::new(),
        task_branch: String::new(),
        repository: "acme/app".to_string(),
        base_branch: String::new(),
        frozen: BTreeMap::new(),
        files: BTreeMap::new(),
        started_by: None,
    }
}

#[test]
fn under_the_budget_the_other_static_keeps_still_keep_the_fan() {
    for policy in [WaitPolicy::Wait, WaitPolicy::GiveBack] {
        // The parts of the run's worker are not built: the code repository is not declared.
        let world = budget_world(true, policy);
        world.parts_fail.store(true, Ordering::SeqCst);
        match world.seam().place(spread_spec(vec![json!("a")])) {
            Placed::Kept(reason) => assert!(reason.contains("is declared"), "{reason}"),
            other => panic!("{policy:?}: {other:?}"),
        }

        // The engine does not run in a hosted job.
        let world = budget_world(true, policy);
        world.no_driver.store(true, Ordering::SeqCst);
        match world.seam().place(spread_spec(vec![json!("a")])) {
            Placed::Kept(reason) => assert!(reason.contains("hosted job"), "{reason}"),
            other => panic!("{policy:?}: {other:?}"),
        }

        // No items.
        let world = budget_world(true, policy);
        let seam = world.seam();
        match seam.clone().place(spread_spec(Vec::new())) {
            Placed::Kept(reason) => assert_eq!(reason, "no items"),
            other => panic!("{policy:?}: {other:?}"),
        }
        assert!(seam.wait_stopped(RUN, HANG_GUARD));
        assert!(world.requests().is_empty());
    }
}

#[test]
fn under_the_budget_a_run_kept_for_its_parts_runs_inside() {
    let root = TempDir::new().unwrap();
    let world = budget_world(true, WaitPolicy::GiveBack);
    world.parts_fail.store(true, Ordering::SeqCst);
    let mut slot = SeamSlot::default();
    let (mut runtime, _) = runtime(&root, &mut slot, &world, &all_present());
    settle(&mut runtime);

    assert_eq!(kept_reasons(&events(&runtime)).len(), 1);
    assert_eq!(started_each(&runtime), (0..3).map(each).collect::<Vec<_>>());
    assert!(succeeded(&runtime));
    assert_eq!(runtime.given_back(RUN), None);
}

#[test]
fn under_give_back_a_failed_placement_gives_the_run_back_uncounted() {
    let root = TempDir::new().unwrap();
    let world = budget_world(true, WaitPolicy::GiveBack);
    let (mut runtime, _slot) = failing_push(&root, &world);
    settle(&mut runtime);

    let given = runtime.given_back(RUN).cloned().unwrap();
    assert_eq!(given.class, "fan-waited");
    assert!(
        given.reason.contains("the head was not pushed"),
        "{}",
        given.reason
    );
    assert!(kept_reasons(&events(&runtime)).is_empty());
    assert!(started_each(&runtime).is_empty(), "no branch runs here");
}

#[test]
fn under_the_budget_a_statically_kept_fan_still_runs_inside_with_its_reason() {
    for policy in [WaitPolicy::Wait, WaitPolicy::GiveBack] {
        let root = TempDir::new().unwrap();
        let world = budget_world(true, policy);
        let mut slot = SeamSlot::default();
        let (mut runtime, _) = layered_runtime(&root, &mut slot, &world, &all_present(), "project");
        settle(&mut runtime);

        let kept = kept_reasons(&events(&runtime));
        assert_eq!(kept.len(), 1, "{policy:?}: {kept:?}");
        assert!(kept[0].contains("no definition commit"), "{}", kept[0]);
        assert_eq!(started_each(&runtime), (0..3).map(each).collect::<Vec<_>>());
        assert!(succeeded(&runtime));
        assert_eq!(runtime.given_back(RUN), None);
        assert!(world.requests().is_empty());
    }
}

#[test]
fn a_run_given_back_ends_as_given_back_and_no_branch_ran_on_the_driver() {
    let root = TempDir::new().unwrap();
    let world = budget_world(true, WaitPolicy::GiveBack);
    let (mut runtime, slot, id) = placed(&root, &world);
    let seam = slot.seam().unwrap().clone();
    // No hosted job takes a branch within `fan.wait_minutes`.
    let wait = u64::from(budget_settings(WaitPolicy::GiveBack).fan.wait_minutes);
    world.advance(wait * 60 + 1);
    seam.poll_now(RUN);
    world.advance(3600);
    seam.poll_now(RUN);
    settle(&mut runtime);

    let given = runtime.given_back(RUN).cloned().unwrap();
    assert_eq!(given.class, "fan-waited");
    assert!(given.reason.contains(&id), "{}", given.reason);
    assert!(world.requests().is_empty(), "the request is gone");
    assert!(world.refs.lock().unwrap().is_empty());
    assert!(started_each(&runtime).is_empty(), "no branch ran here");
    let finished = runtime
        .state(RUN)
        .unwrap()
        .finished
        .iter()
        .filter(|finished| finished.key.node == "each")
        .count();
    assert_eq!(finished, 0, "no branch ran on the driver");

    // The job's cancel ends the run as given back.
    runtime.cancel(RUN).unwrap();
    let events = events(&runtime);
    let note = events
        .iter()
        .find_map(|event| match event {
            Event::Ended {
                note: Some(note), ..
            } => Some(note.clone()),
            _ => None,
        })
        .unwrap();
    assert!(note.starts_with("given back (fan-waited): "), "{note}");
    assert!(events.last() == Some(&Event::Cancelled), "{events:?}");
    assert!(seam.wait_stopped(RUN, HANG_GUARD));
}

/// An auto fan of 2 to 8 branches, which the seam places.
fn auto_spread() -> String {
    SPREAD.replace(
        "spread = true }",
        "spread = true, width = \"auto\", min_width = 2, max_width = 8 }",
    )
}

/// The settings behind the budget tables: 20 hosted jobs, 16 for work, 8 of them for fans.
fn twenty() -> HostedSettings {
    HostedSettings::parse("schema = 1\n[caps]\nhosted_jobs = 20\n").unwrap()
}

fn pass_record(live: Option<u32>, fan_live: Option<u32>) -> String {
    bongos_hosted::dispatch::PassRecord {
        live,
        fan_live,
        ..Default::default()
    }
    .to_toml_string()
}

fn pass_key() -> RecordKey {
    RecordKey::Hosted(bongos_hosted::dispatch::PASS_RECORD.to_string())
}

fn width_with(settings: HostedSettings, body: Option<String>) -> Option<u32> {
    let world = World::new();
    if let Some(body) = body {
        world.put(pass_key(), body);
    }
    world.seam_with(settings, true).auto_width(RUN, "app", 2, 8)
}

#[test]
fn the_width_is_the_free_jobs_between_the_minimum_and_the_maximum() {
    // Free: the fan cap (8) less the fan jobs live, and the work total (16) less the jobs live.
    let record = |live, fan_live| Some(pass_record(Some(live), Some(fan_live)));
    assert_eq!(width_with(twenty(), record(11, 3)), Some(5));
    assert_eq!(width_with(twenty(), record(15, 0)), Some(2), "one free");
    assert_eq!(
        width_with(twenty(), record(0, 0)),
        Some(8),
        "more than the maximum"
    );
    let sixty = HostedSettings::parse("schema = 1\n[caps]\nhosted_jobs = 60\n").unwrap();
    assert_eq!(width_with(sixty, record(0, 0)), Some(8));
}

#[test]
fn a_missing_or_unreadable_pass_record_gives_the_minimum() {
    assert_eq!(width_with(twenty(), None), Some(2));
    assert_eq!(
        width_with(twenty(), Some("not = [ toml".to_string())),
        Some(2)
    );
    assert_eq!(
        width_with(twenty(), Some(pass_record(None, None))),
        Some(2),
        "a pass that wrote no counts"
    );
}

#[test]
fn without_the_job_budget_the_seam_chooses_no_width() {
    let world = World::new();
    world.put(pass_key(), pass_record(Some(0), Some(0)));
    let mut seam = world.seam_with(twenty(), false);
    assert_eq!(seam.auto_width(RUN, "app", 2, 8), None);
}

#[test]
fn an_auto_fan_with_one_free_job_requests_its_minimum_and_waits() {
    let root = TempDir::new().unwrap();
    let world = World::new();
    world.put(pass_key(), pass_record(Some(15), Some(0)));
    let mut slot = SeamSlot::default();
    let (mut runtime, installed) = runtime_of(
        &root,
        &mut slot,
        &all_present(),
        "shipped",
        &auto_spread(),
        |_| world.seam_with(twenty(), true),
    );
    assert_eq!(installed, Installed::New);
    settle(&mut runtime);

    let events = events(&runtime);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::FanWidthChosen { width: 2, .. }))
    );
    let id = placed_requests(&events).remove(0);
    let request = world.request(&id);
    assert_eq!(request.indexes, vec![IndexState::Requested; 2]);
    assert_eq!(
        request.items,
        vec![
            json!({ "shard": 1, "of": 2 }),
            json!({ "shard": 2, "of": 2 })
        ]
    );
    assert!(
        started_each(&runtime).is_empty(),
        "the branches wait, placed"
    );
}

/// [`SPREAD`] with `each` declaring a report and optional notes.
fn spread_with_files() -> String {
    let text = SPREAD.replace(
        "[nodes.each]\nkind = \"agent\"\n",
        "[nodes.each]\nkind = \"agent\"\nfiles = [\n  { name = \"report\", path = \"out/report.md\" },\n  \
         { name = \"notes\", path = \"out/notes.md\", optional = true },\n]\n",
    );
    assert_ne!(text, SPREAD);
    text
}

/// The report of each branch, and the notes branch 1 alone writes.
fn branch_files(index: u32) -> Vec<(&'static str, &'static str, Option<String>)> {
    vec![
        ("report", "out/report.md", Some(format!("report {index}"))),
        (
            "notes",
            "out/notes.md",
            (index == 1).then(|| "noted".to_string()),
        ),
    ]
}

/// The branch job of `index` wrote its file records and a result reporting them, with the
/// result the local runner gives.
fn finish_with_files(world: &World, id: &str, index: u32) {
    let mut files = Vec::new();
    for (slot, (name, path, body)) in branch_files(index).into_iter().enumerate() {
        let slot = slot as u8;
        if let Some(body) = &body {
            world.put(file_record(id, index, 1, slot), body.clone());
        }
        files.push(FileReport {
            slot,
            name: name.to_string(),
            path: path.to_string(),
            bytes: body.as_ref().map_or(0, |body| body.len() as u64),
            missing: body.is_none(),
            sha256: String::new(),
            record: body.is_some().then(|| file_key(id, index, 1, slot)),
        });
    }
    world.finish(id, index);
    let mut result =
        FanResult::parse(&world.records.lock().unwrap()[&result_record(id, index)].body).unwrap();
    result.result = Some(json!({ "summary": "did it" }));
    result.files = files;
    world.put(result_record(id, index), result.to_toml_string());
}

/// What a run leaves of its files: the landings in its log, every file of its folder by relative
/// path, and the results of its state document.
fn landed_files(
    root: &TempDir,
    runtime: &Runtime<FakeRunner>,
) -> (
    Vec<Event>,
    BTreeMap<String, String>,
    BTreeMap<String, serde_json::Value>,
) {
    let landings = events(runtime)
        .into_iter()
        .filter(|event| matches!(event, Event::FilesLanded { .. }))
        .collect();
    let folder = root.path().join(format!("runs/{RUN}/attempts/1/files"));
    let mut files = BTreeMap::new();
    let mut pending = vec![folder.clone()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                let relative = path.strip_prefix(&folder).unwrap().display().to_string();
                files.insert(relative, std::fs::read_to_string(&path).unwrap());
            }
        }
    }
    let state = runtime.state(RUN).unwrap();
    let results = bongos_workflow_model::state_doc::results_of(&state, |_| true)
        .into_iter()
        .map(|(node, results)| (node, serde_json::to_value(results).unwrap()))
        .collect();
    (landings, files, results)
}

#[test]
fn hosted_files_land_as_a_local_run_lands_them() {
    let text = spread_with_files();

    // The fan placed through the seam: the request names each node's files, and each branch
    // job reports its files with their records.
    let hosted_root = TempDir::new().unwrap();
    let world = World::new();
    let mut slot = SeamSlot::default();
    let (mut hosted, installed) = runtime_of(
        &hosted_root,
        &mut slot,
        &all_present(),
        "shipped",
        &text,
        |_| world.seam(),
    );
    assert_eq!(installed, Installed::New);
    settle(&mut hosted);
    let requests = placed_requests(&events(&hosted));
    assert_eq!(requests.len(), 1);
    let id = requests[0].clone();
    assert_eq!(
        world.request(&id).files,
        BTreeMap::from([(
            "each".to_string(),
            vec!["report".to_string(), "notes".to_string()]
        )])
    );
    world.dispatch(&id, &[0, 1, 2]);
    world.list_run(&id, "completed", Some("success"));
    for index in 0..3 {
        finish_with_files(&world, &id, index);
    }
    let seam = slot.seam().unwrap().clone();
    seam.poll_now(RUN);
    settle(&mut hosted);
    assert!(succeeded(&hosted));
    assert!(started_each(&hosted).is_empty());
    // The run's end sweeps the request's file records with the rest.
    assert!(seam.wait_stopped(RUN, HANG_GUARD));
    assert!(world.records.lock().unwrap().is_empty());

    // The same run inside, its branches' files in their worktrees.
    let local_root = TempDir::new().unwrap();
    for index in 0..3 {
        for (_, path, body) in branch_files(index) {
            let Some(body) = body else { continue };
            let path = bongos_workflow::worktrees::branch_worktree_path(
                &local_root.path().join("wt"),
                "split",
                index,
            )
            .join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
    }
    let mut local_slot = SeamSlot::default();
    let inside = Conditions {
        runner_label: None,
        ..all_present()
    };
    let (mut local, _) = runtime_of(
        &local_root,
        &mut local_slot,
        &inside,
        "shipped",
        &text,
        |_| world.seam(),
    );
    settle(&mut local);
    assert!(succeeded(&local));
    assert_eq!(started_each(&local).len(), 3);

    let hosted_files = landed_files(&hosted_root, &hosted);
    assert_eq!(hosted_files.0.len(), 3);
    assert_eq!(hosted_files.1["each/1/notes"], "noted");
    assert_eq!(hosted_files, landed_files(&local_root, &local));
}

//! Tests of the fan placement seam of a hosted lane job: with any condition missing no seam is
//! installed and a spread fan runs inside its run; with all present a spread is placed as one
//! request, its results come back to the run, a cancel ends its rounds and the worker stops with
//! the run's end, and the progress names each branch with its state and job link. The store,
//! the code repository, the clock and the forge are fakes in memory; nothing sleeps.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bongos_forge::{CallOptions, FakeForge, ForgeError, JobInfo, RepoRef, RunInfo};
use bongos_hosted::dispatch::{PassWrite, Records, Stored};
use bongos_hosted::fan::{FanClock, FanGit, FanStore};
use bongos_hosted_model::HostedSettings;
use bongos_hosted_model::fan::{
    FAN_FILE, FanRequest, FanResult, IndexState, branch_job_name, branch_ref, head_ref,
    mark_dispatched, request_record, result_record, round_run_name,
};
use bongos_hosted_model::note::HostedRun;
use bongos_lanes_model::{BranchState, FanProgress, IndexProgress, Progress};
use bongos_project_repo_model::authority::RecordKey;
use bongos_workflow::runtime::fake::FakeRunner;
use bongos_workflow::runtime::{RunSpec, Runtime};
use bongos_workflow_model::record::{EndState, Lifecycle};
use bongos_workflow_model::{Event, Limits, NodeKey, parse};
use serde_json::json;
use tempfile::TempDir;

use crate::fan_seam::{
    Conditions, FanSeam, Installed, PartsFactory, SeamConfig, SeamGit, SeamParts, SeamSlot,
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

    fn seam(&self) -> FanSeam {
        let world = self.clone();
        let parts: PartsFactory = Arc::new(move |_repository: &str| Ok(world.parts()));
        FanSeam::new(
            SeamConfig {
                settings: HostedSettings::default(),
                label: "ubuntu-24.04".to_string(),
                driver: Some(HostedRun {
                    run_id: "4242".to_string(),
                    attempt: 1,
                    url: "https://example.invalid/runs/4242".to_string(),
                }),
                // Only the tests' calls drive the worker.
                tick: Duration::from_secs(3600),
            },
            parts,
        )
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
    let mut runtime = Runtime::new(Limits::default(), runner());
    let installed = slot.install(&mut runtime, conditions, |_label| world.seam());
    runtime
        .add(RunSpec {
            id: RUN.to_string(),
            definition: parse(SPREAD).unwrap(),
            attempt_dir: root.path().join(format!("runs/{RUN}/attempts/1")),
            loop_bound: 5,
        })
        .unwrap();
    (runtime, installed)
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

    // With no seam the runtime offers no spread for placement: the fan is a plain one.
    let events = events(&runtime);
    assert!(placed_requests(&events).is_empty());
    assert!(
        !events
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
        slot.install(&mut runtime, &all_present(), |_| world.seam()),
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

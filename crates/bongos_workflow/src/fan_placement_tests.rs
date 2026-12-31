//! Tests of placing a spreading fan-out through the runtime's placement seam, with a fake seam:
//! a kept fan runs as a plain one, a placed fan is one `FanPlaced`, its news finishes or returns
//! its keys, and a reload, a quit, a drain and a cancel treat placed keys as running elsewhere.

use std::path::Path;
use std::sync::{Arc, Mutex};

use bongos_workflow_model::record::{EndState, Lifecycle};
use bongos_workflow_model::{Event, Limits, NodeKey, SpreadLimit, parse, replay};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::builtin_nodes::NodeSubject;
use crate::fan_placement::{
    self, Adopt, FanNews, FanPlacement, FanSpec, Placed, set_spread_limit, static_check,
};
use crate::runtime::fake::FakeRunner;
use crate::runtime::{RunSpec, Runtime};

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

/// What the fake seam was asked and what it answers.
#[derive(Default)]
struct Seam {
    /// The answer to every `place`; a request `req-<n>` when `None`.
    answer: Option<Placed>,
    /// `place` panics.
    panics: bool,
    specs: Vec<FanSpec>,
    news: Vec<FanNews>,
    cancelled: Vec<String>,
    adopted: Vec<Adopt>,
    /// The answer to every `auto_width`; none leaves the width to the runtime.
    width: Option<u32>,
    /// Each `auto_width` asked, as `(run, min, max)`.
    asks: Vec<(String, u32, u32)>,
}

#[derive(Clone, Default)]
struct FakePlacement(Arc<Mutex<Seam>>);

impl FakePlacement {
    fn seam(&self) -> std::sync::MutexGuard<'_, Seam> {
        self.0.lock().unwrap()
    }

    fn tell(&self, news: FanNews) {
        self.seam().news.push(news);
    }
}

impl FanPlacement for FakePlacement {
    fn place(&mut self, spec: FanSpec) -> Placed {
        let mut seam = self.seam();
        if seam.panics {
            drop(seam);
            panic!("the fake placement failed");
        }
        seam.specs.push(spec);
        let count = seam.specs.len();
        seam.answer
            .clone()
            .unwrap_or_else(|| Placed::Request(format!("req-{count}")))
    }

    fn news(&mut self) -> Vec<FanNews> {
        std::mem::take(&mut self.seam().news)
    }

    fn cancel(&mut self, run: &str) {
        self.seam().cancelled.push(run.to_string());
    }

    fn adopt(&mut self, fan: Adopt) {
        self.seam().adopted.push(fan);
    }

    fn auto_width(&mut self, run: &str, _repository: &str, min: u32, max: u32) -> Option<u32> {
        let mut seam = self.seam();
        seam.asks.push((run.to_string(), min, max));
        seam.width
    }
}

const RUN: &str = "01890a5d-ac96-774b-bcce-b30200000001";

fn spec(root: &Path, text: &str) -> RunSpec {
    RunSpec {
        id: RUN.to_string(),
        definition: parse(text).unwrap(),
        attempt_dir: root.join(format!("runs/{RUN}/attempts/1")),
        loop_bound: 5,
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

/// A runtime running `text` as run [`RUN`], with `placement` when given.
fn runtime(root: &Path, text: &str, placement: Option<&FakePlacement>) -> Runtime<FakeRunner> {
    let mut runtime = Runtime::new(Limits::default(), runner());
    if let Some(placement) = placement {
        runtime.set_fan_placement(Box::new(placement.clone()));
    }
    runtime.add(spec(root, text)).unwrap();
    runtime
}

/// Ticks `runtime` as often as a run of [`SPREAD`] needs to settle.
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

fn keys() -> Vec<NodeKey> {
    (0..3).map(each).collect()
}

fn placed_count(events: &[Event]) -> usize {
    events
        .iter()
        .filter(|event| matches!(event, Event::FanPlaced { .. }))
        .count()
}

fn kept_reason(events: &[Event]) -> Option<String> {
    events.iter().find_map(|event| match event {
        Event::FanKept { reason, .. } => Some(reason.clone()),
        _ => None,
    })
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

fn finished(key: NodeKey, summary: &str) -> FanNews {
    FanNews::Finished {
        run: RUN.to_string(),
        key,
        outcome: Ok(json!({ "summary": summary })),
        cost_usd: 0.0,
        elapsed_ms: 0,
        bundle: None,
        files: Vec::new(),
    }
}

/// The run's merges in order, and its finishes by key with their results.
fn tree(events: &[Event]) -> (Vec<Event>, Vec<(NodeKey, Option<Value>)>) {
    let merges = events
        .iter()
        .filter(|event| matches!(event, Event::BranchMerged { .. }))
        .cloned()
        .collect();
    let mut finishes: Vec<(NodeKey, Option<Value>)> = replay(events)
        .finished
        .into_iter()
        .map(|finished| (finished.key, finished.result))
        .collect();
    finishes.sort_by(|a, b| a.0.cmp(&b.0));
    (merges, finishes)
}

#[test]
fn a_kept_fan_runs_as_a_plain_one() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    placement.seam().answer = Some(Placed::Kept("no runner is free".to_string()));
    let mut runtime = runtime(temp.path(), SPREAD, Some(&placement));
    settle(&mut runtime);

    let events = events(&runtime);
    assert_eq!(kept_reason(&events).as_deref(), Some("no runner is free"));
    assert_eq!(placed_count(&events), 0);
    assert_eq!(started_each(&runtime), keys());
    assert_eq!(
        runtime.state(RUN).unwrap().lifecycle(),
        Lifecycle::Ended(EndState::Succeeded)
    );
}

#[test]
fn a_request_appends_exactly_one_fan_placed() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut runtime = runtime(temp.path(), SPREAD, Some(&placement));
    settle(&mut runtime);

    let events = events(&runtime);
    assert_eq!(placed_count(&events), 1);
    assert!(events.contains(&Event::FanPlaced {
        fan: NodeKey::new("split", 1),
        request: "req-1".to_string(),
        keys: keys(),
    }));
    assert_eq!(kept_reason(&events), None);
    assert!(
        started_each(&runtime).is_empty(),
        "no placed key starts here"
    );
    let seam = placement.seam();
    assert_eq!(seam.specs.len(), 1);
    let spec = &seam.specs[0];
    assert_eq!(spec.run, RUN);
    assert_eq!(spec.workflow, "spread");
    assert_eq!(spec.node, "each");
    assert_eq!(spec.keys, keys());
    assert_eq!(spec.items, vec![json!("a"), json!("b"), json!("c")]);
    let state = runtime.state(RUN).unwrap();
    assert_eq!(state.placed.len(), 3);
    assert_eq!(state.lifecycle(), Lifecycle::Running);
}

#[test]
fn finished_news_joins_in_branch_order_with_the_tree_of_a_local_run() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let mut local = runtime(temp.path(), SPREAD, None);
    settle(&mut local);
    assert_eq!(
        local.state(RUN).unwrap().lifecycle(),
        Lifecycle::Ended(EndState::Succeeded)
    );
    assert_eq!(placed_count(&events(&local)), 0);

    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut runtime = runtime(temp.path(), SPREAD, Some(&placement));
    settle(&mut runtime);
    // The branches finish elsewhere in reverse order; the join still merges in branch order.
    for index in (0..3).rev() {
        placement.tell(finished(each(index), "did it"));
    }
    settle(&mut runtime);

    assert_eq!(
        runtime.state(RUN).unwrap().lifecycle(),
        Lifecycle::Ended(EndState::Succeeded)
    );
    assert!(started_each(&runtime).is_empty());
    assert_eq!(tree(&events(&runtime)), tree(&events(&local)));
    let merged: Vec<u32> = runtime
        .runner()
        .merges
        .iter()
        .map(|(_, _, branch)| branch[0].1)
        .collect();
    assert_eq!(merged, vec![0, 1, 2]);
}

#[test]
fn returned_news_appends_only_fan_returned_and_the_key_restarts_at_try_one() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut runtime = runtime(temp.path(), SPREAD, Some(&placement));
    settle(&mut runtime);
    let before = events(&runtime).len();
    placement.tell(FanNews::Returned {
        run: RUN.to_string(),
        key: each(1),
        reason: "the job was cancelled".to_string(),
        lost: true,
    });
    runtime.tick();

    let after = events(&runtime);
    assert_eq!(
        after[before],
        Event::FanReturned {
            key: each(1),
            reason: "the job was cancelled".to_string(),
            lost: true,
        }
    );
    assert!(
        matches!(&after[before + 1], Event::NodeStarted { key, try_number: 1, .. } if *key == each(1)),
        "the scheduler restarts the key as a first try, got {:?}",
        &after[before + 1..]
    );
    assert_eq!(started_each(&runtime), vec![each(1)]);
    let state = runtime.state(RUN).unwrap();
    assert!(!state.placed.contains_key(&each(1)));
    assert_eq!(state.placed.len(), 2);
}

#[test]
fn a_program_node_is_kept_naming_why() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let text = SPREAD.replace(
        "[nodes.each]\nkind = \"agent\"\n",
        "[nodes.each]\nkind = \"program\"\nwith = { title = \"{{run.id}}\" }\n",
    );
    assert_ne!(text, SPREAD);
    let placement = FakePlacement::default();
    let mut runtime = runtime(temp.path(), &text, Some(&placement));
    settle(&mut runtime);

    assert_eq!(
        kept_reason(&events(&runtime)).as_deref(),
        Some("node 'each' is a program node and reads the engine state")
    );
    assert!(placement.seam().specs.is_empty());
    assert_eq!(started_each(&runtime), keys());
}

#[test]
fn the_static_check_freezes_upstream_results_and_keeps_a_node_not_upstream() {
    let mut node = parse(SPREAD).unwrap().node("each").unwrap().clone();
    let split = NodeKey::new("split", 1);
    let state = replay(&[
        Event::Created,
        Event::NodeStarted {
            key: split.clone(),
            try_number: 1,
            pid: 0,
            pid_start_time: 0,
        },
        Event::NodeFinished {
            key: split.clone(),
            try_number: 1,
            result: Some(json!({ "items": ["a"] })),
            failure: None,
            cost_usd: 0.0,
            turns: None,
            elapsed_ms: 0,
            session_id: None,
            confinement_refusals: Vec::new(),
            tokens: None,
            stop: Default::default(),
        },
    ]);
    let keys = vec![each(0)];
    let frozen = static_check(
        &node,
        &state,
        &split,
        &keys,
        &[],
        Some("{{item}} of {{nodes.split.items}}"),
    )
    .unwrap();
    assert_eq!(
        frozen.upstream.get("split#1"),
        Some(&json!({ "items": ["a"] }))
    );
    let kept = static_check(
        &node,
        &state,
        &split,
        &keys,
        &[],
        Some("{{nodes.gather.summary}}"),
    );
    assert_eq!(
        kept,
        Err(
            "node 'each' reads nodes.gather.summary, a result of no key upstream of the fan"
                .to_string()
        )
    );
    let kept = static_check(&node, &state, &split, &keys, &[], Some("{{inputs.goal}}"));
    assert_eq!(
        kept,
        Err(
            "node 'each' reads inputs.goal, which has no value to freeze into the request"
                .to_string()
        )
    );
    node.needs = Some(bongos_workflow_model::definition::Located {
        value: toml::Value::String("gpu".to_string()),
        line: 1,
    });
    let kept = static_check(&node, &state, &split, &keys, &[], None);
    assert_eq!(kept, Err("node 'each' waits for a pool".to_string()));
}

#[test]
fn a_frozen_result_merges_field_by_field_and_skips_a_non_object_finish() {
    let node = parse(SPREAD).unwrap().node("each").unwrap().clone();
    let split = NodeKey::new("split", 1);
    let finish = |try_number: u32, result: Value| Event::NodeFinished {
        key: split.clone(),
        try_number,
        result: Some(result),
        failure: None,
        cost_usd: 0.0,
        turns: None,
        elapsed_ms: 0,
        session_id: None,
        confinement_refusals: Vec::new(),
        tokens: None,
        stop: Default::default(),
    };
    let state = replay(&[
        Event::Created,
        finish(1, json!({ "items": ["a"], "note": "first" })),
        finish(2, json!({ "items": ["b"] })),
        finish(3, json!("not an object")),
    ]);
    let frozen = static_check(
        &node,
        &state,
        &split,
        &[each(0)],
        &[],
        Some("{{nodes.split.items}} {{nodes.split.note}}"),
    )
    .unwrap();
    assert_eq!(
        frozen.upstream.get("split#1"),
        Some(&json!({ "items": ["b"], "note": "first" }))
    );
}

#[test]
fn a_run_run_value_read_by_an_agent_node_is_kept_naming_why() {
    let node = parse(SPREAD).unwrap().node("each").unwrap().clone();
    let state = replay(&[Event::Created]);
    let split = NodeKey::new("split", 1);
    let kept = static_check(&node, &state, &split, &[each(0)], &[], Some("{{run.id}}"));
    assert_eq!(
        kept,
        Err("node 'each' reads run.id, which is not frozen into the request".to_string())
    );
}

#[test]
fn a_result_whose_last_finish_is_in_a_sibling_branch_is_kept() {
    let node = parse(SPREAD).unwrap().node("each").unwrap().clone();
    let split = NodeKey::new("split", 1);
    let finish = |key: NodeKey, items: Value| Event::NodeFinished {
        key,
        try_number: 1,
        result: Some(items),
        failure: None,
        cost_usd: 0.0,
        turns: None,
        elapsed_ms: 0,
        session_id: None,
        confinement_refusals: Vec::new(),
        tokens: None,
        stop: Default::default(),
    };
    let start = |key: NodeKey| Event::NodeStarted {
        key,
        try_number: 1,
        pid: 0,
        pid_start_time: 0,
    };
    let sibling = NodeKey::new("gather", 1).in_branch("other", 0);
    let state = replay(&[
        Event::Created,
        start(NodeKey::new("gather", 1)),
        finish(NodeKey::new("gather", 1), json!({ "summary": "outer" })),
        start(sibling.clone()),
        finish(sibling, json!({ "summary": "sibling" })),
    ]);
    let kept = static_check(
        &node,
        &state,
        &split,
        &[each(0)],
        &[],
        Some("{{nodes.gather.summary}}"),
    );
    assert_eq!(
        kept,
        Err(
            "node 'each' reads nodes.gather.summary, a result of no key upstream of the fan"
                .to_string()
        )
    );
}

/// Serializes the tests that build a runtime with a seam, which reads the process-wide spread
/// limit; each holds it with no limit (or its own) and lifts it again after.
static LIMIT_LOCK: Mutex<()> = Mutex::new(());

struct LimitGuard(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

impl LimitGuard {
    fn hold(limit: Option<SpreadLimit>) -> Self {
        let lock = LIMIT_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        set_spread_limit(limit);
        Self(lock)
    }

    /// Holds the lock with no limit: for every test that builds a runtime with a seam.
    fn none() -> Self {
        Self::hold(None)
    }

    fn set(limit: SpreadLimit) -> Self {
        Self::hold(Some(limit))
    }
}

impl Drop for LimitGuard {
    fn drop(&mut self) {
        set_spread_limit(None);
    }
}

#[test]
fn a_fan_over_the_limit_inside_is_kept_naming_the_setting() {
    let _limit = LimitGuard::set(SpreadLimit {
        max_branches: 2,
        setting: "fan.max_branches".to_string(),
        work_minutes: None,
    });
    let temp = TempDir::new().unwrap();
    let text = SPREAD.replace("spread = true", "spread = true, over_limit = \"inside\"");
    assert_ne!(text, SPREAD);
    let placement = FakePlacement::default();
    let mut runtime = runtime(temp.path(), &text, Some(&placement));
    settle(&mut runtime);

    assert_eq!(
        kept_reason(&events(&runtime)).as_deref(),
        Some("wider than fan.max_branches (3 branches, the limit is 2)")
    );
    assert!(placement.seam().specs.is_empty());
    assert_eq!(
        runtime.state(RUN).unwrap().lifecycle(),
        Lifecycle::Ended(EndState::Succeeded)
    );
}

#[test]
fn no_limit_means_no_size_check() {
    assert_eq!(fan_placement::size_check(1_000, None), Ok(()));
    let limit = SpreadLimit {
        max_branches: 3,
        setting: "caps.fan_out".to_string(),
        work_minutes: None,
    };
    assert_eq!(fan_placement::size_check(3, Some(&limit)), Ok(()));
    assert!(fan_placement::size_check(4, Some(&limit)).is_err());
}

#[test]
fn news_of_a_key_not_placed_changes_nothing() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut runtime = runtime(temp.path(), SPREAD, Some(&placement));
    settle(&mut runtime);
    let before = events(&runtime);
    placement.tell(finished(each(7), "stray"));
    placement.tell(FanNews::Returned {
        run: RUN.to_string(),
        key: NodeKey::new("gather", 1),
        reason: "stray".to_string(),
        lost: false,
    });
    placement.tell(finished(each(0).in_branch("other", 0), "stray"));
    placement.tell(FanNews::Finished {
        run: "another run".to_string(),
        key: each(0),
        outcome: Ok(json!({ "summary": "stray" })),
        cost_usd: 0.0,
        elapsed_ms: 0,
        bundle: None,
        files: Vec::new(),
    });
    settle(&mut runtime);

    assert_eq!(events(&runtime), before);
}

#[test]
fn a_reloaded_run_with_placed_keys_is_not_interrupted() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut runtime = runtime(temp.path(), SPREAD, Some(&placement));
    settle(&mut runtime);
    runtime.quit();
    let quit = events(&runtime);
    assert!(
        !quit
            .iter()
            .any(|event| matches!(event, Event::Interrupted { .. })),
        "a quit interrupts no placed key"
    );
    drop(runtime);

    let mut reloaded = Runtime::new(Limits::default(), runner());
    reloaded.set_fan_placement(Box::new(placement.clone()));
    reloaded.load(spec(temp.path(), SPREAD)).unwrap();
    settle(&mut reloaded);

    let events = events(&reloaded);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::Interrupted { .. }))
    );
    let state = reloaded.state(RUN).unwrap();
    assert_eq!(state.placed.len(), 3);
    assert_eq!(state.lifecycle(), Lifecycle::Running);
    assert!(started_each(&reloaded).is_empty());
    assert_eq!(
        placement.seam().specs.len(),
        1,
        "a placed fan is never offered again"
    );
    // The reloaded run's fan is offered for adoption once, with its keys in branch order.
    let adopted = placement.seam().adopted.clone();
    assert_eq!(
        adopted,
        vec![Adopt {
            run: RUN.to_string(),
            attempt: 1,
            request: "req-1".to_string(),
            fan: NodeKey::new("split", 1),
            node: "each".to_string(),
            keys: keys(),
            branch: String::new(),
            repository: String::new(),
        }]
    );
}

#[test]
fn a_draining_runtime_places_nothing_and_starts_nothing() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut runtime = runtime(temp.path(), SPREAD, Some(&placement));
    // `split` starts, then the drain comes before its finish is taken.
    runtime.tick();
    let _drained = runtime.drain();
    settle(&mut runtime);

    let events_drained = events(&runtime);
    assert_eq!(placed_count(&events_drained), 0);
    assert_eq!(kept_reason(&events_drained), None);
    assert!(placement.seam().specs.is_empty());
    assert!(started_each(&runtime).is_empty());

    runtime.undrain();
    settle(&mut runtime);
    assert_eq!(placed_count(&events(&runtime)), 1);
}

#[test]
fn a_cancel_tells_the_seam() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut runtime = runtime(temp.path(), SPREAD, Some(&placement));
    settle(&mut runtime);
    runtime.cancel(RUN).unwrap();

    assert_eq!(placement.seam().cancelled, vec![RUN.to_string()]);
    // What comes back of a cancelled run's placed keys is dropped.
    let before = events(&runtime);
    placement.tell(finished(each(0), "late"));
    settle(&mut runtime);
    assert_eq!(events(&runtime), before);
}

#[test]
fn a_run_that_ends_with_placed_keys_tells_the_seam_once() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let text = SPREAD.replace("wait = \"all\"", "wait = \"any\"");
    assert_ne!(text, SPREAD);
    let mut runtime = runtime(temp.path(), &text, Some(&placement));
    settle(&mut runtime);
    assert!(placement.seam().cancelled.is_empty());
    placement.tell(finished(each(0), "did it"));
    settle(&mut runtime);
    settle(&mut runtime);
    let state = runtime.state(RUN).unwrap();
    assert_eq!(state.lifecycle(), Lifecycle::Ended(EndState::Succeeded));
    assert_eq!(placement.seam().cancelled, vec![RUN.to_string()]);
}

/// [`SPREAD`] with a `check` after the join that sends the run round again while it says so.
fn looping_spread() -> String {
    let text = SPREAD
        .replace(
            "routes = [{ to = \"done\" }]",
            "routes = [{ to = \"check\" }]",
        )
        .replace(
            "[ends.done]",
            "[nodes.check]\nkind = \"agent\"\noutput = { status = { type = \"choice\", values = [\"again\", \"ok\"] } }\nroutes = [\n  { when = { status = \"again\" }, to = \"split\", max_passes = 3 },\n  { when = { status = \"ok\" }, to = \"done\" },\n]\n\n[ends.done]",
        );
    assert_ne!(text, SPREAD);
    text
}

#[test]
fn a_reopened_run_that_places_again_tells_the_seam_again() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let text = looping_spread();
    let mut runtime = runtime(temp.path(), &text, Some(&placement));
    // `check` fails its first three starts (the run fails), then asks for one more round.
    runtime
        .runner_mut()
        .fail("check", 3)
        .script_next("check", json!({ "status": "again" }))
        .script("check", json!({ "status": "ok" }));
    settle(&mut runtime);
    for index in 0..3 {
        placement.tell(finished(each(index), "did it"));
    }
    settle(&mut runtime);
    let state = runtime.state(RUN).unwrap();
    assert_eq!(state.lifecycle(), Lifecycle::Ended(EndState::Failed));
    assert_eq!(placed_count(&events(&runtime)), 1);
    assert_eq!(placement.seam().cancelled, vec![RUN.to_string()]);

    // The retry reopens the run, which goes round and places the fan a second time.
    runtime.rerun(RUN, NodeKey::new("check", 1)).unwrap();
    settle(&mut runtime);
    assert_eq!(placed_count(&events(&runtime)), 2);
    runtime.cancel(RUN).unwrap();
    assert_eq!(
        placement.seam().cancelled,
        vec![RUN.to_string(), RUN.to_string()]
    );
}

#[test]
fn a_placement_that_fails_keeps_the_fan_and_its_keys_start_here() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    placement.seam().panics = true;
    let mut runtime = runtime(temp.path(), SPREAD, Some(&placement));
    settle(&mut runtime);

    let events = events(&runtime);
    assert_eq!(
        kept_reason(&events).as_deref(),
        Some("the placement failed")
    );
    assert_eq!(placed_count(&events), 0);
    assert_eq!(started_each(&runtime), keys());
    assert_eq!(
        runtime.state(RUN).unwrap().lifecycle(),
        Lifecycle::Ended(EndState::Succeeded)
    );
}

#[test]
fn a_placement_that_waits_records_nothing_and_is_offered_again_at_the_next_tick() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    placement.seam().answer = Some(Placed::Wait("the head was not pushed".to_string()));
    let mut runtime = runtime(temp.path(), SPREAD, Some(&placement));
    runtime.tick();
    runtime.tick();
    let asked = placement.seam().specs.len();
    // Over these two ticks the run reaches the spread and offers it once.
    assert_eq!(asked, 1, "the spread was offered once");

    let waiting = events(&runtime);
    assert_eq!(kept_reason(&waiting), None, "a wait is not a keep");
    assert_eq!(placed_count(&waiting), 0);
    assert!(started_each(&runtime).is_empty(), "no key starts here");

    // Once per tick, not once per round: the next tick offers it once more.
    runtime.tick();
    assert_eq!(placement.seam().specs.len(), asked + 1);
    // The wait is logged once, on the change into waiting, however often it is offered.
    assert_eq!(runtime.waits_logged(), 1);
    placement.seam().answer = None;
    runtime.tick();
    let placed = events(&runtime);
    assert_eq!(placed_count(&placed), 1);
    assert_eq!(kept_reason(&placed), None);
    assert!(started_each(&runtime).is_empty());
    assert_eq!(runtime.waits_logged(), 1);
}

#[test]
fn a_run_given_back_starts_nothing_more_even_when_its_keys_finish() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut runtime = runtime(temp.path(), SPREAD, Some(&placement));
    settle(&mut runtime);
    placement.tell(FanNews::GiveBack {
        run: RUN.to_string(),
        request: "req-1".to_string(),
        class: "fan-waited".to_string(),
        reason: "no hosted job took a branch in time".to_string(),
    });
    settle(&mut runtime);
    for index in 0..3 {
        placement.tell(finished(each(index), "did it"));
    }
    settle(&mut runtime);

    let held = events(&runtime);
    assert!(
        !held
            .iter()
            .any(|event| matches!(event, Event::BranchMerged { .. })),
        "{held:?}"
    );
    assert!(
        !runtime
            .runner()
            .started
            .iter()
            .any(|(_, key)| key.node == "gather"),
        "the join does not start"
    );
    assert!(runtime.given_back(RUN).is_some());
    runtime.cancel(RUN).unwrap();
    let (state, note) = given_back_end(&events(&runtime)).unwrap();
    assert_eq!(state, EndState::Failed);
    assert!(note.starts_with("given back (fan-waited): "), "{note}");
}

/// The run's `Ended` before its `Cancelled`, with its note.
fn given_back_end(events: &[Event]) -> Option<(EndState, String)> {
    let at = events
        .iter()
        .position(|event| matches!(event, Event::Cancelled))?;
    match events.get(at.checked_sub(1)?)? {
        Event::Ended {
            state,
            note: Some(note),
            ..
        } => Some((*state, note.clone())),
        _ => None,
    }
}

#[test]
fn give_back_news_holds_the_run_until_its_cancel_ends_it_as_given_back() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut runtime = runtime(temp.path(), SPREAD, Some(&placement));
    settle(&mut runtime);
    assert_eq!(runtime.given_back(RUN), None);
    placement.tell(FanNews::WaitedLong {
        run: RUN.to_string(),
        request: "req-1".to_string(),
        minutes: 30,
        policy: "wait".to_string(),
    });
    let before = events(&runtime);
    settle(&mut runtime);
    assert_eq!(events(&runtime), before, "a long wait changes nothing");

    placement.tell(FanNews::GiveBack {
        run: RUN.to_string(),
        request: "req-1".to_string(),
        class: "fan-waited".to_string(),
        reason: "no hosted job took a branch in time".to_string(),
    });
    settle(&mut runtime);
    let given = runtime.given_back(RUN).cloned().unwrap();
    assert_eq!(given.class, "fan-waited");
    assert!(given.reason.contains("req-1"), "{}", given.reason);
    assert_eq!(
        events(&runtime),
        before,
        "nothing is written before the cancel"
    );
    assert!(started_each(&runtime).is_empty(), "no branch ran here");

    runtime.cancel(RUN).unwrap();
    let events = events(&runtime);
    let (state, note) = given_back_end(&events).unwrap();
    assert_eq!(state, EndState::Failed);
    assert!(note.starts_with("given back (fan-waited): "), "{note}");
    assert!(
        !replay(&events)
            .finished
            .iter()
            .any(|finished| finished.key.node == "each"),
        "no branch finished"
    );
    assert_eq!(runtime.given_back(RUN), None);
    assert_eq!(placement.seam().cancelled, vec![RUN.to_string()]);
}

#[test]
fn a_give_back_for_a_lost_branch_keeps_the_loss_class() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut runtime = runtime(temp.path(), SPREAD, Some(&placement));
    settle(&mut runtime);
    placement.tell(FanNews::GiveBack {
        run: RUN.to_string(),
        request: "req-1".to_string(),
        class: "runner-lost".to_string(),
        reason: "branch 1 was lost past its retries".to_string(),
    });
    settle(&mut runtime);
    assert_eq!(runtime.given_back(RUN).unwrap().class, "runner-lost");
    runtime.cancel(RUN).unwrap();
    let (_, note) = given_back_end(&events(&runtime)).unwrap();
    assert!(note.starts_with("given back (runner-lost): "), "{note}");
}

#[test]
fn a_placement_that_gives_back_starts_no_key_and_offers_the_spread_once() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    placement.seam().answer = Some(Placed::GiveBack {
        class: "fan-waited".to_string(),
        reason: "the fan was not placed: the head was not pushed".to_string(),
    });
    let mut runtime = runtime(temp.path(), SPREAD, Some(&placement));
    settle(&mut runtime);

    assert_eq!(placement.seam().specs.len(), 1);
    let events = events(&runtime);
    assert_eq!(kept_reason(&events), None);
    assert_eq!(placed_count(&events), 0);
    assert!(started_each(&runtime).is_empty());
    assert_eq!(runtime.given_back(RUN).unwrap().class, "fan-waited");
}

#[test]
fn give_back_news_of_a_run_not_live_is_dropped() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut runtime = runtime(temp.path(), SPREAD, Some(&placement));
    settle(&mut runtime);
    runtime.cancel(RUN).unwrap();
    placement.tell(FanNews::GiveBack {
        run: RUN.to_string(),
        request: "req-1".to_string(),
        class: "fan-waited".to_string(),
        reason: "late".to_string(),
    });
    settle(&mut runtime);
    assert_eq!(runtime.given_back(RUN), None);
}

#[test]
fn without_a_seam_a_spread_runs_as_a_plain_fan_out() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let mut runtime = runtime(temp.path(), SPREAD, None);
    settle(&mut runtime);

    let events = events(&runtime);
    assert_eq!(placed_count(&events), 0);
    assert_eq!(kept_reason(&events), Some("no placement seam".to_string()));
    assert_eq!(started_each(&runtime), keys());
    assert_eq!(
        runtime.state(RUN).unwrap().lifecycle(),
        Lifecycle::Ended(EndState::Succeeded)
    );
}

/// An auto fan of 2 to 8 branches, spreading.
fn auto(min_max: &str) -> String {
    SPREAD.replace(
        "spread = true }",
        &format!("spread = true, width = \"auto\", {min_max} }}"),
    )
}

fn chosen(events: &[Event]) -> Vec<u32> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::FanWidthChosen { width, .. } => Some(*width),
            _ => None,
        })
        .collect()
}

/// `split` spreads a list of three nodes; `unit` and `review` are agents, `lint` a program.
const LIST: &str = r#"
schema = 1
name = "list"
start = "split"

[nodes.split]
kind = "agent"
output = { ok = { type = "text" } }
routes = [{ to = ["unit", "lint", "review"], spread = true }]

[nodes.unit]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "gather" }]

[nodes.lint]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "gather" }]

[nodes.review]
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

fn listed(index: u32, node: &str) -> NodeKey {
    NodeKey::new(node, 1).in_branch("split", index)
}

fn list_keys() -> Vec<NodeKey> {
    ["unit", "lint", "review"]
        .iter()
        .enumerate()
        .map(|(index, node)| listed(index as u32, node))
        .collect()
}

fn list_spec(text: &str) -> Result<FanSpec, String> {
    let definition = parse(text).unwrap();
    let state = replay(&[Event::Created]);
    fan_placement::spec_for(
        RUN,
        &definition,
        None,
        &state,
        &NodeKey::new("split", 1),
        &list_keys(),
        false,
    )
}

#[test]
fn a_spread_list_fan_spec_names_its_nodes_and_items_in_list_order() {
    let spec = list_spec(LIST).unwrap();
    assert_eq!(spec.nodes, vec!["unit", "lint", "review"]);
    assert_eq!(
        spec.items,
        vec![json!("unit"), json!("lint"), json!("review")]
    );
    assert_eq!(spec.node, "unit");
    assert_eq!(spec.keys, list_keys());
}

#[test]
fn the_request_of_a_spread_list_fan_passes_the_index_checks() {
    use bongos_hosted_model::fan::{self, FanRequest, IndexState, Requested};
    use bongos_hosted_model::note::HostedRun;

    let spec = list_spec(LIST).unwrap();
    let request = FanRequest {
        run: spec.run.clone(),
        attempt: spec.attempt,
        workflow: spec.workflow.clone(),
        layer: spec.layer.clone(),
        definition_commit: "d".repeat(40),
        fan: spec.fan.to_string(),
        node: spec.node.clone(),
        head: "h".repeat(40),
        repository: "app".to_string(),
        label: "ubuntu-24.04".to_string(),
        created_at: 0,
        branch_list: fan::branch_list(&spec.items),
        indexes: vec![IndexState::Requested; spec.items.len()],
        items: spec.items.clone(),
        inputs: spec.inputs.clone(),
        upstream: spec.upstream.clone(),
        driver: HostedRun {
            run_id: "1".to_string(),
            attempt: 1,
            url: "https://example.invalid/runs/1".to_string(),
        },
        rounds: Vec::new(),
        started_by: String::new(),
        class: Default::default(),
        nodes: spec.nodes.clone(),
        sides: Vec::new(),
        task: None,
        results: Default::default(),
        branch: String::new(),
        run_branch: String::new(),
        base_branch: String::new(),
        frozen: Default::default(),
        files: Default::default(),
    };
    assert!(matches!(
        fan::request(None, request),
        Ok(Requested::Write(_))
    ));
}

#[test]
fn a_mixed_list_fan_with_one_node_reading_the_run_is_kept_whole() {
    let text = LIST.replace(
        "[nodes.lint]\nkind = \"agent\"",
        "[nodes.lint]\nkind = \"agent\"\nwith = { note = \"{{run.id}}\" }",
    );
    assert_eq!(
        list_spec(&text),
        Err("node 'lint' reads run.id, which is not frozen into the request".to_string())
    );
}

#[test]
fn a_checks_branch_reading_items_from_a_result_is_kept_naming_it() {
    let text = LIST.replace(
        "[nodes.review]\nkind = \"agent\"",
        "[nodes.review]\nkind = \"program\"\nuse = \"checks\"\nwith = { items_from = \"nodes.split.files\" }",
    );
    assert_ne!(text, LIST);
    let kept = list_spec(&text).unwrap_err();
    assert_eq!(
        kept,
        "node 'review' reads its items from an earlier node's result"
    );
}

#[test]
fn a_per_item_fan_spec_repeats_its_node_per_key() {
    let definition = parse(SPREAD).unwrap();
    let state = replay(&[Event::Created]);
    let spec = fan_placement::spec_for(
        RUN,
        &definition,
        None,
        &state,
        &NodeKey::new("split", 1),
        &keys(),
        false,
    )
    .unwrap();
    assert_eq!(spec.node, "each");
    assert_eq!(spec.nodes, vec!["each", "each", "each"]);
    assert_eq!(spec.keys, keys());
}

/// [`SPREAD`] with `each` a program node that reads nothing through templates.
fn program_spread() -> String {
    let text = SPREAD.replace(
        "[nodes.each]\nkind = \"agent\"\n",
        "[nodes.each]\nkind = \"program\"\nscript = \"each.py\"\n",
    );
    assert_ne!(text, SPREAD);
    text
}

fn node_finished(key: NodeKey, result: Value) -> Event {
    Event::NodeFinished {
        key,
        try_number: 1,
        result: Some(result),
        failure: None,
        cost_usd: 0.25,
        turns: None,
        elapsed_ms: 0,
        session_id: None,
        confinement_refusals: Vec::new(),
        tokens: None,
        stop: Default::default(),
    }
}

/// A run where `triage` finished twice at the root, `split` spread three items and was kept, a
/// node in a sibling branch finished and so did the first branch of the fan.
fn frozen_state() -> bongos_workflow_model::RunState {
    replay(&[
        Event::Created,
        node_finished(NodeKey::new("triage", 1), json!({ "mode": "first" })),
        node_finished(NodeKey::new("triage", 2), json!({ "mode": "second" })),
        node_finished(
            NodeKey::new("side", 1).in_branch("other", 0),
            json!({ "x": 1 }),
        ),
        node_finished(
            NodeKey::new("split", 1),
            json!({ "items": ["a", "b", "c"] }),
        ),
        Event::FanKept {
            fan: NodeKey::new("split", 1),
            reason: "no runner is free".to_string(),
        },
        node_finished(each(0), json!({ "status": "ok" })),
    ])
}

fn frozen_inputs() -> Vec<bongos_workflow_model::inputs::Input> {
    use bongos_workflow_model::inputs::{Input, InputValue};
    vec![
        Input {
            name: "goal".to_string(),
            value: Some(InputValue::Text("Ship it".to_string())),
            source: "task.goal".to_string(),
            missing: false,
        },
        Input {
            name: "pr".to_string(),
            value: None,
            source: "task.pr".to_string(),
            missing: false,
        },
    ]
}

fn frozen_binding(root: &Path) -> crate::runtime::RunBinding {
    let mut binding = crate::dispatch_tests::binding(root, "spread");
    binding.checkout.branch = Some("feature/parser".to_string());
    binding.inputs = frozen_inputs();
    binding
}

fn branch_paths() -> bongos_workflow_model::state_doc::Paths {
    bongos_workflow_model::state_doc::Paths {
        worktree: "/worktrees/each-1".into(),
        scratch: "/scratch/each-1".into(),
        trees: Default::default(),
        files_dir: None,
    }
}

fn settings() -> toml::Table {
    toml::from_str("command = \"cargo test\"\n").unwrap()
}

#[test]
fn a_program_branch_document_holds_every_input_and_only_the_enclosing_results() {
    use bongos_workflow_model::state_doc::{build_branch, input_values};

    let state = frozen_state();
    let split = NodeKey::new("split", 1);
    let frozen = fan_placement::frozen_branch(RUN, "spread", None, &state, &split, &each(1));
    assert_eq!(frozen.label, "branch 1 of 'split'");
    let doc = build_branch(
        &input_values(&frozen_inputs()),
        &frozen,
        &settings(),
        branch_paths(),
    );
    let value: Value = serde_json::from_str(&doc.to_json()).unwrap();
    assert_eq!(value["inputs"], json!({ "goal": "Ship it", "pr": null }));
    assert_eq!(
        value["results"],
        json!({
            "split": { "items": ["a", "b", "c"] },
            "triage": [
                { "branch": "root", "pass": 1, "result": { "mode": "first" } },
                { "branch": "root", "pass": 2, "result": { "mode": "second" } }
            ]
        }),
        "a sibling branch's node and a branch of the fan itself are not read"
    );
    assert_eq!(value["run"]["id"], json!(RUN));
    assert_eq!(value["run"]["todo"], Value::Null);
    assert_eq!(value["run"]["task_dir"], json!("/scratch/each-1"));
    assert_eq!(value["run"]["passes"], json!({}));
    assert_eq!(value["run"]["cost_usd"], json!(0.0));
    assert_eq!(value["graph_edits"], json!({}));
}

#[test]
fn a_branch_document_from_the_spec_is_the_one_built_here() {
    use bongos_workflow_model::state_doc::{build_branch, input_values};

    let temp = TempDir::new().unwrap();
    let binding = frozen_binding(temp.path());
    let definition = parse(&program_spread()).unwrap();
    let state = frozen_state();
    let split = NodeKey::new("split", 1);
    let spec = fan_placement::spec_for(
        RUN,
        &definition,
        Some(&binding),
        &state,
        &split,
        &keys(),
        true,
    )
    .unwrap();
    assert_eq!(
        spec.inputs,
        [
            ("goal".to_string(), json!("Ship it")),
            ("pr".to_string(), Value::Null)
        ]
        .into()
    );
    assert_eq!(
        spec.results.keys().collect::<Vec<_>>(),
        vec!["split", "triage"]
    );
    assert_eq!(spec.branch, "branch-1");
    assert_eq!(spec.task_branch, "feature/parser");
    assert_eq!(spec.task_id, "task");
    for key in keys() {
        let from_spec = build_branch(
            &spec.inputs,
            &spec.frozen_branch(&key),
            &settings(),
            branch_paths(),
        );
        let here = build_branch(
            &input_values(&binding.inputs),
            &fan_placement::frozen_branch(RUN, "spread", Some(&binding), &state, &split, &key),
            &settings(),
            branch_paths(),
        );
        assert_eq!(from_spec.to_json(), here.to_json());
    }
}

#[test]
fn a_kept_spread_program_fan_starts_its_branches_with_frozen_documents() {
    use bongos_workflow_model::state_doc::{build_branch, input_values};

    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    placement.seam().answer = Some(Placed::Kept("no runner is free".to_string()));
    let mut runtime = runtime(temp.path(), &program_spread(), Some(&placement));
    runtime.set_fan_out_checks(true);
    let binding = frozen_binding(temp.path());
    runtime.bind(RUN, binding.clone());
    settle(&mut runtime);

    assert_eq!(
        kept_reason(&events(&runtime)).as_deref(),
        Some("no runner is free")
    );
    assert_eq!(
        placement.seam().specs.len(),
        1,
        "the program fan is offered"
    );
    let starts = runtime.runner().frozen_starts.clone();
    assert_eq!(
        starts.iter().find(|(key, _)| key.node == "split"),
        Some(&(NodeKey::new("split", 1), None))
    );
    let branches: Vec<_> = starts
        .iter()
        .filter(|(key, _)| key.node == "each")
        .collect();
    assert_eq!(
        branches
            .iter()
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>(),
        keys()
    );
    for (key, frozen) in branches {
        let frozen = frozen.as_ref().expect("a spread program branch is frozen");
        assert_eq!(
            frozen.label,
            format!("branch {} of 'split'", key.branch[0].1)
        );
        let doc = build_branch(
            &input_values(&binding.inputs),
            frozen,
            &settings(),
            branch_paths(),
        );
        let value: Value = serde_json::from_str(&doc.to_json()).unwrap();
        assert_eq!(value["run"]["id"], json!(RUN));
        assert_eq!(value["run"]["workflow"], json!("spread"));
        assert_eq!(value["run"]["task_id"], json!("task"));
        assert_eq!(value["run"]["branch"], json!("feature/parser"));
        assert_eq!(value["run"]["run_branch"], json!("branch-1"));
        assert_eq!(
            value["results"],
            json!({ "split": { "items": ["a", "b", "c"] } })
        );
    }
    assert_eq!(
        runtime.state(RUN).unwrap().lifecycle(),
        Lifecycle::Ended(EndState::Succeeded)
    );
}

#[test]
fn with_no_placement_seam_a_spread_program_branch_reads_the_frozen_document() {
    use bongos_workflow_model::state_doc::{build_branch, input_values};

    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let mut runtime = runtime(temp.path(), &program_spread(), None);
    runtime.set_fan_out_checks(true);
    let binding = frozen_binding(temp.path());
    runtime.bind(RUN, binding.clone());
    settle(&mut runtime);

    assert_eq!(
        kept_reason(&events(&runtime)).as_deref(),
        Some(crate::runtime::NO_PLACEMENT_SEAM)
    );
    assert_eq!(started_each(&runtime), keys());
    let starts = runtime.runner().frozen_starts.clone();
    let branches: Vec<_> = starts
        .iter()
        .filter(|(key, _)| key.node == "each")
        .collect();
    assert_eq!(branches.len(), keys().len());
    for (key, frozen) in branches {
        let frozen = frozen
            .as_ref()
            .expect("a spread program branch run here is frozen");
        assert_eq!(
            frozen.label,
            format!("branch {} of 'split'", key.branch[0].1)
        );
        let doc = build_branch(
            &input_values(&binding.inputs),
            frozen,
            &settings(),
            branch_paths(),
        );
        let value: Value = serde_json::from_str(&doc.to_json()).unwrap();
        assert_eq!(value["run"]["task_id"], json!("task"));
        assert_eq!(value["run"]["branch"], json!("feature/parser"));
        assert_ne!(value["run"]["branch"], json!("detached"));
        assert_eq!(
            value["results"],
            json!({ "split": { "items": ["a", "b", "c"] } })
        );
    }
}

#[test]
fn with_fan_out_checks_off_a_program_fan_is_kept_and_reads_the_run_state() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut runtime = runtime(temp.path(), &program_spread(), Some(&placement));
    runtime.bind(RUN, frozen_binding(temp.path()));
    settle(&mut runtime);

    assert_eq!(
        kept_reason(&events(&runtime)).as_deref(),
        Some("node 'each' is a program node and reads the engine state")
    );
    assert!(placement.seam().specs.is_empty());
    assert_eq!(started_each(&runtime), keys());
    assert!(
        runtime
            .runner()
            .frozen_starts
            .iter()
            .all(|(_, frozen)| frozen.is_none())
    );
    let definition = parse(&program_spread()).unwrap();
    assert_eq!(
        fan_placement::spec_for(
            RUN,
            &definition,
            None,
            &frozen_state(),
            &NodeKey::new("split", 1),
            &keys(),
            false,
        ),
        Err("node 'each' is a program node and reads the engine state".to_string())
    );
}

fn bundled(key: NodeKey, bundle: &str) -> FanNews {
    FanNews::Finished {
        run: RUN.to_string(),
        key,
        outcome: Ok(json!({ "summary": "from the branch" })),
        cost_usd: 0.5,
        elapsed_ms: 7,
        bundle: Some(bundle.to_string()),
        files: Vec::new(),
    }
}

/// The finishes of `key` in the run's log, with their results and failure details.
fn finishes_of(events: &[Event], key: &NodeKey) -> Vec<(Option<Value>, Option<String>)> {
    replay(events)
        .finished
        .into_iter()
        .filter(|finished| finished.key == *key)
        .map(|finished| {
            (
                finished.result,
                finished.failure.map(|failure| failure.detail),
            )
        })
        .collect()
}

#[test]
fn an_auto_fan_is_placed_at_the_width_the_seam_chose_with_its_items_under_over() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    placement.seam().width = Some(5);
    let text = auto("min_width = 2, max_width = 8");
    let mut runtime = runtime(temp.path(), &text, Some(&placement));
    settle(&mut runtime);

    let events = events(&runtime);
    assert_eq!(chosen(&events), vec![5]);
    let seam = placement.seam();
    assert_eq!(seam.asks, vec![(RUN.to_string(), 2, 8)]);
    assert_eq!(seam.specs.len(), 1);
    let spec = &seam.specs[0];
    assert_eq!(spec.keys, (0..5).map(each).collect::<Vec<_>>());
    let expected: Vec<Value> = (1..=5)
        .map(|shard| json!({ "shard": shard, "of": 5 }))
        .collect();
    assert_eq!(spec.items, expected);
    assert_eq!(runtime.state(RUN).unwrap().placed.len(), 5);
}

#[test]
fn a_seam_answer_outside_the_bounds_is_clamped() {
    let _limit = LimitGuard::none();
    for (answer, expected) in [(1, 2), (20, 8), (5, 5)] {
        let temp = TempDir::new().unwrap();
        let placement = FakePlacement::default();
        placement.seam().width = Some(answer);
        let text = auto("min_width = 2, max_width = 8");
        let mut runtime = runtime(temp.path(), &text, Some(&placement));
        settle(&mut runtime);
        assert_eq!(chosen(&events(&runtime)), vec![expected]);
        assert_eq!(placement.seam().specs[0].keys.len(), expected as usize);
    }
}

#[test]
fn a_resumed_run_keeps_its_width_and_does_not_ask_again() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    placement.seam().width = Some(5);
    let text = auto("min_width = 2, max_width = 8");
    let mut runtime = runtime(temp.path(), &text, Some(&placement));
    settle(&mut runtime);
    runtime.quit();
    drop(runtime);

    placement.seam().width = Some(3);
    let mut reloaded = Runtime::new(Limits::default(), runner());
    reloaded.set_fan_placement(Box::new(placement.clone()));
    reloaded.load(spec(temp.path(), &text)).unwrap();
    settle(&mut reloaded);

    assert_eq!(chosen(&events(&reloaded)), vec![5]);
    assert_eq!(placement.seam().asks.len(), 1, "the seam is asked once");
    assert_eq!(reloaded.state(RUN).unwrap().placed.len(), 5);
}

#[test]
fn a_local_auto_fan_is_the_smaller_of_its_max_and_the_setting() {
    let _limit = LimitGuard::none();
    for (limit, max, expected) in [(4u32, "max_width = 8", 4usize), (8, "max_width = 3", 3)] {
        let temp = TempDir::new().unwrap();
        let text = auto(&format!("min_width = 2, {max}"));
        let limits = Limits {
            fan_out_width: limit,
            ..Limits::default()
        };
        let mut runtime = Runtime::new(limits, runner());
        runtime.add(spec(temp.path(), &text)).unwrap();
        settle(&mut runtime);
        assert_eq!(chosen(&events(&runtime)), vec![expected as u32]);
        assert_eq!(
            started_each(&runtime),
            (0..expected as u32).map(each).collect::<Vec<_>>()
        );
        assert_eq!(
            runtime.state(RUN).unwrap().lifecycle(),
            Lifecycle::Ended(EndState::Succeeded)
        );
    }
}

/// The width chosen for a sized fan over `items` with `free` slots (none: no seam answer).
fn sized_width(items: Value, free: Option<u32>, min_max: &str, limit: u32) -> Vec<u32> {
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    placement.seam().width = free;
    let text = auto(&format!("{min_max}, size = \"items\""));
    let limits = Limits {
        fan_out_width: limit,
        ..Limits::default()
    };
    let mut runner = runner();
    runner.script("split", json!({ "items": items }));
    let mut runtime = Runtime::new(limits, runner);
    if free.is_some() {
        runtime.set_fan_placement(Box::new(placement));
    }
    runtime.add(spec(temp.path(), &text)).unwrap();
    settle(&mut runtime);
    chosen(&events(&runtime))
}

#[test]
fn a_sized_fan_is_as_wide_as_its_work_when_free_slots_allow() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    placement.seam().width = Some(8);
    let text = auto("min_width = 1, max_width = 12, size = \"items\"");
    let mut runtime = runtime(temp.path(), &text, Some(&placement));
    settle(&mut runtime);

    assert_eq!(chosen(&events(&runtime)), vec![3]);
    let seam = placement.seam();
    let expected: Vec<Value> = (1..=3)
        .map(|shard| json!({ "shard": shard, "of": 3 }))
        .collect();
    assert_eq!(seam.specs[0].items, expected);
}

#[test]
fn a_sized_fan_is_capped_by_free_slots_and_floored_by_min_width() {
    let _limit = LimitGuard::none();
    let items = json!(["a", "b", "c"]);
    assert_eq!(
        sized_width(items.clone(), Some(2), "min_width = 2, max_width = 8", 8),
        vec![2]
    );
    assert_eq!(
        sized_width(items.clone(), Some(1), "min_width = 2, max_width = 8", 8),
        vec![2]
    );
    assert_eq!(
        sized_width(items, Some(8), "min_width = 1, max_width = 2", 8),
        vec![2]
    );
}

#[test]
fn a_sized_fan_over_an_empty_list_is_min_width() {
    let _limit = LimitGuard::none();
    assert_eq!(
        sized_width(json!([]), Some(8), "min_width = 2, max_width = 8", 8),
        vec![2]
    );
}

#[test]
fn a_local_sized_fan_is_clamped_need_against_the_setting() {
    let _limit = LimitGuard::none();
    let items = json!(["a", "b", "c"]);
    for (local, min_max, expected) in [
        (8u32, "min_width = 1, max_width = 8", 3u32),
        (2, "min_width = 1, max_width = 8", 2),
        (2, "min_width = 3, max_width = 8", 3),
        (8, "min_width = 1, max_width = 2", 2),
    ] {
        assert_eq!(
            sized_width(items.clone(), None, min_max, local),
            vec![expected],
            "{local} {min_max}"
        );
    }
}

#[test]
fn a_resumed_sized_fan_keeps_its_width() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    placement.seam().width = Some(8);
    let text = auto("min_width = 1, max_width = 12, size = \"items\"");
    let mut runtime = runtime(temp.path(), &text, Some(&placement));
    settle(&mut runtime);
    runtime.quit();
    drop(runtime);

    placement.seam().width = Some(1);
    let mut reloaded = Runtime::new(Limits::default(), runner());
    reloaded.set_fan_placement(Box::new(placement.clone()));
    reloaded.load(spec(temp.path(), &text)).unwrap();
    settle(&mut reloaded);

    assert_eq!(chosen(&events(&reloaded)), vec![3]);
    assert_eq!(placement.seam().asks.len(), 1);
}

#[test]
fn an_unsized_fan_keeps_the_local_width_unclamped() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let text = auto("min_width = 6, max_width = 8");
    let limits = Limits {
        fan_out_width: 4,
        ..Limits::default()
    };
    let mut runtime = Runtime::new(limits, runner());
    runtime.add(spec(temp.path(), &text)).unwrap();
    settle(&mut runtime);
    assert_eq!(chosen(&events(&runtime)), vec![4]);
}

#[test]
fn a_local_auto_fan_result_holds_its_items_under_the_over_name() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let text = auto("min_width = 2, max_width = 8");
    let limits = Limits {
        fan_out_width: 4,
        ..Limits::default()
    };
    let mut runtime = Runtime::new(limits, runner());
    runtime.add(spec(temp.path(), &text)).unwrap();
    settle(&mut runtime);
    let events = events(&runtime);
    let width = chosen(&events)[0];
    let state = replay(&events);
    let split = NodeKey::new("split", 1);
    let result = state
        .finished
        .iter()
        .rev()
        .filter(|finished| finished.key == split && finished.succeeded())
        .find_map(|finished| finished.result.clone())
        .unwrap();
    let expected = bongos_workflow_model::scheduler::auto_fan_values(width);
    assert_eq!(result["items"], Value::Array(expected.clone()));
    // The same items a hosted placement carries.
    let definition = parse(&text).unwrap();
    assert_eq!(
        fan_placement::items_of(&definition, &state, &split),
        expected
    );
}

#[test]
fn a_bundle_is_adopted_before_its_finish_and_the_adopted_result_is_recorded() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut runtime = runtime(temp.path(), SPREAD, Some(&placement));
    settle(&mut runtime);
    placement.tell(bundled(each(0), "bundle-0"));
    settle(&mut runtime);

    assert!(
        finishes_of(&events(&runtime), &each(0)).is_empty(),
        "no finish before the adoption"
    );
    let adoptions = runtime.take_adoptions();
    assert_eq!(adoptions.len(), 1);
    assert_eq!(adoptions[0].run, RUN);
    assert_eq!(adoptions[0].key, each(0));
    assert_eq!(adoptions[0].bundle, "bundle-0");
    // News told again while it is adopted adopts nothing more.
    placement.tell(bundled(each(0), "bundle-0"));
    settle(&mut runtime);
    assert!(runtime.take_adoptions().is_empty());

    assert!(runtime.adopted(&adoptions[0], Ok(json!({ "summary": "adopted" }))));
    settle(&mut runtime);
    assert_eq!(
        finishes_of(&events(&runtime), &each(0)),
        vec![(Some(json!({ "summary": "adopted" })), None)]
    );
}

#[test]
fn a_failed_adoption_fails_the_key() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut runtime = runtime(temp.path(), SPREAD, Some(&placement));
    settle(&mut runtime);
    placement.tell(bundled(each(1), "bundle-1"));
    settle(&mut runtime);
    let adoptions = runtime.take_adoptions();
    assert_eq!(adoptions.len(), 1);

    runtime.adopted(&adoptions[0], Err("the patch does not apply".to_string()));
    settle(&mut runtime);
    // The failed try is the key's first finish; a retry of it, if any, runs here.
    let finishes = finishes_of(&events(&runtime), &each(1));
    assert!(!finishes.is_empty());
    assert_eq!(
        finishes[0].0, None,
        "a failed adoption never passes the key"
    );
    let detail = finishes[0].1.clone().expect("the key failed");
    assert!(detail.contains("the patch does not apply"), "{detail}");
}

#[test]
fn a_crash_between_adopt_and_its_finish_adopts_again_once() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut runtime = runtime(temp.path(), SPREAD, Some(&placement));
    settle(&mut runtime);
    placement.tell(bundled(each(2), "bundle-2"));
    settle(&mut runtime);
    assert_eq!(runtime.take_adoptions().len(), 1);
    // The adoption ran, then the process died before the finish was appended.
    drop(runtime);

    let mut reloaded = Runtime::new(Limits::default(), runner());
    reloaded.set_fan_placement(Box::new(placement.clone()));
    reloaded.load(spec(temp.path(), SPREAD)).unwrap();
    settle(&mut reloaded);
    assert!(finishes_of(&events(&reloaded), &each(2)).is_empty());
    // The adopted placement tells the branch's finish again, twice in one pass.
    placement.tell(bundled(each(2), "bundle-2"));
    placement.tell(bundled(each(2), "bundle-2"));
    settle(&mut reloaded);
    let adoptions = reloaded.take_adoptions();
    assert_eq!(adoptions.len(), 1, "adopted again exactly once");
    assert_eq!(adoptions[0].bundle, "bundle-2");

    reloaded.adopted(&adoptions[0], Ok(json!({ "summary": "adopted" })));
    settle(&mut reloaded);
    assert!(reloaded.take_adoptions().is_empty());
    assert_eq!(
        finishes_of(&events(&reloaded), &each(2)),
        vec![(Some(json!({ "summary": "adopted" })), None)]
    );
}

fn returned(key: NodeKey) -> FanNews {
    FanNews::Returned {
        run: RUN.to_string(),
        key,
        reason: "the job was cancelled".to_string(),
        lost: true,
    }
}

#[test]
fn a_seam_that_does_not_choose_leaves_the_local_width() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let text = auto("min_width = 2, max_width = 8");
    let mut runtime = runtime(temp.path(), &text, Some(&placement));
    settle(&mut runtime);
    assert_eq!(chosen(&events(&runtime)), vec![8]);
}

#[test]
fn an_adoption_of_a_returned_key_never_finishes_its_next_try() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut runtime = runtime(temp.path(), SPREAD, Some(&placement));
    settle(&mut runtime);
    placement.tell(bundled(each(0), "bundle-0"));
    placement.tell(bundled(each(1), "bundle-1"));
    settle(&mut runtime);
    let adoptions = runtime.take_adoptions();
    assert_eq!(adoptions.len(), 2);
    let (first, second) = (&adoptions[0], &adoptions[1]);
    assert_eq!((&first.key, &second.key), (&each(0), &each(1)));
    assert_ne!(first.id, second.id);

    // each(1)'s adoption ends before its return is heard; each(0)'s only after.
    assert!(runtime.adopted(second, Ok(json!({ "summary": "stale" }))));
    placement.tell(returned(each(0)));
    placement.tell(returned(each(1)));
    settle(&mut runtime);
    assert!(
        !runtime.adopted(first, Ok(json!({ "summary": "stale" }))),
        "a returned key is no longer adopting"
    );
    settle(&mut runtime);

    for key in [each(0), each(1)] {
        let finishes = finishes_of(&events(&runtime), &key);
        assert!(!finishes.is_empty(), "{key} ran again here");
        assert!(
            finishes
                .iter()
                .all(|(result, _)| *result != Some(json!({ "summary": "stale" }))),
            "a stale adoption finished the next try of {key}: {finishes:?}"
        );
    }
    assert!(runtime.take_adoptions().is_empty());
}

#[test]
fn a_program_fan_over_fan_max_branches_is_kept_naming_the_setting() {
    let _limit = LimitGuard::set(SpreadLimit {
        max_branches: 2,
        setting: "fan.max_branches".to_string(),
        work_minutes: None,
    });
    let temp = TempDir::new().unwrap();
    let text = program_spread().replace("spread = true", "spread = true, over_limit = \"inside\"");
    assert_ne!(text, program_spread());
    let placement = FakePlacement::default();
    let mut runtime = runtime(temp.path(), &text, Some(&placement));
    runtime.set_fan_out_checks(true);
    runtime.bind(RUN, frozen_binding(temp.path()));
    settle(&mut runtime);

    assert_eq!(
        kept_reason(&events(&runtime)).as_deref(),
        Some("wider than fan.max_branches (3 branches, the limit is 2)")
    );
    assert!(placement.seam().specs.is_empty());
    assert_eq!(started_each(&runtime), keys());
}

/// [`SPREAD`] with `each` the checks node, running the task's `unit` check.
fn checks_spread() -> String {
    let text = SPREAD.replace(
        "[nodes.each]\nkind = \"agent\"\noutput = { summary = { type = \"text\" } }\n",
        "[nodes.each]\nkind = \"program\"\nuse = \"checks\"\nwith = { checks = [\"unit\"] }\n",
    );
    assert_ne!(text, SPREAD);
    text
}

/// A binding whose task's `task.toml` names the base branch `main`.
fn based_binding(root: &Path) -> crate::runtime::RunBinding {
    let binding = frozen_binding(root);
    let mut file = bongos_work_model::TaskFile::new("Ship it", bongos_work_model::Kind::PrShip);
    file.base = Some("main".to_string());
    std::fs::create_dir_all(&binding.task_dir).unwrap();
    std::fs::write(
        bongos_work_model::layout::task_file(&binding.task_dir),
        bongos_work_model::serialize_task(&file).unwrap(),
    )
    .unwrap();
    binding
}

#[test]
fn a_placed_checks_fan_carries_its_base_branch_and_the_history_frozen_once_per_node() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut runtime = runtime(temp.path(), &checks_spread(), Some(&placement));
    runtime.set_fan_out_checks(true);
    runtime.bind(RUN, based_binding(temp.path()));
    let mut asked: Vec<(String, NodeSubject, String, toml::Table)> = Vec::new();
    for _ in 0..8 {
        runtime.tick_with(&mut |program: &str,
                                subject: &NodeSubject,
                                node: &str,
                                with: &toml::Table| {
            asked.push((
                program.to_string(),
                subject.clone(),
                node.to_string(),
                with.clone(),
            ));
            Ok(Some("[history]\n".to_string()))
        });
    }

    let specs = std::mem::take(&mut placement.seam().specs);
    assert_eq!(specs.len(), 1, "{:?}", kept_reason(&events(&runtime)));
    let spec = &specs[0];
    assert_eq!(spec.base_branch, "main");
    assert_eq!(spec.branch, "branch-1");
    assert_eq!(spec.task_branch, "feature/parser");
    assert_eq!(
        spec.frozen,
        std::collections::BTreeMap::from([("each".to_string(), "[history]\n".to_string())])
    );
    // One distinct checks node, three branches: one freeze.
    assert_eq!(asked.len(), 1);
    let (program, subject, node, with) = &asked[0];
    assert_eq!(program, "checks");
    assert_eq!(
        subject,
        &NodeSubject {
            run: RUN.to_string(),
            task: Some("task".to_string()),
        }
    );
    assert_eq!(node, "each");
    assert_eq!(with.get("checks"), Some(&toml::Value::from(vec!["unit"])));
}

#[test]
fn a_checks_fan_whose_freeze_fails_is_kept_naming_the_node() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut runtime = runtime(temp.path(), &checks_spread(), Some(&placement));
    runtime.set_fan_out_checks(true);
    runtime.bind(RUN, based_binding(temp.path()));
    for _ in 0..8 {
        runtime.tick_with(&mut |_: &str, _: &NodeSubject, _: &str, _: &toml::Table| {
            Err("the task has no checks state".to_string())
        });
    }

    assert_eq!(
        kept_reason(&events(&runtime)).as_deref(),
        Some("node 'each' cannot be frozen for its branches: the task has no checks state")
    );
    assert!(placement.seam().specs.is_empty());
}

#[test]
fn a_checks_fan_ticked_with_no_app_is_kept_when_checks_is_a_detached_builtin() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut runtime = runtime(temp.path(), &checks_spread(), Some(&placement));
    runtime.set_fan_out_checks(true);
    runtime.set_detached_programs(std::collections::BTreeSet::from(["checks".to_string()]));
    runtime.bind(RUN, based_binding(temp.path()));
    settle(&mut runtime);

    assert_eq!(
        kept_reason(&events(&runtime)).as_deref(),
        Some(
            "node 'each' cannot be frozen for its branches: 'checks' is a detached built-in and \
             there is no app to freeze it in"
        )
    );
    assert!(placement.seam().specs.is_empty());
    assert_eq!(started_each(&runtime), keys());
}

/// A lifecycle whose runtime runs [`checks_spread`] as run [`RUN`], placing through `placement`.
fn checks_lifecycle(
    root: &Path,
    placement: &FakePlacement,
) -> crate::lifecycle::Lifecycle<FakeRunner> {
    let worktrees = crate::test_world::DirWorktrees {
        root: root.join("worktrees"),
        error: Arc::default(),
    };
    let mut lifecycle =
        crate::lifecycle::Lifecycle::new(runner(), Box::new(worktrees), Default::default());
    let runtime = lifecycle.runtime_mut();
    runtime.set_fan_placement(Box::new(placement.clone()));
    runtime.add(spec(root, &checks_spread())).unwrap();
    runtime.set_fan_out_checks(true);
    runtime.set_detached_programs(std::collections::BTreeSet::from(["checks".to_string()]));
    runtime.bind(RUN, based_binding(root));
    lifecycle
}

fn refused() -> crate::graph_edits::GraphEditReceipt {
    crate::graph_edits::GraphEditReceipt::Refused {
        change: None,
        cause: "off".to_string(),
    }
}

#[test]
fn the_tick_after_graph_edits_end_freezes_a_placed_fan() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut lifecycle = checks_lifecycle(temp.path(), &placement);
    let split = NodeKey::new("split", 1);
    for _ in 0..8 {
        lifecycle.graph_edits_ended(
            RUN,
            &split,
            refused(),
            &mut |_: &str, _: &NodeSubject, _: &str, _: &toml::Table| {
                Ok(Some("[history]\n".to_string()))
            },
        );
    }

    let specs = std::mem::take(&mut placement.seam().specs);
    assert_eq!(
        specs.len(),
        1,
        "{:?}",
        kept_reason(&events(lifecycle.runtime()))
    );
    assert_eq!(
        specs[0].frozen,
        std::collections::BTreeMap::from([("each".to_string(), "[history]\n".to_string())])
    );
}

#[test]
fn a_lifecycle_ticked_with_no_app_keeps_a_detached_builtin_fan_here() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut lifecycle = checks_lifecycle(temp.path(), &placement);
    for _ in 0..8 {
        lifecycle.tick();
    }

    assert!(placement.seam().specs.is_empty());
    assert_eq!(
        kept_reason(&events(lifecycle.runtime())).as_deref(),
        Some(
            "node 'each' cannot be frozen for its branches: 'checks' is a detached built-in and \
             there is no app to freeze it in"
        )
    );
}

/// A detached built-in whose freeze panics.
struct PanickingFreeze;

impl crate::builtin_nodes::DetachedBuiltin for PanickingFreeze {
    fn run(
        &self,
        _job: crate::builtin_nodes::DetachedBuiltinJob,
        _cx: &mut gpui::App,
    ) -> gpui::Task<crate::builtin_nodes::DetachedBuiltinOutcome> {
        unreachable!("only frozen")
    }

    fn freeze(
        &self,
        _subject: &NodeSubject,
        _node: &str,
        _with: &toml::Table,
        _cx: &mut gpui::App,
    ) -> Result<Option<String>, String> {
        panic!("the freeze blew up")
    }

    fn adopt(
        &self,
        _key: &NodeKey,
        _subject: &NodeSubject,
        _bundle: &str,
        _cx: &mut gpui::App,
    ) -> gpui::Task<Result<Value, String>> {
        unreachable!("only frozen")
    }
}

#[gpui::test]
fn a_fan_whose_freeze_panics_in_the_app_is_kept_naming_the_node(cx: &mut gpui::TestAppContext) {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut runtime = runtime(temp.path(), &checks_spread(), Some(&placement));
    runtime.set_fan_out_checks(true);
    runtime.bind(RUN, based_binding(temp.path()));
    cx.update(|cx| {
        crate::builtin_nodes::BuiltinNodes::register_detached(
            "checks",
            Arc::new(PanickingFreeze),
            cx,
        );
        for _ in 0..8 {
            runtime.tick_with(&mut crate::engine::app_freeze(cx));
        }
    });

    assert_eq!(
        kept_reason(&events(&runtime)).as_deref(),
        Some("node 'each' cannot be frozen for its branches: the freeze of 'checks' failed")
    );
    assert!(placement.seam().specs.is_empty());
    assert_eq!(started_each(&runtime), keys());
}

/// A detached built-in that records the subject it is frozen for.
#[derive(Default)]
struct RecordingFreeze {
    subjects: Mutex<Vec<NodeSubject>>,
}

impl crate::builtin_nodes::DetachedBuiltin for Arc<RecordingFreeze> {
    fn run(
        &self,
        _job: crate::builtin_nodes::DetachedBuiltinJob,
        _cx: &mut gpui::App,
    ) -> gpui::Task<crate::builtin_nodes::DetachedBuiltinOutcome> {
        unreachable!("only frozen")
    }

    fn freeze(
        &self,
        subject: &NodeSubject,
        _node: &str,
        _with: &toml::Table,
        _cx: &mut gpui::App,
    ) -> Result<Option<String>, String> {
        self.subjects.lock().unwrap().push(subject.clone());
        Ok(Some("[history]\n".to_string()))
    }

    fn adopt(
        &self,
        _key: &NodeKey,
        _subject: &NodeSubject,
        _bundle: &str,
        _cx: &mut gpui::App,
    ) -> gpui::Task<Result<Value, String>> {
        unreachable!("only frozen")
    }
}

#[gpui::test]
fn the_app_freezes_a_detached_builtin_for_the_run_and_its_task(cx: &mut gpui::TestAppContext) {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut runtime = runtime(temp.path(), &checks_spread(), Some(&placement));
    runtime.set_fan_out_checks(true);
    runtime.bind(RUN, based_binding(temp.path()));
    let recording = Arc::new(RecordingFreeze::default());
    cx.update(|cx| {
        crate::builtin_nodes::BuiltinNodes::register_detached(
            "checks",
            Arc::new(recording.clone()),
            cx,
        );
        for _ in 0..8 {
            runtime.tick_with(&mut crate::engine::app_freeze(cx));
        }
    });

    assert_eq!(
        *recording.subjects.lock().unwrap(),
        vec![NodeSubject {
            run: RUN.to_string(),
            task: Some("task".to_string()),
        }]
    );
    assert_eq!(placement.seam().specs.len(), 1);
}

/// [`frozen_binding`] as a run with no task is bound: no task, the base its start named in its
/// checkout's branch, the project's slug as its checkout's, and `repository` the declared
/// repository its tree resolved to (or why there is none).
fn project_binding(root: &Path, repository: Result<String, String>) -> crate::runtime::RunBinding {
    let mut binding = frozen_binding(root);
    binding.task_id = String::new();
    binding.checkout.slug = "app-project".to_string();
    binding.checkout.branch = Some("main".to_string());
    binding.setup.repositories = Vec::new();
    binding.setup.project_repository = Some(repository);
    binding
}

/// The spec of the program spread `split` of [`frozen_state`] under `binding`.
fn program_spec(binding: &crate::runtime::RunBinding) -> Result<FanSpec, String> {
    let definition = parse(&program_spread()).unwrap();
    fan_placement::spec_for(
        RUN,
        &definition,
        Some(binding),
        &frozen_state(),
        &NodeKey::new("split", 1),
        &keys(),
        true,
    )
}

/// The fans `binding`'s run would be offered for adoption after a reload, with `split` placed.
fn adopted_under(binding: &crate::runtime::RunBinding) -> Vec<Adopt> {
    let placed = Event::FanPlaced {
        fan: NodeKey::new("split", 1),
        request: "req-1".to_string(),
        keys: keys(),
    };
    let state = replay(&[Event::Created, placed.clone()]);
    fan_placement::adoptions(RUN, &[placed], Some(binding), &state)
}

#[test]
fn a_project_runs_spec_carries_its_base_and_its_declared_repository_and_adoption_agrees() {
    let temp = TempDir::new().unwrap();
    let binding = project_binding(temp.path(), Ok("app".to_string()));
    let spec = program_spec(&binding).unwrap();
    assert_eq!(spec.base_branch, "main");
    assert_eq!(spec.repository, "app");
    assert_eq!(spec.task_id, "");
    let adopted = adopted_under(&binding);
    assert_eq!(adopted.len(), 1);
    assert_eq!(adopted[0].repository, "app");
}

#[test]
fn a_project_run_with_no_declared_repository_keeps_its_fan_and_never_names_its_slug() {
    let temp = TempDir::new().unwrap();
    let binding = project_binding(
        temp.path(),
        Err(fan_placement::NO_DECLARED_REPOSITORY.to_string()),
    );
    assert_eq!(
        program_spec(&binding).unwrap_err(),
        "no declared repository matches the run's tree"
    );
    let adopted = adopted_under(&binding);
    assert_eq!(adopted.len(), 1);
    assert_eq!(adopted[0].repository, "");
    assert_ne!(adopted[0].repository, binding.checkout.slug);
}

#[test]
fn an_auto_fan_of_a_project_run_with_no_declared_repository_keeps_the_local_width_unasked() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    placement.seam().width = Some(5);
    let text = auto("min_width = 2, max_width = 8");
    let mut runtime = runtime(temp.path(), &text, Some(&placement));
    runtime.bind(
        RUN,
        project_binding(
            temp.path(),
            Err(fan_placement::NO_DECLARED_REPOSITORY.to_string()),
        ),
    );
    settle(&mut runtime);
    assert_eq!(chosen(&events(&runtime)), vec![8]);
    assert!(placement.seam().asks.is_empty(), "the seam is never asked");
}

#[test]
fn a_task_runs_spec_keeps_its_repository_and_its_tasks_base() {
    let temp = TempDir::new().unwrap();
    let mut binding = based_binding(temp.path());
    assert_eq!(binding.setup.project_repository, None);
    let spec = program_spec(&binding).unwrap();
    // The base of its task file, never its checkout's branch.
    assert_eq!(spec.base_branch, "main");
    assert_eq!(spec.task_branch, "feature/parser");
    assert_eq!(spec.repository, binding.checkout.slug);
    binding.setup.repositories = vec!["app".to_string(), "docs".to_string()];
    let spec = program_spec(&binding).unwrap();
    assert_eq!(spec.repository, "app");
    assert_eq!(adopted_under(&binding)[0].repository, "app");
}

#[test]
fn a_run_with_no_task_names_the_declared_repository_of_its_tree() {
    use bongos_workflow_model::record::RunTreeRecord;
    use std::path::PathBuf;

    let app = PathBuf::from("/repos/app");
    let docs = PathBuf::from("/repos/docs");
    let other = PathBuf::from("/repos/other");
    let checkouts = vec![
        ("docs".to_string(), docs.clone()),
        ("app".to_string(), app.clone()),
    ];
    let names = |names: &[&str]| -> Vec<String> { names.iter().map(|n| n.to_string()).collect() };
    let on = |repo: &Path| RunTreeRecord::Repository {
        repo: repo.to_path_buf(),
        base: "main".to_string(),
        merge_into: None,
    };
    let none = || Err(fan_placement::NO_DECLARED_REPOSITORY.to_string());
    let of = |tree: Option<&RunTreeRecord>, declared: &[&str], checkouts: &[(String, PathBuf)]| {
        fan_placement::declared_repository_of(tree, &names(declared), checkouts)
    };

    // A repository tree takes the entry at its path, whichever the project declares first.
    assert_eq!(
        of(Some(&on(&app)), &["docs", "app"], &checkouts),
        Ok("app".to_string())
    );
    assert_eq!(
        of(Some(&on(&docs)), &["docs", "app"], &checkouts),
        Ok("docs".to_string())
    );
    // At no entry's path: the lone declared repository, else no match.
    assert_eq!(
        of(Some(&on(&other)), &["app"], &checkouts),
        Ok("app".to_string())
    );
    assert_eq!(of(Some(&on(&other)), &[], &[]), none());
    // Several declared and none at its path: refused, naming the path.
    let refused = of(Some(&on(&other)), &["docs", "app"], &checkouts).unwrap_err();
    assert!(refused.contains("/repos/other"), "{refused}");
    assert_ne!(refused, fan_placement::NO_DECLARED_REPOSITORY);

    // A tree with no repository takes only the lone declared repository, never a path match.
    let existing = RunTreeRecord::Existing { path: app.clone() };
    let lane = RunTreeRecord::Lane {
        path: app,
        run_dir: PathBuf::from("/lanes/one/run"),
    };
    for tree in [
        Some(&existing),
        Some(&lane),
        Some(&RunTreeRecord::Work),
        None,
    ] {
        assert_eq!(
            of(tree, &["app"], &checkouts),
            Ok("app".to_string()),
            "{tree:?}"
        );
        assert_eq!(of(tree, &["docs", "app"], &checkouts), none(), "{tree:?}");
        assert_eq!(of(tree, &[], &checkouts), none(), "{tree:?}");
    }
}

/// [`SPREAD`] with the side node `perf` beside the `each` branches, which also joins at `gather`.
fn sided() -> String {
    let text = SPREAD.replace("spread = true }", "spread = true, beside = [\"perf\"] }");
    assert_ne!(text, SPREAD);
    text.replace(
        "[nodes.gather]",
        "[nodes.perf]\nkind = \"agent\"\noutput = { summary = { type = \"text\" } }\nroutes = [{ to = \"gather\" }]\n\n[nodes.gather]",
    )
}

fn side(index: u32) -> NodeKey {
    NodeKey::new("perf", 1).in_branch("split", index)
}

fn sided_runner() -> FakeRunner {
    let mut runner = runner();
    runner.script("perf", json!({ "summary": "measured" }));
    runner
}

fn sided_runtime(
    root: &Path,
    text: &str,
    placement: Option<&FakePlacement>,
) -> Runtime<FakeRunner> {
    let mut runtime = Runtime::new(Limits::default(), sided_runner());
    if let Some(placement) = placement {
        runtime.set_fan_placement(Box::new(placement.clone()));
    }
    runtime.add(spec(root, text)).unwrap();
    runtime
}

fn started_side(runtime: &Runtime<FakeRunner>) -> Vec<NodeKey> {
    runtime
        .runner()
        .started
        .iter()
        .map(|(_, key)| key.clone())
        .filter(|key| key.node == "perf")
        .collect()
}

#[test]
fn a_spec_with_sides_names_its_items_and_its_side_nodes_apart() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut runtime = sided_runtime(temp.path(), &sided(), Some(&placement));
    settle(&mut runtime);

    let seam = placement.seam();
    assert_eq!(seam.specs.len(), 1);
    let spec = &seam.specs[0];
    assert_eq!(spec.node, "each");
    assert_eq!(spec.nodes, vec!["each", "each", "each"]);
    assert_eq!(spec.sides, vec!["perf"]);
    assert_eq!(spec.items, vec![json!("a"), json!("b"), json!("c")]);
    let mut expected = keys();
    expected.push(side(3));
    assert_eq!(spec.keys, expected);
}

#[test]
fn an_auto_width_with_one_side_on_n_free_slots_is_n_minus_one_and_all_start_at_once() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    placement.seam().width = Some(5);
    placement.seam().answer = Some(Placed::Kept("run here".to_string()));
    let text = sided().replace(
        "spread = true,",
        "spread = true, width = \"auto\", min_width = 1, max_width = 8,",
    );
    let mut runtime = sided_runtime(temp.path(), &text, Some(&placement));
    settle(&mut runtime);

    assert_eq!(chosen(&events(&runtime)), vec![4]);
    let spec_keys = placement.seam().specs[0].keys.clone();
    assert_eq!(spec_keys.len(), 5);
    assert_eq!(started_each(&runtime), (0..4).map(each).collect::<Vec<_>>());
    assert_eq!(started_side(&runtime), vec![side(4)]);
    // Item and side keys start in the same step: the first started keys hold them all.
    let first: Vec<NodeKey> = runtime
        .runner()
        .started
        .iter()
        .map(|(_, key)| key.clone())
        .filter(|key| key.node == "each" || key.node == "perf")
        .take(5)
        .collect();
    assert_eq!(first.len(), 5);
}

#[test]
fn a_local_budget_is_unchanged_by_sides() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let text = sided().replace(
        "spread = true,",
        "spread = true, width = \"auto\", min_width = 2, max_width = 8,",
    );
    let limits = Limits {
        fan_out_width: 4,
        ..Limits::default()
    };
    let mut runtime = Runtime::new(limits, sided_runner());
    runtime.add(spec(temp.path(), &text)).unwrap();
    settle(&mut runtime);

    assert_eq!(chosen(&events(&runtime)), vec![4]);
    assert_eq!(started_each(&runtime), (0..4).map(each).collect::<Vec<_>>());
    assert_eq!(started_side(&runtime), vec![side(4)]);
}

#[test]
fn a_kept_fan_runs_its_side_here_under_max_parallel_branches() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    placement.seam().answer = Some(Placed::Kept("no runner is free".to_string()));
    let mut runtime = sided_runtime(temp.path(), &sided(), Some(&placement));
    settle(&mut runtime);

    let events = events(&runtime);
    assert_eq!(placed_count(&events), 0);
    assert_eq!(started_each(&runtime), keys());
    assert_eq!(started_side(&runtime), vec![side(3)]);
    assert_eq!(
        runtime.state(RUN).unwrap().lifecycle(),
        Lifecycle::Ended(EndState::Succeeded)
    );
}

#[test]
fn static_checks_apply_to_each_side_node() {
    let text = sided().replace(
        "[nodes.perf]\nkind = \"agent\"",
        "[nodes.perf]\nkind = \"agent\"\nwith = { note = \"{{run.id}}\" }",
    );
    assert_ne!(text, sided());
    let definition = parse(&text).unwrap();
    let state = replay(&[Event::Created]);
    let mut all = keys();
    all.push(side(3));
    let result = fan_placement::spec_for(
        RUN,
        &definition,
        None,
        &state,
        &NodeKey::new("split", 1),
        &all,
        false,
    );
    assert_eq!(
        result,
        Err("node 'perf' reads run.id, which is not frozen into the request".to_string())
    );
}

#[test]
fn a_placed_sides_result_is_adopted_like_a_branchs() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut runtime = sided_runtime(temp.path(), &sided(), Some(&placement));
    settle(&mut runtime);
    for index in (0..3).rev() {
        placement.tell(finished(each(index), "did it"));
    }
    placement.tell(finished(side(3), "measured"));
    settle(&mut runtime);

    let events = events(&runtime);
    let state = replay(&events);
    let perf = state
        .finished
        .iter()
        .find(|finished| finished.key == side(3))
        .expect("the side's finish is in the log");
    assert!(perf.succeeded());
    assert_eq!(perf.result, Some(json!({ "summary": "measured" })));
    assert!(started_side(&runtime).is_empty());
    assert_eq!(
        runtime.state(RUN).unwrap().lifecycle(),
        Lifecycle::Ended(EndState::Succeeded)
    );
}

#[test]
fn a_spread_node_naming_landed_files_is_kept_here_naming_why() {
    let mut node = parse(SPREAD).unwrap().node("each").unwrap().clone();
    let state = replay(&[Event::Created]);
    let split = NodeKey::new("split", 1);
    let kept = static_check(
        &node,
        &state,
        &split,
        &[each(0)],
        &[],
        Some("{{files.perf.timings}}"),
    );
    assert_eq!(
        kept,
        Err(
            "node 'each' reads files.perf.timings, a file landed in this run's directory"
                .to_string()
        )
    );
    node.with.insert(
        "timings".to_string(),
        toml::Value::String("{{files.perf.timings}}".to_string()),
    );
    let kept = static_check(&node, &state, &split, &[each(0)], &[], None);
    assert_eq!(
        kept,
        Err(
            "node 'each' reads files.perf.timings, a file landed in this run's directory"
                .to_string()
        )
    );
}

#[path = "fan_placement_files_tests.rs"]
mod files_tests;

const GIVES_BACK: &str = r#"
schema = 1
name = "givesback"
start = "split"

[nodes.split]
kind = "agent"
output = { items = { type = "list", of = "text" } }
routes = [{ to = "later" }]

[ends.done]
kind = "success"

[ends.later]
kind = "give_back"
reason = "no hosted job is free"
"#;

// With a placement a hosted job reads the give-back and cancels the run: the class is recorded
// and nothing is written until that cancel.
#[test]
fn a_give_back_end_records_the_given_back_class_for_the_hosted_job_to_cancel() {
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut runtime = runtime(temp.path(), GIVES_BACK, Some(&placement));
    settle(&mut runtime);
    let given = runtime.given_back(RUN).cloned().unwrap();
    assert_eq!(given.class, "given-back");
    assert_eq!(given.reason, "later: no hosted job is free");
    assert!(!runtime.state(RUN).unwrap().is_over());
    runtime.cancel(RUN).unwrap();
    let (state, note) = given_back_end(&events(&runtime)).unwrap();
    assert_eq!(state, EndState::Failed);
    assert!(note.starts_with("given back (given-back): "), "{note}");
}

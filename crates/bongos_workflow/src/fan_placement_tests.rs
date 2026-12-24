//! Tests of placing a spreading fan-out through the runtime's placement seam, with a fake seam:
//! a kept fan runs as a plain one, a placed fan is one `FanPlaced`, its news finishes or returns
//! its keys, and a reload, a quit, a drain and a cancel treat placed keys as running elsewhere.

use std::path::Path;
use std::sync::{Arc, Mutex};

use bongos_workflow_model::record::{EndState, Lifecycle};
use bongos_workflow_model::{Event, Limits, NodeKey, SpreadLimit, parse, replay};
use serde_json::{Value, json};
use tempfile::TempDir;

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
    assert!(asked >= 1, "the spread was offered");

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
    assert_eq!(kept_reason(&events), None);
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

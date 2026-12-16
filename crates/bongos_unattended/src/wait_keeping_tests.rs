//! The pools, notices and long marks of run waits over feature 20's runtime and its scripted
//! runner: the pools and the notices are fakes, the rows are in a state store in a fresh
//! temporary directory, and the clock is pinned and moved by hand. Nothing sleeps.

#![cfg_attr(not(test), allow(dead_code, unused_imports))]

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::Arc;

use bongos_pools::{HoldLevel, ReleaseFilter, ReleasedHold};
use bongos_pools_model::Need;
use bongos_project_repo::StateWriter;
use bongos_unattended_model::usage::rfc3339;
use bongos_workflow::{EnvironmentProbe as _, Recheck};
use bongos_workflow_model::{
    Attention, EnvWait, FailureClass, FailureReason, JudgeVerdict, Judgment, RunState, WaitAction,
};
use chrono::{DateTime, Duration, Utc};
use futures::channel::oneshot;
use gpui::{App, AppContext as _, Task, TestAppContext};
use tempfile::TempDir;

use crate::env_tests::{
    AGENT, Bench, FakeSources, PROJECT, base, handler, run_id, setup, work, writer,
};
use crate::wait_keeping::{
    KeeperSources, LONG_PREFIX, LongRow, NOTIFIED_PREFIX, RELEASED_PREFIX, ReleasedRow, WaitKeeper,
    key_text, row_key,
};

pub(crate) fn hold(pool: &str, level: HoldLevel) -> ReleasedHold {
    ReleasedHold {
        need: Need {
            pool: pool.to_string(),
            mode: None,
            count: None,
        },
        level,
        label: "run".to_string(),
    }
}

/// Pools that give up what the test scripts for each filter, and an asking-again the test
/// grants by hand, as a queue does once the request ahead of it lets go.
pub(crate) struct FakePools {
    pub(crate) now: Cell<DateTime<Utc>>,
    writer: Arc<StateWriter>,
    pub(crate) releasable: RefCell<Vec<ReleasedHold>>,
    pub(crate) all: RefCell<Vec<ReleasedHold>>,
    pub(crate) releases: RefCell<Vec<ReleaseFilter>>,
    /// Whether each release let the lane job's holds go too.
    pub(crate) with_job: RefCell<Vec<bool>>,
    pub(crate) asked: RefCell<Vec<Vec<ReleasedHold>>>,
    pub(crate) grant: RefCell<Option<oneshot::Sender<Result<(), String>>>>,
    pub(crate) notices: RefCell<Vec<(String, String)>>,
    /// The runs over (ended or cancelled); every other run is live.
    ended: RefCell<BTreeSet<String>>,
}

impl FakePools {
    pub(crate) fn new(writer: Arc<StateWriter>) -> Rc<Self> {
        Rc::new(Self {
            now: Cell::new(base()),
            writer,
            releasable: RefCell::default(),
            all: RefCell::default(),
            releases: RefCell::default(),
            with_job: RefCell::default(),
            asked: RefCell::default(),
            grant: RefCell::default(),
            notices: RefCell::default(),
            ended: RefCell::default(),
        })
    }
}

impl KeeperSources for FakePools {
    fn now(&self) -> DateTime<Utc> {
        self.now.get()
    }

    fn writer(&self, _project: &str, _cx: &App) -> Option<Arc<StateWriter>> {
        Some(self.writer.clone())
    }

    fn release(
        &self,
        _project: &str,
        _run: &str,
        filter: ReleaseFilter,
        with_job: bool,
        _cx: &mut App,
    ) -> Vec<ReleasedHold> {
        self.releases.borrow_mut().push(filter);
        self.with_job.borrow_mut().push(with_job);
        let mut released = std::mem::take(&mut *self.releasable.borrow_mut());
        if filter == ReleaseFilter::All {
            released.extend(std::mem::take(&mut *self.all.borrow_mut()));
        }
        released
    }

    fn reacquire(
        &self,
        _project: &str,
        _run: &str,
        released: Vec<ReleasedHold>,
        cx: &mut App,
    ) -> Task<Result<(), String>> {
        self.asked.borrow_mut().push(released);
        let (grant, granted) = oneshot::channel();
        *self.grant.borrow_mut() = Some(grant);
        cx.background_spawn(async move { granted.await.unwrap_or(Err("gone".to_string())) })
    }

    fn run_live(&self, _project: &str, run: &str, _cx: &App) -> bool {
        !self.ended.borrow().contains(run)
    }

    fn notify(&self, title: &str, body: &str, _cx: &mut App) {
        self.notices
            .borrow_mut()
            .push((title.to_string(), body.to_string()));
    }
}

pub(crate) fn row<T: for<'de> serde::Deserialize<'de>>(
    writer: &StateWriter,
    key: &str,
) -> Option<T> {
    crate::wait_keeping::read_row(writer, key).unwrap()
}

struct World {
    _root: TempDir,
    state: Arc<StateWriter>,
    pools: Rc<FakePools>,
    keeper: WaitKeeper,
    bench: Rc<Bench>,
}

/// An agent run waiting on a logged-out runner (`Ask`), its pools and its keeper.
fn world(cx: &mut TestAppContext) -> World {
    setup(cx);
    let root = TempDir::new().unwrap();
    let state = writer(&root);
    let pools = FakePools::new(state.clone());
    let keeper = WaitKeeper::new(pools.clone());
    cx.update(|cx| crate::wait_keeping::install(keeper.clone(), cx));
    let bench = Bench::new();
    World {
        _root: root,
        state,
        pools,
        keeper,
        bench,
    }
}

fn keep(world: &World, cx: &mut TestAppContext) {
    let wait = world.bench.wait(1, &work());
    cx.update(|cx| world.keeper.keep(PROJECT, &run_id(1), &work(), &wait, cx));
}

fn released(world: &World) -> Option<ReleasedRow> {
    row(&world.state, &row_key(RELEASED_PREFIX, &run_id(1), &work()))
}

// A waiting run lets its releasable pools go at once and every pool once it has waited 30
// minutes, each release appended to `released/<run id>/<wait key>`. Its recheck finds the
// environment fine and still holds the clear while the pools are asked for again ("waiting for
// pool <name>"), through their queue; the wait clears once they are held, and the row goes.
#[gpui::test]
async fn releasable_pools_go_at_once_all_after_the_hold_limit_and_come_back_before_the_rerun(
    cx: &mut TestAppContext,
) {
    let world = world(cx);
    let sources = FakeSources::new();
    let handler = handler(&sources, world.bench.log(), cx);
    world.bench.runtime.borrow_mut().runner_mut().fail_as(
        "work",
        1,
        FailureReason::NetworkUnavailable,
    );
    world.bench.add(1, AGENT);
    world.bench.settle(&handler, base());
    assert_eq!(world.bench.wait(1, &work()).action, WaitAction::Wait);

    *world.pools.releasable.borrow_mut() = vec![hold("gpu", HoldLevel::Run)];
    *world.pools.all.borrow_mut() = vec![hold("jobs", HoldLevel::Job)];
    keep(&world, cx);
    assert_eq!(*world.pools.releases.borrow(), [ReleaseFilter::Releasable]);
    assert_eq!(
        released(&world),
        Some(ReleasedRow {
            holds: vec![hold("gpu", HoldLevel::Run)],
            all: false
        })
    );

    world.pools.now.set(base() + Duration::minutes(29));
    keep(&world, cx);
    assert_eq!(released(&world).unwrap().holds.len(), 1);
    world.pools.now.set(base() + Duration::minutes(30));
    keep(&world, cx);
    assert_eq!(
        world.pools.releases.borrow().last(),
        Some(&ReleaseFilter::All)
    );
    assert_eq!(
        released(&world),
        Some(ReleasedRow {
            holds: vec![hold("gpu", HoldLevel::Run), hold("jobs", HoldLevel::Job)],
            all: true
        })
    );

    // The network is back: the agent's probe passes, but the pools come first.
    *sources.network.borrow_mut() = vec![true, true, true];
    let wait = world.bench.wait(1, &work());
    let found = cx
        .update(|cx| handler.recheck(&run_id(1), &work(), &wait, cx))
        .await;
    assert_eq!(found, Recheck::Still("waiting for pool gpu".to_string()));
    assert_eq!(
        *world.pools.asked.borrow(),
        [vec![
            hold("gpu", HoldLevel::Run),
            hold("jobs", HoldLevel::Job)
        ]]
    );
    // Meanwhile nothing is released again and nothing is asked twice.
    world.pools.now.set(base() + Duration::minutes(40));
    keep(&world, cx);
    sources.advance(Duration::minutes(15));
    let found = cx
        .update(|cx| handler.recheck(&run_id(1), &work(), &wait, cx))
        .await;
    assert_eq!(found, Recheck::Still("waiting for pool gpu".to_string()));
    assert_eq!(world.pools.asked.borrow().len(), 1);
    assert_eq!(world.pools.releases.borrow().len(), 3);

    let grant = world.pools.grant.borrow_mut().take().unwrap();
    grant.send(Ok(())).unwrap();
    cx.run_until_parked();
    assert_eq!(released(&world), None, "the row goes once they are held");
    sources.advance(Duration::minutes(15));
    let found = cx
        .update(|cx| handler.recheck(&run_id(1), &work(), &wait, cx))
        .await;
    assert_eq!(found, Recheck::Clear);
}

// Between the recheck that lets the wait clear and the engine removing it, a tick past the hold
// limit lets go of nothing: the holds just held again stay. A later wait at the same key lets go
// as usual.
#[gpui::test]
async fn a_tick_while_the_wait_clears_does_not_let_go_of_the_holds_held_again(
    cx: &mut TestAppContext,
) {
    let world = world(cx);
    let sources = FakeSources::new();
    let handler = handler(&sources, world.bench.log(), cx);
    world.bench.runtime.borrow_mut().runner_mut().fail_as(
        "work",
        1,
        FailureReason::NetworkUnavailable,
    );
    world.bench.add(1, AGENT);
    world.bench.settle(&handler, base());
    *world.pools.releasable.borrow_mut() = vec![hold("gpu", HoldLevel::Run)];
    keep(&world, cx);
    assert_eq!(world.pools.releases.borrow().len(), 1);

    *sources.network.borrow_mut() = vec![true, true];
    world.pools.now.set(base() + Duration::minutes(10));
    let wait = world.bench.wait(1, &work());
    let found = cx
        .update(|cx| handler.recheck(&run_id(1), &work(), &wait, cx))
        .await;
    assert_eq!(found, Recheck::Still("waiting for pool gpu".to_string()));
    let grant = world.pools.grant.borrow_mut().take().unwrap();
    grant.send(Ok(())).unwrap();
    cx.run_until_parked();
    sources.advance(Duration::minutes(15));
    let found = cx
        .update(|cx| handler.recheck(&run_id(1), &work(), &wait, cx))
        .await;
    assert_eq!(found, Recheck::Clear);

    // The engine has not removed the wait yet; a tick past the hold limit comes first.
    world.pools.now.set(base() + Duration::minutes(40));
    *world.pools.releasable.borrow_mut() = vec![hold("gpu", HoldLevel::Run)];
    *world.pools.all.borrow_mut() = vec![hold("jobs", HoldLevel::Job)];
    keep(&world, cx);
    assert_eq!(world.pools.releases.borrow().len(), 1, "nothing let go");
    assert_eq!(released(&world), None);

    // A later wait at the same key lets go again.
    let later = bongos_workflow_model::EnvWait {
        since: rfc3339(base() + Duration::hours(1)),
        ..wait
    };
    world.pools.now.set(base() + Duration::hours(1));
    cx.update(|cx| world.keeper.keep(PROJECT, &run_id(1), &work(), &later, cx));
    assert_eq!(
        *world.pools.releases.borrow(),
        [ReleaseFilter::Releasable, ReleaseFilter::Releasable]
    );
    assert_eq!(
        released(&world).unwrap().holds,
        [hold("gpu", HoldLevel::Run)]
    );
}

// A lane job's holds go only for an environment wait: a run stopped at an open gate keeps them
// (and its own), however long the gate stays open.
#[gpui::test]
async fn a_lane_jobs_holds_go_for_an_environment_wait_and_never_for_a_gate(
    cx: &mut TestAppContext,
) {
    let world = world(cx);
    *world.pools.releasable.borrow_mut() = vec![hold("gpu", HoldLevel::Run)];
    *world.pools.all.borrow_mut() = vec![hold("jobs", HoldLevel::Job)];
    let gate = work().unwrap();
    let mut state = RunState::default();
    state.open_gates.insert(gate, "Ship it?".to_string());
    for minutes in [0, 45, 600] {
        world.pools.now.set(base() + Duration::minutes(minutes));
        let kept = cx.update(|cx| world.keeper.keep_run_state(PROJECT, &run_id(1), &state, cx));
        // No environment wait is kept for a gate; only the waiting list's notice row of the run.
        assert_eq!(kept, [(run_id(1), "attention".to_string())]);
    }
    assert!(world.pools.releases.borrow().is_empty(), "nothing let go");
    assert_eq!(released(&world), None);

    // An environment wait past the hold limit lets go of everything, the lane job's too.
    state.env_waits.insert(
        work(),
        EnvWait {
            reason: FailureReason::NetworkUnavailable,
            class: FailureClass::Environment,
            action: WaitAction::Wait,
            waits_for: "the network".to_string(),
            since: rfc3339(base()),
            next_check: None,
            reading: None,
        },
    );
    let kept = cx.update(|cx| world.keeper.keep_run_state(PROJECT, &run_id(1), &state, cx));
    assert_eq!(
        kept,
        [
            (run_id(1), key_text(&work())),
            (run_id(1), "attention".to_string())
        ]
    );
    assert_eq!(*world.pools.releases.borrow(), [ReleaseFilter::All]);
    assert_eq!(*world.pools.with_job.borrow(), [true]);
    assert_eq!(
        released(&world).unwrap().holds,
        [hold("gpu", HoldLevel::Run), hold("jobs", HoldLevel::Job)]
    );
}

// With no `released/` row (nothing was released, or a crash came between the release and the
// row) there is nothing to ask for again: the recheck clears at once.
#[gpui::test]
async fn a_missing_released_row_means_nothing_to_reacquire(cx: &mut TestAppContext) {
    let world = world(cx);
    let missing = cx.update(|cx| world.keeper.before_clear(PROJECT, &run_id(1), &work(), cx));
    assert_eq!(missing, None);
    assert!(world.pools.asked.borrow().is_empty());
}

// A wait past `wait.long_hours` (6) is marked long with its age; the run neither fails nor
// heals for it.
#[gpui::test]
async fn a_wait_past_six_hours_is_long_and_not_failed(cx: &mut TestAppContext) {
    let world = world(cx);
    let sources = FakeSources::new();
    let handler = handler(&sources, world.bench.log(), cx);
    world.bench.runtime.borrow_mut().runner_mut().fail_as(
        "work",
        1,
        FailureReason::AgentNotInstalledOrLoggedOut,
    );
    world.bench.add(1, AGENT);
    world.bench.settle(&handler, base());
    let long_key = row_key(LONG_PREFIX, &run_id(1), &work());

    world.pools.now.set(base() + Duration::minutes(359));
    keep(&world, cx);
    assert_eq!(row::<LongRow>(&world.state, &long_key), None);
    world.pools.now.set(base() + Duration::minutes(365));
    keep(&world, cx);
    assert_eq!(
        row::<LongRow>(&world.state, &long_key),
        Some(LongRow {
            since: rfc3339(base()),
            age: "long: waiting 6 h 5 min".to_string()
        })
    );
    let state = world.bench.state(1);
    assert!(state.ended.is_none(), "{state:?}");
    assert!(state.env_waits.contains_key(&work()));

    // Gone, the wait's rows are swept.
    cx.update(|cx| world.keeper.sweep(PROJECT, &BTreeSet::new(), cx));
    assert_eq!(row::<LongRow>(&world.state, &long_key), None);
}

// One notice when a wait starts and one when it is handed to a person, however often it is
// kept; the `notified/` row remembers them, and a later wait at the same key has its own.
#[gpui::test]
async fn one_notice_when_a_wait_starts_and_one_when_it_asks(cx: &mut TestAppContext) {
    let world = world(cx);
    let sources = FakeSources::new();
    let handler = handler(&sources, world.bench.log(), cx);
    world.bench.runtime.borrow_mut().runner_mut().fail_as(
        "work",
        1,
        FailureReason::NetworkUnavailable,
    );
    world.bench.add(1, AGENT);
    world.bench.settle(&handler, base());
    for _ in 0..3 {
        keep(&world, cx);
    }
    let titles = || -> Vec<String> {
        world
            .pools
            .notices
            .borrow()
            .iter()
            .map(|(title, _)| title.clone())
            .collect()
    };
    assert_eq!(titles(), ["Waiting on environment"]);
    assert!(
        world.pools.notices.borrow()[0]
            .1
            .contains("Waiting on environment: network unavailable"),
        "{:?}",
        world.pools.notices.borrow()
    );
    let notified = row_key(NOTIFIED_PREFIX, &run_id(1), &work());
    assert!(row::<crate::NoticeRow>(&world.state, &notified).is_some());

    world
        .bench
        .runtime
        .borrow_mut()
        .ask_wait(&run_id(1), &work(), "a person must look".to_string())
        .unwrap();
    for _ in 0..3 {
        keep(&world, cx);
    }
    assert_eq!(titles(), ["Waiting on environment", "Needs you"]);

    // A restarted writer (a new keeper) stays quiet.
    let restarted = WaitKeeper::new(world.pools.clone());
    let wait = world.bench.wait(1, &work());
    cx.update(|cx| restarted.keep(PROJECT, &run_id(1), &work(), &wait, cx));
    assert_eq!(titles().len(), 2);

    // A later wait at the same key starts afresh.
    let later = bongos_workflow_model::EnvWait {
        since: rfc3339(base() + Duration::hours(1)),
        ..wait
    };
    cx.update(|cx| restarted.keep(PROJECT, &run_id(1), &work(), &later, cx));
    assert_eq!(titles().len(), 3);
}

/// Writes the `released/` row of run 1's wait at `work`, as a release did.
fn write_released(world: &World, holds: Vec<ReleasedHold>) {
    let row = ReleasedRow { holds, all: false };
    let key = row_key(RELEASED_PREFIX, &run_id(1), &work());
    world
        .state
        .transact(|tx| crate::wait_keeping::put_row(tx, &key, &row))
        .unwrap();
}

// A wait a person cleared is gone at the next sweep: the holds its live run let go are asked for
// again, and its row goes. Once granted they stay held.
#[gpui::test]
async fn a_sweep_asks_again_for_the_pools_of_a_wait_a_person_cleared(cx: &mut TestAppContext) {
    let world = world(cx);
    write_released(&world, vec![hold("gpu", HoldLevel::Run)]);
    cx.update(|cx| world.keeper.sweep(PROJECT, &BTreeSet::new(), cx));
    assert_eq!(released(&world), None);
    assert_eq!(
        *world.pools.asked.borrow(),
        [vec![hold("gpu", HoldLevel::Run)]]
    );
    let grant = world.pools.grant.borrow_mut().take().unwrap();
    grant.send(Ok(())).unwrap();
    cx.run_until_parked();
    assert!(
        world.pools.releases.borrow().is_empty(),
        "held for the live run"
    );
}

// The `released/` row of a run that ended is only removed: nothing is asked for again, since
// nothing would let it go.
#[gpui::test]
async fn a_sweep_drops_the_released_row_of_an_ended_run_without_asking(cx: &mut TestAppContext) {
    let world = world(cx);
    write_released(&world, vec![hold("gpu", HoldLevel::Run)]);
    world.pools.ended.borrow_mut().insert(run_id(1));
    cx.update(|cx| world.keeper.sweep(PROJECT, &BTreeSet::new(), cx));
    cx.run_until_parked();
    assert_eq!(released(&world), None);
    assert!(world.pools.asked.borrow().is_empty());
    assert!(world.pools.releases.borrow().is_empty());
}

// A run cancelled while its pools are asked for again: once granted, they are let go again at
// once (the run's end released its holds before the grant), and the row goes.
#[gpui::test]
async fn pools_granted_to_a_run_cancelled_mid_ask_are_let_go(cx: &mut TestAppContext) {
    let world = world(cx);
    write_released(&world, vec![hold("gpu", HoldLevel::Run)]);
    let waiting = cx.update(|cx| world.keeper.before_clear(PROJECT, &run_id(1), &work(), cx));
    assert_eq!(waiting.as_deref(), Some("waiting for pool gpu"));
    world.pools.ended.borrow_mut().insert(run_id(1));
    let grant = world.pools.grant.borrow_mut().take().unwrap();
    grant.send(Ok(())).unwrap();
    cx.run_until_parked();
    assert_eq!(*world.pools.releases.borrow(), [ReleaseFilter::All]);
    assert_eq!(released(&world), None);
    // Nothing is left of the asking: a later sweep asks for nothing.
    cx.update(|cx| world.keeper.sweep(PROJECT, &BTreeSet::new(), cx));
    assert_eq!(world.pools.asked.borrow().len(), 1);
}

// Pools held again for a wait whose environment fails again before it clears are let go again
// at the next keep: the recheck that finds it failing ends the asking-again.
#[gpui::test]
async fn pools_held_again_are_let_go_when_the_environment_fails_again(cx: &mut TestAppContext) {
    let world = world(cx);
    let sources = FakeSources::new();
    let handler = handler(&sources, world.bench.log(), cx);
    world.bench.runtime.borrow_mut().runner_mut().fail_as(
        "work",
        1,
        FailureReason::NetworkUnavailable,
    );
    world.bench.add(1, AGENT);
    world.bench.settle(&handler, base());
    *world.pools.releasable.borrow_mut() = vec![hold("gpu", HoldLevel::Run)];
    keep(&world, cx);
    assert_eq!(world.pools.releases.borrow().len(), 1);

    *sources.network.borrow_mut() = vec![true, false, false, false];
    let wait = world.bench.wait(1, &work());
    let found = cx
        .update(|cx| handler.recheck(&run_id(1), &work(), &wait, cx))
        .await;
    assert_eq!(found, Recheck::Still("waiting for pool gpu".to_string()));
    let grant = world.pools.grant.borrow_mut().take().unwrap();
    grant.send(Ok(())).unwrap();
    cx.run_until_parked();
    assert_eq!(released(&world), None, "held again");
    // Held again, the pools are not let go while the wait clears.
    keep(&world, cx);
    assert_eq!(world.pools.releases.borrow().len(), 1);

    // The network is down again before the clear.
    sources.advance(Duration::minutes(15));
    let found = cx
        .update(|cx| handler.recheck(&run_id(1), &work(), &wait, cx))
        .await;
    assert_ne!(found, Recheck::Clear);
    *world.pools.releasable.borrow_mut() = vec![hold("gpu", HoldLevel::Run)];
    keep(&world, cx);
    assert_eq!(world.pools.releases.borrow().len(), 2);
    assert_eq!(
        released(&world).unwrap().holds,
        [hold("gpu", HoldLevel::Run)]
    );
}

/// A run its judge halted at its success end, after `tries` finished tries.
fn judge_halted_state(tries: usize) -> RunState {
    let mut state = RunState {
        halted: true,
        judged: Some(Judgment {
            verdict: JudgeVerdict::Halt,
            why: "the tests never ran".to_string(),
        }),
        ..RunState::default()
    };
    state.finished = (1..=tries)
        .map(|try_number| bongos_workflow_model::record::FinishedNode {
            key: bongos_workflow_model::NodeKey::new("work", 1),
            try_number: try_number as u32,
            result: None,
            failure: None,
            cost_usd: 0.0,
            turns: None,
            elapsed_ms: 0,
            session_id: None,
            tokens: None,
            stop: Default::default(),
            had_start: true,
        })
        .collect();
    state
}

// A run its judge halted reads "judge halted: <why>; resume from a window" and gets one notice,
// however often it is kept and across a restarted keeper, and its row is not swept while it stays
// halted. A later halt of the same run, after more work, gets its own notice; a person's pass
// ends the notices.
#[gpui::test]
fn a_judge_halt_reads_its_attention_and_gets_one_notice(cx: &mut TestAppContext) {
    let world = world(cx);
    let run = run_id(1);
    let state = judge_halted_state(1);
    let text = "Waiting on you: judge halted: the tests never ran; resume from a window";
    assert_eq!(
        state.attention(),
        Some(Attention::WaitingOnYou(text.to_string()))
    );

    let kept = cx.update(|cx| world.keeper.keep_run_state(PROJECT, &run, &state, cx));
    cx.update(|cx| world.keeper.keep_run_state(PROJECT, &run, &state, cx));
    let live: BTreeSet<(String, String)> = kept.into_iter().collect();
    cx.update(|cx| world.keeper.sweep(PROJECT, &live, cx));
    let restarted = WaitKeeper::new(world.pools.clone());
    cx.update(|cx| restarted.keep_run_state(PROJECT, &run, &state, cx));
    let short = bongos_lanes_model::short_run(&run);
    assert_eq!(
        *world.pools.notices.borrow(),
        [("Needs you".to_string(), format!("Run {short}: {text}"))]
    );

    let later = judge_halted_state(3);
    cx.update(|cx| world.keeper.keep_run_state(PROJECT, &run, &later, cx));
    assert_eq!(world.pools.notices.borrow().len(), 2);

    let mut passed = later;
    passed.pre_passed = true;
    assert_eq!(passed.attention(), None);
    let kept = cx.update(|cx| world.keeper.keep_run_state(PROJECT, &run, &passed, cx));
    // No wait of the halt is kept once it is passed; only the waiting list's notice row.
    assert_eq!(kept, [(run, "attention".to_string())]);
    assert_eq!(world.pools.notices.borrow().len(), 2);
}

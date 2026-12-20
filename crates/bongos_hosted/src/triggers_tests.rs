use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use bongos_forge::{ForgeError, RunInfo};
use bongos_hosted_model::HostedSettings;
use bongos_project_repo_model::authority::RecordKey;

use crate::dispatch::*;
use crate::dispatch_tests::{
    FakeStore, dispatch_calls, forge, options, pass as plain_pass, ready, settings, verified_store,
};
use crate::triggers::*;

fn trigger_settings() -> HostedSettings {
    let mut settings = settings(&[("build", 2)], true);
    settings.trigger_kind = Some("build".to_string());
    settings
}

/// A sweep that answers the same due triggers at every pass: which of them still fire is up to
/// the marks.
struct FakeSweep {
    due: Vec<DueTrigger>,
    calls: Cell<u32>,
}

impl FakeSweep {
    fn new(due: Vec<DueTrigger>) -> Self {
        Self {
            due,
            calls: Cell::new(0),
        }
    }
}

impl TriggerSweep for FakeSweep {
    fn due(&mut self, _now: u64) -> Result<Vec<DueTrigger>, String> {
        self.calls.set(self.calls.get() + 1);
        Ok(self.due.clone())
    }
}

/// Marks and queues in memory; a mark is a swap, so a due time is claimed by one caller only.
#[derive(Default)]
struct FakeEffects {
    marks: RefCell<BTreeMap<String, u64>>,
    tips: RefCell<BTreeMap<String, String>>,
    pushed: RefCell<Vec<(String, BTreeMap<String, String>)>>,
}

impl FakeEffects {
    /// The effects over `store`, where a claim writes its firing record.
    fn over<'a>(&'a self, store: &'a FakeStore) -> OverStore<'a> {
        OverStore {
            effects: self,
            store,
        }
    }
}

/// [`FakeEffects`] whose claims write their firing records to `store` in the swap of the mark:
/// a firing write that fails moves no mark.
struct OverStore<'a> {
    effects: &'a FakeEffects,
    store: &'a FakeStore,
}

impl OverStore<'_> {
    fn write(&self, firing: Vec<PassWrite>) -> Result<(), String> {
        if firing.is_empty() {
            return Ok(());
        }
        self.store.swap(firing)
    }
}

impl TriggerEffects for OverStore<'_> {
    fn claim_mark(&self, trigger: &str, due: u64, firing: Vec<PassWrite>) -> Result<bool, String> {
        let mut marks = self.effects.marks.borrow_mut();
        if marks.get(trigger).is_some_and(|marked| *marked >= due) {
            return Ok(false);
        }
        self.write(firing)?;
        marks.insert(trigger.to_string(), due);
        Ok(true)
    }

    fn claim_tip(
        &self,
        trigger: &str,
        tip: &str,
        firing: Vec<PassWrite>,
    ) -> Result<TipClaim, String> {
        let mut tips = self.effects.tips.borrow_mut();
        let claim = match tips.get(trigger) {
            None => TipClaim::Recorded,
            Some(held) if held == tip => return Ok(TipClaim::Unchanged),
            Some(_) => TipClaim::Moved,
        };
        if claim == TipClaim::Moved {
            self.write(firing)?;
        }
        tips.insert(trigger.to_string(), tip.to_string());
        Ok(claim)
    }

    fn push_queue(
        &self,
        _trigger: &str,
        queue: &str,
        fields: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        self.effects
            .pushed
            .borrow_mut()
            .push((queue.to_string(), fields.clone()));
        Ok(())
    }
}

fn workflow(name: &str, due: u64) -> DueTrigger {
    DueTrigger {
        name: name.to_string(),
        due,
        tip: None,
        action: TriggerAction::Workflow {
            inputs: BTreeMap::from([("flavor".to_string(), "full".to_string())]),
        },
    }
}

fn claimant(run_id: &str) -> FiringClaim {
    FiringClaim {
        engine: "hosted-build-1".to_string(),
        run_id: run_id.to_string(),
    }
}

/// The names of the `hosted/` records the fake holds, so the next pass lists them.
fn relist(store: &mut FakeStore) {
    store.listed = store
        .records
        .borrow()
        .keys()
        .filter_map(|key| match key {
            RecordKey::Hosted(name) => Some(name.clone()),
            _ => None,
        })
        .collect();
}

fn firing_names(store: &FakeStore) -> Vec<String> {
    let mut names: Vec<String> = store
        .records
        .borrow()
        .keys()
        .filter_map(|key| match key {
            RecordKey::Hosted(name) if name.starts_with(FIRING_PREFIX) => Some(name.clone()),
            _ => None,
        })
        .collect();
    names.sort();
    names
}

fn pass_with(
    store: &FakeStore,
    forge: &bongos_forge::FakeForge,
    sweep: &mut FakeSweep,
    effects: &FakeEffects,
    now: u64,
) -> PassReport {
    let effects = effects.over(store);
    let mut seams = HostedTriggers {
        sweep,
        effects: &effects,
    };
    let mut opts = options(trigger_settings(), &["build"]);
    opts.now = now;
    run_pass(store, forge, &mut seams, &ready(&[]), &opts).unwrap()
}

fn lane_dispatches(forge: &bongos_forge::FakeForge) -> Vec<Vec<String>> {
    dispatch_calls(forge)
        .into_iter()
        .filter(|call| call[1] == "bongos-lane-build.yml")
        .collect()
}

#[test]
fn no_trigger_means_the_sweep_does_nothing() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    let mut sweep = FakeSweep::new(Vec::new());
    let effects = FakeEffects::default();
    let report = pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_000);
    assert_eq!(sweep.calls.get(), 1);
    assert!(firing_names(&store).is_empty());
    assert!(effects.marks.borrow().is_empty() && effects.pushed.borrow().is_empty());
    assert!(lane_dispatches(&forge).is_empty());
    let record = report.record.unwrap();
    assert!(record.firings_written.is_empty() && record.firings_lost.is_empty());
}

#[test]
fn a_due_timer_fires_once_across_two_passes() {
    let forge = forge();
    let mut store = verified_store(&forge, &["build"]);
    let mut sweep = FakeSweep::new(vec![workflow("nightly", 100)]);
    let effects = FakeEffects::default();
    let first = pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_000);
    assert_eq!(first.record.unwrap().firings_written, ["nightly-100"]);
    relist(&mut store);
    let second = pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_060);
    assert!(second.record.unwrap().firings_written.is_empty());
    assert_eq!(firing_names(&store), ["firing-nightly-100"]);
}

#[test]
fn a_queue_push_action_lands_in_the_remote_queue_at_once() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    let mut sweep = FakeSweep::new(vec![DueTrigger {
        name: "feed".to_string(),
        due: 5,
        tip: None,
        action: TriggerAction::QueuePush {
            queue: "inbox".to_string(),
            fields: BTreeMap::from([("text".to_string(), "look at it".to_string())]),
        },
    }]);
    let effects = FakeEffects::default();
    pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_000);
    assert_eq!(
        *effects.pushed.borrow(),
        [(
            "inbox".to_string(),
            BTreeMap::from([("text".to_string(), "look at it".to_string())])
        )]
    );
    assert!(firing_names(&store).is_empty());
    assert!(lane_dispatches(&forge).is_empty());
}

fn on_tip(name: &str, due: u64, tip: &str) -> DueTrigger {
    DueTrigger {
        tip: Some(tip.to_string()),
        ..workflow(name, due)
    }
}

#[test]
fn a_push_trigger_fires_once_for_a_new_tip_and_the_first_tip_only_records() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    let effects = FakeEffects::default();

    // The first tip is recorded and fires nothing.
    let mut sweep = FakeSweep::new(vec![on_tip("deploy", 100, "aaaa")]);
    pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_000);
    assert!(firing_names(&store).is_empty());
    assert!(effects.marks.borrow().is_empty());
    assert_eq!(effects.tips.borrow().get("deploy").unwrap(), "aaaa");

    // The same tip again fires nothing.
    pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_060);
    assert!(firing_names(&store).is_empty());

    // A new tip fires once, with the inputs the sweep resolved, whatever the due time.
    let mut sweep = FakeSweep::new(vec![on_tip("deploy", 200, "bbbb")]);
    pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_120);
    assert_eq!(firing_names(&store), ["firing-deploy-200"]);
    pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_180);
    assert_eq!(firing_names(&store), ["firing-deploy-200"]);
    assert_eq!(lane_dispatches(&forge).len(), 1);
}

// A condition that is false only moves its mark: when it turns true again its tip moves and it
// fires once; while it stays true it fires no more.
#[test]
fn a_recorded_condition_moves_its_mark_and_fires_only_when_it_turns_true() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    let effects = FakeEffects::default();
    let record = |due: u64| DueTrigger {
        tip: Some("false".to_string()),
        action: TriggerAction::Record,
        ..workflow("shipped", due)
    };

    // First seen true: only recorded (a newly declared condition fires nothing).
    let mut sweep = FakeSweep::new(vec![on_tip("shipped", 100, "true")]);
    pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_000);
    // It turns false: the mark moves, and nothing is written or started.
    let mut sweep = FakeSweep::new(vec![record(200)]);
    let report = pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_060);
    assert!(report.record.unwrap().firings_written.is_empty());
    assert_eq!(effects.tips.borrow().get("shipped").unwrap(), "false");
    assert!(firing_names(&store).is_empty());
    // True again: it fires once.
    let mut sweep = FakeSweep::new(vec![on_tip("shipped", 300, "true")]);
    pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_120);
    pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_180);
    assert_eq!(firing_names(&store), ["firing-shipped-300"]);
    assert_eq!(lane_dispatches(&forge).len(), 1);
}

/// A sweep that says how many listed runs the pass showed it.
struct RunsSweep {
    seen: Vec<Option<usize>>,
}

impl TriggerSweep for RunsSweep {
    fn due(&mut self, _now: u64) -> Result<Vec<DueTrigger>, String> {
        unreachable!("the pass asks with its runs")
    }

    fn due_in(&mut self, input: &SweepInput) -> Result<Vec<DueTrigger>, String> {
        self.seen.push(input.runs.map(<[RunInfo]>::len));
        Ok(Vec::new())
    }
}

// The sweep is shown the lane runs the pass listed, for the triggers on a run's end.
#[test]
fn the_sweep_is_shown_the_runs_the_pass_listed() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    let effects = FakeEffects::default();
    let effects = effects.over(&store);
    let mut sweep = RunsSweep { seen: Vec::new() };
    let mut seams = HostedTriggers {
        sweep: &mut sweep,
        effects: &effects,
    };
    let mut opts = options(trigger_settings(), &["build"]);
    opts.now = 1_800_000_000;
    run_pass(&store, &*forge, &mut seams, &ready(&[]), &opts).unwrap();
    assert_eq!(sweep.seen, [Some(0)]);
}

#[test]
fn a_dispatcher_action_is_a_no_op_in_the_pass() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    let mut sweep = FakeSweep::new(vec![DueTrigger {
        name: "wake".to_string(),
        due: 5,
        tip: None,
        action: TriggerAction::Dispatcher,
    }]);
    let effects = FakeEffects::default();
    pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_000);
    assert!(effects.marks.borrow().is_empty());
    assert!(firing_names(&store).is_empty());
    assert!(lane_dispatches(&forge).is_empty());
}

#[test]
fn a_workflow_action_dispatches_one_job_and_the_job_runs_the_workflow_once() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    let mut sweep = FakeSweep::new(vec![workflow("nightly", 100)]);
    let effects = FakeEffects::default();
    pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_000);
    let lanes = lane_dispatches(&forge);
    assert_eq!(lanes.len(), 1);
    assert_eq!(lanes[0][3..], ["slot=1", "firing=nightly-100"]);

    let mut fired: Vec<FiringRecord> = Vec::new();
    let job = run_firing(&store, "nightly-100", claimant("77"), &mut |record| {
        fired.push(record.clone());
        Ok("started".to_string())
    })
    .unwrap();
    assert_eq!(job, FiringJob::Fired("started".to_string()));
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].trigger, "nightly");
    assert_eq!(fired[0].inputs["flavor"], "full");
}

#[test]
fn a_second_job_with_the_same_firing_id_does_nothing() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    let mut sweep = FakeSweep::new(vec![workflow("nightly", 100)]);
    pass_with(
        &store,
        &forge,
        &mut sweep,
        &FakeEffects::default(),
        1_800_000_000,
    );
    let fired = Cell::new(0);
    let mut fire = |_: &FiringRecord| {
        fired.set(fired.get() + 1);
        Ok(String::new())
    };
    run_firing(&store, "nightly-100", claimant("77"), &mut fire).unwrap();
    let second = run_firing(&store, "nightly-100", claimant("78"), &mut fire).unwrap();
    assert_eq!(second, FiringJob::NotClaimed(NotClaimed::ClaimedElsewhere));
    assert_eq!(fired.get(), 1);
    let absent = run_firing(&store, "nothing-1", claimant("79"), &mut fire).unwrap();
    assert_eq!(absent, FiringJob::NotClaimed(NotClaimed::Gone));
    assert_eq!(fired.get(), 1);
}

/// A store whose next swap is preceded by a rival's, as a concurrent caller's.
struct RacingStore {
    inner: FakeStore,
    rival: RefCell<Option<Box<dyn FnOnce(&FakeStore)>>>,
}

impl PassStore for RacingStore {
    fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String> {
        self.inner.read_fresh(keys)
    }

    fn list_hosted(&self) -> Result<Vec<String>, String> {
        self.inner.list_hosted()
    }

    fn swap(&self, writes: Vec<PassWrite>) -> Result<(), String> {
        if let Some(rival) = self.rival.borrow_mut().take() {
            rival(&self.inner);
        }
        self.inner.swap(writes)
    }
}

/// A store whose swaps fail with `error` and whose reads answer `read` once its swap failed.
struct FailingStore {
    inner: FakeStore,
    error: &'static str,
    read: Option<&'static str>,
    swapped: Cell<bool>,
}

impl PassStore for FailingStore {
    fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String> {
        match self.read {
            Some(read) if self.swapped.get() => Err(read.to_string()),
            _ => self.inner.read_fresh(keys),
        }
    }

    fn list_hosted(&self) -> Result<Vec<String>, String> {
        self.inner.list_hosted()
    }

    fn swap(&self, _writes: Vec<PassWrite>) -> Result<(), String> {
        self.swapped.set(true);
        Err(self.error.to_string())
    }
}

#[test]
fn a_claim_the_remote_refused_says_what_the_remote_answered() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    let mut sweep = FakeSweep::new(vec![workflow("nightly", 100)]);
    pass_with(
        &store,
        &forge,
        &mut sweep,
        &FakeEffects::default(),
        1_800_000_000,
    );
    let mut failing = FailingStore {
        inner: store,
        error: "remote unreachable",
        read: None,
        swapped: Cell::new(false),
    };
    let mut fire = |_: &FiringRecord| -> Result<String, String> { panic!("nothing is fired") };
    let job = run_firing(&failing, "nightly-100", claimant("77"), &mut fire).unwrap();
    assert_eq!(
        job,
        FiringJob::NotClaimed(NotClaimed::RemoteFailed(
            "the claim's swap failed: remote unreachable".to_string()
        ))
    );
    failing.read = Some("fetch timed out");
    failing.swapped.set(false);
    let job = run_firing(&failing, "nightly-100", claimant("77"), &mut fire).unwrap();
    assert_eq!(
        job,
        FiringJob::NotClaimed(NotClaimed::RemoteFailed(
            "the claim's swap failed: remote unreachable; reading the record again failed: \
             fetch timed out"
                .to_string()
        ))
    );
}

/// A store whose swap lands and then reports an error, as a push whose answer was lost.
struct LandedThenFailedStore {
    inner: FakeStore,
}

impl PassStore for LandedThenFailedStore {
    fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String> {
        self.inner.read_fresh(keys)
    }

    fn list_hosted(&self) -> Result<Vec<String>, String> {
        self.inner.list_hosted()
    }

    fn swap(&self, writes: Vec<PassWrite>) -> Result<(), String> {
        self.inner.swap(writes)?;
        Err("connection reset after the push".to_string())
    }
}

#[test]
fn a_claim_whose_swap_landed_but_reported_an_error_is_ours() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    let mut sweep = FakeSweep::new(vec![workflow("nightly", 100)]);
    pass_with(
        &store,
        &forge,
        &mut sweep,
        &FakeEffects::default(),
        1_800_000_000,
    );
    let landed = LandedThenFailedStore { inner: store };
    let claimed = claim_firing(&landed, "nightly-100", claimant("77"))
        .unwrap()
        .unwrap();
    assert_eq!(claimed.claimed, Some(claimant("77")));
    let other = claim_firing(&landed, "nightly-100", claimant("78")).unwrap();
    assert_eq!(other, Err(NotClaimed::ClaimedElsewhere));
}

#[test]
fn a_firing_record_with_only_its_trigger_and_due_time_reads() {
    let record = FiringRecord::parse("trigger = \"demo-note\"\ndue = 1\n").unwrap();
    assert_eq!(record.trigger, "demo-note");
    assert_eq!(record.due, 1);
    assert!(record.inputs.is_empty() && record.claimed.is_none());
    assert_eq!(FiringRecord::parse(&record.to_toml_string()), Some(record));
}

#[test]
fn the_claim_of_a_firing_and_the_mark_are_swaps_with_one_winner() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    let mut sweep = FakeSweep::new(vec![workflow("nightly", 100)]);
    pass_with(
        &store,
        &forge,
        &mut sweep,
        &FakeEffects::default(),
        1_800_000_000,
    );
    let racing = RacingStore {
        inner: store,
        rival: RefCell::new(Some(Box::new(|inner: &FakeStore| {
            let won = claim_firing(inner, "nightly-100", claimant("rival")).unwrap();
            assert!(won.is_ok());
        }))),
    };
    let fired = Cell::new(0);
    let job = run_firing(&racing, "nightly-100", claimant("me"), &mut |_| {
        fired.set(fired.get() + 1);
        Ok(String::new())
    })
    .unwrap();
    assert_eq!(job, FiringJob::NotClaimed(NotClaimed::ClaimedElsewhere));
    assert_eq!(fired.get(), 0);
    let body = racing
        .inner
        .records
        .borrow()
        .get(&firing_key("nightly-100"))
        .unwrap()
        .body
        .clone();
    assert_eq!(
        FiringRecord::parse(&body).unwrap().claimed.unwrap().run_id,
        "rival"
    );

    // Two passes racing for one due time: the mark has one winner.
    let effects = FakeEffects::default();
    let effects = effects.over(&racing.inner);
    assert_eq!(effects.claim_mark("nightly", 200, Vec::new()), Ok(true));
    assert_eq!(effects.claim_mark("nightly", 200, Vec::new()), Ok(false));
}

#[test]
fn a_failed_dispatch_leaves_the_firing_unclaimed_and_the_next_pass_dispatches_it_again() {
    let forge = forge();
    let mut store = verified_store(&forge, &["build"]);
    forge.push_workflow_dispatch(Err(ForgeError::Other("boom".into())));
    let mut sweep = FakeSweep::new(vec![workflow("nightly", 100)]);
    let effects = FakeEffects::default();
    let first = pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_000);
    assert_eq!(first.failed.len(), 1);
    assert!(first.started.is_empty());
    let body = store
        .records
        .borrow()
        .get(&firing_key("nightly-100"))
        .unwrap()
        .body
        .clone();
    assert!(FiringRecord::parse(&body).unwrap().claimed.is_none());

    relist(&mut store);
    let second = pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_060);
    assert_eq!(second.started.len(), 1);
    assert_eq!(second.started[0].firing.as_deref(), Some("nightly-100"));
    let lanes = lane_dispatches(&forge);
    assert_eq!(lanes.len(), 2);
    assert_eq!(lanes[1].last().unwrap(), "firing=nightly-100");
}

#[test]
fn a_dispatched_firing_is_not_dispatched_again_within_the_grace_but_is_after_it() {
    let forge = forge();
    let mut store = verified_store(&forge, &["build"]);
    let mut sweep = FakeSweep::new(vec![workflow("nightly", 100)]);
    let effects = FakeEffects::default();
    let first = pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_000);
    assert_eq!(first.started.len(), 1);
    assert_eq!(lane_dispatches(&forge).len(), 1);

    // Nothing claims the firing: inside the grace the pending start carries it.
    relist(&mut store);
    let second = pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_060);
    assert!(second.started.is_empty());
    assert_eq!(lane_dispatches(&forge).len(), 1);

    // Past the grace the start is forgotten and the unclaimed firing is dispatched again.
    relist(&mut store);
    let third = pass_with(
        &store,
        &forge,
        &mut sweep,
        &effects,
        1_800_000_000 + 11 * 60 + 60,
    );
    assert_eq!(third.started.len(), 1);
    assert_eq!(third.started[0].firing.as_deref(), Some("nightly-100"));
    assert_eq!(lane_dispatches(&forge).len(), 2);
}

// Invariant: crash between two writes. The firing record is written in the swap of the mark, so
// a record that cannot be written moves no mark and loses no firing: the next pass fires it once.
#[test]
fn a_firing_record_that_cannot_be_written_leaves_the_mark_unmoved_and_fires_next_pass() {
    let forge = forge();
    let mut store = verified_store(&forge, &["build"]);
    store.fail_swap_containing = Some("firing-".to_string());
    let mut sweep = FakeSweep::new(vec![workflow("nightly", 100)]);
    let effects = FakeEffects::default();
    let first = pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_000);
    assert!(effects.marks.borrow().is_empty(), "the mark did not move");
    assert!(firing_names(&store).is_empty());
    let record = first.record.unwrap();
    assert!(record.firings_lost.is_empty() && record.firings_written.is_empty());
    assert!(lane_dispatches(&forge).is_empty());

    store.fail_swap_containing = None;
    relist(&mut store);
    let second = pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_060);
    assert_eq!(second.record.unwrap().firings_written, ["nightly-100"]);
    assert_eq!(effects.marks.borrow()["nightly"], 100);
    assert_eq!(firing_names(&store), ["firing-nightly-100"]);
    assert_eq!(lane_dispatches(&forge).len(), 1);
}

// The same for a push trigger's tip: the tip stays unmarked until its firing record is written.
#[test]
fn a_tip_whose_firing_record_cannot_be_written_stays_unmarked_and_fires_next_pass() {
    let forge = forge();
    let mut store = verified_store(&forge, &["build"]);
    let effects = FakeEffects::default();
    let mut sweep = FakeSweep::new(vec![on_tip("deploy", 100, "aaaa")]);
    pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_000);

    store.fail_swap_containing = Some("firing-".to_string());
    let mut sweep = FakeSweep::new(vec![on_tip("deploy", 200, "bbbb")]);
    let failed = pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_060);
    assert_eq!(
        effects.tips.borrow()["deploy"],
        "aaaa",
        "the mark did not move"
    );
    assert!(failed.record.unwrap().firings_lost.is_empty());
    assert!(firing_names(&store).is_empty());

    store.fail_swap_containing = None;
    relist(&mut store);
    pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_120);
    assert_eq!(effects.tips.borrow()["deploy"], "bbbb");
    assert_eq!(firing_names(&store), ["firing-deploy-200"]);
    assert_eq!(lane_dispatches(&forge).len(), 1);
}

fn run_with_id(id: u64, status: &str) -> RunInfo {
    RunInfo {
        id,
        ..crate::dispatch_tests::run("bongos build-1", status)
    }
}

#[test]
fn a_job_that_claimed_and_died_is_not_fired_again_and_its_record_is_deleted() {
    let forge = forge();
    let mut store = verified_store(&forge, &["build"]);
    let mut sweep = FakeSweep::new(vec![workflow("nightly", 100)]);
    let effects = FakeEffects::default();
    pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_000);
    // The job claims, then dies before it fires anything.
    assert!(
        claim_firing(&store, "nightly-100", claimant("77"))
            .unwrap()
            .is_ok()
    );
    relist(&mut store);

    // Its run is still live: the record stays, and no job is dispatched for it.
    forge.default_runs_list(Ok(vec![run_with_id(77, "in_progress")]));
    let live = pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_060);
    assert!(live.record.unwrap().firings_deleted.is_empty());
    assert_eq!(firing_names(&store), ["firing-nightly-100"]);
    assert_eq!(lane_dispatches(&forge).len(), 1, "only the first dispatch");

    // Its run ended: the record is deleted and the pass record names it. A later job with the id
    // finds nothing and fires nothing.
    forge.default_runs_list(Ok(vec![run_with_id(77, "completed")]));
    let ended = pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_120);
    assert_eq!(
        ended.record.unwrap().firings_deleted,
        ["firing-nightly-100"]
    );
    assert!(firing_names(&store).is_empty());
    assert_eq!(
        store.pass_record().unwrap().firings_deleted,
        ["firing-nightly-100"]
    );
    let late = run_firing(&store, "nightly-100", claimant("78"), &mut |_| {
        panic!("a deleted firing is never fired")
    })
    .unwrap();
    assert_eq!(late, FiringJob::NotClaimed(NotClaimed::Gone));
    assert_eq!(lane_dispatches(&forge).len(), 1);
}

#[test]
fn a_failed_deletion_of_a_finished_firing_is_noted_and_not_named_deleted() {
    let forge = forge();
    let mut store = verified_store(&forge, &["build"]);
    let mut sweep = FakeSweep::new(vec![workflow("nightly", 100)]);
    let effects = FakeEffects::default();
    pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_000);
    assert!(
        claim_firing(&store, "nightly-100", claimant("77"))
            .unwrap()
            .is_ok()
    );
    relist(&mut store);
    store.fail_delete = true;
    forge.default_runs_list(Ok(vec![run_with_id(77, "completed")]));
    let failed = pass_with(&store, &forge, &mut sweep, &effects, 1_800_000_120);
    let record = failed.record.unwrap();
    assert!(record.firings_deleted.is_empty());
    assert!(store.pass_record().unwrap().firings_deleted.is_empty());
    assert_eq!(firing_names(&store), ["firing-nightly-100"]);
    assert!(
        record
            .skipped
            .iter()
            .any(|note| note.contains("were not deleted")),
        "{:?}",
        record.skipped
    );
}

#[test]
fn a_pass_without_the_triggers_seam_is_unchanged() {
    let forge = forge();
    let store = verified_store(&forge, &["build"]);
    let opts = options(trigger_settings(), &["build"]);
    let report = plain_pass(&store, &forge, &ready(&[]), &opts).unwrap();
    assert!(report.record.unwrap().firings_written.is_empty());
    assert!(lane_dispatches(&forge).is_empty());
}

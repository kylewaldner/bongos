use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use bongos_project_repo::StateError;
use bongos_project_repo_model::authority::RetryPolicy;
use chrono::{DateTime, TimeDelta, Utc};
use gpui::TestAppContext;

use crate::DEFAULT_LOCK_EXPIRY_SECONDS;
use crate::remote_test_support::{Clock, FakeRemote, InstantWaiter, engine};
use crate::remote_triggers::{
    MarkOutcome, RemoteFire, RemoteTriggerMarks, TipOutcome, TriggerMark, trigger_key,
};
use crate::triggers::stamp;

const TRIGGER: &str = "nightly";

fn marks(remote: &Arc<FakeRemote>, name: &str, clock: &Clock) -> RemoteTriggerMarks {
    let clock = clock.clone();
    RemoteTriggerMarks::new(
        engine(name),
        remote.clone(),
        Arc::new(move || clock.seconds()),
        RetryPolicy::default(),
        Arc::new(InstantWaiter),
    )
}

/// The due time `minutes` after the test clock's start.
fn due(clock_start: u64, minutes: i64) -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp(clock_start as i64, 0).unwrap() + TimeDelta::minutes(minutes)
}

/// Counts the firings that ran.
#[derive(Clone, Default)]
struct Fired(Rc<Cell<u32>>);

impl Fired {
    fn count(&self) -> u32 {
        self.0.get()
    }

    fn firing(&self) -> impl FnOnce() -> std::future::Ready<u32> + use<> {
        let fired = self.0.clone();
        move || {
            fired.set(fired.get() + 1);
            std::future::ready(fired.get())
        }
    }
}

#[gpui::test]
async fn a_trigger_whose_mark_cannot_be_swapped_does_not_fire(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let start = clock.seconds();
    let desk = marks(&remote, "desk", &clock);
    let fired = Fired::default();

    remote.set_unreachable(true);
    let error = desk
        .fire_due(TRIGGER, due(start, 1), fired.firing())
        .await
        .unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<StateError>(),
            Some(StateError::RemoteUnreachable(_))
        ),
        "{error:#}"
    );
    assert!(
        format!("{error:#}").contains("the remote did not answer"),
        "{error:#}"
    );
    assert_eq!(fired.count(), 0, "the firing never started");

    remote.set_unreachable(false);
    assert_eq!(
        desk.read(TRIGGER).await.unwrap(),
        None,
        "nothing was marked"
    );
}

#[gpui::test]
async fn a_mark_swapped_before_a_crash_fires_nothing_twice(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let start = clock.seconds();
    let fired = Fired::default();

    // The desk swaps the mark for minute 1, then stops before its firing starts.
    let desk = marks(&remote, "desk", &clock);
    assert_eq!(
        desk.mark(TRIGGER, due(start, 1)).await.unwrap(),
        MarkOutcome::Won
    );
    drop(desk);

    // Restarted, its due check of the same minute fires nothing; nor does another engine's.
    clock.advance(30);
    let desk = marks(&remote, "desk", &clock);
    assert_eq!(
        desk.fire_due(TRIGGER, due(start, 1), fired.firing())
            .await
            .unwrap(),
        RemoteFire::Skipped { by: engine("desk") }
    );
    let laptop = marks(&remote, "laptop", &clock);
    assert_eq!(
        laptop
            .fire_due(TRIGGER, due(start, 1), fired.firing())
            .await
            .unwrap(),
        RemoteFire::Skipped { by: engine("desk") }
    );
    assert_eq!(fired.count(), 0);

    // A swap that landed with its answer lost fires nothing either, then or later.
    *remote.lose_next_answer.lock().unwrap() = true;
    assert!(
        desk.fire_due(TRIGGER, due(start, 2), fired.firing())
            .await
            .is_err()
    );
    assert_eq!(
        desk.fire_due(TRIGGER, due(start, 2), fired.firing())
            .await
            .unwrap(),
        RemoteFire::Skipped { by: engine("desk") }
    );
    assert_eq!(fired.count(), 0);

    // The next due time fires once.
    assert_eq!(
        desk.fire_due(TRIGGER, due(start, 3), fired.firing())
            .await
            .unwrap(),
        RemoteFire::Fired(1)
    );
    let mark = desk.read(TRIGGER).await.unwrap().unwrap();
    assert_eq!(mark.last_slot, stamp(&due(start, 3)));
    assert_eq!(mark.sequence, 3, "one commit per marked due time");
}

#[gpui::test]
async fn a_firing_whose_mark_swap_failed_is_retried_at_the_next_due_time(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let start = clock.seconds();
    let desk = marks(&remote, "desk", &clock);
    let fired = Fired::default();

    remote.set_unreachable(true);
    assert!(
        desk.fire_due(TRIGGER, due(start, 1), fired.firing())
            .await
            .is_err()
    );
    assert_eq!(fired.count(), 0);

    remote.set_unreachable(false);
    clock.advance(60);
    assert_eq!(
        desk.fire_due(TRIGGER, due(start, 2), fired.firing())
            .await
            .unwrap(),
        RemoteFire::Fired(1)
    );
    let mark = desk.read(TRIGGER).await.unwrap().unwrap();
    assert_eq!(mark.last_slot, stamp(&due(start, 2)));
    assert_eq!(
        mark.sequence, 1,
        "the first swap creates the mark at sequence 1"
    );
    assert_eq!(mark.engine, engine("desk"));
    assert_eq!(mark.marked_at, clock.seconds());
    assert!(remote.body(&trigger_key(TRIGGER).unwrap()).is_some());
}

#[gpui::test]
async fn two_engines_fire_one_trigger_at_the_same_due_time_and_exactly_one_swap_wins(
    cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let start = clock.seconds();
    let desk = marks(&remote, "desk", &clock);
    let laptop = Rc::new(marks(&remote, "laptop", &clock));
    let fired_desk = Fired::default();
    let fired_laptop = Fired::default();

    // The laptop reads no mark and swaps, but its swap is slow to reach the remote.
    let open = remote.gate_next_swap(&cx.background_executor);
    let racing = cx.foreground_executor().spawn({
        let laptop = laptop.clone();
        let firing = fired_laptop.firing();
        async move { laptop.fire_due(TRIGGER, due(start, 1), firing).await }
    });
    cx.run_until_parked();
    assert_eq!(fired_laptop.count(), 0);

    // The desk's swap of the same due time lands first and fires.
    assert_eq!(
        desk.fire_due(TRIGGER, due(start, 1), fired_desk.firing())
            .await
            .unwrap(),
        RemoteFire::Fired(1)
    );

    open.send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(
        racing.await.unwrap(),
        RemoteFire::Skipped { by: engine("desk") }
    );
    assert_eq!(remote.lost_swaps(), 1, "the laptop's swap lost");
    assert_eq!((fired_desk.count(), fired_laptop.count()), (1, 0));
    let mark = laptop.read(TRIGGER).await.unwrap().unwrap();
    assert_eq!(mark.engine, engine("desk"));
    assert_eq!(mark.sequence, 1);
}

/// The mark of `TRIGGER`, which must exist.
async fn mark_now(marks: &RemoteTriggerMarks) -> TriggerMark {
    marks.read(TRIGGER).await.unwrap().expect("a mark")
}

// Invariant: a give-back or a settle touches only this engine's claim of the tip it names. A newer
// tip has moved the mark: neither does anything, and the mark is as it was.
#[gpui::test]
async fn a_newer_tip_leaves_the_give_back_and_the_settle_of_an_older_one_nothing_to_do(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = marks(&remote, "desk", &clock);
    assert!(matches!(
        desk.mark_tip(TRIGGER, "t0").await.unwrap(),
        TipOutcome::Recorded
    ));
    assert!(matches!(
        desk.mark_tip(TRIGGER, "t1").await.unwrap(),
        TipOutcome::Won { .. }
    ));
    assert!(matches!(
        desk.mark_tip(TRIGGER, "t2").await.unwrap(),
        TipOutcome::Won { .. }
    ));
    let before = mark_now(&desk).await;
    assert_eq!(before.tip.as_deref(), Some("t2"));

    assert!(!desk.give_back_tip(TRIGGER, "t1").await.unwrap());
    assert!(!desk.settle_tip(TRIGGER, "t1").await.unwrap());
    assert_eq!(mark_now(&desk).await, before, "nothing was written");
}

// Invariant: another engine that took this engine's pending claim over owns the tip now: this
// engine's give-back and settle do nothing, and the mark keeps the other engine's claim.
#[gpui::test]
async fn a_claim_another_engine_took_over_is_not_given_back_or_settled(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = marks(&remote, "desk", &clock);
    let laptop = marks(&remote, "laptop", &clock);
    desk.mark_tip(TRIGGER, "t0").await.unwrap();
    assert!(matches!(
        desk.mark_tip(TRIGGER, "t1").await.unwrap(),
        TipOutcome::Won { .. }
    ));

    // The desk stays silent for the lock expiry; the laptop takes its claim over.
    assert!(matches!(
        laptop.mark_tip(TRIGGER, "t1").await.unwrap(),
        TipOutcome::Claimed { .. }
    ));
    clock.advance(DEFAULT_LOCK_EXPIRY_SECONDS);
    assert_eq!(
        laptop.mark_tip(TRIGGER, "t1").await.unwrap(),
        TipOutcome::Won {
            previous: "t0".to_string()
        }
    );
    let before = mark_now(&laptop).await;
    assert_eq!(before.engine, engine("laptop"));
    assert_eq!(before.tip.as_deref(), Some("t1"));
    assert!(before.pending.is_some());

    assert!(!desk.give_back_tip(TRIGGER, "t1").await.unwrap());
    assert!(!desk.settle_tip(TRIGGER, "t1").await.unwrap());
    assert_eq!(mark_now(&desk).await, before, "nothing was written");
}

// Invariant: a mark with no tip before it has nothing to give back: the first tip only recorded
// is never taken away, and a settle finds no pending claim.
#[gpui::test]
async fn a_mark_with_no_previous_tip_has_nothing_to_give_back(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = marks(&remote, "desk", &clock);
    assert!(matches!(
        desk.mark_tip(TRIGGER, "t0").await.unwrap(),
        TipOutcome::Recorded
    ));
    let before = mark_now(&desk).await;
    assert_eq!(before.previous_tip, None);

    assert!(!desk.give_back_tip(TRIGGER, "t0").await.unwrap());
    assert!(!desk.settle_tip(TRIGGER, "t0").await.unwrap());
    assert_eq!(mark_now(&desk).await, before, "nothing was written");

    // No mark at all: nothing to do either.
    assert!(!desk.give_back_tip("other", "t0").await.unwrap());
    assert!(!desk.settle_tip("other", "t0").await.unwrap());
}

// Control for the guards: this engine's own claim is given back, pending or settled, and the mark
// holds the tip before it again with no claim.
#[gpui::test]
async fn an_own_claim_is_given_back_pending_or_settled(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = marks(&remote, "desk", &clock);
    desk.mark_tip(TRIGGER, "t0").await.unwrap();

    desk.mark_tip(TRIGGER, "t1").await.unwrap();
    assert!(desk.give_back_tip(TRIGGER, "t1").await.unwrap());
    let mark = mark_now(&desk).await;
    assert_eq!(mark.tip.as_deref(), Some("t0"));
    assert_eq!(mark.pending, None);

    desk.mark_tip(TRIGGER, "t1").await.unwrap();
    assert!(desk.settle_tip(TRIGGER, "t1").await.unwrap());
    assert!(desk.give_back_tip(TRIGGER, "t1").await.unwrap());
    assert_eq!(mark_now(&desk).await.tip.as_deref(), Some("t0"));
}

const OLD_LAYOUT: &str = "last_run = \"2026-01-01T00:00:00Z\"\nlast_tip = \"abc\"\n\
    [[history]]\nslot = \"2026-01-01T00:00:00Z\"\nrun = \"run-1\"\n";

#[gpui::test]
async fn an_old_layout_record_reads_as_unmarked_and_the_first_sighting_replaces_it(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = marks(&remote, "desk", &clock);
    let key = trigger_key(TRIGGER).unwrap();
    remote.put(key.clone(), OLD_LAYOUT);

    assert_eq!(desk.read(TRIGGER).await.unwrap(), None);
    assert_eq!(
        desk.mark_tip(TRIGGER, "def").await.unwrap(),
        TipOutcome::Recorded
    );
    let mark: TriggerMark = toml::from_str(&remote.body(&key).unwrap()).unwrap();
    assert_eq!(mark.sequence, 1);
    assert_eq!(mark.tip.as_deref(), Some("def"));
}

#[gpui::test]
async fn marking_over_an_old_layout_record_wins(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let start = clock.seconds();
    let desk = marks(&remote, "desk", &clock);
    let key = trigger_key(TRIGGER).unwrap();
    remote.put(key.clone(), OLD_LAYOUT);

    assert_eq!(
        desk.mark(TRIGGER, due(start, 1)).await.unwrap(),
        MarkOutcome::Won
    );
    let mark: TriggerMark = toml::from_str(&remote.body(&key).unwrap()).unwrap();
    assert_eq!(mark.sequence, 1);
}

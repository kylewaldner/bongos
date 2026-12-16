use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use bongos_project_repo::StateError;
use bongos_project_repo_model::authority::RetryPolicy;
use chrono::{DateTime, TimeDelta, Utc};
use gpui::TestAppContext;

use crate::remote_test_support::{Clock, FakeRemote, InstantWaiter, engine};
use crate::remote_triggers::{MarkOutcome, RemoteFire, RemoteTriggerMarks, trigger_key};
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

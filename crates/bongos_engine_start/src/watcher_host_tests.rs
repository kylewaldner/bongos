//! Tests of how the watcher host shows a notice: through `bongos_notify`, as a run event, from one
//! task on the main thread.

use std::sync::Arc;

use bongos_notify::{NotificationSettings, Presence, Source};
use bongos_notify_model::{BURST_WINDOW, FakeClock, FakeSink, Policy};
use gpui::TestAppContext;
use settings::{Settings as _, SettingsStore};

use super::{notice_event, notice_sender, set_presence, start_notices};

struct Notifications {
    clock: FakeClock,
    sink: FakeSink,
}

fn settle(notifications: &Notifications, cx: &mut TestAppContext) {
    // What was handed over is taken in before the burst window starts.
    cx.run_until_parked();
    notifications.clock.advance(BURST_WINDOW);
    cx.executor().advance_clock(BURST_WINDOW);
    cx.run_until_parked();
}

/// The watcher host's notices over a fake clock and sink, decided by `policy`.
fn setup(
    policy: Policy,
    cx: &mut TestAppContext,
) -> (
    Notifications,
    futures::channel::mpsc::UnboundedSender<bongos_notify::Event>,
) {
    let clock = FakeClock::new();
    let sink = FakeSink::new();
    let sender = cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        NotificationSettings::override_global(NotificationSettings { policy }, cx);
        bongos_notify::init_with(Arc::new(clock.clone()), Arc::new(sink.clone()), cx);
        set_presence(cx);
        start_notices(cx)
    });
    (Notifications { clock, sink }, sender)
}

fn runs_on() -> Policy {
    Policy {
        enabled: true,
        runs: true,
        ..Policy::default()
    }
}

#[test]
fn a_watcher_notice_is_a_run_event_keyed_by_its_text() {
    let event = notice_event("bongos watcher stall", "build stalled");
    assert_eq!(event.source, Source::Runs);
    assert_eq!(event.title, "bongos watcher stall");
    assert_eq!(event.body, "build stalled");
    assert_eq!(event.target, None);
    assert_eq!(event.key, "watcher:bongos watcher stall:build stalled");
}

#[gpui::test]
fn the_watcher_host_sends_a_notice_from_its_pass_thread_as_a_run(cx: &mut TestAppContext) {
    let (notifications, sender) = setup(runs_on(), cx);
    assert_eq!(
        cx.update(|cx| bongos_notify::presence(cx)),
        Presence::Detached,
        "the host has no window"
    );
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut notify = notice_sender(sender.clone());
            notify("bongos watcher stall", "build stalled");
        });
    });
    settle(&notifications, cx);
    let delivered = notifications.sink.delivered();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].source(), Source::Runs);
    assert_eq!(delivered[0].title(), "bongos watcher stall");
    assert_eq!(delivered[0].body(), "build stalled");
}

#[gpui::test]
fn the_master_switch_or_the_runs_switch_off_sends_nothing(cx: &mut TestAppContext) {
    for policy in [
        Policy::default(),
        Policy {
            runs: false,
            ..runs_on()
        },
    ] {
        let (notifications, sender) = setup(policy, cx);
        let mut notify = notice_sender(sender);
        notify("bongos watcher stall", "build stalled");
        settle(&notifications, cx);
        assert!(notifications.sink.delivered().is_empty());
    }
}

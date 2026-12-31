//! Tests of the desktop notifier of alerts: it hands each alert, from any thread, to one task on
//! the main thread, which sends it through `bongos_notify` as an inbox event of the alert's kind.

use std::sync::Arc;

use bongos_notify::{NotificationSettings, Source, Target};
use bongos_notify_model::{BURST_WINDOW, FakeClock, FakeSink, Policy};
use gpui::TestAppContext;
use settings::{Settings as _, SettingsStore};

use crate::router::router_seams::{DesktopNotifier, INBOX_KIND};
use crate::router::writer_wiring::{SystemDesktop, alert_event};

struct Notifications {
    clock: FakeClock,
    sink: FakeSink,
}

fn setup(policy: Policy, cx: &mut TestAppContext) -> (Notifications, SystemDesktop) {
    let clock = FakeClock::new();
    let sink = FakeSink::new();
    let desktop = cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        NotificationSettings::override_global(NotificationSettings { policy }, cx);
        bongos_notify::init_with(Arc::new(clock.clone()), Arc::new(sink.clone()), cx);
        SystemDesktop::new(cx)
    });
    (Notifications { clock, sink }, desktop)
}

fn settle(notifications: &Notifications, cx: &mut TestAppContext) {
    // What was handed over is taken in before the burst window starts.
    cx.run_until_parked();
    notifications.clock.advance(BURST_WINDOW);
    cx.executor().advance_clock(BURST_WINDOW);
    cx.run_until_parked();
}

fn inbox_on() -> Policy {
    Policy {
        enabled: true,
        inbox: true,
        ..Policy::default()
    }
}

#[test]
fn an_alert_event_is_an_inbox_event_of_the_alerts_kind_keyed_by_its_item() {
    let event = alert_event(INBOX_KIND, "stall:7", "bongos", "build stalled");
    assert_eq!(event.source, Source::Inbox);
    assert_eq!(event.kind.as_deref(), Some(INBOX_KIND));
    assert_eq!(event.key, "inbox:stall:7");
    assert_eq!(event.target, Some(Target::Inbox));
}

#[gpui::test]
fn an_alert_from_another_thread_is_sent_on_the_main_thread_as_an_inbox_event(
    cx: &mut TestAppContext,
) {
    let (notifications, desktop) = setup(inbox_on(), cx);
    // The router calls from a background thread with no `App`.
    std::thread::scope(|scope| {
        scope.spawn(|| desktop.notify(INBOX_KIND, "stall:7", "bongos", "build stalled"));
    });
    settle(&notifications, cx);
    let delivered = notifications.sink.delivered();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].title(), "bongos");
    assert_eq!(delivered[0].body(), "build stalled");
    assert_eq!(delivered[0].source(), Source::Inbox);
}

#[gpui::test]
fn the_same_alert_twice_is_sent_once(cx: &mut TestAppContext) {
    let (notifications, desktop) = setup(inbox_on(), cx);
    desktop.notify(INBOX_KIND, "stall:7", "bongos", "build stalled");
    desktop.notify(INBOX_KIND, "stall:7", "bongos", "build stalled");
    settle(&notifications, cx);
    assert_eq!(notifications.sink.delivered().len(), 1);
}

#[gpui::test]
fn the_master_switch_or_the_kind_switch_off_sends_nothing(cx: &mut TestAppContext) {
    for policy in [
        Policy::default(),
        Policy {
            enabled: true,
            inbox: false,
            ..Policy::default()
        },
        Policy {
            inbox_kinds: bongos_notify_model::InboxKinds {
                other: false,
                ..Default::default()
            },
            ..inbox_on()
        },
    ] {
        let (notifications, desktop) = setup(policy, cx);
        desktop.notify(INBOX_KIND, "stall:7", "bongos", "build stalled");
        settle(&notifications, cx);
        assert!(notifications.sink.delivered().is_empty());
    }
}

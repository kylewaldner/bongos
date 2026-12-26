//! Tests of the desktop half of a queue notice: it goes through `bongos_notify` as a lane gate
//! event, so it obeys the lanes setting, the master switch and `notifications.lane_gates`.

use std::sync::Arc;

use bongos_notify_model::{BURST_WINDOW, FakeClock, FakeSink};
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::SettingsStore;

use crate::participant::desktop_notice;

/// A notifier over a fake clock and sink, with the default settings and then the given switches.
struct Switches {
    lanes: bool,
    master: bool,
    lane_gates: bool,
}

struct Harness {
    clock: FakeClock,
    sink: FakeSink,
}

fn setup(switches: Switches, cx: &mut TestAppContext) -> Harness {
    let clock = FakeClock::new();
    let sink = FakeSink::new();
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.lanes.get_or_insert_default().enabled = Some(switches.lanes);
                let notifications = content.notifications.get_or_insert_default();
                notifications.enabled = Some(switches.master);
                notifications.lane_gates = Some(switches.lane_gates);
            });
        });
        bongos_notify::init_with(Arc::new(clock.clone()), Arc::new(sink.clone()), cx);
    });
    Harness { clock, sink }
}

fn send(text: &str, cx: &mut TestAppContext) -> bool {
    cx.update(|cx| desktop_notice("project", text, cx))
}

fn settle(harness: &Harness, cx: &mut TestAppContext) {
    harness.clock.advance(BURST_WINDOW);
    cx.executor().advance_clock(BURST_WINDOW);
    cx.run_until_parked();
}

fn delivered(harness: &Harness) -> Vec<(String, String)> {
    harness
        .sink
        .delivered()
        .iter()
        .map(|n| (n.title().to_string(), n.body().to_string()))
        .collect()
}

#[gpui::test]
fn a_queue_notice_is_sent_as_a_lane_gate_when_every_switch_is_on(cx: &mut TestAppContext) {
    let harness = setup(
        Switches {
            lanes: true,
            master: true,
            lane_gates: true,
        },
        cx,
    );
    assert!(send("2 items refused", cx));
    settle(&harness, cx);
    assert_eq!(
        delivered(&harness),
        [("bongos queues".to_string(), "2 items refused".to_string())]
    );
}

#[gpui::test]
fn a_fresh_install_sends_no_queue_notice(cx: &mut TestAppContext) {
    // The defaults: lanes on, the master switch off.
    let clock = FakeClock::new();
    let sink = FakeSink::new();
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        bongos_notify::init_with(Arc::new(clock.clone()), Arc::new(sink.clone()), cx);
    });
    let harness = Harness { clock, sink };
    assert!(!send("2 items refused", cx));
    settle(&harness, cx);
    assert!(delivered(&harness).is_empty());
}

#[gpui::test]
fn a_queue_notice_obeys_the_lanes_setting_and_both_notification_switches(cx: &mut TestAppContext) {
    for (lanes, master, lane_gates) in [
        (false, true, true),
        (true, false, true),
        (true, true, false),
    ] {
        let harness = setup(
            Switches {
                lanes,
                master,
                lane_gates,
            },
            cx,
        );
        assert!(
            !send("2 items refused", cx),
            "lanes {lanes}, master {master}, lane gates {lane_gates}"
        );
        settle(&harness, cx);
        assert!(delivered(&harness).is_empty());
    }
}

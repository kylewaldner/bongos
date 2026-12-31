//! Tests of the person's desktop notices: the person route hands each notice, from any thread, to
//! the app's `bongos_notify` handle, which takes it in on the main thread as an inbox event of the
//! notice's kind. Also the notifier setups the router and notice tests build their routes over.

use std::sync::{Arc, Mutex};

use bongos_notify::{Event, NotificationSettings, Notifier, Presence, Source, Target};
use bongos_notify_model::{BURST_WINDOW, FakeClock, FakeSink, Policy};
use gpui::{Global, TestAppContext};
use settings::{Settings as _, SettingsStore};

use crate::router::notices::{PersonRoute, alert_event};
use crate::router::router_seams::{INBOX_KIND, InboxAlert};

/// The fake clock and sink a notifier set up by [`setup`] delivers to.
pub(crate) struct Notifications {
    pub clock: FakeClock,
    pub sink: FakeSink,
}

/// Sets up the app's notifier over a fake clock and sink, decided by `policy`, in a process with
/// no window (detached); the handle routes send through.
pub(crate) fn setup(policy: Policy, cx: &mut TestAppContext) -> (Notifications, Notifier) {
    let clock = FakeClock::new();
    let sink = FakeSink::new();
    let notifier = cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        NotificationSettings::override_global(NotificationSettings { policy }, cx);
        bongos_notify::init_with(Arc::new(clock.clone()), Arc::new(sink.clone()), cx);
        Notifier::from_app(cx)
    });
    (Notifications { clock, sink }, notifier)
}

/// Takes in what was handed over, then closes the burst window so it is delivered.
pub(crate) fn settle(notifications: &Notifications, cx: &mut TestAppContext) {
    // What was handed over is taken in before the burst window starts.
    cx.run_until_parked();
    notifications.clock.advance(BURST_WINDOW);
    cx.executor().advance_clock(BURST_WINDOW);
    cx.run_until_parked();
}

pub(crate) fn inbox_on() -> Policy {
    Policy {
        enabled: true,
        inbox: true,
        ..Policy::default()
    }
}

/// Every event the app's notifier took in, in arrival order, before its dedupe and bursts.
#[derive(Clone, Default)]
pub(crate) struct Recorded(Arc<Mutex<Vec<Event>>>);

impl Global for Recorded {}

impl Recorded {
    /// The events taken in so far, once everything handed over is taken in.
    pub fn events(&self, cx: &mut TestAppContext) -> Vec<Event> {
        cx.run_until_parked();
        self.0.lock().unwrap().clone()
    }

    /// The body of each event taken in so far.
    pub fn bodies(&self, cx: &mut TestAppContext) -> Vec<String> {
        self.events(cx)
            .into_iter()
            .map(|event| event.body)
            .collect()
    }
}

/// The app's notifier set up to record every event it takes in (an engine host whose windows get
/// each event forwarded), and a handle to it. Set up once per app: later calls give the same
/// recording, so the routes of one test share it.
pub(crate) fn recording(cx: &mut TestAppContext) -> (Notifier, Recorded) {
    cx.update(|cx| {
        if let Some(recorded) = cx.try_global::<Recorded>().cloned() {
            return (Notifier::from_app(cx), recorded);
        }
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        NotificationSettings::override_global(NotificationSettings { policy: inbox_on() }, cx);
        bongos_notify::init_with(
            Arc::new(FakeClock::new()),
            Arc::new(FakeSink::new()),
            cx,
        );
        bongos_notify::set_presence_provider(
            cx,
            Box::new(|_| Presence::Host { window_clients: 1 }),
        );
        let recorded = Recorded::default();
        let events = recorded.0.clone();
        bongos_notify::set_forwarder(
            cx,
            Box::new(move |event, _| events.lock().unwrap().push(event)),
        );
        cx.set_global(recorded.clone());
        (Notifier::from_app(cx), recorded)
    })
}

fn alert(summary: &str) -> InboxAlert {
    InboxAlert {
        kind: INBOX_KIND,
        target: "project:p1".into(),
        summary: summary.into(),
        body: format!("{summary} (stall:7)"),
        at: 0,
    }
}

/// The route of a process with no window and the inbox off.
fn detached(notifier: Notifier) -> PersonRoute {
    PersonRoute::new(false, None, notifier)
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
    let (notifications, notifier) = setup(inbox_on(), cx);
    let route = detached(notifier);
    // The router calls from a background thread with no `App`.
    std::thread::scope(|scope| {
        scope.spawn(|| route.tell("p1", "stall:7", &alert("build stalled")));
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
    let (notifications, notifier) = setup(inbox_on(), cx);
    let route = detached(notifier);
    route.tell("p1", "stall:7", &alert("build stalled")).ok();
    route.tell("p1", "stall:7", &alert("build stalled")).ok();
    settle(&notifications, cx);
    assert_eq!(notifications.sink.delivered().len(), 1);
}

// Supervision keeps no dedupe of its own: two threads telling the same key at once give one
// notice through `bongos_notify`'s dedupe.
#[gpui::test]
fn the_same_alert_from_two_threads_is_sent_once(cx: &mut TestAppContext) {
    let (notifications, notifier) = setup(inbox_on(), cx);
    let route = detached(notifier);
    let start = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                start.wait();
                route.tell("p1", "stall:7", &alert("build stalled")).ok();
            });
        }
    });
    settle(&notifications, cx);
    let delivered = notifications.sink.delivered();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].body(), "build stalled");
}

#[gpui::test]
fn a_route_with_a_window_sends_no_desktop_notice(cx: &mut TestAppContext) {
    let (notifications, notifier) = setup(inbox_on(), cx);
    let route = PersonRoute::new(true, None, notifier);
    route.tell("p1", "stall:7", &alert("build stalled")).ok();
    settle(&notifications, cx);
    assert!(notifications.sink.delivered().is_empty());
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
        let (notifications, notifier) = setup(policy, cx);
        detached(notifier)
            .tell("p1", "stall:7", &alert("build stalled"))
            .ok();
        settle(&notifications, cx);
        assert!(notifications.sink.delivered().is_empty());
    }
}

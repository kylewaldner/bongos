use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use bongos_notify_model::{FakeClock, FakeSink, Policy};
use gpui::TestAppContext;
use settings::{Settings as _, SettingsStore};

use super::*;

struct Harness {
    clock: FakeClock,
    sink: FakeSink,
}

/// A notifier over a fake clock and sink; `policy` is `None` for no settings at all.
fn setup(policy: Option<Policy>, cx: &mut TestAppContext) -> Harness {
    let clock = FakeClock::new();
    let sink = FakeSink::new();
    cx.update(|cx| {
        if let Some(policy) = policy {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            NotificationSettings::override_global(NotificationSettings { policy }, cx);
        }
        init_with(Arc::new(clock.clone()), Arc::new(sink.clone()), cx);
    });
    Harness { clock, sink }
}

/// Moves the fake clock and the executor's clock together, then runs what became ready.
fn advance(harness: &Harness, by: Duration, cx: &mut TestAppContext) {
    harness.clock.advance(by);
    cx.executor().advance_clock(by);
    cx.run_until_parked();
}

fn on() -> Policy {
    Policy {
        enabled: true,
        lane_gates: true,
        inbox: true,
        runs: true,
        ..Policy::default()
    }
}

fn event(source: Source, key: &str) -> Event {
    Event {
        source,
        kind: None,
        title: "Lane 2 waits".to_string(),
        body: format!("event {key}"),
        target: Some(Target::Lanes),
        key: key.to_string(),
    }
}

fn bodies(harness: &Harness) -> Vec<String> {
    harness
        .sink
        .delivered()
        .iter()
        .map(|n| n.body().to_string())
        .collect()
}

#[gpui::test]
fn the_master_switch_off_sends_nothing(cx: &mut TestAppContext) {
    let harness = setup(Some(Policy::default()), cx);
    cx.update(|cx| {
        assert!(!enabled(Source::LaneGates, cx));
        notify(event(Source::LaneGates, "a"), cx);
        receive_forwarded(event(Source::LaneGates, "b"), cx);
    });
    advance(&harness, BURST_WINDOW * 2, cx);
    assert!(harness.sink.delivered().is_empty());
}

#[gpui::test]
fn no_settings_registered_means_off(cx: &mut TestAppContext) {
    let harness = setup(None, cx);
    cx.update(|cx| {
        for source in [Source::Inbox, Source::LaneGates, Source::Runs] {
            assert!(!enabled(source, cx));
        }
        notify(event(Source::LaneGates, "a"), cx);
    });
    advance(&harness, BURST_WINDOW * 2, cx);
    assert!(harness.sink.delivered().is_empty());
}

#[gpui::test]
fn no_provider_means_detached(cx: &mut TestAppContext) {
    let harness = setup(Some(on()), cx);
    cx.update(|cx| {
        assert_eq!(presence(cx), Presence::Detached);
        notify(event(Source::LaneGates, "a"), cx);
    });
    advance(&harness, BURST_WINDOW, cx);
    assert_eq!(bodies(&harness), ["event a"]);
}

#[gpui::test]
fn a_window_delivers_without_focus_and_drops_with_it(cx: &mut TestAppContext) {
    let harness = setup(Some(on()), cx);
    let focused = Rc::new(Cell::new(false));
    cx.update(|cx| {
        let focused = focused.clone();
        set_presence_provider(
            cx,
            Box::new(move |_| Presence::Window {
                focused: focused.get(),
            }),
        );
        notify(event(Source::LaneGates, "unfocused"), cx);
    });
    advance(&harness, BURST_WINDOW, cx);
    focused.set(true);
    cx.update(|cx| notify(event(Source::LaneGates, "focused"), cx));
    advance(&harness, BURST_WINDOW, cx);
    assert_eq!(bodies(&harness), ["event unfocused"]);
}

#[gpui::test]
fn a_host_with_a_window_client_forwards(cx: &mut TestAppContext) {
    let harness = setup(Some(on()), cx);
    let clients = Rc::new(Cell::new(1));
    let forwarded = Rc::new(RefCell::new(Vec::new()));
    cx.update(|cx| {
        let clients = clients.clone();
        set_presence_provider(
            cx,
            Box::new(move |_| Presence::Host {
                window_clients: clients.get(),
            }),
        );
        let forwarded = forwarded.clone();
        set_forwarder(
            cx,
            Box::new(move |event, _| forwarded.borrow_mut().push(event)),
        );
        notify(event(Source::LaneGates, "forwarded"), cx);
    });
    advance(&harness, BURST_WINDOW, cx);
    assert_eq!(*forwarded.borrow(), [event(Source::LaneGates, "forwarded")]);
    assert!(harness.sink.delivered().is_empty());

    // With no window attached the host shows it itself.
    clients.set(0);
    cx.update(|cx| notify(event(Source::LaneGates, "kept"), cx));
    advance(&harness, BURST_WINDOW, cx);
    assert_eq!(forwarded.borrow().len(), 1);
    assert_eq!(bodies(&harness), ["event kept"]);
}

#[gpui::test]
fn a_forwarded_event_obeys_the_windows_focus(cx: &mut TestAppContext) {
    let harness = setup(Some(on()), cx);
    let focused = Rc::new(Cell::new(true));
    cx.update(|cx| {
        let focused = focused.clone();
        set_presence_provider(
            cx,
            Box::new(move |_| Presence::Window {
                focused: focused.get(),
            }),
        );
        receive_forwarded(event(Source::LaneGates, "while focused"), cx);
    });
    advance(&harness, BURST_WINDOW, cx);
    assert!(harness.sink.delivered().is_empty());

    focused.set(false);
    cx.update(|cx| receive_forwarded(event(Source::LaneGates, "unfocused"), cx));
    advance(&harness, BURST_WINDOW, cx);
    assert_eq!(bodies(&harness), ["event unfocused"]);
}

#[gpui::test]
fn a_burst_fires_its_timer_once(cx: &mut TestAppContext) {
    let harness = setup(
        Some(Policy {
            sound: true,
            ..on()
        }),
        cx,
    );
    cx.update(|cx| {
        notify(event(Source::LaneGates, "a"), cx);
        notify(event(Source::LaneGates, "b"), cx);
        // A repeated key is dropped, not counted.
        notify(event(Source::LaneGates, "b"), cx);
    });
    advance(&harness, Duration::from_secs(1), cx);
    cx.update(|cx| notify(event(Source::LaneGates, "c"), cx));
    advance(&harness, Duration::from_secs(1), cx);
    assert!(harness.sink.delivered().is_empty());

    advance(&harness, BURST_WINDOW - Duration::from_secs(2), cx);
    let delivered = harness.sink.delivered();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].body(), "3 lanes need you");
    assert!(delivered[0].sound());

    advance(&harness, BURST_WINDOW * 4, cx);
    assert_eq!(harness.sink.delivered().len(), 1);
}

/// Sends `events` through `notifier` on a real background thread and waits for it to finish.
fn send_on_thread(notifier: &Notifier, events: Vec<Event>) -> std::thread::JoinHandle<()> {
    let notifier = notifier.clone();
    std::thread::spawn(move || {
        for event in events {
            notifier.send(event);
        }
    })
}

fn keyed(source: Source, key: &str, body: &str) -> Event {
    Event {
        body: body.to_string(),
        ..event(source, key)
    }
}

/// A host with a window attached forwards every event, so the forwarder sees arrival order.
fn record_forwarded(cx: &mut TestAppContext) -> Rc<RefCell<Vec<String>>> {
    let forwarded = Rc::new(RefCell::new(Vec::new()));
    cx.update(|cx| {
        set_presence_provider(cx, Box::new(|_| Presence::Host { window_clients: 1 }));
        let forwarded = forwarded.clone();
        set_forwarder(
            cx,
            Box::new(move |event, _| forwarded.borrow_mut().push(event.key)),
        );
    });
    forwarded
}

fn keys(prefix: &str) -> Vec<String> {
    (0..20).map(|n| format!("{prefix}{n}")).collect()
}

fn lane_events(prefix: &str) -> Vec<Event> {
    keys(prefix)
        .iter()
        .map(|key| event(Source::LaneGates, key))
        .collect()
}

#[test]
fn the_handle_is_shareable_across_threads() {
    fn shareable<T: Clone + Send + Sync + 'static>() {}
    shareable::<Notifier>();
}

// The test scheduler rejects a wake from a foreign thread, so in these tests every thread's sends
// finish before the main thread first runs the draining task.

#[gpui::test]
fn sends_from_threads_arrive_in_send_order(cx: &mut TestAppContext) {
    let _harness = setup(Some(on()), cx);
    let forwarded = record_forwarded(cx);
    let notifier = cx.update(|cx| Notifier::from_app(cx));

    // Thread B starts once thread A's sends are done, so the whole order is fixed.
    send_on_thread(&notifier, lane_events("a")).join().unwrap();
    send_on_thread(&notifier, lane_events("b")).join().unwrap();
    cx.run_until_parked();
    let mut expected = keys("a");
    expected.extend(keys("b"));
    assert_eq!(*forwarded.borrow(), expected);
}

#[gpui::test]
fn interleaved_sends_keep_each_threads_order(cx: &mut TestAppContext) {
    let _harness = setup(Some(on()), cx);
    let forwarded = record_forwarded(cx);
    let notifier = cx.update(|cx| Notifier::from_app(cx));

    let first = send_on_thread(&notifier, lane_events("p"));
    let second = send_on_thread(&notifier, lane_events("q"));
    first.join().unwrap();
    second.join().unwrap();
    cx.run_until_parked();
    let arrived = forwarded.borrow().clone();
    assert_eq!(arrived.len(), 40);
    for prefix in ["p", "q"] {
        let own: Vec<String> = arrived
            .iter()
            .filter(|key| key.starts_with(prefix))
            .cloned()
            .collect();
        assert_eq!(own, keys(prefix));
    }
}

#[gpui::test]
fn sends_from_threads_go_through_dedupe_and_bursts_like_notify(cx: &mut TestAppContext) {
    let thread_a = vec![
        keyed(Source::LaneGates, "a", "lane a"),
        keyed(Source::LaneGates, "b", "lane b"),
        keyed(Source::LaneGates, "b", "lane b again"),
        keyed(Source::Inbox, "k", "from a"),
    ];
    let thread_b = vec![
        keyed(Source::LaneGates, "c", "lane c"),
        keyed(Source::LaneGates, "a", "lane a again"),
        keyed(Source::Inbox, "k", "from b"),
    ];

    let harness = setup(Some(on()), cx);
    let notifier = cx.update(|cx| Notifier::from_app(cx));
    send_on_thread(&notifier, thread_a.clone()).join().unwrap();
    send_on_thread(&notifier, thread_b.clone()).join().unwrap();
    cx.run_until_parked();

    // The same events through `notify` directly, in another app on the same executor.
    let mut direct_cx = cx.new_app();
    let direct = setup(Some(on()), &mut direct_cx);
    direct_cx.update(|cx| {
        for event in thread_a.into_iter().chain(thread_b) {
            notify(event, cx);
        }
    });

    // Both fake clocks move before the shared executor fires the burst timers.
    direct.clock.advance(BURST_WINDOW);
    advance(&harness, BURST_WINDOW, cx);

    let sorted = |harness: &Harness| {
        let mut bodies = bodies(harness);
        bodies.sort();
        bodies
    };
    // Repeated keys are dropped (the first sender wins) and each source's burst is one notification.
    assert_eq!(sorted(&harness), ["3 lanes need you", "from a"]);
    assert_eq!(sorted(&harness), sorted(&direct));
}

#[gpui::test]
fn a_send_before_init_is_dropped_and_logged_once(cx: &mut TestAppContext) {
    let early = cx.update(|cx| Notifier::from_app(cx));
    early.send(event(Source::LaneGates, "a"));
    early.clone().send(event(Source::LaneGates, "b"));
    assert_eq!(early.drop_log_lines(), 1);
    assert!(early.is_closed());

    let harness = setup(Some(on()), cx);
    advance(&harness, BURST_WINDOW * 2, cx);
    assert!(harness.sink.delivered().is_empty());
}

#[gpui::test]
fn dropping_the_app_ends_the_task(cx: &mut TestAppContext) {
    let mut app_cx = cx.new_app();
    let _harness = setup(Some(on()), &mut app_cx);
    let notifier = app_cx.update(|cx| Notifier::from_app(cx));
    notifier.send(event(Source::LaneGates, "a"));
    app_cx.run_until_parked();
    assert!(!notifier.is_closed());

    // The handle outlives the app, yet the task stops and lets go of its receiver.
    let app = Rc::downgrade(&app_cx.app);
    drop(app_cx);
    assert!(app.upgrade().is_none(), "the app is still alive");
    cx.run_until_parked();
    assert!(notifier.is_closed());
    notifier.send(event(Source::LaneGates, "b"));
    notifier.send(event(Source::LaneGates, "c"));
    assert_eq!(notifier.drop_log_lines(), 1);
}

#[gpui::test]
async fn the_test_needs_the_master_switch_and_reports_reasons(cx: &mut TestAppContext) {
    let harness = setup(Some(Policy::default()), cx);
    let result = cx.update(send_test).await;
    assert_eq!(result, Err(Undelivered::Off));
    assert_eq!(
        cx.update(|cx| LastTest::get(cx).cloned()),
        Some(LastTest {
            seq: 1,
            reason: Some("Notifications are off (notifications.enabled)".to_string()),
        })
    );
    assert!(harness.sink.delivered().is_empty());

    // The test skips the source switches: only the master switch counts.
    cx.update(|cx| {
        NotificationSettings::override_global(
            NotificationSettings {
                policy: Policy {
                    enabled: true,
                    lane_gates: false,
                    ..Policy::default()
                },
            },
            cx,
        )
    });
    harness.sink.fail_with(Some(Undelivered::NoDaemon));
    let result = cx.update(send_test).await;
    assert_eq!(result, Err(Undelivered::NoDaemon));
    assert_eq!(
        cx.update(|cx| LastTest::get(cx).cloned()),
        Some(LastTest {
            seq: 2,
            reason: Some("No notification service is running".to_string()),
        })
    );

    harness.sink.fail_with(None);
    let result = cx.update(send_test).await;
    assert_eq!(result, Ok(()));
    assert_eq!(
        cx.update(|cx| LastTest::get(cx).cloned()),
        Some(LastTest {
            seq: 3,
            reason: None
        })
    );
    assert_eq!(harness.sink.delivered(), [Notification::test()]);
}

#[gpui::test]
async fn the_newer_test_wins(cx: &mut TestAppContext) {
    let harness = setup(Some(on()), cx);
    harness.sink.fail_with(Some(Undelivered::NoDaemon));
    let first = cx.update(send_test);
    let second = cx.update(send_test);
    // Both in flight report their own outcome.
    assert_eq!(second.await, Err(Undelivered::NoDaemon));
    assert_eq!(first.await, Err(Undelivered::NoDaemon));
    assert_eq!(
        cx.update(|cx| LastTest::get(cx).map(|last| last.seq)),
        Some(2)
    );

    // An older test that reports late changes nothing.
    cx.update(|cx| record_test(1, None, cx));
    assert_eq!(
        cx.update(|cx| LastTest::get(cx).cloned()),
        Some(LastTest {
            seq: 2,
            reason: Some("No notification service is running".to_string()),
        })
    );
}

#[gpui::test]
fn target_openers_open_the_first_that_takes_it(cx: &mut TestAppContext) {
    let opened = Rc::new(RefCell::new(Vec::new()));
    cx.update(|cx| {
        assert!(!open_target(&Target::Lanes, cx));
        TargetOpeners::register(|target, _| matches!(target, Target::Inbox), cx);
        let opened = opened.clone();
        TargetOpeners::register(
            move |target, _| {
                opened.borrow_mut().push(target.clone());
                true
            },
            cx,
        );
        assert!(open_target(&Target::Inbox, cx));
        assert!(open_target(&Target::Lanes, cx));
    });
    assert_eq!(*opened.borrow(), [Target::Lanes]);
}

#[gpui::test]
fn open_target_activates_the_window_and_calls_the_opener(cx: &mut TestAppContext) {
    let window = cx.add_window(|_, _| gpui::Empty);
    let opened = Rc::new(RefCell::new(Vec::new()));
    cx.update(|cx| {
        let opened = opened.clone();
        TargetOpeners::register(
            move |target, _| {
                opened.borrow_mut().push(target.clone());
                true
            },
            cx,
        );
        assert!(open_target(&Target::Inbox, cx));
        assert_eq!(
            cx.active_window().map(|active| active.window_id()),
            Some(window.window_id())
        );
    });
    assert_eq!(*opened.borrow(), [Target::Inbox]);
}

#[gpui::test]
fn open_target_with_no_opener_echoes_a_line(cx: &mut TestAppContext) {
    let lines = Rc::new(RefCell::new(Vec::new()));
    cx.update(|cx| {
        let sink = lines.clone();
        set_echo(
            cx,
            Box::new(move |line, _| sink.borrow_mut().push(line.to_string())),
        );
        assert!(!open_target(&Target::Lanes, cx));
    });
    assert_eq!(
        *lines.borrow(),
        ["Nothing opens bongos://notification/lanes"]
    );
}

#[test]
fn the_crate_depends_on_neither_the_engine_host_nor_the_workflows() {
    let manifest = include_str!("../Cargo.toml");
    for forbidden in ["bongos_engine_host", "bongos_workflow"] {
        assert!(
            !manifest.contains(forbidden),
            "Cargo.toml names {forbidden}"
        );
    }
}

#[cfg(debug_assertions)]
#[test]
fn the_file_sink_writes_one_json_line() {
    let notification = Notification::from_event(&event(Source::LaneGates, "a"), true);
    let line = sinks::json_line(&notification);
    assert!(!line.contains('\n'));
    let value: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        value,
        serde_json::json!({
            "source": "LaneGates",
            "title": "Lane 2 waits",
            "body": "event a",
            "target": "bongos://notification/lanes",
            "sound": true,
        })
    );
}

struct RecordingRunner(std::sync::Mutex<Vec<Vec<String>>>);

impl CommandRunner for RecordingRunner {
    fn run(&self, program: &str, args: &[String]) -> Result<(), bongos_notify_model::CommandError> {
        let mut call = vec![program.to_string()];
        call.extend(args.iter().cloned());
        self.0.lock().unwrap().push(call);
        Ok(())
    }
}

/// Clicks on a notification for the inbox under `presence`: what ran, and whether an opener
/// was asked.
fn click_under(presence: Presence, cx: &mut TestAppContext) -> (Vec<Vec<String>>, bool) {
    let runner = Arc::new(RecordingRunner(Default::default()));
    let opened = Rc::new(Cell::new(false));
    cx.update(|cx| {
        set_presence_provider(cx, Box::new(move |_| presence));
        let seen = opened.clone();
        TargetOpeners::register(
            move |_, _| {
                seen.set(true);
                false
            },
            cx,
        );
        handle_click(
            Target::Inbox,
            runner.clone(),
            PathBuf::from("/bin/bongos"),
            cx,
        );
    });
    cx.run_until_parked();
    let calls = runner.0.lock().unwrap().clone();
    (calls, opened.get())
}

#[gpui::test]
fn a_notification_click_follows_the_presence(cx: &mut TestAppContext) {
    let url = Target::Inbox.url();
    for presence in [Presence::Host { window_clients: 1 }, Presence::Detached] {
        let (calls, opened) = click_under(presence, cx);
        assert_eq!(calls, vec![vec!["/bin/bongos".to_string(), url.clone()]]);
        assert!(!opened);
    }
    let (calls, opened) = click_under(Presence::Window { focused: false }, cx);
    assert!(calls.is_empty());
    assert!(opened);
}

fn echo_lines(cx: &mut TestAppContext) -> Rc<RefCell<Vec<String>>> {
    let lines = Rc::new(RefCell::new(Vec::new()));
    let sink = lines.clone();
    cx.update(|cx| {
        set_echo(
            cx,
            Box::new(move |line, _| sink.borrow_mut().push(line.to_string())),
        )
    });
    lines
}

#[gpui::test]
fn notifications_send_test_action_reports_delivery_or_the_reason(cx: &mut TestAppContext) {
    let harness = setup(Some(on()), cx);
    let lines = echo_lines(cx);
    let window = cx.add_empty_window();
    window.dispatch_action(SendTest);
    window.run_until_parked();
    assert_eq!(*lines.borrow(), ["Test notification sent"]);
    assert_eq!(harness.sink.delivered().len(), 1);

    window.update(|_, cx| {
        NotificationSettings::override_global(
            NotificationSettings {
                policy: Policy::default(),
            },
            cx,
        )
    });
    window.dispatch_action(SendTest);
    window.run_until_parked();
    assert_eq!(lines.borrow()[1], Undelivered::Off.reason());
}

#[gpui::test]
fn notifications_toggle_action_flips_the_switch_and_says_so(cx: &mut TestAppContext) {
    let _harness = setup(Some(Policy::default()), cx);
    cx.update(|cx| {
        <dyn Fs>::set_global(fs::FakeFs::new(cx.background_executor().clone()), cx);
    });
    let lines = echo_lines(cx);
    let window = cx.add_empty_window();
    window.dispatch_action(Toggle);
    window.run_until_parked();
    assert_eq!(*lines.borrow(), ["Notifications on"]);
    window.update(|_, cx| {
        NotificationSettings::override_global(NotificationSettings { policy: on() }, cx)
    });
    window.dispatch_action(Toggle);
    window.run_until_parked();
    assert_eq!(lines.borrow()[1], "Notifications off");
}

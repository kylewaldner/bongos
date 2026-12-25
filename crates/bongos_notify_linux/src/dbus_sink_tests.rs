use std::sync::atomic::{AtomicU32, Ordering};

use bongos_notify_model::{Event, Source};

use super::*;

#[derive(Default)]
struct FakeState {
    requests: Mutex<Vec<NotifyRequest>>,
    capabilities: Mutex<Option<Result<Vec<String>, Undelivered>>>,
    handler: Mutex<Option<Arc<dyn Fn(BusSignal) + Send + Sync>>>,
    next_id: AtomicU32,
}

#[derive(Clone, Default)]
struct FakeBus(Arc<FakeState>);

impl FakeBus {
    fn with_capabilities(caps: &[&str]) -> Self {
        let bus = FakeBus::default();
        *lock(&bus.0.capabilities) = Some(Ok(caps.iter().map(|c| c.to_string()).collect()));
        bus
    }

    fn failing(error: Undelivered) -> Self {
        let bus = FakeBus::default();
        *lock(&bus.0.capabilities) = Some(Err(error));
        bus
    }

    fn requests(&self) -> Vec<NotifyRequest> {
        lock(&self.0.requests).clone()
    }

    fn fire(&self, signal: BusSignal) {
        let handler = lock(&self.0.handler).clone().expect("subscribed");
        handler(signal);
    }
}

impl NotificationsBus for FakeBus {
    fn notify(&self, req: NotifyRequest) -> Result<u32, Undelivered> {
        lock(&self.0.requests).push(req);
        Ok(self.0.next_id.fetch_add(1, Ordering::SeqCst) + 1)
    }

    fn capabilities(&self) -> Result<Vec<String>, Undelivered> {
        lock(&self.0.capabilities).clone().expect("scripted")
    }

    fn subscribe(&self, handler: Arc<dyn Fn(BusSignal) + Send + Sync>) {
        *lock(&self.0.handler) = Some(handler);
    }
}

fn notification(body: &str, target: Option<Target>, sound: bool) -> Notification {
    Notification::from_event(
        &Event {
            source: Source::Inbox,
            kind: None,
            title: "Title".to_string(),
            body: body.to_string(),
            target,
            key: "k".to_string(),
        },
        sound,
    )
}

fn clicks() -> (Arc<Mutex<Vec<Target>>>, Arc<dyn Fn(Target) + Send + Sync>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink_seen = seen.clone();
    (seen, Arc::new(move |target| lock(&sink_seen).push(target)))
}

fn sink(bus: &FakeBus) -> (DbusSink<FakeBus>, Arc<Mutex<Vec<Target>>>) {
    let (seen, callback) = clicks();
    (DbusSink::new(bus.clone(), callback), seen)
}

#[test]
fn request_has_app_name_icon_hints_and_timeout() {
    let bus = FakeBus::with_capabilities(&[]);
    let (sink, _) = sink(&bus);
    sink.deliver(&notification("hello", None, false)).unwrap();
    sink.deliver(&notification("hello", None, true)).unwrap();
    let requests = bus.requests();
    let quiet = &requests[0];
    assert_eq!(quiet.app_name, "bongos");
    assert_eq!(quiet.app_icon, "bongos");
    assert_eq!(quiet.replaces_id, 0);
    assert_eq!(quiet.summary, "Title");
    assert_eq!(quiet.expire_timeout, -1);
    assert!(
        quiet
            .hints
            .contains(&("suppress-sound".to_string(), HintValue::Bool(true)))
    );
    assert!(quiet.hints.contains(&(
        "desktop-entry".to_string(),
        HintValue::Str("bongos".to_string())
    )));
    assert!(requests[1].hints.contains(&(
        "sound-name".to_string(),
        HintValue::Str("message-new-instant".to_string())
    )));
}

#[test]
fn default_action_needs_actions_capability_and_target() {
    let with = FakeBus::with_capabilities(&["actions"]);
    let (sink_with, _) = sink(&with);
    sink_with
        .deliver(&notification("b", Some(Target::Inbox), false))
        .unwrap();
    sink_with.deliver(&notification("b", None, false)).unwrap();
    let requests = with.requests();
    assert_eq!(requests[0].actions, vec!["default", "Open"]);
    assert!(requests[1].actions.is_empty());

    let without = FakeBus::with_capabilities(&["body"]);
    let (sink_without, _) = sink(&without);
    sink_without
        .deliver(&notification("b", Some(Target::Inbox), false))
        .unwrap();
    assert!(without.requests()[0].actions.is_empty());
}

#[test]
fn body_is_escaped_only_with_markup_capability() {
    let raw = "a & b <i> c";
    let markup = FakeBus::with_capabilities(&["body-markup"]);
    let (markup_sink, _) = sink(&markup);
    markup_sink
        .deliver(&notification(raw, None, false))
        .unwrap();
    assert_eq!(markup.requests()[0].body, "a &amp; b &lt;i&gt; c");

    let plain = FakeBus::with_capabilities(&["body"]);
    let (plain_sink, _) = sink(&plain);
    plain_sink.deliver(&notification(raw, None, false)).unwrap();
    assert_eq!(plain.requests()[0].body, raw);
}

#[test]
fn action_invoked_calls_back_with_the_target() {
    let bus = FakeBus::with_capabilities(&["actions"]);
    let (sink, seen) = sink(&bus);
    let target = Target::Run("r1".to_string());
    sink.deliver(&notification("b", Some(target.clone()), false))
        .unwrap();
    bus.fire(BusSignal::ActionInvoked {
        id: 1,
        key: "other".to_string(),
    });
    assert!(lock(&seen).is_empty());
    bus.fire(BusSignal::ActionInvoked {
        id: 1,
        key: "default".to_string(),
    });
    assert_eq!(*lock(&seen), vec![target]);
}

#[test]
fn closed_notification_is_forgotten() {
    let bus = FakeBus::with_capabilities(&["actions"]);
    let (sink, seen) = sink(&bus);
    sink.deliver(&notification("b", Some(Target::Lanes), false))
        .unwrap();
    bus.fire(BusSignal::Closed { id: 1 });
    bus.fire(BusSignal::ActionInvoked {
        id: 1,
        key: "default".to_string(),
    });
    assert!(lock(&seen).is_empty());
}

#[test]
fn connect_failure_is_no_session_bus() {
    let bus = FakeBus::failing(Undelivered::NoSessionBus);
    let (sink, _) = sink(&bus);
    assert_eq!(
        sink.deliver(&notification("b", None, false)),
        Err(Undelivered::NoSessionBus)
    );
    assert!(bus.requests().is_empty());
}

#[test]
fn service_unknown_is_no_daemon() {
    let bus = FakeBus::failing(crate::classify_method_error(
        "org.freedesktop.DBus.Error.ServiceUnknown",
        Some("The name is not activatable"),
    ));
    let (sink, _) = sink(&bus);
    assert_eq!(
        sink.deliver(&notification("b", None, false)),
        Err(Undelivered::NoDaemon)
    );
}

#[test]
fn id_map_is_bounded_and_evicts_oldest() {
    let bus = FakeBus::with_capabilities(&["actions"]);
    let (sink, seen) = sink(&bus);
    for index in 0..=ID_CAPACITY {
        sink.deliver(&notification(
            "b",
            Some(Target::Run(index.to_string())),
            false,
        ))
        .unwrap();
    }
    bus.fire(BusSignal::ActionInvoked {
        id: 1,
        key: "default".to_string(),
    });
    assert!(lock(&seen).is_empty());
    bus.fire(BusSignal::ActionInvoked {
        id: 2,
        key: "default".to_string(),
    });
    assert_eq!(*lock(&seen), vec![Target::Run("1".to_string())]);
}

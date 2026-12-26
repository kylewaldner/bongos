//! Notification events through the engine host's real socket: which clients count as listening,
//! who hears a `Notify`, and what a client's subscription carries over the wire.

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bongos_notify_model::{Event, Source, Target};
use bongos_project_repo::ClientKind;
use futures::StreamExt as _;
use gpui::TestAppContext;
use tempfile::TempDir;

use crate::client::wire_topics;
use crate::engine_host_tests::{VERSION, fixture, start_writer, wait_for};
use crate::protocol::{HostCtl, HostTopic, encode_line};
use crate::{
    ClientMessage, ClientOptions, HostClient, HostCommand, HostEvent, HostMode, HostNotifications,
    HostResult, PROTOCOL_VERSION, ServerMessage,
};

fn event(key: &str) -> Event {
    Event {
        source: Source::Inbox,
        kind: Some("approval".to_string()),
        title: "Approve the plan".to_string(),
        body: "Plan one waits".to_string(),
        target: Some(Target::Inbox),
        key: key.to_string(),
    }
}

/// Resolves once the writer has handled everything this client sent before.
async fn synced(client: &HostClient) {
    client
        .request(HostCommand::Host(HostCtl::Status))
        .await
        .unwrap();
}

#[test]
fn a_notify_event_round_trips_through_json_on_its_own_topic() {
    let notify = HostEvent::Notify {
        event: event("inbox:a"),
    };
    assert_eq!(notify.topic(), HostTopic::Notifications);
    let json = serde_json::to_string(&notify).unwrap();
    assert!(json.contains("\"event\":\"notify\""), "{json}");
    assert_eq!(serde_json::from_str::<HostEvent>(&json).unwrap(), notify);
    assert_eq!(
        serde_json::to_string(&HostTopic::Notifications).unwrap(),
        "\"notifications\""
    );
    // The older notice keeps its own topic.
    assert_eq!(
        HostEvent::Notice {
            text: "x".to_string()
        }
        .topic(),
        HostTopic::Notices
    );
}

#[test]
fn the_wire_subscription_is_the_union_with_writer_and_no_implied_notifications() {
    let (sender, _receiver) = futures::channel::mpsc::unbounded();
    let state = (Some(vec![HostTopic::State]), sender.clone());
    assert_eq!(
        wire_topics(std::slice::from_ref(&state)),
        vec![HostTopic::State, HostTopic::Writer]
    );
    let everything = (None, sender.clone());
    let all = wire_topics(std::slice::from_ref(&everything));
    assert!(all.contains(&HostTopic::Writer) && all.contains(&HostTopic::Runs));
    assert!(!all.contains(&HostTopic::Notifications));
    let notifications = (Some(vec![HostTopic::Notifications]), sender);
    assert_eq!(
        wire_topics(&[state, notifications, everything]),
        vec![
            HostTopic::State,
            HostTopic::Runs,
            HostTopic::Lanes,
            HostTopic::Notices,
            HostTopic::Writer,
            HostTopic::Notifications,
        ]
    );
}

#[gpui::test]
async fn a_client_that_names_notifications_is_counted(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = fixture();
    let host = start_writer(&fixture, true, cx);
    let server = host.server().unwrap();
    assert_eq!(server.notification_clients(), 0);
    let client = fixture.connect(ClientKind::Window, cx);
    let _events = client
        .subscribe(Some(vec![HostTopic::Notifications]))
        .unwrap();
    synced(&client).await;
    assert_eq!(server.notification_clients(), 1);
    assert_eq!(server.notifications().window_clients(), 1);
}

#[gpui::test]
async fn a_client_of_every_or_other_topics_is_not_counted(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = fixture();
    let host = start_writer(&fixture, true, cx);
    let server = host.server().unwrap();

    let all = fixture.connect(ClientKind::Window, cx);
    let _all_events = all.subscribe(None).unwrap();
    let other = fixture.connect(ClientKind::Window, cx);
    let _other_events = other.subscribe(Some(vec![HostTopic::State])).unwrap();
    // A raw client that sends an empty topic list, the wire's "every topic".
    let socket = server.socket().to_path_buf();
    let (answered, answer) = futures::channel::oneshot::channel();
    let raw = std::thread::spawn(move || {
        let mut raw = UnixStream::connect(&socket).unwrap();
        for message in [
            ClientMessage::Hello {
                protocol: PROTOCOL_VERSION,
                bongos_version: VERSION.to_string(),
                client: ClientKind::Window,
            },
            ClientMessage::Subscribe { topics: Vec::new() },
            ClientMessage::Request {
                id: 1,
                command: HostCommand::Host(HostCtl::Status),
            },
        ] {
            raw.write_all(&encode_line(&message).unwrap()).unwrap();
        }
        let mut reader = BufReader::new(raw.try_clone().unwrap());
        loop {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if let ServerMessage::Reply { id: 1, .. } = serde_json::from_str(&line).unwrap() {
                break;
            }
        }
        answered.send(()).ok();
        // Stays connected until the test ends.
        let mut rest = String::new();
        while reader.read_line(&mut rest).is_ok_and(|read| read > 0) {}
    });
    answer.await.unwrap();
    synced(&all).await;
    synced(&other).await;
    assert_eq!(server.connection_count(), 3);
    assert_eq!(server.notification_clients(), 0);
    drop(all);
    drop(other);
    drop(host);
    raw.join().unwrap();
}

#[gpui::test]
async fn a_client_that_adds_notifications_after_state_is_counted(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = fixture();
    let host = start_writer(&fixture, true, cx);
    let server = host.server().unwrap();
    let client = fixture.connect(ClientKind::Window, cx);
    let _state = client.subscribe(Some(vec![HostTopic::State])).unwrap();
    synced(&client).await;
    assert_eq!(server.notification_clients(), 0);
    let _later = client
        .subscribe(Some(vec![HostTopic::Notifications]))
        .unwrap();
    synced(&client).await;
    assert_eq!(server.notification_clients(), 1);
}

#[gpui::test]
async fn a_notify_reaches_only_the_clients_that_named_notifications(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = fixture();
    let host = start_writer(&fixture, true, cx);
    let listening = fixture.connect(ClientKind::Window, cx);
    let mut heard = listening
        .subscribe(Some(vec![HostTopic::Notifications]))
        .unwrap();
    let other = fixture.connect(ClientKind::Window, cx);
    let mut other_events = other
        .subscribe(Some(vec![HostTopic::State, HostTopic::Notices]))
        .unwrap();
    let everything = fixture.connect(ClientKind::Window, cx);
    let mut every_event = everything.subscribe(None).unwrap();
    for client in [&listening, &other, &everything] {
        synced(client).await;
    }

    let server = host.server().unwrap();
    server.notifications().broadcast(event("first"));
    // The notice that follows is the next thing the others hear: the notify skipped them.
    server.broadcast(&HostEvent::Notice {
        text: "marker".to_string(),
    });
    let marker = HostEvent::Notice {
        text: "marker".to_string(),
    };
    assert_eq!(
        heard.next().await,
        Some(HostEvent::Notify {
            event: event("first")
        })
    );
    assert_eq!(other_events.next().await, Some(marker.clone()));
    assert_eq!(every_event.next().await, Some(marker));
}

#[gpui::test]
async fn the_observe_hook_fires_once_per_event_with_or_without_listeners(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = fixture();
    let host = start_writer(&fixture, true, cx);
    let notifications = host.server().unwrap().notifications();
    let seen = Arc::new(AtomicUsize::new(0));
    let counter = seen.clone();
    notifications.observe(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
    });
    notifications.broadcast(event("none-listening"));
    assert_eq!(seen.load(Ordering::SeqCst), 1);

    let client = fixture.connect(ClientKind::Window, cx);
    let mut events = client
        .subscribe(Some(vec![HostTopic::Notifications]))
        .unwrap();
    synced(&client).await;
    notifications.broadcast(event("listening"));
    notifications.broadcast(event("again"));
    assert_eq!(seen.load(Ordering::SeqCst), 3);
    assert!(matches!(
        events.next().await,
        Some(HostEvent::Notify { .. })
    ));
    assert!(matches!(
        events.next().await,
        Some(HostEvent::Notify { .. })
    ));

    // Without a server nothing is counted and sending is harmless.
    let none = HostNotifications::none();
    assert_eq!(none.window_clients(), 0);
    none.broadcast(event("nowhere"));
    assert_eq!(seen.load(Ordering::SeqCst), 3);
}

#[gpui::test]
async fn a_client_that_leaves_lowers_the_count(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = fixture();
    let host = start_writer(&fixture, true, cx);
    let server = host.server().unwrap();
    let client = fixture.connect(ClientKind::Window, cx);
    let events = client
        .subscribe(Some(vec![HostTopic::Notifications]))
        .unwrap();
    synced(&client).await;
    assert_eq!(server.notification_clients(), 1);
    drop(events);
    drop(client);
    wait_for(cx, |_| server.notification_clients() == 0);
}

// The writer moves and no request was in flight: the subscriptions carry over, and the new
// connection's first `Subscribe` has State, Notifications and Writer.
#[gpui::test]
async fn subscriptions_survive_a_writer_move_with_no_refused_request(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let socket = root.path().join("moving.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let (subscribes, received) = std::sync::mpsc::channel::<(u8, Vec<HostTopic>)>();
    let fake = std::thread::spawn(move || {
        for connection in 1..=2u8 {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let welcome = ServerMessage::Welcome {
                protocol: PROTOCOL_VERSION,
                bongos_version: VERSION.to_string(),
                writer_pid: 1,
                mode: HostMode::Window,
                generation: 0,
            };
            (&stream)
                .write_all(&encode_line(&welcome).unwrap())
                .unwrap();
            let mut seen = 0;
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap() == 0 {
                    break;
                }
                match serde_json::from_str::<ClientMessage>(&line).unwrap() {
                    ClientMessage::Subscribe { topics } => {
                        subscribes.send((connection, topics)).unwrap();
                        seen += 1;
                        if connection == 1 && seen == 2 {
                            let moving = ServerMessage::Event {
                                event: HostEvent::WriterMoving { to_pid: 2 },
                            };
                            (&stream).write_all(&encode_line(&moving).unwrap()).unwrap();
                            stream.shutdown(std::net::Shutdown::Both).unwrap();
                            break;
                        }
                    }
                    ClientMessage::Request { id, .. } => {
                        let reply = ServerMessage::Reply {
                            id,
                            result: HostResult::Ok(serde_json::Value::Null),
                        };
                        (&stream).write_all(&encode_line(&reply).unwrap()).unwrap();
                        return;
                    }
                    ClientMessage::Hello { .. } => {}
                }
            }
        }
    });
    let options = ClientOptions::new(ClientKind::Window, VERSION, root.path().join("host.log"));
    let client = HostClient::connect(&socket, options, cx.executor()).unwrap();
    let _state = client.subscribe(Some(vec![HostTopic::State])).unwrap();
    let _notifications = client
        .subscribe(Some(vec![HostTopic::Notifications]))
        .unwrap();
    wait_for(cx, |_| client.is_closed());

    synced(&client).await;
    fake.join().unwrap();
    let guard = Duration::from_secs(30);
    let mut sent = Vec::new();
    while let Ok(message) = received.recv_timeout(guard) {
        sent.push(message);
        if sent.len() == 3 {
            break;
        }
    }
    assert_eq!(
        sent,
        vec![
            (1, vec![HostTopic::State, HostTopic::Writer]),
            (
                1,
                vec![
                    HostTopic::State,
                    HostTopic::Writer,
                    HostTopic::Notifications
                ]
            ),
            (
                2,
                vec![
                    HostTopic::State,
                    HostTopic::Writer,
                    HostTopic::Notifications
                ]
            ),
        ]
    );
}

// A local subscriber of every topic (`None`) does not hear a notify, as on the wire.
#[gpui::test]
async fn a_subscriber_of_every_topic_does_not_hear_a_notify(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = fixture();
    let host = start_writer(&fixture, true, cx);
    let client = fixture.connect(ClientKind::Window, cx);
    let mut every_event = client.subscribe(None).unwrap();
    // Makes the wire subscription carry Notifications, so the server does send the notify.
    let mut notifications = client
        .subscribe(Some(vec![HostTopic::Notifications]))
        .unwrap();
    synced(&client).await;

    let server = host.server().unwrap();
    server.notifications().broadcast(event("first"));
    assert!(matches!(
        notifications.next().await,
        Some(HostEvent::Notify { .. })
    ));
    server.broadcast(&HostEvent::Notice {
        text: "marker".to_string(),
    });
    assert_eq!(
        every_event.next().await,
        Some(HostEvent::Notice {
            text: "marker".to_string()
        })
    );
}

// A subscriber added after the old connection closed for a move and before the next request
// reconnects: `subscribe` succeeds and the new connection carries the union.
#[gpui::test]
async fn subscribing_between_a_move_and_the_reconnect_succeeds(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let socket = root.path().join("moving.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let (subscribes, received) = std::sync::mpsc::channel::<(u8, Vec<HostTopic>)>();
    let fake = std::thread::spawn(move || {
        for connection in 1..=2u8 {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let welcome = ServerMessage::Welcome {
                protocol: PROTOCOL_VERSION,
                bongos_version: VERSION.to_string(),
                writer_pid: 1,
                mode: HostMode::Window,
                generation: 0,
            };
            (&stream)
                .write_all(&encode_line(&welcome).unwrap())
                .unwrap();
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap() == 0 {
                    break;
                }
                match serde_json::from_str::<ClientMessage>(&line).unwrap() {
                    ClientMessage::Subscribe { topics } => {
                        subscribes.send((connection, topics)).unwrap();
                        if connection == 1 {
                            let moving = ServerMessage::Event {
                                event: HostEvent::WriterMoving { to_pid: 2 },
                            };
                            (&stream).write_all(&encode_line(&moving).unwrap()).unwrap();
                            stream.shutdown(std::net::Shutdown::Both).unwrap();
                            break;
                        }
                    }
                    ClientMessage::Request { id, .. } => {
                        let reply = ServerMessage::Reply {
                            id,
                            result: HostResult::Ok(serde_json::Value::Null),
                        };
                        (&stream).write_all(&encode_line(&reply).unwrap()).unwrap();
                        return;
                    }
                    ClientMessage::Hello { .. } => {}
                }
            }
        }
    });
    let options = ClientOptions::new(ClientKind::Window, VERSION, root.path().join("host.log"));
    let client = HostClient::connect(&socket, options, cx.executor()).unwrap();
    let _state = client.subscribe(Some(vec![HostTopic::State])).unwrap();
    wait_for(cx, |_| client.is_closed());
    let _notifications = client
        .subscribe(Some(vec![HostTopic::Notifications]))
        .expect("subscribing while the writer moves does not fail");

    synced(&client).await;
    fake.join().unwrap();
    let guard = Duration::from_secs(30);
    let mut sent = Vec::new();
    while let Ok(message) = received.recv_timeout(guard) {
        sent.push(message);
        if sent.len() == 2 {
            break;
        }
    }
    assert_eq!(
        sent,
        vec![
            (1, vec![HostTopic::State, HostTopic::Writer]),
            (
                2,
                vec![
                    HostTopic::State,
                    HostTopic::Writer,
                    HostTopic::Notifications
                ]
            ),
        ]
    );
}

#[gpui::test]
async fn a_window_client_hands_what_it_hears_to_the_received_hooks(cx: &mut TestAppContext) {
    let (heard_sender, mut heard) = futures::channel::mpsc::unbounded();
    cx.update(|cx| {
        HostNotifications::observe_received(cx, move |event, _| {
            heard_sender.unbounded_send(event).ok();
        })
    });
    let notify = cx.update(crate::window::received_sender);
    let (events, incoming) = futures::channel::mpsc::unbounded();
    let mut changes = crate::window::state_changes(incoming, notify, &cx.executor());
    events
        .unbounded_send(HostEvent::Notify {
            event: event("inbox:a"),
        })
        .unwrap();
    events
        .unbounded_send(HostEvent::StateChanged {
            generation: 7,
            task_ids: Vec::new(),
            namespaces: Vec::new(),
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(heard.next().await, Some(event("inbox:a")));
    assert!(matches!(
        changes.next().await,
        Some(bongos_project_repo::StateEvent::Changed { generation: 7, .. })
    ));
}

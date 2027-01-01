use super::*;
use serde::de::DeserializeOwned;

type Message = ClientMessage<serde_json::Value>;

/// The line `message` encodes to equals `golden`, so does `to_string`, and the line parses back.
fn check<T>(message: &T, golden: &str)
where
    T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let line = encode_line(message).unwrap();
    assert_eq!(
        String::from_utf8(line.clone()).unwrap(),
        format!("{golden}\n")
    );
    assert_eq!(serde_json::to_string(message).unwrap(), golden);
    let parsed: T = serde_json::from_slice(&line).unwrap();
    assert_eq!(&parsed, message);
}

#[test]
fn hello_from_the_cli_has_stable_bytes() {
    check(
        &Message::Hello {
            protocol: 1,
            bongos_version: "0.1.0".into(),
            client: ClientKind::Cli,
        },
        r#"{"message":"hello","protocol":1,"bongos_version":"0.1.0","client":"cli"}"#,
    );
}

#[test]
fn hello_from_a_window_has_stable_bytes() {
    check(
        &Message::Hello {
            protocol: 1,
            bongos_version: "0.1.0".into(),
            client: ClientKind::Window,
        },
        r#"{"message":"hello","protocol":1,"bongos_version":"0.1.0","client":"window"}"#,
    );
}

#[test]
fn request_has_stable_bytes() {
    check(
        &Message::Request {
            id: 7,
            command: serde_json::json!({"host": "status"}),
        },
        r#"{"message":"request","id":7,"command":{"host":"status"}}"#,
    );
}

#[test]
fn subscribe_has_stable_bytes() {
    check(
        &Message::Subscribe {
            topics: vec![HostTopic::State, HostTopic::Notifications],
        },
        r#"{"message":"subscribe","topics":["state","notifications"]}"#,
    );
}

#[test]
fn welcome_has_stable_bytes() {
    check(
        &ServerMessage::Welcome {
            protocol: 1,
            bongos_version: "0.1.0".into(),
            writer_pid: 4242,
            mode: HostMode::Host,
            generation: 9,
        },
        r#"{"message":"welcome","protocol":1,"bongos_version":"0.1.0","writer_pid":4242,"mode":"host","generation":9}"#,
    );
}

#[test]
fn refused_has_stable_bytes() {
    check(
        &ServerMessage::Refused {
            text: version_refusal("0.1.0"),
        },
        r#"{"message":"refused","text":"the engine host runs bongos 0.1.0; stop it with bongos host stop when its jobs end"}"#,
    );
}

#[test]
fn reply_ok_has_stable_bytes() {
    check(
        &ServerMessage::Reply {
            id: 7,
            result: HostResult::Ok(serde_json::json!({"state": "ready", "n": 2})),
        },
        r#"{"message":"reply","id":7,"result":{"ok":{"state":"ready","n":2}}}"#,
    );
}

#[test]
fn reply_refused_has_stable_bytes() {
    check(
        &ServerMessage::Reply {
            id: 7,
            result: HostResult::Refused(MOVING_REFUSAL.into()),
        },
        r#"{"message":"reply","id":7,"result":{"refused":"the writer is moving; retry"}}"#,
    );
}

#[test]
fn event_has_stable_bytes() {
    check(
        &ServerMessage::Event {
            event: HostEvent::StateChanged {
                generation: 3,
                task_ids: vec!["t1".into()],
                namespaces: vec!["work".into()],
            },
        },
        r#"{"message":"event","event":{"event":"state-changed","generation":3,"task_ids":["t1"],"namespaces":["work"]}}"#,
    );
}

#[test]
fn event_topics_and_constants() {
    assert_eq!(HostEvent::LanesChanged.topic(), HostTopic::Lanes);
    check(&HostEvent::LanesChanged, r#"{"event":"lanes-changed"}"#);
    assert_eq!(ANSWER_TIMEOUT, Duration::from_secs(10));
    assert_eq!(SLOW_ANSWER_TIMEOUT, Duration::from_secs(600));
    assert_eq!(MOVING_RETRY, Duration::from_millis(50));
}

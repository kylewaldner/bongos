use super::*;

fn all_targets() -> Vec<Target> {
    vec![
        Target::Inbox,
        Target::Lanes,
        Target::InboxItem("plain-name_1.eml".to_string()),
        Target::InboxItem("a/b c%d \u{e9}\u{1f600}".to_string()),
        Target::Gate {
            run: "run/1".to_string(),
            node: "node 2%".to_string(),
        },
        Target::Gate {
            run: "\u{4e2d}\u{6587}".to_string(),
            node: "~._-".to_string(),
        },
        Target::Run("12345".to_string()),
        Target::Run("weird/%2F/ ?#".to_string()),
    ]
}

#[test]
fn hosted_need_url_round_trips() {
    let target = Target::HostedNeed("lane 1/need%2".to_string());
    let url = target.url();
    assert_eq!(url, "bongos://notification/hosted-need/lane%201%2Fneed%252");
    assert_eq!(Target::from_url(&url), Some(target));
    assert_eq!(Target::from_url("bongos://notification/hosted-need"), None);
}

#[test]
fn url_round_trips_for_every_target() {
    for target in all_targets() {
        let url = target.url();
        assert!(url.starts_with("bongos://notification/"), "{url}");
        assert!(url.is_ascii(), "{url}");
        assert_eq!(Target::from_url(&url), Some(target), "{url}");
    }
}

#[test]
fn url_shapes() {
    assert_eq!(Target::Inbox.url(), "bongos://notification/inbox");
    assert_eq!(Target::Lanes.url(), "bongos://notification/lanes");
    assert_eq!(
        Target::InboxItem("a b".to_string()).url(),
        "bongos://notification/inbox-item/a%20b"
    );
    assert_eq!(
        Target::Gate {
            run: "r/1".to_string(),
            node: "n".to_string()
        }
        .url(),
        "bongos://notification/gate/r%2F1/n"
    );
    assert_eq!(
        Target::Run("x".to_string()).url(),
        "bongos://notification/run/x"
    );
}

#[test]
fn lowercase_percent_escapes_decode() {
    assert_eq!(
        Target::from_url("bongos://notification/run/a%2fb"),
        Some(Target::Run("a/b".to_string()))
    );
}

#[test]
fn malformed_urls_are_none() {
    for url in [
        "",
        "bongos://notification",
        "bongos://notification/",
        "bongos://other/inbox",
        "http://notification/inbox",
        "bongos:/notification/inbox",
        "bongos://notification/unknown",
        "bongos://notification/unknown/x",
        "bongos://notification/inbox/",
        "bongos://notification/inbox/extra",
        "bongos://notification/inbox-item",
        "bongos://notification/inbox-item/",
        "bongos://notification/inbox-item/a/b",
        "bongos://notification/gate/run",
        "bongos://notification/gate/run/",
        "bongos://notification/gate//node",
        "bongos://notification/gate/run/node/extra",
        "bongos://notification/lanes/x",
        "bongos://notification/run",
        "bongos://notification/run/",
        "bongos://notification/run/a/",
        "bongos://notification/run/%",
        "bongos://notification/run/%4",
        "bongos://notification/run/%zz",
        "bongos://notification/run/%ff",
        "xbongos://notification/inbox",
        "bongos://notification/Inbox",
    ] {
        assert_eq!(Target::from_url(url), None, "{url:?}");
    }
}

#[test]
fn event_serde_json_round_trips() {
    for target in all_targets().into_iter().map(Some).chain([None]) {
        let event = Event {
            source: Source::LaneGates,
            kind: Some("gate-failed".to_string()),
            title: "Title \u{e9}".to_string(),
            body: "line1\nline2".to_string(),
            target,
            key: "k".to_string(),
        };
        let json = serde_json::to_string(&event).unwrap();
        let back: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(back, event);
    }
    let event = Event {
        source: Source::Runs,
        kind: None,
        title: String::new(),
        body: String::new(),
        target: None,
        key: String::new(),
    };
    let back: Event = serde_json::from_str(&serde_json::to_string(&event).unwrap()).unwrap();
    assert_eq!(back, event);
}

#[test]
fn empty_ids_do_not_round_trip_or_panic() {
    for target in [
        Target::InboxItem(String::new()),
        Target::Run(String::new()),
        Target::Gate {
            run: String::new(),
            node: "n".to_string(),
        },
        Target::Gate {
            run: "r".to_string(),
            node: String::new(),
        },
    ] {
        let url = target.url();
        assert!(!url.is_empty());
        assert_eq!(Target::from_url(&url), None, "{url}");
    }
}

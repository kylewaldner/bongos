use std::collections::BTreeSet;
use std::time::Duration;

use bongos_engine_protocol::wire::{ANSWER_TIMEOUT, SLOW_ANSWER_TIMEOUT};

use crate::acted::Actor;
use crate::github_request::{
    BRANCH_ANSWER_TIMEOUT, GithubRefusal, GithubRequest, GithubRoute, GithubVerb, GiveBackOrder,
    RoutedVerb,
};

fn text(value: &str) -> String {
    value.to_string()
}

fn give_back(
    kind: Option<&str>,
    caller: &str,
    outcome: &str,
    until: Option<Option<u64>>,
    order: GiveBackOrder,
) -> GithubRequest {
    GithubRequest::GiveBack {
        kind: kind.map(text),
        caller: text(caller),
        outcome: text(outcome),
        until,
        order,
    }
}

/// One request of each wire verb and the payload its sender writes today.
fn wire_rows() -> Vec<(GithubRequest, &'static str)> {
    vec![
        (
            GithubRequest::Requirements { json: true },
            r#"{"json":true,"verb":"requirements"}"#,
        ),
        (
            GithubRequest::Status { json: false },
            r#"{"json":false,"verb":"status"}"#,
        ),
        (GithubRequest::Prepare, r#"{"verb":"prepare"}"#),
        (GithubRequest::Preflight, r#"{"verb":"preflight"}"#),
        (
            GithubRequest::Dispatch { report: true },
            r#"{"report":true,"verb":"dispatch"}"#,
        ),
        (
            GithubRequest::VerifyJob {
                nonce: text("nonce-1"),
            },
            r#"{"nonce":"nonce-1","verb":"verify-job"}"#,
        ),
        (
            GithubRequest::CacheKey {
                profile: text("rust"),
            },
            r#"{"profile":"rust","verb":"cache-key"}"#,
        ),
        (
            GithubRequest::CacheBudget {
                profile: text("rust"),
            },
            r#"{"profile":"rust","verb":"cache-budget"}"#,
        ),
        (
            GithubRequest::CachePrune {
                profile: text("rust"),
            },
            r#"{"profile":"rust","verb":"cache-prune"}"#,
        ),
        (
            GithubRequest::CachePlace {
                profile: text("rust"),
            },
            r#"{"profile":"rust","verb":"cache-place"}"#,
        ),
        (
            GithubRequest::CacheFit {
                profile: text("rust"),
            },
            r#"{"profile":"rust","verb":"cache-fit"}"#,
        ),
        (
            GithubRequest::Warm {
                profile: text("rust"),
            },
            r#"{"profile":"rust","verb":"warm"}"#,
        ),
        (
            give_back(
                Some("build"),
                "start",
                "at-rest",
                Some(None),
                GiveBackOrder::Job,
            ),
            r#"{"kind":"build","caller":"start","outcome":"at-rest","until":null,"verb":"give-back"}"#,
        ),
        (
            GithubRequest::Progress {
                kind: text("build"),
            },
            r#"{"kind":"build","verb":"progress"}"#,
        ),
        (
            GithubRequest::EvidenceWrite {
                kind: text("build"),
            },
            r#"{"kind":"build","verb":"evidence-write"}"#,
        ),
        (
            GithubRequest::Healing {
                kind: text("build"),
            },
            r#"{"kind":"build","verb":"healing"}"#,
        ),
        (
            GithubRequest::PlannedPick {
                kind: text("build"),
            },
            r#"{"kind":"build","verb":"planned-pick"}"#,
        ),
        (
            GithubRequest::Evidence { run: text("9001") },
            r#"{"run":"9001","verb":"evidence"}"#,
        ),
        (
            GithubRequest::RunLive { run: text("9001") },
            r#"{"run":"9001","verb":"run-live"}"#,
        ),
        (GithubRequest::CancelCheck, r#"{"verb":"cancel-check"}"#),
        (
            GithubRequest::Release {
                actor: Actor::Agent { name: text("ana") },
                reason: Some(text("fixed by hand")),
                task: text("t1"),
            },
            r#"{"actor":{"by":"agent","name":"ana"},"reason":"fixed by hand","task":"t1","verb":"release"}"#,
        ),
        (
            GithubRequest::ClearPause {
                actor: Actor::CommandLine,
                reason: None,
            },
            r#"{"actor":{"by":"command_line"},"verb":"clear-pause"}"#,
        ),
        (
            GithubRequest::Firing {
                firing: text("f-1"),
            },
            r#"{"firing":"f-1","verb":"firing"}"#,
        ),
        (
            GithubRequest::Branch {
                request: text("req-1"),
                round: 2,
                index: 3,
            },
            r#"{"request":"req-1","round":2,"index":3,"verb":"branch"}"#,
        ),
    ]
}

#[test]
fn github_request_payload_bytes_equal_todays_senders() {
    let rows = wire_rows();
    for (request, wire) in &rows {
        assert_eq!(request.payload().to_string(), *wire, "{request:?}");
        let parsed: GithubRequest = serde_json::from_str(wire).unwrap();
        assert_eq!(&parsed, request, "{wire}");
    }
    // The table holds one row of each of the 24 wire verbs: every name but `job` and `finish`,
    // which are process modes and never reach the host under their own name.
    let covered: BTreeSet<&str> = rows
        .iter()
        .map(|(request, _)| request.verb().as_str())
        .collect();
    let wire_verbs: BTreeSet<&str> = GithubVerb::NAMES
        .iter()
        .filter(|verb| !matches!(verb, GithubVerb::Job | GithubVerb::Finish))
        .map(|verb| verb.as_str())
        .collect();
    assert_eq!(rows.len(), 24);
    assert_eq!(covered, wire_verbs);
}

#[test]
fn github_request_give_back_keeps_each_senders_key_order() {
    let rows = [
        // `github finish --kind build --until 1700000000`
        (
            give_back(
                Some("build"),
                "finish",
                "runner-lost",
                Some(Some(1_700_000_000)),
                GiveBackOrder::Argv { until_first: false },
            ),
            r#"{"caller":"finish","outcome":"runner-lost","kind":"build","until":1700000000,"verb":"give-back"}"#,
        ),
        // `github finish --until 1700000000 --class cancelled --kind build`
        (
            give_back(
                Some("build"),
                "finish",
                "cancelled",
                Some(Some(1_700_000_000)),
                GiveBackOrder::Argv { until_first: true },
            ),
            r#"{"caller":"finish","outcome":"cancelled","until":1700000000,"kind":"build","verb":"give-back"}"#,
        ),
        // `github finish`
        (
            give_back(
                None,
                "finish",
                "runner-lost",
                None,
                GiveBackOrder::Argv { until_first: false },
            ),
            r#"{"caller":"finish","outcome":"runner-lost","verb":"give-back"}"#,
        ),
        // A job's give-back with a pause.
        (
            give_back(
                Some("build"),
                "end",
                "halted",
                Some(Some(1_700_000_000)),
                GiveBackOrder::Job,
            ),
            r#"{"kind":"build","caller":"end","outcome":"halted","until":1700000000,"verb":"give-back"}"#,
        ),
        // A job's give-back with no pause.
        (
            give_back(
                Some("build"),
                "start",
                "deferred",
                Some(None),
                GiveBackOrder::Job,
            ),
            r#"{"kind":"build","caller":"start","outcome":"deferred","until":null,"verb":"give-back"}"#,
        ),
        // A job's `mark_end` with no pause: it names `until`, null.
        (
            give_back(
                Some("build"),
                "mark-end",
                "job-time-limit",
                Some(None),
                GiveBackOrder::Job,
            ),
            r#"{"kind":"build","caller":"mark-end","outcome":"job-time-limit","until":null,"verb":"give-back"}"#,
        ),
    ];
    for (request, wire) in &rows {
        assert_eq!(request.payload().to_string(), *wire);
        let parsed: GithubRequest = serde_json::from_str(wire).unwrap();
        assert_eq!(&parsed, request, "{wire}");
        let GithubRequest::GiveBack { order, until, .. } = parsed else {
            panic!("{wire} is not a give-back");
        };
        assert_eq!(order, GiveBackOrder::Job);
        let GithubRequest::GiveBack { until: sent, .. } = request else {
            unreachable!();
        };
        assert_eq!(until, *sent, "{wire}");
    }
}

#[test]
fn github_request_without_actor_is_the_command_line() {
    let release: GithubRequest = serde_json::from_str(r#"{"task":"t1","verb":"release"}"#).unwrap();
    assert_eq!(
        release,
        GithubRequest::Release {
            actor: Actor::CommandLine,
            reason: None,
            task: text("t1"),
        }
    );
    let clear: GithubRequest =
        serde_json::from_str(r#"{"reason":"done","verb":"clear-pause"}"#).unwrap();
    assert_eq!(
        clear,
        GithubRequest::ClearPause {
            actor: Actor::CommandLine,
            reason: Some(text("done")),
        }
    );
}

#[test]
fn github_request_verb_is_its_tag_and_names_round_trip() {
    for (request, _) in wire_rows() {
        assert_eq!(
            request.payload()["verb"].as_str(),
            Some(request.verb().as_str())
        );
    }
    let names: BTreeSet<&str> = GithubVerb::NAMES.iter().map(|verb| verb.as_str()).collect();
    assert_eq!(names.len(), 26);
    for verb in GithubVerb::NAMES {
        assert_eq!(GithubVerb::parse(verb.as_str()), Some(verb));
    }
    for absent in ["set-up", "regenerate", "switch", "generate-files", ""] {
        assert_eq!(GithubVerb::parse(absent), None, "{absent}");
    }
}

#[test]
fn github_request_listed_verbs_are_the_words_verbs() {
    // Today's `VERBS` of the `github` word, copied: the crate that holds it depends on this one.
    let verbs = [
        "requirements",
        "status",
        "dispatch",
        "job",
        "finish",
        "prepare",
        "verify-job",
        "branch",
        "cache-key",
        "warm",
        "cache-budget",
        "cache-prune",
        "cache-place",
        "cache-fit",
        "release",
        "clear-pause",
    ];
    let listed: Vec<&str> = GithubVerb::LISTED
        .iter()
        .map(|verb| verb.as_str())
        .collect();
    assert_eq!(listed, verbs);
    assert!(!GithubVerb::LISTED.contains(&GithubVerb::Evidence));
}

#[test]
fn github_request_answer_timeout_by_verb() {
    assert_eq!(BRANCH_ANSWER_TIMEOUT, Duration::from_secs(390 * 60));
    for (request, _) in wire_rows() {
        let expected = match request.verb() {
            GithubVerb::Branch | GithubVerb::VerifyJob | GithubVerb::Preflight => {
                BRANCH_ANSWER_TIMEOUT
            }
            GithubVerb::GiveBack
            | GithubVerb::Prepare
            | GithubVerb::Dispatch
            | GithubVerb::Warm
            | GithubVerb::CacheKey
            | GithubVerb::CacheBudget
            | GithubVerb::CachePrune
            | GithubVerb::CachePlace
            | GithubVerb::CacheFit
            | GithubVerb::EvidenceWrite
            | GithubVerb::Firing
            | GithubVerb::Release
            | GithubVerb::ClearPause => SLOW_ANSWER_TIMEOUT,
            _ => ANSWER_TIMEOUT,
        };
        assert_eq!(request.answer_timeout(), expected, "{request:?}");
    }
    assert_eq!(GithubRequest::Prepare.answer_timeout(), SLOW_ANSWER_TIMEOUT);
    assert_eq!(
        GithubRequest::Preflight.answer_timeout(),
        BRANCH_ANSWER_TIMEOUT
    );
    assert_eq!(
        GithubRequest::Status { json: false }.answer_timeout(),
        ANSWER_TIMEOUT
    );
}

#[test]
fn github_route_decodes_each_wire_row() {
    for (request, _) in wire_rows() {
        let payload = request.payload();
        let route = GithubRoute::decode(&payload).unwrap();
        assert_eq!(route.verb, RoutedVerb::Known(request.verb()), "{request:?}");
        assert_eq!(route.name(), request.verb().as_str());
        match &request {
            GithubRequest::Requirements { json } | GithubRequest::Status { json } => {
                assert_eq!(route.json, *json);
            }
            GithubRequest::Dispatch { report } => assert_eq!(route.report, *report),
            GithubRequest::VerifyJob { nonce } => {
                assert_eq!(route.require_nonce().as_deref(), Ok(nonce.as_str()));
            }
            GithubRequest::CacheKey { profile }
            | GithubRequest::CacheBudget { profile }
            | GithubRequest::CachePrune { profile }
            | GithubRequest::CachePlace { profile }
            | GithubRequest::CacheFit { profile }
            | GithubRequest::Warm { profile } => {
                assert_eq!(
                    route.require_profile(request.verb()).as_deref(),
                    Ok(profile.as_str())
                );
            }
            GithubRequest::RunLive { run } => {
                assert_eq!(route.require_run().as_deref(), Ok(run.as_str()));
            }
            _ => {}
        }
    }
}

#[test]
fn github_route_unknown_verb_carries_its_name() {
    let route = GithubRoute::decode(&serde_json::json!({ "verb": "mystery" })).unwrap();
    assert_eq!(route.verb, RoutedVerb::Unknown("mystery".to_string()));
    assert_eq!(route.name(), "mystery");
    assert!(!route.json && !route.report);
}

#[test]
fn github_route_defaults_flags_and_drops_non_string_fields() {
    let route = GithubRoute::decode(&serde_json::json!({
        "verb": "status", "json": "yes", "report": 1, "nonce": 3, "profile": null, "run": true
    }))
    .unwrap();
    assert!(!route.json && !route.report);
    assert_eq!(route.require_nonce(), Err(GithubRefusal::NoNonce));
    assert_eq!(route.require_run(), Err(GithubRefusal::NoRun));
    assert!(route.require_profile(GithubVerb::Warm).is_err());
}

#[test]
fn github_refusal_no_verb_text() {
    for payload in [serde_json::json!({}), serde_json::json!({ "verb": 4 })] {
        let refusal = GithubRoute::decode(&payload).unwrap_err();
        assert_eq!(refusal.to_string(), "the github command names no verb");
    }
}

#[test]
fn github_refusal_no_nonce_text() {
    let route = GithubRoute::decode(&serde_json::json!({ "verb": "verify-job" })).unwrap();
    assert_eq!(
        route.require_nonce().unwrap_err().to_string(),
        "github verify-job names no nonce"
    );
}

#[test]
fn github_refusal_no_profile_text_names_the_verb() {
    let route = GithubRoute::decode(&serde_json::json!({ "verb": "cache-fit" })).unwrap();
    for verb in [
        GithubVerb::CacheKey,
        GithubVerb::CacheBudget,
        GithubVerb::CachePrune,
        GithubVerb::CachePlace,
        GithubVerb::CacheFit,
        GithubVerb::Warm,
    ] {
        assert_eq!(
            route.require_profile(verb).unwrap_err().to_string(),
            format!("github {} names no profile", verb.as_str())
        );
    }
}

#[test]
fn github_refusal_no_run_text() {
    let route = GithubRoute::decode(&serde_json::json!({ "verb": "run-live" })).unwrap();
    assert_eq!(
        route.require_run().unwrap_err().to_string(),
        "github run-live names no run"
    );
}

use std::collections::BTreeMap;

use bongos_project_profile_model::format::Variable;
use bongos_project_repo_model::DeclaredRepository;
use bongos_project_repo_model::authority::RecordKey;
use serde_json::json;

use crate::fan::*;
use crate::note::HostedRun;
use crate::{HostedSettings, Tokens};

fn fixture(run: &str, head: &str, items: Vec<serde_json::Value>) -> FanRequest {
    let count = items.len();
    FanRequest {
        run: run.to_string(),
        attempt: 1,
        workflow: "ship".to_string(),
        layer: "project".to_string(),
        definition_commit: "d".repeat(40),
        fan: "tests".to_string(),
        node: "run-suite".to_string(),
        head: head.to_string(),
        repository: "app".to_string(),
        label: "ubuntu-24.04".to_string(),
        created_at: 1_700_000_000,
        branch_list: branch_list(&items),
        items,
        inputs: BTreeMap::from([("task".to_string(), json!({"title": "x", "none": null}))]),
        upstream: BTreeMap::from([("plan".to_string(), json!(["a", 1, null]))]),
        indexes: vec![IndexState::Requested; count],
        driver: HostedRun {
            run_id: "4242".to_string(),
            attempt: 1,
            url: "https://example.invalid/runs/4242".to_string(),
        },
        rounds: Vec::new(),
        started_by: String::new(),
    }
}

fn three() -> FanRequest {
    fixture(
        "run-one",
        &"a".repeat(40),
        vec![json!("x"), json!("y"), json!({"z": 3})],
    )
}

fn result(req: &FanRequest, index: u32) -> FanResult {
    FanResult {
        request: req.id(),
        index,
        round: 1,
        result: Some(json!({"passed": true, "notes": null})),
        unavailable: None,
        branch_ref: Some(branch_ref(&req.id(), index, 1)),
        branch_sha: Some("b".repeat(40)),
        cost_usd: 0.25,
        elapsed_ms: 1200,
        failure: None,
    }
}

#[test]
fn fan_id_changes_with_each_input_and_holds_none_of_their_text() {
    let base = request_id("run-alpha", 1, "fan-gamma", "node-delta", "head-omega");
    assert!(is_request_id(&base), "{base}");
    assert_eq!(base.len(), 21);
    for text in [
        "run-alpha",
        "fan-gamma",
        "node-delta",
        "head-omega",
        "alpha",
        "gamma",
    ] {
        assert!(!base.contains(text), "{base} holds {text}");
    }
    let others = [
        request_id("run-beta", 1, "fan-gamma", "node-delta", "head-omega"),
        request_id("run-alpha", 2, "fan-gamma", "node-delta", "head-omega"),
        request_id("run-alpha", 1, "fan-other", "node-delta", "head-omega"),
        request_id("run-alpha", 1, "fan-gamma", "node-other", "head-omega"),
        request_id("run-alpha", 1, "fan-gamma", "node-delta", "head-other"),
    ];
    for other in &others {
        assert_ne!(*other, base);
    }
    // The encoding is unambiguous: moving text between fields changes the id.
    assert_ne!(
        request_id("ab", 1, "c", "n", "h"),
        request_id("a", 1, "bc", "n", "h")
    );
    assert_eq!(
        base,
        request_id("run-alpha", 1, "fan-gamma", "node-delta", "head-omega")
    );
}

#[test]
fn fan_branch_list_follows_the_items_and_their_order() {
    let a = branch_list(&[json!("x"), json!("y")]);
    assert_eq!(a, branch_list(&[json!("x"), json!("y")]));
    assert_ne!(a, branch_list(&[json!("y"), json!("x")]));
    assert_ne!(a, branch_list(&[json!("xy")]));
    assert_ne!(branch_list(&[]), branch_list(&[json!("")]));
}

#[test]
fn fan_names_of_refs_and_records() {
    let id = three().id();
    assert_eq!(ref_prefix(&id), format!("refs/bongos/fan/{id}/"));
    assert_eq!(head_ref(&id), format!("refs/bongos/fan/{id}/head"));
    assert_eq!(
        branch_ref(&id, 3, 2),
        format!("refs/bongos/fan/{id}/branch-3-r2")
    );
    assert!(branch_ref(&id, 0, 1).starts_with(&ref_prefix(&id)));
    assert_eq!(request_record(&id), RecordKey::Hosted(format!("fan-{id}")));
    assert_eq!(
        result_record(&id, 7),
        RecordKey::Hosted(format!("fan-{id}-7"))
    );
    assert!(request_record(&id).validated().is_ok());
    assert!(result_record(&id, 7).validated().is_ok());
    assert_eq!(
        parse_record_name(&format!("fan-{id}")),
        Some(FanRecordName::Request(id.clone()))
    );
    assert_eq!(
        parse_record_name(&format!("fan-{id}-12")),
        Some(FanRecordName::Result {
            request: id.clone(),
            index: 12
        })
    );
    assert_eq!(parse_record_name(&format!("fan-{id}-07")), None);
    assert_eq!(parse_record_name("fan-short"), None);
    assert_eq!(parse_record_name("pass"), None);
    assert_eq!(FAN_FILE, "bongos-fan.yml");
}

#[test]
fn fan_absent_request_is_written_and_same_one_adopted() {
    let new = three();
    assert_eq!(
        request(None, new.clone()),
        Ok(Requested::Write(new.clone()))
    );

    let stored = mark_dispatched(&new, &[0, 1], 1, 10).unwrap();
    assert_eq!(
        request(Some(&stored), new),
        Ok(Requested::Adopted(stored.clone())),
        "the record read is adopted unchanged"
    );
}

#[test]
fn fan_request_with_another_head_or_branch_list_is_refused() {
    let stored = three();
    let id = stored.id();

    let mut other_head = three();
    other_head.head = "c".repeat(40);
    let refused = request(Some(&stored), other_head).unwrap_err();
    assert!(refused.0.contains("head"), "{refused}");

    let other_list = fixture(
        "run-one",
        &"a".repeat(40),
        vec![json!("x"), json!("w"), json!(1)],
    );
    let refused = request(Some(&stored), other_list).unwrap_err();
    assert_eq!(
        refused.0,
        format!("request {id} exists with another branch_list")
    );

    let mut other_attempt = three();
    other_attempt.attempt = 2;
    assert!(
        request(Some(&stored), other_attempt)
            .unwrap_err()
            .0
            .contains("attempt")
    );

    let mut tampered = three();
    tampered.branch_list = "0".repeat(64);
    assert!(request(None, tampered).is_err());
}

#[test]
fn fan_mark_dispatched_from_local_or_canceled_is_refused() {
    let req = three();
    let local = take_local(&req, 1).unwrap();
    let refused = mark_dispatched(&local, &[1], 1, 10).unwrap_err();
    assert!(refused.0.contains("it is local"), "{refused}");
    // Nothing of a refused round is applied, not even its other indexes.
    assert!(mark_dispatched(&local, &[0, 1], 1, 10).is_err());

    let canceled = cancel_all(&req);
    assert!(canceled.indexes.iter().all(|s| *s == IndexState::Canceled));
    assert!(
        mark_dispatched(&canceled, &[0], 1, 10)
            .unwrap_err()
            .0
            .contains("canceled")
    );

    let dispatched = mark_dispatched(&req, &[0], 1, 10).unwrap();
    assert!(mark_dispatched(&dispatched, &[0], 2, 20).is_err());
    assert!(
        mark_dispatched(&dispatched, &[1], 1, 20).is_err(),
        "round 1 is used"
    );
    assert!(mark_dispatched(&req, &[], 1, 10).is_err());
    assert!(mark_dispatched(&req, &[3], 1, 10).is_err());
    assert!(mark_dispatched(&req, &[2, 2], 1, 10).is_err());
}

#[test]
fn fan_transitions_follow_their_states() {
    let req = three();
    let first = mark_dispatched(&req, &[0, 2], 1, 10).unwrap();
    assert_eq!(
        first.indexes,
        vec![
            IndexState::Dispatched(1),
            IndexState::Requested,
            IndexState::Dispatched(1)
        ]
    );
    assert_eq!(
        first.rounds,
        vec![Round {
            round: 1,
            indexes: vec![0, 2],
            dispatched_at: 10
        }]
    );
    assert!(
        retry(&first, 1).is_err(),
        "only a dispatched index is retried"
    );
    let again = retry(&first, 2).unwrap();
    assert_eq!(again.indexes[2], IndexState::Retry);
    let second = mark_dispatched(&again, &[1, 2], 2, 20).unwrap();
    assert_eq!(second.indexes[2], IndexState::Dispatched(2));
    assert_eq!(second.rounds.len(), 2);

    let local = take_local(&second, 0).unwrap();
    assert_eq!(local.indexes[0], IndexState::Local);
    assert!(take_local(&local, 0).is_err());
    let ended = cancel_all(&local);
    assert_eq!(
        ended.indexes,
        vec![
            IndexState::Local,
            IndexState::Canceled,
            IndexState::Canceled
        ]
    );
    assert!(take_local(&ended, 1).is_err());
}

/// A record at one ref: a swap lands only at the version it was computed from.
struct Versioned {
    version: u32,
    body: String,
}

impl Versioned {
    fn swap(&mut self, read: u32, body: String) -> bool {
        if self.version != read {
            return false;
        }
        self.version += 1;
        self.body = body;
        true
    }
}

#[test]
fn fan_take_local_and_mark_dispatched_of_one_index_cannot_both_apply() {
    let mut stored = Versioned {
        version: 1,
        body: three().to_toml_string(),
    };
    let read = stored.version;
    let seen = FanRequest::parse(&stored.body).unwrap();
    let local = take_local(&seen, 1).unwrap();
    let dispatched = mark_dispatched(&seen, &[1], 1, 10).unwrap();

    assert!(stored.swap(read, local.to_toml_string()));
    assert!(
        !stored.swap(read, dispatched.to_toml_string()),
        "the second swap fails on the version"
    );
    // Computed again from the record now stored, the dispatch is refused.
    let now = FanRequest::parse(&stored.body).unwrap();
    assert_eq!(now.indexes[1], IndexState::Local);
    assert!(mark_dispatched(&now, &[1], 1, 10).is_err());

    // The other order: once dispatched, taking it local is still allowed (the starting job
    // takes back a job it gave up on), but a later round cannot dispatch it again.
    let taken = take_local(&dispatched, 1).unwrap();
    assert!(mark_dispatched(&taken, &[1], 2, 20).is_err());
}

#[test]
fn fan_request_and_results_round_trip_through_toml() {
    let req = mark_dispatched(&three(), &[0, 1], 1, 10).unwrap();
    let req = retry(&req, 1).unwrap();
    let req = take_local(&req, 2).unwrap();
    let body = req.to_toml_string();
    assert!(!body.is_empty());
    assert_eq!(FanRequest::parse(&body), Ok(req.clone()));

    let done = result(&req, 0);
    assert_eq!(FanResult::parse(&done.to_toml_string()), Ok(done));

    let failed = FanResult {
        result: None,
        failure: Some(Failure {
            reason: "command-failed".to_string(),
            detail: "exit 2".to_string(),
        }),
        branch_ref: None,
        branch_sha: None,
        ..result(&req, 1)
    };
    let body = failed.to_toml_string();
    assert!(!body.contains("result ="), "{body}");
    assert_eq!(FanResult::parse(&body), Ok(failed));

    let unavailable = FanResult {
        result: None,
        unavailable: Some("a profile variable cannot be bound".to_string()),
        ..result(&req, 2)
    };
    assert_eq!(
        FanResult::parse(&unavailable.to_toml_string()),
        Ok(unavailable)
    );
    assert!(FanRequest::parse("run = 3\n").is_err());
    assert!(FanResult::parse("").is_err());
}

#[test]
fn fan_live_jobs_counts_dispatched_indexes_without_a_result() {
    assert_eq!(live_jobs(std::iter::empty()), 0, "no record: nothing live");

    // Four dispatched, one local, one canceled-before-running request.
    let a = mark_dispatched(&three(), &[0, 1, 2], 1, 10).unwrap();
    let a_results = vec![result(&a, 0)];
    let b = fixture(
        "run-two",
        &"e".repeat(40),
        vec![json!(1), json!(2), json!(3)],
    );
    let b = mark_dispatched(&b, &[0, 1], 1, 10).unwrap();
    let b = take_local(&b, 2).unwrap();
    let c = cancel_all(
        &mark_dispatched(&fixture("run-three", "h", vec![json!(1)]), &[0], 1, 10).unwrap(),
    );
    // A result of another request does not count for this one.
    let b_results = vec![result(&a, 1)];
    let none: Vec<FanResult> = Vec::new();

    let records = [
        (&a, a_results.as_slice()),
        (&b, b_results.as_slice()),
        (&c, none.as_slice()),
    ];
    assert_eq!(live_jobs(records), 2 + 2);

    let b_done = vec![result(&b, 0), result(&b, 1)];
    assert_eq!(
        live_jobs([(&a, a_results.as_slice()), (&b, b_done.as_slice())]),
        2
    );
}

#[test]
fn fan_mismatch_names_the_first_differing_field() {
    let req = three();
    let id = req.id();
    let list = req.branch_list.clone();
    let commit = req.definition_commit.clone();
    assert_eq!(mismatch(&req, &req.head, &list, &commit), None);
    assert_eq!(
        mismatch(&req, "other", &list, "other"),
        Some(format!("request {id} mismatch: head"))
    );
    assert_eq!(
        mismatch(&req, &req.head, "other", &commit),
        Some(format!("request {id} mismatch: branch_list"))
    );
    assert_eq!(
        mismatch(&req, &req.head, &list, "other"),
        Some(format!("request {id} mismatch: definition_commit"))
    );
}

fn variable(name: &str, secret: Option<&str>) -> Variable {
    Variable {
        scope: "all".to_string(),
        name: name.to_string(),
        secret: secret.map(str::to_string),
        value: secret.is_none().then(|| "1".to_string()),
        ..Variable::default()
    }
}

fn repository(name: &str, token: &str, read_token: Option<&str>) -> DeclaredRepository {
    DeclaredRepository {
        name: name.to_string(),
        url: format!("https://example.invalid/{name}"),
        default_branch: None,
        setup_command: None,
        merge_method: "squash".to_string(),
        merge_is_ship: false,
        deployments: false,
        branch_template: None,
        token: Some(token.to_string()),
        read_token: read_token.map(str::to_string),
    }
}

#[test]
fn fan_branch_dropped_drops_repository_and_engine_only_tokens() {
    let settings = HostedSettings {
        tokens: Tokens {
            project: Some("PROJECT_TOKEN".into()),
            project_repository: Some("PROJECT_REPOSITORY".into()),
            actions: Some("ACTIONS_TOKEN".into()),
            wake: Some("WAKE_TOKEN".into()),
            agent: Some("AGENT_TOKEN".into()),
        },
        ..HostedSettings::default()
    };
    let repositories = [repository("app", "APP_TOKEN", Some("APP_READ"))];
    let variables = [
        variable("GH_TOKEN", Some("APP_TOKEN")),
        variable("READ", Some("APP_READ")),
        variable("PROJECT", Some("PROJECT_TOKEN")),
        variable("WAKE", Some("WAKE_TOKEN")),
        variable("ACTIONS", Some("ACTIONS_TOKEN")),
        variable("AGENT", Some("AGENT_TOKEN")),
        variable("NPM_TOKEN", Some("NPM_TOKEN")),
        variable("CI", None),
    ];
    let split = branch_dropped(&settings, &repositories, &variables);
    let names = |list: &[Variable]| list.iter().map(|v| v.name.clone()).collect::<Vec<_>>();
    assert_eq!(
        names(&split.dropped),
        ["GH_TOKEN", "READ", "PROJECT", "WAKE", "ACTIONS"]
    );
    assert_eq!(names(&split.kept), ["AGENT", "NPM_TOKEN", "CI"]);

    // The job's own token has no secret name, so nothing is dropped for it.
    let job = HostedSettings {
        tokens: Tokens {
            actions: Some(crate::JOB_TOKEN.into()),
            ..Tokens::default()
        },
        ..HostedSettings::default()
    };
    let split = branch_dropped(&job, &[], &[variable("JOB", Some("job"))]);
    assert!(split.dropped.is_empty());
    assert_eq!(split.kept.len(), 1);
}

#[test]
fn fan_branch_dropped_withholds_the_alert_token_only_with_alerts_on() {
    let variables = [
        variable("ALERTS", Some("ALERTS_TOKEN")),
        variable("NPM_TOKEN", Some("NPM_TOKEN")),
    ];
    let names = |list: &[Variable]| list.iter().map(|v| v.name.clone()).collect::<Vec<_>>();

    let on = HostedSettings {
        alerts: crate::Alerts::on_for_tests("owner/alerts"),
        ..HostedSettings::default()
    };
    let split = branch_dropped(&on, &[], &variables);
    assert_eq!(names(&split.dropped), ["ALERTS"]);
    assert_eq!(names(&split.kept), ["NPM_TOKEN"]);

    // Off, even with a token name left in the table, nothing is withheld for it.
    let mut off = on.clone();
    off.alerts.issue_repository = None;
    let split = branch_dropped(&off, &[], &variables);
    assert!(split.dropped.is_empty());
    assert_eq!(names(&split.kept), ["ALERTS", "NPM_TOKEN"]);
}

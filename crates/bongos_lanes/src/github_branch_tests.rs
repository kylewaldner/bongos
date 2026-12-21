use bongos_hosted_model::plan::PlanRepository;
use serde_json::json;

use super::*;

#[test]
fn the_payload_names_the_request_round_and_index() {
    let job =
        job_of(&json!({ "request": "f0123456789abcdef0123", "round": 2, "index": 7 })).unwrap();
    assert_eq!(
        job,
        BranchJob {
            request: "f0123456789abcdef0123".to_string(),
            round: 2,
            index: 7,
        }
    );
    for payload in [
        json!({ "round": 2, "index": 7 }),
        json!({ "request": "not-an-id", "round": 2, "index": 7 }),
        json!({ "request": "f0123456789abcdef0123", "index": 7 }),
        json!({ "request": "f0123456789abcdef0123", "round": 2, "index": -1 }),
    ] {
        assert!(job_of(&payload).is_err(), "{payload}");
    }
}

#[test]
fn the_declared_repositories_carry_the_plans_token_names() {
    let repository = |name: &str, token: &str, read_token: Option<&str>| PlanRepository {
        name: name.to_string(),
        url: format!("https://example.com/owner/{name}.git"),
        default_branch: None,
        merge_method: "squash".to_string(),
        merge_is_ship: false,
        deployments: false,
        token: token.to_string(),
        read_token: read_token.map(str::to_string),
        is_host: false,
    };
    let plan = HostedPlan {
        repositories: vec![
            repository("actions-host", "HOST_TOKEN", None),
            repository("app", "APP_TOKEN", Some("APP_READ_TOKEN")),
        ],
        ..HostedPlan::default()
    };
    let declared = declared(&plan);
    let tokens: Vec<(&str, Option<&str>, Option<&str>)> = declared
        .iter()
        .map(|repository| {
            (
                repository.name.as_str(),
                repository.token.as_deref(),
                repository.read_token.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        tokens,
        [
            ("actions-host", Some("HOST_TOKEN"), None),
            ("app", Some("APP_TOKEN"), Some("APP_READ_TOKEN")),
        ]
    );
}

#[test]
fn an_item_and_the_frozen_inputs_reach_the_node_as_a_run_gives_them() {
    assert_eq!(item_text(&json!("alpha")), "alpha");
    assert_eq!(item_text(&json!({ "name": "beta" })), r#"{"name":"beta"}"#);
    let request = FanRequest {
        inputs: [
            ("topic".to_string(), json!("login")),
            ("tags".to_string(), json!(["a", "b"])),
            ("fast".to_string(), json!(true)),
        ]
        .into_iter()
        .collect(),
        ..request()
    };
    let inputs = inputs_of(&request);
    let values: Vec<(&str, Option<InputValue>)> = inputs
        .iter()
        .map(|input| (input.name.as_str(), input.value.clone()))
        .collect();
    assert_eq!(
        values,
        [
            ("fast", Some(InputValue::Bool(true))),
            ("tags", Some(InputValue::List(vec!["a".into(), "b".into()]))),
            ("topic", Some(InputValue::Text("login".into()))),
        ]
    );
    assert!(
        inputs
            .iter()
            .all(|input| !input.missing && input.source == INPUT_SOURCE)
    );
}

fn request() -> FanRequest {
    let items = vec![json!("alpha")];
    FanRequest {
        run: "run-one".to_string(),
        attempt: 1,
        workflow: "ship".to_string(),
        layer: "project".to_string(),
        definition_commit: "d".repeat(40),
        fan: "tests".to_string(),
        node: "run-suite".to_string(),
        head: "a".repeat(40),
        repository: "app".to_string(),
        label: "ubuntu-24.04".to_string(),
        created_at: 1,
        branch_list: bongos_hosted_model::fan::branch_list(&items),
        indexes: vec![bongos_hosted_model::fan::IndexState::Requested; items.len()],
        items,
        inputs: BTreeMap::new(),
        upstream: BTreeMap::new(),
        driver: bongos_hosted_model::note::HostedRun {
            run_id: "4242".to_string(),
            attempt: 1,
            url: "https://example.invalid/runs/4242".to_string(),
        },
        rounds: Vec::new(),
    }
}

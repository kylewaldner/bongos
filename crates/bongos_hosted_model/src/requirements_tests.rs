use crate::plan::fixtures::{host_is_project, private_with_host};
use crate::plan::{HostedPlan, PlanSecret, SecretHome, SecretReceiver, SecretRole};
use crate::requirements::*;

fn summary(list: &[Requirement]) -> Vec<(Kind, String)> {
    list.iter().map(|r| (r.kind, r.name.clone())).collect()
}

fn find<'a>(list: &'a [Requirement], kind: Kind, name: &str) -> &'a Requirement {
    list.iter()
        .find(|r| r.kind == kind && r.name == name)
        .unwrap_or_else(|| panic!("no {kind:?} {name}: {:?}", summary(list)))
}

fn k(kind: Kind, name: &str) -> (Kind, String) {
    (kind, name.to_string())
}

#[test]
fn list_of_a_project_whose_host_is_the_project_repository() {
    let plan = host_is_project().build().unwrap();
    let list = requirements(&plan);
    let mut expected = vec![
        k(Kind::Repository, "app"),
        k(Kind::Token, "PROJECT_TOKEN"),
        k(Kind::Secret, "PROJECT_REPOSITORY"),
        k(Kind::Token, "AGENT_TOKEN"),
        k(Kind::Token, "APP_TOKEN"),
        k(Kind::Environment, TIMER_ENVIRONMENT),
        k(Kind::RunnerLabel, "ubuntu-24.04"),
        k(Kind::Cache, "ci/cargo"),
        k(Kind::Cap, "account_jobs"),
        k(Kind::Cap, "reserve_jobs"),
        k(Kind::Cap, "total"),
        k(Kind::Cap, "kind implement"),
        k(Kind::Switch, "dispatch"),
        k(Kind::Switch, "health_actions"),
        k(Kind::Switch, "two_lanes"),
        k(Kind::Switch, "stacking"),
        k(Kind::Switch, "cancel"),
        k(Kind::GateRule, "ship PR / merge"),
        k(Kind::MergeMethod, "app"),
        k(Kind::PinnedAction, "actions/cache/restore"),
        k(Kind::PinnedAction, "actions/cache/save"),
    ];
    let host = "the project repository";
    expected.extend([
        k(Kind::WorkflowHost, host),
        k(Kind::Repository, &format!("{host} visibility")),
        k(Kind::WorkflowHost, &format!("{host} billing")),
        k(Kind::WorkflowHost, &format!("{host} wait timer")),
        k(Kind::WorkflowFile, ".github/workflows/bongos-dispatch.yml"),
        k(Kind::WorkflowFile, ".github/workflows/bongos-timer.yml"),
        k(Kind::WorkflowFile, ".github/workflows/bongos-verify.yml"),
        k(
            Kind::WorkflowFile,
            ".github/workflows/bongos-lane-implement.yml",
        ),
        // The default `caps.fan_out` is above 0.
        k(Kind::WorkflowFile, ".github/workflows/bongos-fan.yml"),
        k(Kind::External, "required status checks"),
        k(Kind::External, "rulesets"),
        k(Kind::External, "allowed-actions policy"),
        k(Kind::External, "organization secrets"),
        k(Kind::Verify, "last verify"),
        k(Kind::ReleasePin, "0.4.7"),
    ]);
    assert_eq!(summary(&list), expected);
    assert_eq!(
        find(&list, Kind::ReleasePin, "0.4.7").purpose,
        "lanes run bongos release 0.4.7"
    );
    // The model alone checks nothing.
    assert!(
        list.iter()
            .all(|r| !matches!(r.presence, Presence::Present | Presence::Missing))
    );
}

#[test]
fn list_of_a_private_project_with_a_declared_host() {
    let plan = private_with_host().build().unwrap();
    let list = requirements(&plan);
    let host = "actions-host";
    let expected = vec![
        k(Kind::Repository, "actions-host"),
        k(Kind::Repository, "app"),
        k(Kind::Token, "PROJECT_TOKEN"),
        k(Kind::Secret, "PROJECT_REPOSITORY"),
        k(Kind::Token, "ACTIONS_TOKEN"),
        k(Kind::Token, "WAKE_TOKEN"),
        k(Kind::Token, "HOST_TOKEN"),
        k(Kind::Token, "APP_TOKEN"),
        k(Kind::Token, "APP_READ_TOKEN"),
        k(Kind::Secret, "DEPLOY_TOKEN"),
        k(Kind::Environment, TIMER_ENVIRONMENT),
        k(Kind::RunnerLabel, "ubuntu-24.04"),
        k(Kind::RunnerLabel, "ubuntu-latest"),
        k(Kind::Cache, "ci/npm"),
        k(Kind::Cap, "account_jobs"),
        k(Kind::Cap, "reserve_jobs"),
        k(Kind::Cap, "total"),
        k(Kind::Cap, "kind implement"),
        k(Kind::Cap, "kind finish"),
        k(Kind::Switch, "dispatch"),
        k(Kind::Switch, "health_actions"),
        k(Kind::Switch, "two_lanes"),
        k(Kind::Switch, "stacking"),
        k(Kind::Switch, "cancel"),
        k(Kind::GateRule, "ship PR / merge"),
        k(Kind::MergeMethod, "actions-host"),
        k(Kind::MergeMethod, "app"),
        k(Kind::PinnedAction, "actions/cache/restore"),
        k(Kind::WorkflowHost, host),
        k(Kind::Repository, &format!("{host} visibility")),
        k(Kind::WorkflowHost, &format!("{host} billing")),
        k(Kind::WorkflowHost, &format!("{host} wait timer")),
        k(Kind::WorkflowFile, ".github/workflows/bongos-dispatch.yml"),
        k(Kind::WorkflowFile, ".github/workflows/bongos-timer.yml"),
        k(Kind::WorkflowFile, ".github/workflows/bongos-verify.yml"),
        k(
            Kind::WorkflowFile,
            ".github/workflows/bongos-lane-implement.yml",
        ),
        k(
            Kind::WorkflowFile,
            ".github/workflows/bongos-lane-finish.yml",
        ),
        k(Kind::WorkflowFile, ".github/workflows/bongos-fan.yml"),
        k(Kind::WorkflowFile, WAKE_WORKFLOW_FILE),
        k(Kind::External, "required status checks"),
        k(Kind::External, "rulesets"),
        k(Kind::External, "allowed-actions policy"),
        k(Kind::External, "organization secrets"),
        k(Kind::Verify, "last verify"),
        k(Kind::ReleasePin, "newest release"),
    ];
    assert_eq!(summary(&list), expected);
    assert_eq!(
        find(&list, Kind::Cap, "kind finish").purpose,
        "at most 2 jobs of finish at once"
    );
}

#[test]
fn a_secret_lists_the_nodes_that_receive_it_and_its_scope() {
    let plan = private_with_host().build().unwrap();
    let list = requirements(&plan);
    let app = find(&list, Kind::Token, "APP_TOKEN");
    assert_eq!(app.nodes, ["implement as GH_TOKEN", "finish as GH_TOKEN"]);
    assert_eq!(
        app.scope,
        "contents and pull requests of app and nothing else"
    );
    assert_eq!(app.location, "Actions secrets of actions-host");
    let deploy = find(&list, Kind::Secret, "DEPLOY_TOKEN");
    assert_eq!(deploy.nodes, ["finish as DEPLOY_KEY"]);
    let wake = find(&list, Kind::Token, "WAKE_TOKEN");
    assert_eq!(wake.location, "Actions secrets of the project repository");
    assert!(wake.nodes.is_empty());
    assert!(wake.notes.iter().any(|n| n.contains("engine only")));
}

#[test]
fn a_moving_runner_label_is_listed_with_a_warning() {
    let plan = private_with_host().build().unwrap();
    let list = requirements(&plan);
    let latest = find(&list, Kind::RunnerLabel, "ubuntu-latest");
    assert!(
        latest
            .notes
            .iter()
            .any(|n| n.starts_with("warning:") && n.contains("-latest"))
    );
    let pinned = find(&list, Kind::RunnerLabel, "ubuntu-24.04");
    assert!(pinned.notes.is_empty());
}

#[test]
fn things_bongos_cannot_see_are_listed_for_a_hand_check() {
    let list = requirements(&host_is_project().build().unwrap());
    for name in [
        "required status checks",
        "rulesets",
        "allowed-actions policy",
        "organization secrets",
    ] {
        let r = find(&list, Kind::External, name);
        assert_eq!(r.presence, Presence::NotVisible);
        assert!(r.notes[0].starts_with("check by hand:"), "{r:?}");
    }
    assert!(render_text(&list).contains("[not visible to bongos] external rulesets"));
    assert!(matches!(
        find(&list, Kind::Verify, "last verify").presence,
        Presence::Unknown { .. }
    ));
}

#[test]
fn a_gate_rule_whose_hash_changed_asks_again() {
    let plan = host_is_project().build().unwrap();
    let mut list = requirements(&plan);
    let name = "ship PR / merge";
    mark_gate_rules(&mut list, |_, _| Some("9f2c".into()));
    assert_eq!(
        find(&list, Kind::GateRule, name).presence,
        Presence::Present
    );
    mark_gate_rules(&mut list, |workflow, layer| {
        assert_eq!((workflow, layer), ("ship PR", "shipped"));
        Some("0000".into())
    });
    assert_eq!(
        find(&list, Kind::GateRule, name).presence,
        Presence::AsksAgain
    );
    assert!(render_text(&list).contains("[asks again] gate rule ship PR / merge"));
    mark_gate_rules(&mut list, |_, _| None);
    assert_eq!(
        find(&list, Kind::GateRule, name).presence,
        Presence::AsksAgain
    );
}

#[test]
fn an_empty_plan_says_so_and_names_the_first_key() {
    let list = requirements(&HostedPlan::default());
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].kind, Kind::Hosted);
    assert_eq!(list[0].name, "no hosted declaration");
    assert!(list[0].notes[0].contains("first add runner = \"<runner label>\""));
    assert!(render_text(&list).contains("no hosted declaration"));
}

fn secret(name: &str, role: SecretRole, repository: Option<&str>, kind: &str) -> PlanSecret {
    PlanSecret {
        name: name.into(),
        role,
        purpose: format!("purpose of {}", repository.unwrap_or("agent")),
        scope: format!("scope of {}", repository.unwrap_or("agent")),
        repository: repository.map(str::to_string),
        home: SecretHome::Host,
        in_lane_env: true,
        engine_only: false,
        receivers: vec![SecretReceiver {
            kind: kind.into(),
            profile: "ci".into(),
            scope: "all".into(),
            variable: "GH_TOKEN".into(),
        }],
    }
}

#[test]
fn secrets_that_share_a_name_are_merged() {
    let mut plan = host_is_project().build().unwrap();
    plan.secrets = vec![
        secret(
            "SHARED",
            SecretRole::RepositoryToken,
            Some("app"),
            "implement",
        ),
        secret("SHARED", SecretRole::RepositoryToken, Some("lib"), "finish"),
        secret("SHARED", SecretRole::Agent, None, "implement"),
    ];
    let merged = merged_secrets(&plan);
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].repositories, ["app", "lib"]);
    assert_eq!(merged[0].role, SecretRole::RepositoryToken);
    let list = requirements(&plan);
    let shared: Vec<_> = list.iter().filter(|r| r.name == "SHARED").collect();
    assert_eq!(shared.len(), 1);
    assert_eq!(
        shared[0].nodes,
        ["implement as GH_TOKEN", "finish as GH_TOKEN"]
    );
    assert_eq!(
        shared[0].scope,
        "scope of app; scope of lib; scope of agent"
    );
    assert_eq!(
        shared[0].purpose,
        "purpose of app; purpose of lib; purpose of agent"
    );
}

#[test]
fn renders_carry_no_value_and_json_has_where() {
    let list = requirements(&private_with_host().build().unwrap());
    let json = render_json(&list);
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    let first = &parsed[0];
    assert_eq!(first["kind"], "repository");
    assert!(first.get("where").is_some() && first.get("location").is_none());
    assert_eq!(first["presence"]["state"], "not_checked");
    let text = render_text(&list);
    assert!(text.contains("[not checked] token APP_TOKEN"));
    assert!(text.contains("    where: Actions secrets of actions-host"));
}

#[test]
fn the_workflow_files_and_actions_listed_are_the_ones_the_generator_writes() {
    use crate::generate::{FileTarget, GenerateOptions, generate_checked};
    for plan in [
        host_is_project().build().unwrap(),
        private_with_host().build().unwrap(),
    ] {
        let generated = generate_checked(
            &plan,
            &GenerateOptions {
                definitions_commit: "0123456789abcdef0123456789abcdef01234567".into(),
            },
        )
        .unwrap();
        let list = requirements(&plan);
        let listed: Vec<&Requirement> = list
            .iter()
            .filter(|r| r.kind == Kind::WorkflowFile)
            .collect();
        let mut generated_paths: Vec<&str> = generated.iter().map(|f| f.path.as_str()).collect();
        let mut listed_paths: Vec<&str> = listed.iter().map(|r| r.name.as_str()).collect();
        generated_paths.sort();
        listed_paths.sort();
        assert_eq!(listed_paths, generated_paths);
        for file in &generated {
            let requirement = listed.iter().find(|r| r.name == file.path).unwrap();
            let in_project = matches!(file.target, FileTarget::ProjectRepository);
            assert_eq!(
                requirement.location == "the project repository" && plan.host.is_separate(),
                in_project,
                "{requirement:?}"
            );
        }
        // Every action a generated file uses is listed, and nothing else.
        let mut used: Vec<String> = Vec::new();
        for file in &generated {
            for line in file.content.lines() {
                if let Some(uses) = line.trim().trim_start_matches("- ").strip_prefix("uses:") {
                    let action = uses.trim().split('@').next().unwrap().to_string();
                    if !used.contains(&action) {
                        used.push(action);
                    }
                }
            }
        }
        used.sort();
        let mut pinned: Vec<String> = list
            .iter()
            .filter(|r| r.kind == Kind::PinnedAction)
            .map(|r| r.name.clone())
            .collect();
        pinned.sort();
        assert_eq!(pinned, used);
        assert!(!pinned.iter().any(|a| a == "actions/checkout"));
    }
}

use crate::plan::fixtures::{host_is_project, named_tokens, private_with_host};
use crate::plan::{HostedPlan, PlanSecret, SecretHome, SecretReceiver, SecretRole};
use crate::requirements::*;
use bongos_project_profile_model::scope::VariableScope;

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
        k(Kind::Cap, "fan_out"),
        k(Kind::Cap, "kind implement"),
        k(Kind::Fan, "fan.max_branches"),
        k(Kind::Fan, "fan.wait_minutes"),
        k(Kind::Fan, "fan.retries"),
        k(Kind::Fan, "fan.job_minutes"),
        k(Kind::Fan, "fan.poll_seconds"),
        k(Kind::Fan, "fan.cache"),
        k(Kind::FanSecret, "AGENT_TOKEN"),
        k(Kind::FanSecret, "APP_TOKEN"),
        k(Kind::FanSecret, "PROJECT_REPOSITORY"),
        k(Kind::FanSecret, "PROJECT_TOKEN"),
        k(Kind::FanSecret, "APP_TOKEN"),
        k(Kind::Fan, "dropped implement"),
        k(Kind::Switch, "dispatch"),
        k(Kind::Switch, "health_actions"),
        k(Kind::Switch, "two_lanes"),
        k(Kind::Switch, "stacking"),
        k(Kind::Switch, "cancel"),
        k(Kind::GateRule, "ship PR / merge"),
        k(Kind::MergeMethod, "app"),
        k(Kind::PinnedAction, "actions/cache/restore"),
        k(Kind::PinnedAction, "actions/cache/save"),
        k(Kind::PinnedAction, "actions/upload-artifact"),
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
        k(Kind::Cap, "fan_out"),
        k(Kind::Cap, "kind implement"),
        k(Kind::Cap, "kind finish"),
        k(Kind::Fan, "fan.max_branches"),
        k(Kind::Fan, "fan.wait_minutes"),
        k(Kind::Fan, "fan.retries"),
        k(Kind::Fan, "fan.job_minutes"),
        k(Kind::Fan, "fan.poll_seconds"),
        k(Kind::Fan, "fan.cache"),
        k(Kind::FanSecret, "APP_TOKEN"),
        k(Kind::FanSecret, "HOST_TOKEN"),
        k(Kind::FanSecret, "PROJECT_REPOSITORY"),
        k(Kind::FanSecret, "PROJECT_TOKEN"),
        k(Kind::FanSecret, "APP_TOKEN"),
        k(Kind::FanSecret, "HOST_TOKEN"),
        k(Kind::Fan, "dropped implement"),
        k(Kind::Fan, "dropped finish"),
        k(Kind::Switch, "dispatch"),
        k(Kind::Switch, "health_actions"),
        k(Kind::Switch, "two_lanes"),
        k(Kind::Switch, "stacking"),
        k(Kind::Switch, "cancel"),
        k(Kind::GateRule, "ship PR / merge"),
        k(Kind::MergeMethod, "actions-host"),
        k(Kind::MergeMethod, "app"),
        k(Kind::PinnedAction, "actions/cache/restore"),
        k(Kind::PinnedAction, "actions/upload-artifact"),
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
        "contents, pull requests and commit statuses of app; changing workflow files needs the workflows permission, which a project may leave out"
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
        token: None,
        home: SecretHome::Host,
        in_lane_env: true,
        engine_only: false,
        receivers: vec![SecretReceiver {
            kind: kind.into(),
            profile: "ci".into(),
            scope: VariableScope::All,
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
    let shared: Vec<_> = list
        .iter()
        .filter(|r| r.name == "SHARED" && r.kind == Kind::Token)
        .collect();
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

fn with_fan_out(fan_out: u32) -> HostedPlan {
    let mut plan = host_is_project().build().unwrap();
    plan.caps.fan_out = fan_out;
    plan
}

#[test]
fn a_fan_cap_lists_the_cap_the_settings_and_the_secrets_a_branch_job_holds() {
    let mut plan = with_fan_out(6);
    plan.fan.wait_minutes = 45;
    let list = requirements(&plan);

    let cap = find(&list, Kind::Cap, "fan_out");
    assert_eq!(
        cap.purpose,
        "at most 6 hosted branch jobs of fan-outs at once"
    );

    let wait = find(&list, Kind::Fan, "fan.wait_minutes");
    assert_eq!(wait.purpose, "wait_minutes = 45");
    assert_eq!(wait.location, "github.toml [fan] (set)");
    let retries = find(&list, Kind::Fan, "fan.retries");
    assert_eq!(retries.purpose, "retries = 1");
    assert_eq!(retries.location, "github.toml [fan] (default)");
    assert_eq!(
        find(&list, Kind::Fan, "fan.cache").purpose,
        "cache = restore"
    );

    // The branch job holds the project, repository and agent secrets, never a profile's.
    let branch: Vec<&str> = list
        .iter()
        .filter(|r| r.kind == Kind::FanSecret && r.nodes == ["fan branch job"])
        .map(|r| r.name.as_str())
        .collect();
    assert_eq!(
        branch,
        [
            "AGENT_TOKEN",
            "APP_TOKEN",
            "PROJECT_REPOSITORY",
            "PROJECT_TOKEN"
        ]
    );
    // The dispatcher holds the code repositories' tokens for the fan file.
    let dispatcher: Vec<&str> = list
        .iter()
        .filter(|r| r.kind == Kind::FanSecret && r.nodes == ["dispatcher"])
        .map(|r| r.name.as_str())
        .collect();
    assert_eq!(dispatcher, ["APP_TOKEN"]);
    // The fan file is listed with the workflow files.
    find(
        &list,
        Kind::WorkflowFile,
        ".github/workflows/bongos-fan.yml",
    );
    // The repository token a node variable binds is dropped from a branch job.
    let dropped = find(&list, Kind::Fan, "dropped implement");
    assert_eq!(dropped.purpose, "a branch job does not receive: GH_TOKEN");
    assert_eq!(dropped.nodes, ["implement"]);
}

#[test]
fn a_fan_setting_that_is_not_in_the_settings_file_is_marked_default() {
    let list = requirements(&with_fan_out(4));
    for key in [
        "max_branches",
        "wait_minutes",
        "retries",
        "job_minutes",
        "poll_seconds",
        "cache",
    ] {
        assert_eq!(
            find(&list, Kind::Fan, &format!("fan.{key}")).location,
            "github.toml [fan] (default)",
            "{key}"
        );
    }
}

#[test]
fn without_a_fan_cap_the_list_has_no_fan_rows() {
    let list = requirements(&with_fan_out(0));
    assert!(
        list.iter()
            .all(|r| !matches!(r.kind, Kind::Fan | Kind::FanSecret)),
        "{:?}",
        summary(&list)
    );
    assert!(
        !list
            .iter()
            .any(|r| r.kind == Kind::Cap && r.name == "fan_out")
    );
    assert!(
        !list
            .iter()
            .any(|r| r.kind == Kind::WorkflowFile && r.name.ends_with("bongos-fan.yml"))
    );
}

#[test]
fn the_fan_secret_rows_are_what_the_generator_puts_in_the_fan_workflow_env() {
    let plan = with_fan_out(4);
    let files = crate::generate::generate(
        &plan,
        &crate::generate::GenerateOptions {
            definitions_commit: "a".repeat(40),
        },
    );
    let fan = files
        .iter()
        .find(|file| file.path.ends_with("bongos-fan.yml"))
        .expect("a fan file");
    for name in plan.fan_branch_env_names() {
        assert!(
            fan.content
                .contains(&format!("{name}: ${{{{ secrets.{name} }}}}")),
            "{name}"
        );
    }
}

fn row(kind: Kind, name: &str, presence: Presence) -> Requirement {
    let mut list = requirements(&host_is_project().build().unwrap());
    let mut row = list.remove(0);
    row.kind = kind;
    row.name = name.to_string();
    row.presence = presence;
    row.notes.clear();
    row
}

#[test]
fn exit_class_fails_on_a_checked_item_that_is_missing_or_unknown() {
    let present = row(Kind::Secret, "A", Presence::Present);
    let missing = row(Kind::Secret, "B", Presence::Missing);
    let unknown = row(Kind::Secret, "C", Presence::unknown("offline"));
    assert_eq!(exit_class(std::slice::from_ref(&present)), ExitClass::Pass);
    assert_eq!(exit_class(&[present.clone(), missing]), ExitClass::Fail);
    assert_eq!(exit_class(&[present, unknown]), ExitClass::Fail);
}

#[test]
fn exit_class_ignores_the_items_to_check_by_hand() {
    let by_hand = row(Kind::External, "rulesets", Presence::NotVisible);
    let billing = row(
        Kind::WorkflowHost,
        "host billing",
        Presence::unknown("not visible"),
    );
    assert_eq!(
        exit_class(&[by_hand.clone(), billing.clone()]),
        ExitClass::Pass
    );
    let both = [by_hand, billing];
    let (checked, hand) = split(&both);
    assert!(checked.is_empty());
    assert_eq!(hand.len(), 2);
}

#[test]
fn a_project_with_no_hosted_lane_kind_passes() {
    let list = requirements(&HostedPlan::default());
    assert_eq!(exit_class(&list), ExitClass::Pass);
}

#[test]
fn render_grouped_puts_the_by_hand_items_under_their_heading() {
    let mut hand = row(Kind::External, "rulesets", Presence::NotVisible);
    hand.notes
        .push("the token cannot read rulesets (HTTP 403); check Settings".into());
    let list = vec![
        row(Kind::Secret, "A", Presence::Present),
        row(Kind::Secret, "B", Presence::Missing),
        hand,
    ];
    let text = render_grouped(&list);
    let heading = text.find("Check by hand\n").expect("the heading");
    assert!(text.find("[pass] secret A").unwrap() < heading);
    assert!(text.find("[fail: missing] secret B").unwrap() < heading);
    assert!(text[heading..].contains("external rulesets"));
    assert!(text[heading..].contains("(HTTP 403)"));
    assert!(!text[..heading].contains("rulesets"));
}

#[test]
fn job_budget_rows_name_the_source_of_each_derived_cap() {
    let fixture = host_is_project().with_hosted(
        "schema = 1\nrelease_source = \"https://example.com/o/r/releases\"\ntrigger_kind = \"implement\"\n[caps]\nhosted_jobs = 20\nreserve_jobs = 3\n[tokens]\nproject = \"PROJECT_TOKEN\"\nproject_repository = \"PROJECT_REPOSITORY\"\nactions = \"job\"\nagent = \"AGENT_TOKEN\"\n",
    );
    let plan = fixture.build_with_budget().unwrap();
    let list = requirements(&plan);
    let fan = find(&list, Kind::Cap, "fan_out");
    assert!(
        fan.purpose.contains("fan_out 8 (derived)"),
        "{}",
        fan.purpose
    );
    let reserve = find(&list, Kind::Cap, "reserve_jobs");
    assert!(reserve.purpose.contains("(written)"), "{}", reserve.purpose);
    let kind = find(&list, Kind::Cap, "kind implement");
    assert!(kind.purpose.contains("(derived)"), "{}", kind.purpose);
}

#[test]
fn keyed_cache_row_says_the_warm_job_writes_it_and_how_many_it_keeps() {
    use crate::plan::KeyedCache;
    let mut plan = host_is_project().build().unwrap();
    let keyed = |keep| KeyedCache {
        namespace: "bongos.ci.cargo.".into(),
        key_files: Vec::new(),
        key_files_in: vec!["crates".into()],
        restore: Vec::new(),
        writer: Some("warm".into()),
        keep,
        budget: Default::default(),
        key_toolchain: Vec::new(),
        max_bytes: None,
    };
    plan.caches[0].keyed = Some(keyed(Some(2)));
    let list = requirements(&plan);
    assert_eq!(
        find(&list, Kind::Cache, "ci/cargo").notes,
        ["written by the warm job, keeps 2"]
    );
    plan.caches[0].keyed = Some(keyed(None));
    let list = requirements(&plan);
    assert_eq!(
        find(&list, Kind::Cache, "ci/cargo").notes,
        [format!(
            "written by the warm job, keeps {}",
            crate::prune::DEFAULT_KEEP
        )]
    );
}

#[test]
fn list_holds_the_alert_token_only_with_alerts_on() {
    for (fixture, host) in [
        (host_is_project(), "the project repository"),
        (private_with_host(), "actions-host"),
    ] {
        let off = requirements(&fixture.build().unwrap());
        assert!(!off.iter().any(|r| r.name.contains("ALERTS_TOKEN")));
        let mut on = fixture;
        on.hosted.alerts = crate::Alerts::on_for_tests("owner/alerts");
        let list = requirements(&on.build().unwrap());

        let token = find(&list, Kind::Token, "ALERTS_TOKEN");
        assert_eq!(
            token.scope,
            "Issues: read and write on owner/alerts; nothing else; checked by the dispatcher, \
             see github status"
        );
        assert_eq!(token.location, format!("Actions secrets of {host}"));
        assert_eq!(token.presence, Presence::NotChecked);
        assert!(token.nodes.is_empty());
        assert!(
            token
                .notes
                .iter()
                .any(|n| n == "engine only: never bound to a node")
        );
        // It is the one row alerts add: no fan secret, no other row.
        let rest: Vec<Requirement> = list
            .iter()
            .filter(|r| r.name != "ALERTS_TOKEN")
            .cloned()
            .collect();
        assert_eq!(rest, off);
        assert_eq!(list.len(), off.len() + 1);
    }
}

const TOKEN_REPOSITORY: &str = r#"
title = "Named"
repositories = ["app"]
[code_repository.app]
url = "https://example.com/owner/app.git"
[code_repository.app.tokens.work]
secret = "APP_WORK_TOKEN"
purpose = "branches and review requests"
default = true
[code_repository.app.tokens.ship]
secret = "APP_SHIP_TOKEN"
purpose = "lands changes"
merges = true
"#;

const SHIP_GRANT: &str = r#"
[[token_grants]]
repository = "app"
token = "ship"
workflow = "ship PR"
layer = "shipped"
hash = "h1"
"#;

fn token_section(project: &str, bind: bool, current: &'static str) -> (TokenRequirements, String) {
    let fixture = named_tokens();
    let plan = fixture.build().unwrap();
    let profiles = if bind { fixture.profiles } else { Vec::new() };
    let project: bongos_work_model::ProjectFile = toml::from_str(project).unwrap();
    let section = token_requirements(&project, &profiles, &plan.kinds, |workflow, layer| {
        (workflow == "ship PR" && layer == "shipped").then(|| current.to_string())
    });
    let text = section.render();
    (section, text)
}

fn token_row<'a>(section: &'a TokenRequirements, name: &str) -> &'a TokenRow {
    section.tokens.iter().find(|row| row.name == name).unwrap()
}

#[test]
fn work_and_ship_list_with_their_scopes_and_holders() {
    let (section, text) = token_section(&format!("{TOKEN_REPOSITORY}{SHIP_GRANT}"), true, "h1");
    let ship = token_row(&section, "ship");
    let work = token_row(&section, "work");
    assert_eq!(
        work.scope,
        "push non-main branches and open pull requests of app"
    );
    assert_eq!(
        ship.scope,
        "merge pull requests of app, this repository only"
    );
    assert_eq!(work.holders, vec!["every workflow".to_string()]);
    assert_eq!(ship.holders, vec!["ship PR (shipped): current".to_string()]);
    assert_eq!(ship.kinds, vec!["finish".to_string()]);
    assert!(text.contains("holders: every workflow"));
    assert!(text.contains("Protect `main`: require a pull request"));
    assert!(section.warnings.is_empty());
}

#[test]
fn a_stale_grant_prints_the_current_hash() {
    let (section, text) = token_section(&format!("{TOKEN_REPOSITORY}{SHIP_GRANT}"), true, "h2");
    assert_eq!(
        token_row(&section, "ship").holders,
        vec!["ship PR (shipped): stale, current hash h2".to_string()]
    );
    assert!(text.contains("stale, current hash h2"));
}

#[test]
fn a_repository_no_profile_binds_says_your_own_sign_in() {
    let (section, text) = token_section(TOKEN_REPOSITORY, false, "h1");
    assert!(section.tokens.iter().all(|row| row.kinds.is_empty()));
    assert_eq!(text.matches(OWN_SIGN_IN).count(), 2);
}

#[test]
fn a_repository_with_tokens_and_no_ship_prints_the_warning() {
    let project = r#"
title = "Named"
repositories = ["app"]
[code_repository.app]
url = "https://example.com/owner/app.git"
[code_repository.app.tokens.work]
secret = "APP_WORK_TOKEN"
purpose = "branches and review requests"
default = true
"#;
    let (section, text) = token_section(project, true, "h1");
    assert_eq!(section.warnings.len(), 1);
    assert!(text.contains("warning: code_repository.app: "));
    assert!(text.contains("token ship"));
}

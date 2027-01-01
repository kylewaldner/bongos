use std::sync::Arc;

use bongos_core::time::FakeClock;
use bongos_forge::{
    ActionsPermissions, BranchRule, CallOptions, EnvironmentInfo, FakeForge, FileContent,
    ForgeError, RepoInfo, RepoRef, SelectedActions, Token, WorkflowInfo, WorkflowState,
};
use bongos_hosted_model::plan::HostedPlan;
use bongos_hosted_model::plan::fixtures::private_with_host;
use bongos_hosted_model::requirements::{
    ExitClass, Kind, Presence, Requirement, exit_class, render_grouped, split,
};

use crate::requirements::PresenceOptions;
use crate::requirements_api::{ApiLimits, BILLING_REASON, WORKFLOWS_ENABLED, checked_list};

const SENTINEL: &str = "sentinel-token-3b9d1f";
const LIMITS: ApiLimits = ApiLimits {
    attempts: 3,
    timeout_seconds: 0,
};

const ALL_SECRETS: &[&str] = &[
    "PROJECT_TOKEN",
    "PROJECT_REPOSITORY",
    "ACTIONS_TOKEN",
    "WAKE_TOKEN",
    "HOST_TOKEN",
    "APP_TOKEN",
    "APP_READ_TOKEN",
    "DEPLOY_TOKEN",
];

/// The names of the rows the API fills.
const API_ROWS: &[&str] = &[
    "bongos-timer",
    "actions-host wait timer",
    "actions-host billing",
    "required status checks",
    "rulesets",
    "allowed-actions policy",
    "organization secrets",
    WORKFLOWS_ENABLED,
];

fn plan() -> HostedPlan {
    private_with_host().build().unwrap()
}

fn options(token: Option<&str>) -> PresenceOptions {
    PresenceOptions {
        call: token.map_or_else(CallOptions::default, |t| {
            CallOptions::with_token(Token::new(t))
        }),
        project_repository: RepoRef::parse("owner/project"),
        ..PresenceOptions::default()
    }
}

fn repo_info(visibility: &str) -> RepoInfo {
    RepoInfo {
        default_branch: "main".into(),
        visibility: visibility.into(),
        private: visibility != "public",
        allow_merge_commit: true,
        allow_squash_merge: true,
        allow_rebase_merge: true,
    }
}

/// A private host whose every read answers well.
pub(crate) fn healthy() -> Arc<FakeForge> {
    let forge = FakeForge::new();
    forge.default_secret_names(Ok(ALL_SECRETS.iter().map(|s| s.to_string()).collect()));
    forge.default_repo_view(Ok(repo_info("private")));
    forge.default_file_view(Ok(FileContent {
        text: "name: lane".into(),
        sha: "abc".into(),
    }));
    forge.default_workflow_view(Ok(WorkflowInfo {
        id: 1,
        path: ".github/workflows/lane.yml".into(),
        state: WorkflowState::Enabled,
    }));
    forge.set_environment_view(EnvironmentInfo {
        exists: true,
        wait_timer: Some(5),
    });
    forge.set_branch_required_checks(vec!["ci".into()]);
    forge.set_branch_rules(Vec::new());
    forge.set_actions_permissions(ActionsPermissions {
        enabled: true,
        allowed_actions: Some("all".into()),
    });
    forge.set_selected_actions(SelectedActions {
        github_owned_allowed: false,
        verified_allowed: false,
        patterns_allowed: Vec::new(),
    });
    forge.set_organization_secret_names(Vec::new());
    forge
}

fn list_of(forge: &FakeForge) -> Vec<Requirement> {
    let clock = FakeClock::new();
    checked_list(&plan(), forge, &options(None), LIMITS, &clock)
}

fn row<'a>(list: &'a [Requirement], name: &str) -> &'a Requirement {
    list.iter()
        .find(|r| r.name == name && r.kind != Kind::Repository)
        .unwrap_or_else(|| panic!("no row {name}"))
}

fn api_rows(list: &[Requirement]) -> Vec<Requirement> {
    list.iter()
        .filter(|r| API_ROWS.contains(&r.name.as_str()))
        .cloned()
        .collect()
}

#[test]
fn every_row_the_api_can_tell_passes_on_a_healthy_host() {
    let list = list_of(&healthy());
    for name in API_ROWS {
        let presence = &row(&list, name).presence;
        if name.ends_with("billing") {
            assert_eq!(presence, &Presence::NotVisible, "{name}");
        } else {
            assert_eq!(presence, &Presence::Present, "{name}");
        }
    }
    assert_eq!(exit_class(&api_rows(&list)), ExitClass::Pass);
}

#[test]
fn billing_is_always_by_hand_with_its_reason_and_is_never_asked() {
    let forge = healthy();
    let list = list_of(&forge);
    let billing = row(&list, "actions-host billing");
    assert_eq!(billing.presence, Presence::NotVisible);
    assert!(billing.notes.iter().any(|n| n == BILLING_REASON));
    let (_, by_hand) = split(&list);
    assert!(by_hand.iter().any(|r| r.name == "actions-host billing"));
    // A public host does not change it.
    forge.default_repo_view(Ok(repo_info("public")));
    let list = list_of(&forge);
    assert_eq!(
        row(&list, "actions-host billing").presence,
        Presence::NotVisible
    );
}

#[test]
fn a_forbidden_read_leaves_the_item_not_visible_with_the_reason() {
    type Break = fn(&FakeForge);
    let cases: [(&str, Break, &str); 6] = [
        (
            "bongos-timer",
            |f| f.default_environment_view(Err(ForgeError::Forbidden)),
            "the token cannot read the environment (HTTP 403); check Settings, Environments of owner/actions-host",
        ),
        (
            "required status checks",
            |f| f.default_branch_required_checks(Err(ForgeError::Forbidden)),
            "the token cannot read the branch protection of owner/app (HTTP 403); check Settings, Branches of owner/app (protection needs administration read)",
        ),
        (
            "rulesets",
            |f| f.default_branch_rules(Err(ForgeError::Forbidden)),
            "the token cannot read the rulesets of owner/app (HTTP 403); check Settings, Rules of owner/app",
        ),
        (
            WORKFLOWS_ENABLED,
            |f| f.default_actions_permissions(Err(ForgeError::Forbidden)),
            "the token cannot read the Actions permissions (HTTP 403); check Settings, Actions, General of owner/actions-host",
        ),
        (
            "allowed-actions policy",
            |f| f.default_actions_permissions(Err(ForgeError::Forbidden)),
            "the token cannot read the Actions permissions (HTTP 403); check Settings, Actions, General of owner/actions-host",
        ),
        (
            "organization secrets",
            |f| f.default_organization_secret_names(Err(ForgeError::Forbidden)),
            "the token cannot read the organization secrets of owner/actions-host (HTTP 403); check Settings, Secrets of the owner organization",
        ),
    ];
    for (name, make_forbidden, reason) in cases {
        let forge = healthy();
        make_forbidden(&forge);
        let list = list_of(&forge);
        let item = row(&list, name);
        assert_eq!(item.presence, Presence::NotVisible, "{name}");
        assert!(
            item.notes.iter().any(|n| n == reason),
            "{name}: {:?}",
            item.notes
        );
    }
    // Everything forbidden: all by hand, and nothing fails.
    let forge = healthy();
    forge.default_environment_view(Err(ForgeError::Forbidden));
    forge.default_branch_required_checks(Err(ForgeError::Forbidden));
    forge.default_branch_rules(Err(ForgeError::Forbidden));
    forge.default_actions_permissions(Err(ForgeError::Forbidden));
    forge.default_organization_secret_names(Err(ForgeError::Forbidden));
    let list = list_of(&forge);
    let rows = api_rows(&list);
    assert!(
        rows.iter().all(|r| r.presence == Presence::NotVisible),
        "{rows:?}"
    );
    assert_eq!(exit_class(&rows), ExitClass::Pass);
}

#[test]
fn a_requirement_the_api_finds_unmet_is_missing() {
    type Break = fn(&FakeForge);
    let cases: [(&str, Break); 6] = [
        ("bongos-timer", |f| {
            f.set_environment_view(EnvironmentInfo {
                exists: false,
                wait_timer: None,
            })
        }),
        ("bongos-timer", |f| {
            f.set_environment_view(EnvironmentInfo {
                exists: true,
                wait_timer: None,
            })
        }),
        (WORKFLOWS_ENABLED, |f| {
            f.set_actions_permissions(ActionsPermissions {
                enabled: false,
                allowed_actions: None,
            })
        }),
        ("allowed-actions policy", |f| {
            f.set_actions_permissions(ActionsPermissions {
                enabled: true,
                allowed_actions: Some("local_only".into()),
            })
        }),
        ("allowed-actions policy", |f| {
            f.set_actions_permissions(ActionsPermissions {
                enabled: true,
                allowed_actions: Some("selected".into()),
            })
        }),
        // A secret missing at the repository and at the organization.
        ("organization secrets", |f| {
            f.default_secret_names(Ok(vec!["PROJECT_TOKEN".into()]))
        }),
    ];
    for (name, make_unmet) in cases {
        let forge = healthy();
        make_unmet(&forge);
        let list = list_of(&forge);
        assert_eq!(row(&list, name).presence, Presence::Missing, "{name}");
        assert_eq!(exit_class(&api_rows(&list)), ExitClass::Fail, "{name}");
    }
}

fn rule(kind: &str) -> BranchRule {
    BranchRule {
        kind: kind.into(),
        ruleset_id: Some(7),
    }
}

#[test]
fn a_push_blocking_rule_is_by_hand_because_the_bypass_is_not_visible() {
    for kind in ["update", "non_fast_forward", "required_signatures"] {
        let forge = healthy();
        forge.set_branch_rules(vec![rule(kind)]);
        let list = list_of(&forge);
        let rulesets = row(&list, "rulesets");
        assert_eq!(rulesets.presence, Presence::NotVisible, "{kind}");
        assert!(
            rulesets
                .notes
                .iter()
                .any(|n| n.contains("cannot see whether the bot may bypass")
                    && n.contains("Settings, Rules of owner/app")),
            "{kind}: {:?}",
            rulesets.notes
        );
        assert_eq!(exit_class(&api_rows(&list)), ExitClass::Pass, "{kind}");
    }
    // Creating or deleting a branch does not stop a push to an existing one.
    let forge = healthy();
    forge.set_branch_rules(vec![rule("creation"), rule("deletion")]);
    let list = list_of(&forge);
    assert_eq!(row(&list, "rulesets").presence, Presence::Present);
}

#[test]
fn organization_secrets_are_read_per_repository_of_the_secret() {
    let all = || {
        ALL_SECRETS
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>()
    };
    // The calls go in slug order: the host (owner/actions-host), then owner/project.
    // A secret shared only with the host does not count for the project repository.
    let forge = healthy();
    forge.default_secret_names(Ok(Vec::new()));
    forge.push_organization_secret_names(Ok(all()));
    forge.push_organization_secret_names(Ok(Vec::new()));
    let list = list_of(&forge);
    assert_eq!(row(&list, "ACTIONS_TOKEN").presence, Presence::Present);
    assert_eq!(row(&list, "WAKE_TOKEN").presence, Presence::Missing);
    assert_eq!(
        row(&list, "organization secrets").presence,
        Presence::Missing
    );
    // And a secret shared only with the project repository does not count for the host.
    let forge = healthy();
    forge.default_secret_names(Ok(Vec::new()));
    forge.push_organization_secret_names(Ok(vec!["ACTIONS_TOKEN".into()]));
    forge.push_organization_secret_names(Ok(vec!["WAKE_TOKEN".into(), "HOST_TOKEN".into()]));
    let list = list_of(&forge);
    assert_eq!(row(&list, "ACTIONS_TOKEN").presence, Presence::Present);
    assert_eq!(row(&list, "WAKE_TOKEN").presence, Presence::Present);
    assert_eq!(row(&list, "HOST_TOKEN").presence, Presence::Missing);
}

#[test]
fn a_forbidden_organization_read_leaves_the_unset_secrets_not_visible() {
    let forge = healthy();
    forge.default_secret_names(Ok(vec!["PROJECT_TOKEN".into()]));
    forge.default_organization_secret_names(Err(ForgeError::Forbidden));
    let list = list_of(&forge);
    for name in ["ACTIONS_TOKEN", "WAKE_TOKEN"] {
        let secret = row(&list, name);
        assert_eq!(secret.presence, Presence::NotVisible, "{name}");
        assert!(
            secret.notes.iter().any(|n| n
                .starts_with("the token cannot read the organization secrets of owner/")
                && n.contains("(HTTP 403); check Settings, Secrets of the owner organization")),
            "{name}: {:?}",
            secret.notes
        );
    }
    assert_eq!(
        row(&list, "organization secrets").presence,
        Presence::NotVisible
    );
}

fn validation_failed() -> ForgeError {
    ForgeError::Other("gh: Validation Failed (HTTP 422)".into())
}

#[test]
fn a_user_owned_host_has_no_organization_secrets_and_is_not_a_failure() {
    let forge = healthy();
    forge.default_secret_names(Ok(vec!["PROJECT_TOKEN".into()]));
    forge.default_organization_secret_names(Err(validation_failed()));
    forge.default_owner_is_user(Ok(true));
    let list = list_of(&forge);
    assert_eq!(row(&list, "ACTIONS_TOKEN").presence, Presence::Missing);
    assert!(
        !matches!(
            row(&list, "organization secrets").presence,
            Presence::Unknown { .. } | Presence::NotVisible
        ),
        "{:?}",
        row(&list, "organization secrets").presence
    );
}

#[test]
fn an_organization_owned_host_with_the_same_error_still_fails() {
    let forge = healthy();
    forge.default_secret_names(Ok(vec!["PROJECT_TOKEN".into()]));
    forge.default_organization_secret_names(Err(validation_failed()));
    forge.default_owner_is_user(Ok(false));
    let list = list_of(&forge);
    assert!(
        matches!(
            row(&list, "organization secrets").presence,
            Presence::Unknown { .. }
        ),
        "{:?}",
        row(&list, "organization secrets").presence
    );
}

#[test]
fn a_forbidden_visibility_or_selected_actions_read_is_not_visible() {
    let forge = healthy();
    forge.default_repo_view(Err(ForgeError::Forbidden));
    let list = list_of(&forge);
    let timer = row(&list, "actions-host wait timer");
    assert_eq!(timer.presence, Presence::NotVisible);
    assert!(timer.notes.iter().any(|n| n
        == "the token cannot read the visibility of owner/actions-host (HTTP 403); check Settings of owner/actions-host"));

    let forge = healthy();
    forge.set_actions_permissions(ActionsPermissions {
        enabled: true,
        allowed_actions: Some("selected".into()),
    });
    forge.default_selected_actions(Err(ForgeError::Forbidden));
    let list = list_of(&forge);
    let policy = row(&list, "allowed-actions policy");
    assert_eq!(policy.presence, Presence::NotVisible);
    assert!(policy.notes.iter().any(|n| n
        == "the token cannot read the allowed actions (HTTP 403); check Settings, Actions, General of owner/actions-host"));
}

#[test]
fn selected_actions_pass_when_a_pattern_or_the_owner_allows_the_pinned_action() {
    for selected in [
        SelectedActions {
            github_owned_allowed: false,
            verified_allowed: false,
            patterns_allowed: vec!["actions/cache@*".into(), "actions/upload-artifact@*".into()],
        },
        SelectedActions {
            github_owned_allowed: true,
            verified_allowed: false,
            patterns_allowed: Vec::new(),
        },
    ] {
        let forge = healthy();
        forge.set_actions_permissions(ActionsPermissions {
            enabled: true,
            allowed_actions: Some("selected".into()),
        });
        forge.set_selected_actions(selected);
        let list = list_of(&forge);
        assert_eq!(
            row(&list, "allowed-actions policy").presence,
            Presence::Present
        );
    }
}

#[test]
fn the_wait_timer_is_allowed_by_a_public_host_or_a_timer_that_is_set() {
    let forge = healthy();
    let list = list_of(&forge);
    assert_eq!(
        row(&list, "actions-host wait timer").presence,
        Presence::Present
    );
    forge.set_environment_view(EnvironmentInfo {
        exists: true,
        wait_timer: None,
    });
    let list = list_of(&forge);
    let timer = row(&list, "actions-host wait timer");
    assert_eq!(timer.presence, Presence::NotVisible);
    assert!(timer.notes.iter().any(|n| n.contains("owner's plan")));
    forge.default_repo_view(Ok(repo_info("public")));
    let list = list_of(&forge);
    assert_eq!(
        row(&list, "actions-host wait timer").presence,
        Presence::Present
    );
}

#[test]
fn a_secret_set_at_organization_level_is_present() {
    let forge = healthy();
    forge.default_secret_names(Ok(vec!["PROJECT_TOKEN".into()]));
    forge.set_organization_secret_names(ALL_SECRETS.iter().map(|s| s.to_string()).collect());
    let list = list_of(&forge);
    assert_eq!(row(&list, "ACTIONS_TOKEN").presence, Presence::Present);
    assert_eq!(
        row(&list, "organization secrets").presence,
        Presence::Present
    );
}

#[test]
fn a_transient_error_is_retried_then_unknown_and_failing() {
    let forge = healthy();
    forge.default_environment_view(Err(ForgeError::Offline));
    let clock = FakeClock::new();
    let list = checked_list(&plan(), forge.as_ref(), &options(None), LIMITS, &clock);
    let environment = row(&list, "bongos-timer");
    assert!(matches!(environment.presence, Presence::Unknown { .. }));
    let calls = forge
        .calls()
        .iter()
        .filter(|c| c.method == "environment_view")
        .count();
    // One read for the environment and the wait timer, tried `attempts` times.
    assert_eq!(calls, LIMITS.attempts as usize);
    assert_eq!(clock.sleeps().len(), LIMITS.attempts as usize - 1);
    assert_eq!(exit_class(&api_rows(&list)), ExitClass::Fail);
}

#[test]
fn a_transient_error_that_recovers_on_retry_passes() {
    let forge = healthy();
    forge.push_branch_required_checks(Err(ForgeError::Offline));
    forge.push_branch_required_checks(Err(ForgeError::RateLimited { resets_at: None }));
    let list = list_of(&forge);
    assert_eq!(
        row(&list, "required status checks").presence,
        Presence::Present
    );
}

#[test]
fn every_call_offline_is_unknown_and_nothing_passes() {
    let forge = FakeForge::new();
    forge.default_repo_view(Err(ForgeError::Offline));
    forge.default_secret_names(Err(ForgeError::Offline));
    forge.default_file_view(Err(ForgeError::Offline));
    forge.default_environment_view(Err(ForgeError::Offline));
    forge.default_branch_required_checks(Err(ForgeError::Offline));
    forge.default_branch_rules(Err(ForgeError::Offline));
    forge.default_actions_permissions(Err(ForgeError::Offline));
    forge.default_organization_secret_names(Err(ForgeError::Offline));
    let list = list_of(&forge);
    for name in API_ROWS.iter().filter(|n| !n.ends_with("billing")) {
        assert!(
            matches!(row(&list, name).presence, Presence::Unknown { .. }),
            "{name}"
        );
    }
    assert_eq!(exit_class(&list), ExitClass::Fail);
}

#[test]
fn the_grouped_text_lists_what_to_check_by_hand_and_holds_no_token() {
    let forge = healthy();
    forge.default_branch_rules(Err(ForgeError::Forbidden));
    let clock = FakeClock::new();
    let list = checked_list(
        &plan(),
        forge.as_ref(),
        &options(Some(SENTINEL)),
        LIMITS,
        &clock,
    );
    let text = render_grouped(&list);
    let heading = text.find("Check by hand\n").expect("the heading");
    assert!(text[heading..].contains("external rulesets"));
    assert!(text[heading..].contains("(HTTP 403)"));
    assert!(text[heading..].contains("actions-host billing"));
    assert!(text[..heading].contains("[pass] "));
    assert!(!text.contains(SENTINEL));
    assert!(forge.calls().iter().all(|call| call.had_token));
    assert!(
        forge
            .calls()
            .iter()
            .all(|call| call.args.iter().all(|a| !a.contains(SENTINEL)))
    );
}

#[test]
fn with_no_hosted_lane_kind_nothing_is_required_and_nothing_is_asked() {
    let forge = FakeForge::new();
    let clock = FakeClock::new();
    let list = checked_list(
        &HostedPlan::default(),
        forge.as_ref(),
        &options(None),
        LIMITS,
        &clock,
    );
    assert!(forge.calls().is_empty());
    assert_eq!(exit_class(&list), ExitClass::Pass);
}

/// The private fixture's plan with alerts on: its alert token is a secret of the host.
fn alerts_plan() -> HostedPlan {
    let mut fixture = private_with_host();
    fixture.hosted.alerts = bongos_hosted_model::Alerts::on_for_tests("owner/alerts");
    fixture.build().unwrap()
}

fn alerts_list(forge: &FakeForge) -> Vec<Requirement> {
    let clock = FakeClock::new();
    checked_list(&alerts_plan(), forge, &options(None), LIMITS, &clock)
}

#[test]
fn the_alert_token_is_present_or_missing_by_its_name() {
    let with_alerts = || {
        ALL_SECRETS
            .iter()
            .chain(&["ALERTS_TOKEN"])
            .map(|s| s.to_string())
            .collect::<Vec<_>>()
    };
    // Listed by name among the host's secrets: present.
    let forge = healthy();
    forge.default_secret_names(Ok(with_alerts()));
    let list = alerts_list(&forge);
    let token = row(&list, "ALERTS_TOKEN");
    assert_eq!(token.kind, Kind::Token);
    assert_eq!(token.presence, Presence::Present);
    assert!(
        token
            .scope
            .starts_with("Issues: read and write on owner/alerts;")
    );

    // Not listed in the host or its organization: missing, and the check fails.
    let forge = healthy();
    let list = alerts_list(&forge);
    assert_eq!(row(&list, "ALERTS_TOKEN").presence, Presence::Missing);
    assert_eq!(exit_class(&list), ExitClass::Fail);

    // Set at organization level: present.
    let forge = healthy();
    forge.set_organization_secret_names(with_alerts());
    let list = alerts_list(&forge);
    assert_eq!(row(&list, "ALERTS_TOKEN").presence, Presence::Present);
}

#[test]
fn a_failing_secrets_listing_leaves_the_alert_token_unknown_and_failing() {
    let forge = healthy();
    forge.default_secret_names(Err(ForgeError::Offline));
    let list = alerts_list(&forge);
    let token = row(&list, "ALERTS_TOKEN");
    assert!(
        matches!(token.presence, Presence::Unknown { .. }),
        "{:?}",
        token.presence
    );
    assert_eq!(exit_class(&list), ExitClass::Fail);
}

#[test]
fn with_alerts_off_no_alert_token_is_required() {
    let list = list_of(&healthy());
    assert!(!list.iter().any(|r| r.name.contains("ALERTS_TOKEN")));
}

#[test]
fn a_default_branch_that_requires_no_check_is_noted_and_does_not_fail() {
    let forge = healthy();
    forge.set_branch_required_checks(Vec::new());
    let list = list_of(&forge);
    let checks = row(&list, "required status checks");
    assert_eq!(checks.presence, Presence::Present);
    assert!(
        checks
            .notes
            .iter()
            .any(|n| n.contains("requires no status check")),
        "{:?}",
        checks.notes
    );
    assert_eq!(exit_class(&api_rows(&list)), ExitClass::Pass);
}

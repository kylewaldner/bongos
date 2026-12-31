use std::collections::BTreeSet;
use std::sync::Arc;

use bongos_forge::{
    CallOptions, FakeForge, FileContent, ForgeError, RepoInfo, RepoRef, Token, WorkflowInfo,
    WorkflowState,
};
use bongos_hosted_model::plan::HostedPlan;
use bongos_hosted_model::plan::fixtures::{host_is_project, private_with_host};
use bongos_hosted_model::requirements::{Kind, Presence, Requirement, render_json, render_text};

use crate::requirements::{PresenceOptions, repo_ref_of_url, with_presence, with_presence_options};

const SENTINEL: &str = "sentinel-value-7d41c0e9";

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

/// A forge that answers every call the list makes with a healthy repository.
fn healthy(visibility: &str, secrets: &[&str]) -> Arc<FakeForge> {
    let forge = FakeForge::new();
    forge.default_secret_names(Ok(secrets.iter().map(|s| s.to_string()).collect()));
    forge.default_repo_view(Ok(repo_info(visibility)));
    forge.default_file_view(Ok(FileContent {
        text: "name: lane".into(),
        sha: "abc".into(),
    }));
    forge.default_workflow_view(Ok(WorkflowInfo {
        id: 1,
        path: ".github/workflows/bongos-lane-implement.yml".into(),
        state: WorkflowState::Enabled,
    }));
    forge
}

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

fn options() -> PresenceOptions {
    PresenceOptions {
        project_repository: RepoRef::parse("owner/project"),
        ..PresenceOptions::default()
    }
}

fn private_plan() -> HostedPlan {
    private_with_host().build().unwrap()
}

fn find<'a>(list: &'a [Requirement], kind: Kind, name: &str) -> &'a Requirement {
    list.iter()
        .find(|r| r.kind == kind && r.name == name)
        .unwrap_or_else(|| panic!("no {kind:?} {name}"))
}

fn reason(requirement: &Requirement) -> &str {
    match &requirement.presence {
        Presence::Unknown { reason } => reason,
        other => panic!("{} is {other:?}, not unknown", requirement.name),
    }
}

const CHECKED: &[Kind] = &[
    Kind::Token,
    Kind::Secret,
    Kind::FanSecret,
    Kind::Repository,
    Kind::MergeMethod,
    Kind::WorkflowHost,
    Kind::WorkflowFile,
];

#[test]
fn everything_present_on_a_healthy_forge() {
    let plan = private_plan();
    let forge = healthy("public", ALL_SECRETS);
    let list = with_presence_options(&plan, forge.as_ref(), &options());
    for requirement in list.iter().filter(|r| CHECKED.contains(&r.kind)) {
        assert_eq!(requirement.presence, Presence::Present, "{requirement:?}");
    }
    assert_eq!(
        find(&list, Kind::Repository, "actions-host visibility").notes,
        ["owner/actions-host is public"]
    );
}

#[test]
fn a_missing_secret_names_the_repository_to_add_it_to() {
    let plan = private_plan();
    let forge = healthy("public", &["PROJECT_TOKEN"]);
    let mut opts = options();
    opts.user_owners = BTreeSet::from(["owner".to_string()]);
    let list = with_presence_options(&plan, forge.as_ref(), &opts);
    let app = find(&list, Kind::Token, "APP_TOKEN");
    assert_eq!(app.presence, Presence::Missing);
    assert_eq!(app.notes, ["add it to owner/actions-host"]);
    let wake = find(&list, Kind::Token, "WAKE_TOKEN");
    assert_eq!(wake.presence, Presence::Missing);
    assert!(wake.notes.iter().any(|n| n == "add it to owner/project"));
    assert_eq!(
        find(&list, Kind::Token, "PROJECT_TOKEN").presence,
        Presence::Present
    );
}

#[test]
fn a_secret_that_may_be_organization_level_is_unknown_never_missing() {
    let plan = private_plan();
    let forge = healthy("public", &[]);
    let list = with_presence_options(&plan, forge.as_ref(), &options());
    let app = find(&list, Kind::Token, "APP_TOKEN");
    assert!(reason(app).contains("organization level"));
    assert!(app.notes.iter().any(|n| n.contains("owner/actions-host")));
    assert!(
        list.iter()
            .all(|r| !matches!(r.kind, Kind::Token | Kind::Secret)
                || r.presence != Presence::Missing)
    );
}

#[test]
fn an_offline_forge_gives_unknown_with_the_error_never_present() {
    let plan = private_plan();
    let forge = FakeForge::new();
    forge.default_secret_names(Err(ForgeError::Offline));
    forge.default_repo_view(Err(ForgeError::Offline));
    forge.default_file_view(Err(ForgeError::Offline));
    forge.default_workflow_view(Err(ForgeError::Offline));
    let list = with_presence_options(&plan, forge.as_ref(), &options());
    for requirement in list.iter().filter(|r| CHECKED.contains(&r.kind)) {
        assert_eq!(reason(requirement), "offline", "{requirement:?}");
    }
    // An unscripted fake errors too, and the list still builds.
    let list = with_presence(&plan, FakeForge::new().as_ref());
    assert!(list.iter().all(|r| r.presence != Presence::Present));
}

fn failing(call: &str, error: &str) -> Arc<FakeForge> {
    let forge = healthy("public", ALL_SECRETS);
    let error = ForgeError::Other(error.to_string());
    match call {
        "secret_names" => forge.default_secret_names(Err(error)),
        "repo_view" => forge.default_repo_view(Err(error)),
        "workflow_view" => forge.default_workflow_view(Err(error)),
        "file_view" => forge.default_file_view(Err(error)),
        other => panic!("{other}"),
    }
    forge
}

#[test]
fn each_failing_call_gives_unknown_with_its_text() {
    let plan = private_plan();
    for (call, kind, name) in [
        ("secret_names", Kind::Token, "APP_TOKEN"),
        ("repo_view", Kind::Repository, "app"),
        ("repo_view", Kind::MergeMethod, "app"),
        (
            "workflow_view",
            Kind::WorkflowFile,
            ".github/workflows/bongos-lane-implement.yml",
        ),
        (
            "file_view",
            Kind::WorkflowFile,
            ".github/workflows/bongos-lane-implement.yml",
        ),
    ] {
        let text = format!("{call} exploded");
        let forge = failing(call, &text);
        let list = with_presence_options(&plan, forge.as_ref(), &options());
        assert_eq!(reason(find(&list, kind, name)), text, "{call}");
    }
}

fn disabled_forge() -> Arc<FakeForge> {
    let forge = healthy("public", ALL_SECRETS);
    forge.default_workflow_view(Ok(WorkflowInfo {
        id: 1,
        path: "p".into(),
        state: WorkflowState::Disabled,
    }));
    forge
}

const SWITCHED_FILES: [&str; 2] = [
    ".github/workflows/bongos-dispatch.yml",
    ".github/workflows/bongos-timer.yml",
];

#[test]
fn the_dispatcher_and_timer_disabled_while_dispatch_is_off_are_present() {
    let mut plan = private_plan();
    plan.switches.dispatch = false;
    let forge = disabled_forge();
    let list = with_presence_options(&plan, forge.as_ref(), &options());
    for name in SWITCHED_FILES {
        let file = find(&list, Kind::WorkflowFile, name);
        assert_eq!(file.presence, Presence::Present, "{name}");
        assert_eq!(file.notes, ["present, disabled until dispatch is on"]);
    }
    let other = find(
        &list,
        Kind::WorkflowFile,
        ".github/workflows/bongos-lane-implement.yml",
    );
    assert_eq!(other.presence, Presence::Missing);
}

#[test]
fn the_dispatcher_and_timer_disabled_while_dispatch_is_on_are_missing() {
    let mut plan = private_plan();
    plan.switches.dispatch = true;
    let forge = disabled_forge();
    let list = with_presence_options(&plan, forge.as_ref(), &options());
    for name in SWITCHED_FILES {
        let file = find(&list, Kind::WorkflowFile, name);
        assert_eq!(file.presence, Presence::Missing, "{name}");
        assert_eq!(file.notes, ["enable it in owner/actions-host"]);
    }
}

#[test]
fn the_dispatcher_absent_while_dispatch_is_off_is_missing() {
    let mut plan = private_plan();
    plan.switches.dispatch = false;
    let forge = disabled_forge();
    forge.default_file_view(Err(ForgeError::NotFound));
    let list = with_presence_options(&plan, forge.as_ref(), &options());
    let file = find(&list, Kind::WorkflowFile, SWITCHED_FILES[0]);
    assert_eq!(file.presence, Presence::Missing);
}

#[test]
fn a_file_missing_from_the_default_branch_and_a_disabled_workflow_are_missing() {
    let plan = private_plan();
    let forge = healthy("public", ALL_SECRETS);
    forge.default_file_view(Err(ForgeError::NotFound));
    let list = with_presence_options(&plan, forge.as_ref(), &options());
    let file = find(
        &list,
        Kind::WorkflowFile,
        ".github/workflows/bongos-lane-implement.yml",
    );
    assert_eq!(file.presence, Presence::Missing);

    let forge = healthy("public", ALL_SECRETS);
    forge.default_workflow_view(Ok(WorkflowInfo {
        id: 1,
        path: "p".into(),
        state: WorkflowState::Disabled,
    }));
    let list = with_presence_options(&plan, forge.as_ref(), &options());
    let file = find(
        &list,
        Kind::WorkflowFile,
        ".github/workflows/bongos-lane-implement.yml",
    );
    assert_eq!(file.presence, Presence::Missing);
    assert_eq!(file.notes, ["enable it in owner/actions-host"]);
}

#[test]
fn a_private_host_has_unknown_billing_and_a_blocked_merge_method_is_missing() {
    let plan = private_plan();
    let forge = healthy("private", ALL_SECRETS);
    let mut info = repo_info("private");
    info.allow_rebase_merge = false;
    forge.default_repo_view(Ok(info));
    let list = with_presence_options(&plan, forge.as_ref(), &options());
    assert!(reason(find(&list, Kind::WorkflowHost, "actions-host billing")).contains("billed"));
    assert!(
        reason(find(&list, Kind::WorkflowHost, "actions-host wait timer")).contains("paid plan")
    );
    assert_eq!(
        find(&list, Kind::MergeMethod, "app").presence,
        Presence::Missing
    );
}

#[test]
fn the_project_repository_host_needs_its_slug() {
    let plan = host_is_project().build().unwrap();
    let forge = healthy("public", ALL_SECRETS);
    let list = with_presence(&plan, forge.as_ref());
    let token = find(&list, Kind::Token, "PROJECT_TOKEN");
    assert!(reason(token).contains("not known"));
    let list = with_presence_options(&plan, forge.as_ref(), &options());
    assert_eq!(
        find(&list, Kind::Token, "PROJECT_TOKEN").presence,
        Presence::Present
    );
}

#[test]
fn an_empty_plan_asks_the_forge_nothing() {
    let forge = FakeForge::new();
    let list = with_presence(&HostedPlan::default(), forge.as_ref());
    assert_eq!(list.len(), 1);
    assert!(forge.calls().is_empty());
}

#[test]
fn no_secret_value_reaches_the_list() {
    let plan = private_plan();
    let forge = healthy("public", ALL_SECRETS);
    // The sentinel is both the token every call reads with and the text of every file the forge
    // returns, so the checks handle it; none of it may reach the list.
    forge.default_file_view(Ok(FileContent {
        text: format!("name: lane\n# {SENTINEL}\n"),
        sha: SENTINEL.into(),
    }));
    let mut opts = options();
    opts.call = CallOptions::with_token(Token::new(SENTINEL));
    let list = with_presence_options(&plan, forge.as_ref(), &opts);
    let calls = forge.calls();
    assert!(
        calls
            .iter()
            .any(|call| call.method == "file_view" && call.had_token),
        "the checks must read a file with the token: {calls:?}"
    );
    let file = find(
        &list,
        Kind::WorkflowFile,
        ".github/workflows/bongos-lane-implement.yml",
    );
    assert_eq!(file.presence, Presence::Present);
    let rendered = format!(
        "{}{}{:?}{:?}",
        render_text(&list),
        render_json(&list),
        list,
        calls
    );
    assert!(!rendered.contains(SENTINEL));
}

#[test]
fn repository_slugs_come_from_clone_urls() {
    let slug = |url| repo_ref_of_url(url).map(|r| r.to_string());
    assert_eq!(
        slug("https://example.com/owner/app.git").as_deref(),
        Some("owner/app")
    );
    assert_eq!(
        slug("git@example.com:owner/app.git").as_deref(),
        Some("owner/app")
    );
    assert_eq!(
        slug("https://example.com/owner/app/").as_deref(),
        Some("owner/app")
    );
    assert_eq!(slug("app"), None);
}

#[test]
fn an_owner_the_forge_calls_a_person_makes_a_secret_missing() {
    let plan = private_plan();
    let forge = healthy("public", &["PROJECT_TOKEN"]);
    forge.default_owner_is_user(Ok(true));
    let list = with_presence_options(&plan, forge.as_ref(), &options());
    assert_eq!(
        find(&list, Kind::Token, "APP_TOKEN").presence,
        Presence::Missing
    );
    // Asked once per owner, however many secrets it misses.
    let asked = forge
        .calls()
        .iter()
        .filter(|call| call.method == "owner_is_user")
        .count();
    assert_eq!(asked, 1);
}

#[test]
fn an_organization_or_an_unanswered_owner_keeps_a_secret_unknown() {
    let plan = private_plan();
    for answer in [Ok(false), Err(bongos_forge::ForgeError::Offline)] {
        let forge = healthy("public", &["PROJECT_TOKEN"]);
        forge.default_owner_is_user(answer);
        let list = with_presence_options(&plan, forge.as_ref(), &options());
        let app = find(&list, Kind::Token, "APP_TOKEN");
        assert!(reason(app).contains("organization level"), "{app:?}");
    }
}

#[test]
fn a_fan_secret_that_is_not_set_is_marked_missing() {
    let plan = private_plan();
    let forge = healthy("public", &["PROJECT_TOKEN", "PROJECT_REPOSITORY"]);
    let mut opts = options();
    opts.user_owners = BTreeSet::from(["owner".to_string()]);
    let list = with_presence_options(&plan, forge.as_ref(), &opts);
    let fan_secret = |name: &str, node: &str| {
        list.iter()
            .find(|r| r.kind == Kind::FanSecret && r.name == name && r.nodes == [node])
            .unwrap_or_else(|| panic!("no fan secret {name} on {node}"))
    };
    assert_eq!(
        fan_secret("APP_TOKEN", "fan branch job").presence,
        Presence::Missing
    );
    assert_eq!(
        fan_secret("APP_TOKEN", "dispatcher").presence,
        Presence::Missing
    );
    assert_eq!(
        fan_secret("PROJECT_TOKEN", "fan branch job").presence,
        Presence::Present
    );
}

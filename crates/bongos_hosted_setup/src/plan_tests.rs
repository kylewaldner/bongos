use std::sync::Mutex;
use std::time::Duration;

use bongos_approvals_model::ProofMethod;
use bongos_forge::{CallOptions, FakeForge, FileContent, ForgeError, RepoInfo, RepoRef};
use bongos_hosted::github_words::AUTHORITY_REFUSAL;
use bongos_hosted::requirements_api::ApiLimits;
use bongos_hosted::retry::Clock;
use bongos_hosted::scrub::SECRET;
use bongos_hosted::set_up::{SetUpInput, propose};
use bongos_hosted::setup_listing::listing;
use bongos_hosted_model::generate::GenerateOptions;
use bongos_hosted_model::plan::fixtures::host_is_project;

use crate::plan::{
    PlanOutput, PlanRefusal, PlanRequest, PlanVerb, attach_verify_line, compute_plan,
};

const PROJECT: &str = "owner/project";
const TOKEN: &str = "ghp_Zx9SECRETvalue0123456789";

/// A clock that never moves and never waits.
struct FakeClock(Mutex<Duration>);

impl Clock for FakeClock {
    fn now(&self) -> Duration {
        *self.0.lock().unwrap()
    }

    fn sleep(&self, duration: Duration) {
        *self.0.lock().unwrap() += duration;
    }
}

fn clock() -> FakeClock {
    FakeClock(Mutex::new(Duration::ZERO))
}

fn input(local_authority: bool) -> SetUpInput {
    SetUpInput {
        local_authority,
        plan: host_is_project().build(),
        options: GenerateOptions {
            definitions_commit: "0123456789abcdef0123456789abcdef01234567".into(),
        },
        call: CallOptions::default(),
        project_repository: RepoRef::parse(PROJECT),
    }
}

fn repo_info() -> RepoInfo {
    RepoInfo {
        default_branch: "main".into(),
        visibility: "private".into(),
        private: true,
        allow_merge_commit: false,
        allow_squash_merge: true,
        allow_rebase_merge: false,
    }
}

fn forge() -> std::sync::Arc<FakeForge> {
    let forge = FakeForge::new();
    forge.default_repo_view(Ok(repo_info()));
    forge.default_file_view(Err(ForgeError::NotFound));
    forge.default_secret_names(Ok(vec![]));
    forge
}

fn plan_with(
    verb: PlanVerb,
    input: &SetUpInput,
    forge: &FakeForge,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<PlanOutput, PlanRefusal> {
    compute_plan(&PlanRequest {
        verb,
        project_id: "project-1",
        nonce: "nonce-1",
        method: ProofMethod::Keyring,
        input,
        forge,
        clock: &clock(),
        limits: ApiLimits::default(),
        list_workflows: &|_| Ok(Vec::new()),
        env,
    })
}

fn plan(input: &SetUpInput, forge: &FakeForge) -> Result<PlanOutput, PlanRefusal> {
    plan_with(PlanVerb::SetUp, input, forge, &|_| None)
}

#[test]
fn plan_writes_nothing() {
    let forge = forge();
    for verb in [PlanVerb::SetUp, PlanVerb::Regenerate] {
        plan_with(verb, &input(false), &forge, &|_| None).expect("a plan");
    }

    let mutating = [
        "pr_open",
        "environment_put",
        "workflow_disable",
        "workflow_enable",
    ];
    assert!(
        forge
            .calls()
            .iter()
            .all(|call| !mutating.contains(&call.method)),
        "{:?}",
        forge.calls()
    );
}

#[test]
fn listing_equals_the_windows() {
    let forge = forge();
    let input = input(false);
    let output = plan(&input, &forge).expect("a plan");

    let proposal = propose(&input).unwrap();
    let window = listing(&proposal, &*forge, &input.call);
    assert_eq!(output.listing, window);
    let lines: Vec<String> = output.document["listing"]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line.as_str().unwrap().to_string())
        .collect();
    assert_eq!(lines, window.lines());
}

#[test]
fn local_authority_refuses_with_the_hand_over_text() {
    let forge = forge();
    let refusal = plan(&input(true), &forge).expect_err("a refusal");
    assert!(refusal.is_local_authority());
    assert_eq!(refusal.to_string(), AUTHORITY_REFUSAL);
    assert!(refusal.to_string().contains("hand over"));
}

#[test]
fn the_statement_changes_with_the_before_state() {
    let first = plan(&input(false), &forge()).expect("a plan");

    let changed = forge();
    changed.default_file_view(Ok(FileContent {
        text: "name: something else\n".into(),
        sha: "s".into(),
    }));
    let second = plan(&input(false), &changed).expect("a plan");

    assert_eq!(first.statement.plan_digest, second.statement.plan_digest);
    assert_ne!(
        first.statement.before_digest,
        second.statement.before_digest
    );
    assert_ne!(first.statement, second.statement);
    assert_ne!(
        first.document["statement"]["signing_bytes_hex"],
        second.document["statement"]["signing_bytes_hex"]
    );
}

#[test]
fn the_output_is_scrubbed() {
    let forge = forge();
    forge.default_actions_permissions(Err(ForgeError::Other(format!(
        "denied for the token {TOKEN}"
    ))));
    forge.default_selected_actions(Err(ForgeError::Other(format!("denied for {TOKEN}"))));
    let env = |name: &str| (name == "APP_TOKEN").then(|| TOKEN.to_string());
    let input = input(false);
    let output = plan_with(PlanVerb::SetUp, &input, &forge, &env).expect("a plan");

    let text = output.render();
    assert!(!text.contains(TOKEN), "{text}");
    assert!(text.contains(SECRET), "{text}");
}

#[test]
fn the_verify_key_is_outside_the_statement_and_scrubbed() {
    let env = |name: &str| (name == "APP_TOKEN").then(|| TOKEN.to_string());
    let input = input(false);
    let mut output = plan_with(PlanVerb::SetUp, &input, &forge(), &env).expect("a plan");
    let before = (
        output.document["statement"].clone(),
        output.statement.clone(),
    );
    assert!(output.document.get("verify").is_none());

    attach_verify_line(&mut output, &format!("verify: unknown, denied for {TOKEN}"));

    assert_eq!(
        before,
        (
            output.document["statement"].clone(),
            output.statement.clone()
        )
    );
    let line = output.document["verify"].as_str().expect("a line");
    assert!(line.starts_with("verify: unknown, denied for "), "{line}");
    assert!(!output.render().contains(TOKEN));
    assert!(line.contains(SECRET), "{line}");
}

#[test]
fn a_scrubbed_document_still_parses_back_with_its_keys() {
    let env = |name: &str| (name == "APP_TOKEN").then(|| TOKEN.to_string());
    let scrub = crate::plan::input_scrub(&input(false), &env);
    let mut document = serde_json::json!({
        "note": format!("denied for {TOKEN}"),
        "items": [format!("{TOKEN} first"), {"inner": format!("x {TOKEN}")}],
        "count": 3,
        "flag": true,
    });
    let keys_before: Vec<String> = document.as_object().unwrap().keys().cloned().collect();

    crate::plan::scrub_value(&scrub, &mut document);

    let text = serde_json::to_string(&document).unwrap();
    assert!(!text.contains(TOKEN), "{text}");
    let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(parsed, document);
    let keys_after: Vec<String> = parsed.as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys_before, keys_after);
    assert_eq!(parsed["count"], 3);
}

/// A forge serving each generated file of `served` in the order the plan reads them.
fn forge_serving(served: &[String]) -> std::sync::Arc<FakeForge> {
    let forge = forge();
    for text in served {
        forge.push_file_view(Ok(FileContent {
            text: text.clone(),
            sha: "s".into(),
        }));
    }
    forge
}

#[test]
fn a_new_definitions_commit_with_the_same_bodies_lists_nothing_to_change() {
    let old = propose(&input(false)).unwrap();
    let served: Vec<String> = old.files.iter().map(|f| f.content.clone()).collect();
    let mut newer = input(false);
    newer.options.definitions_commit = "fedcba9876543210fedcba9876543210fedcba98".into();
    let forge = forge_serving(&served);
    let output = plan(&newer, &forge).expect("a plan");
    assert!(output.listing.nothing_to_change(), "{:?}", output.listing);
}

#[test]
fn a_new_definitions_commit_still_lists_a_changed_body() {
    let old = propose(&input(false)).unwrap();
    let mut served: Vec<String> = old.files.iter().map(|f| f.content.clone()).collect();
    let changed = served[0].replacen("name:", "name: other", 1);
    let hash = bongos_hosted_model::generate::content_hash("# an older generation\n");
    let marker = bongos_hosted_model::generate::HASH_MARKER;
    let end = changed.find(marker).unwrap();
    served[0] = format!("{}{marker}{hash}\n# an older generation\n", &changed[..end]);
    let mut newer = input(false);
    newer.options.definitions_commit = "fedcba9876543210fedcba9876543210fedcba98".into();
    let output = plan(&newer, &forge_serving(&served)).expect("a plan");
    assert!(!output.listing.nothing_to_change(), "{:?}", output.listing);
}

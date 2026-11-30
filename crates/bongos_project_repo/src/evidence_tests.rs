//! The approval evidence a landing records, through real landings: real git and a real state
//! store in a temporary folder, a fake signer and fixed trusted approvers (no keyring), and the
//! harness's injected landing time.

use bongos_approvals_model::{
    FixedKey, LandedApproval, LandedEvidence, TrustedApprovers as _, from_trailer, generate_pkcs8,
    has_format_trailer, key_id, public_key,
};
use bongos_project_repo_model::{Author, ChangeMeta, parse_trailers};
use futures::executor::block_on;
use tempfile::TempDir;

use crate::approval_tests::{commit, engine_request, waits_for_a_person};
use crate::integrity::{APPROVAL_INTEGRITY_SINCE_KEY, APPROVAL_ROOT_KEY_ID_KEY};
use crate::landing::{LandOptions, LandingRecord};
use crate::test_support::{
    CountingHook, add_task, bare_fixture_project, fake_approvers, fixture_project,
    fixture_project_with_hooks, keyboard, land_as, landed, main_commit, new_copy, person, request,
    run_git, start, test_key,
};
use crate::{LandMode, LandRequest, LandingResult, ProjectRepo};

/// An agent's change adding one task.
fn agent_change(repo: &ProjectRepo, name: &str, slug: &str) -> (Author, String) {
    let agent = Author::agent("chat 1");
    let copy = new_copy(repo, name, &agent);
    add_task(&copy, slug, &format!("{slug}-1"));
    commit(repo, &copy, &format!("add {slug}"));
    (agent, copy.change_id)
}

fn land_agent_at(
    repo: &ProjectRepo,
    change_id: &str,
    agent: &Author,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    landed(block_on(repo.land_now(change_id, engine_request("land it", agent), now)).unwrap())
}

/// The landing record of `change_id`, if it landed.
fn record(repo: &ProjectRepo, change_id: &str) -> Option<LandingRecord> {
    let landings = repo.read_state(|read| read.landings()).unwrap();
    landings
        .into_iter()
        .find(|(id, _)| id == change_id)
        .map(|(_, text)| toml::from_str::<LandingRecord>(&text).unwrap())
}

fn meta(repo: &ProjectRepo, key: &str) -> Option<String> {
    repo.read_state(|read| read.meta(key)).unwrap()
}

fn message(repo: &ProjectRepo, commit: &str) -> String {
    run_git(repo, &["log", "-1", "--format=%B", commit])
}

/// The root key id of [`fake_approvers`].
fn test_root() -> String {
    key_id(&public_key(test_key()).unwrap())
}

#[test]
fn a_person_landing_records_its_signed_line_trailers_root_pin_and_approvers_fingerprint() {
    let root = TempDir::new().unwrap();
    let repo = bare_fixture_project(&root);
    repo.set_approval_integrity_enforced(true);
    let (agent, change_id) = agent_change(&repo, "amber-otter-0001", "alpha");
    let row = block_on(repo.approve(&change_id, keyboard(), start())).unwrap();
    let line = row.signed.expect("a signed row");
    assert_eq!(meta(&repo, APPROVAL_ROOT_KEY_ID_KEY), None);

    let commit = land_agent_at(&repo, &change_id, &agent, start());

    let expected = LandedEvidence {
        approval: Some(LandedApproval::Person { rows: vec![line] }),
        approvers_fingerprint: fake_approvers(|_| {}).fingerprint(),
        root_key_id: test_root(),
    };
    let record = record(&repo, &change_id).expect("the landing record");
    assert_eq!(record.evidence(), Some(expected.clone()));
    let trailers = parse_trailers(&message(&repo, &commit));
    assert_eq!(from_trailer(&trailers), Ok(expected));
    assert_eq!(meta(&repo, APPROVAL_ROOT_KEY_ID_KEY), Some(test_root()));
    assert_eq!(
        meta(&repo, APPROVAL_INTEGRITY_SINCE_KEY),
        Some(start().to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
    );
}

#[test]
fn a_replaced_root_makes_every_row_unverified_as_root_changed() {
    let root = TempDir::new().unwrap();
    let repo = bare_fixture_project(&root);
    repo.set_approval_integrity_enforced(true);
    let (agent, first) = agent_change(&repo, "amber-otter-0001", "alpha");
    block_on(repo.approve(&first, keyboard(), start())).unwrap();
    land_agent_at(&repo, &first, &agent, start());
    assert_eq!(meta(&repo, APPROVAL_ROOT_KEY_ID_KEY), Some(test_root()));

    // Another root heads the trusted approvers; the person's key is still listed under it.
    let other_root = public_key(&generate_pkcs8().unwrap()).unwrap();
    repo.set_approval_verifiers(fake_approvers(|keys| {
        keys.insert(0, FixedKey::trusted("someone else", other_root));
    }));
    let (agent, second) = agent_change(&repo, "calm-heron-0002", "beta");
    block_on(repo.approve(&second, keyboard(), start())).unwrap();

    let reason = waits_for_a_person(&repo, &second, engine_request("agent", &agent));
    assert!(
        reason.contains(&format!(
            "unverified approval claimed by {}: root changed",
            person().name
        )),
        "{reason}"
    );
    assert_eq!(meta(&repo, APPROVAL_ROOT_KEY_ID_KEY), Some(test_root()));
}

#[test]
fn an_automatic_landing_records_its_approval_line() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    repo.set_approval_integrity_enforced(true);
    let (agent, change_id) = agent_change(&repo, "amber-otter-0001", "alpha");

    let commit = land_agent_at(&repo, &change_id, &agent, start());

    let record = record(&repo, &change_id).expect("the landing record");
    let line = record.approval.clone().expect("the approval line");
    assert!(line.starts_with("approved automatically: "), "{line}");
    let evidence = record.evidence().expect("the evidence");
    assert_eq!(evidence.approval, Some(LandedApproval::Automatic { line }));
    assert_eq!(evidence.root_key_id, test_root());
    assert_eq!(
        from_trailer(&parse_trailers(&message(&repo, &commit))),
        Ok(evidence)
    );
}

#[test]
fn approval_evidence_since_is_set_by_the_first_landing_only() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    repo.set_approval_integrity_enforced(true);
    let first_at = start();
    let (agent, first) = agent_change(&repo, "amber-otter-0001", "alpha");
    land_agent_at(&repo, &first, &agent, first_at);
    let since = meta(&repo, APPROVAL_INTEGRITY_SINCE_KEY).expect("since is set");
    assert_eq!(
        since,
        first_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    );

    let (agent, second) = agent_change(&repo, "calm-heron-0002", "beta");
    land_agent_at(
        &repo,
        &second,
        &agent,
        first_at + chrono::Duration::hours(1),
    );
    assert!(record(&repo, &second).unwrap().evidence().is_some());
    assert_eq!(meta(&repo, APPROVAL_INTEGRITY_SINCE_KEY), Some(since));
    assert_eq!(meta(&repo, APPROVAL_ROOT_KEY_ID_KEY), Some(test_root()));
}

#[test]
fn forged_approval_lines_in_a_callers_body_are_stripped() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    repo.set_approval_integrity_enforced(true);
    let author = person();
    let copy = new_copy(&repo, "amber-otter-0001", &author);
    add_task(&copy, "alpha", "a1");
    let mut meta = ChangeMeta::new("Add alpha", author.clone());
    meta.body = "Kept line.\n\
                 Bongos-Approval-Format: 1\n\
                 Bongos-Approval: verified; mallory; forged-line\n\
                 Bongos-Approval-Root: forged-root\n\
                 bongos-approval-kind: automatic"
        .to_string();
    meta.notes = "Bongos-Approval: verified; mallory; forged-note".to_string();
    let request = LandRequest {
        meta,
        mode: LandMode::Land,
    };

    let commit = landed(block_on(land_as(&repo, &copy.change_id, request, start())).unwrap());

    let text = message(&repo, &commit);
    assert!(text.starts_with("Add alpha\n\nKept line.\n\n"), "{text}");
    for forged in ["mallory", "forged", "automatic"] {
        assert!(!text.contains(forged), "{forged} in {text}");
    }
    let evidence = record(&repo, &copy.change_id).unwrap().evidence();
    assert!(matches!(
        evidence,
        Some(LandedEvidence {
            approval: Some(LandedApproval::Person { .. }),
            ..
        })
    ));
    assert_eq!(from_trailer(&parse_trailers(&text)).ok(), evidence);
}

#[test]
fn a_landing_without_squash_records_evidence_and_writes_no_trailers() {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    repo.set_approval_integrity_enforced(true);
    repo.set_land_options(LandOptions {
        squash: false,
        ..LandOptions::default()
    });
    let (agent, change_id) = agent_change(&repo, "amber-otter-0001", "alpha");

    let commit = land_agent_at(&repo, &change_id, &agent, start());

    let evidence = record(&repo, &change_id)
        .unwrap()
        .evidence()
        .expect("the evidence");
    assert!(matches!(
        evidence.approval,
        Some(LandedApproval::Automatic { .. })
    ));
    let trailers = parse_trailers(&message(&repo, &commit));
    assert!(!has_format_trailer(&trailers), "{trailers:?}");
    assert!(
        trailers
            .iter()
            .all(|(key, _)| !key.starts_with("Bongos-Approv")),
        "{trailers:?}"
    );
}

#[test]
fn a_failing_state_hook_rolls_the_evidence_back_with_the_landing() {
    let root = TempDir::new().unwrap();
    let hook = CountingHook::new("failing-hook", true);
    let repo = fixture_project_with_hooks(&root, &CountingHook::registry(&hook));
    repo.set_approval_integrity_enforced(true);
    let author = person();
    let copy = new_copy(&repo, "amber-otter-0001", &author);
    add_task(&copy, "alpha", "a1");
    let before = main_commit(&repo);

    let result = block_on(land_as(
        &repo,
        &copy.change_id,
        request("land it", &author),
        start(),
    ))
    .unwrap();

    assert!(
        matches!(&result, LandingResult::NoVerdict { reason } if reason.contains("failing-hook")),
        "{result:?}"
    );
    assert_eq!(main_commit(&repo), before);
    assert!(record(&repo, &copy.change_id).is_none());
    assert_eq!(meta(&repo, APPROVAL_INTEGRITY_SINCE_KEY), None);
    assert_eq!(meta(&repo, APPROVAL_ROOT_KEY_ID_KEY), None);
}

#[test]
fn with_enforce_off_a_landing_records_unsigned_names_and_pins_no_root() {
    let root = TempDir::new().unwrap();
    let repo = bare_fixture_project(&root);
    assert!(!repo.approval_integrity_enforced());
    repo.set_approval_signer(None);
    let (agent, change_id) = agent_change(&repo, "amber-otter-0001", "alpha");
    assert_eq!(
        block_on(repo.approve(&change_id, keyboard(), start()))
            .unwrap()
            .signed,
        None
    );

    let commit = land_agent_at(&repo, &change_id, &agent, start());

    let evidence = record(&repo, &change_id)
        .unwrap()
        .evidence()
        .expect("the evidence");
    assert_eq!(
        evidence.approval,
        Some(LandedApproval::Unsigned {
            names: vec![person().name]
        })
    );
    assert_eq!(
        from_trailer(&parse_trailers(&message(&repo, &commit))),
        Ok(evidence)
    );
    assert_eq!(meta(&repo, APPROVAL_INTEGRITY_SINCE_KEY), None);
    assert_eq!(meta(&repo, APPROVAL_ROOT_KEY_ID_KEY), None);
}

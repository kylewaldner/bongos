//! The approval history walk over real landings: real git and a real state store in a temporary
//! folder, a fake signer and fixed trusted approvers (no keyring), every time an offset from the
//! harness's injected start time, and landing records rewritten as a tampered store would hold
//! them.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bongos_approvals_model::{
    ApprovalGrant, ApproverState, EVIDENCE_DIFFERS, GRANT_NOT_COVERING, GrantScope, LandedApproval,
    LandedEvidence, LandingState, Method, OUTSIDE_VERIFIED_PATH, RowState,
    UNATTENDED_WITHOUT_SETTING, WeakerReason, sign_grant_with, trailer_text,
};
use bongos_project_repo_model::Author;
use bongos_project_repo_model::hosted_approvals::unattended_line;
use chrono::{DateTime, Duration, Utc};
use futures::executor::block_on;
use parking_lot::Mutex;
use tempfile::TempDir;

use crate::approval_tests::{commit, engine_request};
use crate::landing::{LandOptions, LandingRecord};
use crate::master_tests::{landed_project, split_by_outside_commit};
use crate::test_support::{
    FakeSigner, add_task, bare_fixture_project, fake_approvers, keyboard, landed, main_commit,
    new_copy, outside_document, person, run_git, start, test_key,
};
use crate::{
    ADOPTED_MERGE_DIFFERS, ApprovalAudit, MasterStatus, NO_LANDING_RECORD, ProjectRepo,
    ROOT_CHANGED_SINCE_FIRST_LANDING, SplitResolution, StateApplyHooks,
};

/// Starts evidence at `at`, as the first landing with evidence does.
fn start_evidence_at(repo: &ProjectRepo, at: DateTime<Utc>) {
    repo.writer_or_error()
        .unwrap()
        .transact(|tx| {
            tx.set_meta(
                crate::integrity::APPROVAL_INTEGRITY_SINCE_KEY,
                &at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            )
        })
        .unwrap();
}

fn enforced_project(root: &TempDir) -> ProjectRepo {
    let repo = bare_fixture_project(root);
    repo
}

/// An agent's change adding one task, approved by the person at the keyboard at `start()` and
/// landed at `at`. Returns the change id.
fn approved_and_landed(repo: &ProjectRepo, name: &str, slug: &str, at: DateTime<Utc>) -> String {
    let agent = Author::agent("chat 1");
    let copy = new_copy(repo, name, &agent);
    add_task(&copy, slug, &format!("{slug}-1"));
    commit(repo, &copy, &format!("add {slug}"));
    block_on(repo.approve(&copy.change_id, keyboard(), start())).unwrap();
    landed(
        block_on(repo.land_now(&copy.change_id, engine_request("land it", &agent), at)).unwrap(),
    );
    copy.change_id
}

fn without_squash(repo: &ProjectRepo) {
    repo.set_land_options(LandOptions {
        squash: false,
        ..LandOptions::default()
    });
}

fn audit(repo: &ProjectRepo) -> ApprovalAudit {
    block_on(repo.verify_approvals(|_, _| {}, &AtomicBool::new(false))).unwrap()
}

fn state_of(audit: &ApprovalAudit, change_id: &str) -> LandingState {
    audit
        .landings
        .iter()
        .find(|landing| landing.change_id == change_id)
        .expect("the landing is audited")
        .state
        .clone()
}

fn failing(reason: &str) -> LandingState {
    LandingState::Failing {
        claimed: person().name,
        reason: reason.to_string(),
    }
}

fn record(repo: &ProjectRepo, change_id: &str) -> LandingRecord {
    let landings = repo.read_state(|read| read.landings()).unwrap();
    let text = landings
        .into_iter()
        .find(|(id, _)| id == change_id)
        .expect("the landing")
        .1;
    toml::from_str(&text).unwrap()
}

/// Rewrites the landing record of `change_id` with `evidence` (`None`: no evidence text).
fn set_evidence(repo: &ProjectRepo, change_id: &str, evidence: Option<LandedEvidence>) {
    let mut record = record(repo, change_id);
    record.evidence = evidence.as_ref().map(trailer_text);
    let text = toml::to_string(&record).unwrap();
    repo.writer_or_error()
        .unwrap()
        .transact(|tx| tx.replace_landing(change_id, &text))
        .unwrap();
}

#[test]
fn a_clean_history_reports_zero_failures_and_the_count_checked() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    let empty = audit(&repo);
    assert_eq!((empty.checked, empty.failing), (0, 0));
    assert_eq!(empty.summary(), "checked 0 approvals");

    let first = approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    let second = approved_and_landed(
        &repo,
        "calm-heron-0002",
        "beta",
        start() + Duration::hours(1),
    );

    let audit = audit(&repo);
    assert_eq!((audit.checked, audit.failing), (2, 0), "{audit:?}");
    assert_eq!(audit.summary(), "checked 2 approvals");
    let order: Vec<&str> = audit
        .landings
        .iter()
        .map(|landing| landing.change_id.as_str())
        .collect();
    assert_eq!(order, vec![first.as_str(), second.as_str()]);
    for landing in &audit.landings {
        assert_eq!(landing.state, LandingState::Ok, "{landing:?}");
        assert!(
            matches!(
                landing.approvers.as_slice(),
                [ApproverState::Row(RowState::Verified { approver, .. })] if *approver == person().name
            ),
            "{landing:?}"
        );
    }
}

#[test]
fn a_pre_feature_landing_groups_apart_and_does_not_fail() {
    let root = TempDir::new().unwrap();
    let repo = bare_fixture_project(&root);
    // A landing from before evidence was recorded: no evidence and no trailers in its commit.
    without_squash(&repo);
    let old = approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    set_evidence(&repo, &old, None);
    // Evidence started with the second landing, an hour later.
    start_evidence_at(&repo, start() + Duration::hours(1));

    repo.set_land_options(LandOptions::default());
    let new = approved_and_landed(
        &repo,
        "calm-heron-0002",
        "beta",
        start() + Duration::hours(1),
    );

    let audit = audit(&repo);
    assert_eq!(state_of(&audit, &old), LandingState::PreFeature);
    assert_eq!(state_of(&audit, &new), LandingState::Ok);
    assert_eq!(
        (audit.checked, audit.pre_feature, audit.failing),
        (2, 1, 0),
        "{audit:?}"
    );
    assert_eq!(audit.summary(), "checked 2 approvals, 1 pre-feature");
}

#[test]
fn evidence_edited_after_landing_fails_as_evidence_differs() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    let change_id = approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    let mut evidence = record(&repo, &change_id).evidence().expect("the evidence");
    evidence.approvers_fingerprint = "edited".to_string();

    set_evidence(&repo, &change_id, Some(evidence));

    let audit = audit(&repo);
    assert_eq!(state_of(&audit, &change_id), failing(EVIDENCE_DIFFERS));
    assert_eq!((audit.checked, audit.failing), (1, 1));
}

#[test]
fn a_squashed_landing_whose_commit_lost_its_trailers_fails_as_evidence_differs() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    let change_id = approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    let mut landing = record(&repo, &change_id);
    assert_eq!(landing.squash, Some(true));

    // The landed commit rewritten with other content and a message without any trailers.
    let git = repo.git();
    let repository = &repo.location().repository;
    let tree = block_on(git.rev_parse(repository, &format!("{}^{{tree}}", landing.old))).unwrap();
    let rewritten = block_on(git.commit_tree(
        repository,
        &tree,
        &[&landing.old],
        "add alpha\n",
        &crate::Identity::default(),
    ))
    .unwrap();
    // Master was moved to it too, so the commit on master is the one the record names.
    run_git(
        &repo,
        &["update-ref", "refs/heads/main", &rewritten, &landing.commit],
    );
    landing.commit = rewritten;
    let text = toml::to_string(&landing).unwrap();
    repo.writer_or_error()
        .unwrap()
        .transact(|tx| tx.replace_landing(&change_id, &text))
        .unwrap();

    let audit = audit(&repo);
    assert_eq!(state_of(&audit, &change_id), failing(EVIDENCE_DIFFERS));
    assert_eq!((audit.checked, audit.failing), (1, 1));
}

#[test]
fn evidence_deleted_after_since_fails_as_recorded_outside_the_verified_path() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    // The first landing starts the evidence; the later one lands without squash, so its commit
    // carries no trailers, and its record's evidence is then deleted.
    let first = approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    without_squash(&repo);
    let later = approved_and_landed(
        &repo,
        "calm-heron-0002",
        "beta",
        start() + Duration::hours(1),
    );
    assert_eq!(state_of(&audit(&repo), &later), LandingState::Ok);

    set_evidence(&repo, &later, None);

    let audit = audit(&repo);
    assert_eq!(state_of(&audit, &first), LandingState::Ok);
    assert_eq!(
        state_of(&audit, &later),
        LandingState::Failing {
            claimed: String::new(),
            reason: OUTSIDE_VERIFIED_PATH.to_string(),
        }
    );
    assert_eq!((audit.checked, audit.failing), (2, 1));
}

#[test]
fn a_weaker_landing_groups_apart() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    let plain = approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    repo.set_approval_signer(Some(Arc::new(FakeSigner {
        method: Method::Paired {
            requested_on: "laptop".to_string(),
        },
        ..FakeSigner::new()
    })));
    let paired = approved_and_landed(
        &repo,
        "calm-heron-0002",
        "beta",
        start() + Duration::hours(1),
    );
    // A test key store's approval is weaker too, as the verify view and history show it.
    repo.set_approval_signer(Some(Arc::new(FakeSigner {
        method: Method::TestStore,
        ..FakeSigner::new()
    })));
    let test_store = approved_and_landed(
        &repo,
        "quiet-finch-0003",
        "gamma",
        start() + Duration::hours(2),
    );

    let audit = audit(&repo);
    assert_eq!(state_of(&audit, &plain), LandingState::Ok);
    assert_eq!(
        state_of(&audit, &paired),
        LandingState::Weaker {
            reason: WeakerReason::Paired.text().to_string()
        }
    );
    assert_eq!(
        state_of(&audit, &test_store),
        LandingState::Weaker {
            reason: WeakerReason::TestStore.text().to_string()
        }
    );
    assert_eq!(
        (audit.checked, audit.weaker, audit.failing),
        (3, 2, 0),
        "{audit:?}"
    );
    assert_eq!(audit.summary(), "checked 3 approvals, 2 weaker");
}

#[test]
fn a_grant_revoked_before_landing_fails() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    repo.set_approval_signer(None);
    let clock = Arc::new(Mutex::new(start()));
    let read = clock.clone();
    repo.set_clock(Arc::new(move || *read.lock()));
    let lane = Author::workflow("run 7 step write");
    let copy = new_copy(&repo, "amber-otter-0001", &lane);
    add_task(&copy, "alpha", "alpha-1");
    commit(&repo, &copy, "add alpha");
    let grant = sign_grant_with(
        test_key(),
        ApprovalGrant {
            grant_id: "grant-1".to_string(),
            project_id: repo.location().id.clone(),
            approver: person().name,
            key_id: String::new(),
            scope: GrantScope::Changes(vec![copy.change_id.clone()]),
            created_at: start() - Duration::minutes(1),
            expires_at: start() + Duration::hours(1),
        },
    )
    .unwrap();
    repo.add_grant_here(&grant.to_line(), start()).unwrap();
    let landed_at = start() + Duration::minutes(10);
    *clock.lock() = landed_at;
    landed(
        block_on(repo.land_now(&copy.change_id, engine_request("land it", &lane), landed_at))
            .unwrap(),
    );
    let before = audit(&repo);
    assert_eq!(state_of(&before, &copy.change_id), LandingState::Ok);
    assert_eq!(
        before.landings[0].approvers,
        vec![ApproverState::Grant {
            approver: person().name
        }]
    );

    // A revocation dated before the landing, which the landing should have seen.
    *clock.lock() = landed_at - Duration::minutes(5);
    repo.revoke_grant_here("grant-1", landed_at - Duration::minutes(5))
        .unwrap();

    let audit = audit(&repo);
    assert_eq!(
        state_of(&audit, &copy.change_id),
        failing(GRANT_NOT_COVERING)
    );
    assert_eq!((audit.checked, audit.failing), (1, 1));
}

#[test]
fn cancel_stops_early_with_a_partial_result() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    let first = approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    approved_and_landed(
        &repo,
        "calm-heron-0002",
        "beta",
        start() + Duration::hours(1),
    );
    approved_and_landed(
        &repo,
        "eager-gull-0003",
        "gamma",
        start() + Duration::hours(2),
    );
    let cancel = AtomicBool::new(false);
    let mut reports = Vec::new();

    let audit = block_on(repo.verify_approvals_every(
        1,
        |done, total| {
            reports.push((done, total));
            cancel.store(true, Ordering::SeqCst);
        },
        &cancel,
    ))
    .unwrap();

    assert!(audit.cancelled);
    assert_eq!(reports, vec![(1, 3)]);
    assert_eq!(audit.checked, 1);
    assert_eq!(audit.landings.len(), 1);
    assert_eq!(audit.landings[0].change_id, first);
    assert_eq!(audit.summary(), "checked 1 approval (cancelled)");
}

#[test]
fn it_runs_while_a_writer_holds_the_store() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    let change_id = approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    let writer = repo.writer_or_error().unwrap();
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();

    /// Releases the holder when dropped, so a panic in the scope cannot leave it waiting.
    struct Release(std::sync::mpsc::Sender<()>);
    impl Drop for Release {
        fn drop(&mut self) {
            self.0.send(()).ok();
        }
    }

    let audit = std::thread::scope(|scope| {
        let release = Release(release_tx);
        let holder = scope.spawn(move || {
            writer.transact(|tx| {
                tx.set_meta("audit-test-held", "yes")?;
                held_tx.send(()).unwrap();
                release_rx.recv().ok();
                Ok(())
            })
        });
        held_rx.recv().unwrap();
        // The writer is inside a transaction it has not committed.
        let audit = audit(&repo);
        drop(release);
        holder.join().unwrap().unwrap();
        audit
    });

    assert_eq!((audit.checked, audit.failing), (1, 0), "{audit:?}");
    assert_eq!(state_of(&audit, &change_id), LandingState::Ok);
    assert_eq!(
        repo.read_state(|read| read.meta("audit-test-held"))
            .unwrap(),
        Some("yes".to_string())
    );
}

/// Commits on top of `main` with plain git, outside bongos, committed (and authored) at `at`,
/// with `more_parents` after `main`'s tip (a merge when there is one), and moves `main` to it
/// unless `move_main` is false. Returns the commit.
fn plain_git_commit(
    repo: &ProjectRepo,
    message: &str,
    at: DateTime<Utc>,
    more_parents: &[&str],
    move_main: bool,
) -> String {
    let main = main_commit(repo);
    let tree = run_git(repo, &["rev-parse", &format!("{main}^{{tree}}")]);
    let date = format!("{} +0000", at.timestamp());
    let mut command = util::command::new_command(repo.git().binary());
    command
        .current_dir(&repo.location().repository)
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_COMMITTER_DATE", &date)
        .env("GIT_AUTHOR_DATE", &date)
        .args([
            "-c",
            "user.name=someone",
            "-c",
            "user.email=someone@example.com",
            "commit-tree",
            &tree,
            "-p",
            &main,
        ]);
    for parent in more_parents {
        command.args(["-p", parent]);
    }
    command.args(["-m", message]);
    let output = block_on(command.output()).unwrap();
    assert!(output.status.success(), "{output:?}");
    let commit = String::from_utf8(output.stdout).unwrap().trim().to_string();
    if move_main {
        run_git(repo, &["update-ref", "refs/heads/main", &commit, &main]);
    }
    commit
}

/// The entries of the walk of `main`: (commit, state), oldest first.
fn main_entries(audit: &ApprovalAudit) -> Vec<(String, LandingState)> {
    audit
        .landings
        .iter()
        .filter(|landing| landing.change_id.is_empty())
        .map(|landing| (landing.commit.clone(), landing.state.clone()))
        .collect()
}

fn unrecorded() -> LandingState {
    LandingState::Failing {
        claimed: String::new(),
        reason: NO_LANDING_RECORD.to_string(),
    }
}

#[test]
fn a_plain_git_commit_on_main_fails() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    let change_id = approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    let plain = plain_git_commit(
        &repo,
        "edit with git",
        start() + Duration::hours(1),
        &[],
        true,
    );

    let audit = audit(&repo);
    assert_eq!(state_of(&audit, &change_id), LandingState::Ok);
    assert_eq!(main_entries(&audit), vec![(plain, unrecorded())]);
    assert_eq!((audit.checked, audit.failing), (2, 1), "{audit:?}");
    assert_eq!(audit.summary(), "checked 2 approvals, 1 failing");
}

#[test]
fn an_adopted_tip_and_an_intermediate_commit_of_its_range_pass() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    let middle = outside_document(&repo, "one.md", "a first edit made with git");
    let tip = outside_document(&repo, "two.md", "a second edit made with git");
    let MasterStatus::Outside(seen) = block_on(repo.check_master()).unwrap() else {
        panic!("expected an outside change");
    };
    assert_eq!(seen.commit, tip);
    block_on(repo.approve_outside(
        bongos_project_repo_model::PersonAtKeyboard::for_test(),
        start(),
    ))
    .unwrap();
    assert!(
        repo.adopted_approval(&middle)
            .unwrap()
            .and_then(|row| row.signed)
            .is_some()
    );

    let audit = audit(&repo);
    assert_eq!(
        main_entries(&audit),
        vec![(middle, LandingState::Ok), (tip, LandingState::Ok)]
    );
    assert_eq!((audit.checked, audit.failing), (3, 0), "{audit:?}");
}

#[test]
fn an_adoption_row_with_no_signature_fails() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    let tip = outside_document(&repo, "one.md", "an edit made with git");
    block_on(repo.check_master()).unwrap();
    block_on(repo.approve_outside(
        bongos_project_repo_model::PersonAtKeyboard::for_test(),
        start(),
    ))
    .unwrap();
    let mut row = repo.adopted_approval(&tip).unwrap().expect("the row");
    let claimed = row.name.clone();
    row.signed = None;
    let value = toml::Value::try_from(&row).unwrap();
    repo.writer_or_error()
        .unwrap()
        .transact(|tx| {
            tx.kv(crate::adoption::ADOPTED_APPROVALS_NAMESPACE)
                .put(&tip, value.clone())
        })
        .unwrap();

    let audit = audit(&repo);
    assert_eq!(
        main_entries(&audit),
        vec![(
            tip,
            LandingState::Failing {
                claimed,
                reason: "no signature".to_string(),
            }
        )]
    );
}

#[test]
fn a_splits_merge_commit_passes_and_one_with_other_parents_fails() {
    let root = TempDir::new().unwrap();
    let (repo, remote) = landed_project(&root, &StateApplyHooks::new());
    let (_old, _new, outside) = split_by_outside_commit(&repo, &remote);
    let merge = block_on(repo.resolve_split(
        SplitResolution::KeepBongos,
        bongos_project_repo_model::PersonAtKeyboard::for_test(),
        start(),
    ))
    .unwrap()
    .merge;
    assert_eq!(main_commit(&repo), merge);
    let before = audit(&repo);
    assert_eq!(
        main_entries(&before),
        vec![(merge.clone(), LandingState::Ok)]
    );

    // A merge on top whose recorded row is the resolution's, of other parents.
    let row = repo.adopted_approval(&merge).unwrap().expect("the row");
    let other = plain_git_commit(
        &repo,
        "merge with git",
        start() + Duration::hours(2),
        &[&outside],
        true,
    );
    let value = toml::Value::try_from(&row).unwrap();
    repo.writer_or_error()
        .unwrap()
        .transact(|tx| {
            tx.kv(crate::adoption::ADOPTED_APPROVALS_NAMESPACE)
                .put(&other, value.clone())
        })
        .unwrap();

    let audit = audit(&repo);
    assert_eq!(
        main_entries(&audit),
        vec![
            (merge, LandingState::Ok),
            (
                other,
                LandingState::Failing {
                    claimed: person().name,
                    reason: ADOPTED_MERGE_DIFFERS.to_string(),
                }
            ),
        ]
    );
    assert_eq!(audit.failing, before.failing + 1, "{audit:?}");
}

#[test]
fn with_no_landing_that_started_evidence_a_commit_from_before_since_is_pre_feature() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    // The landing set `since`; with its evidence gone no landing started evidence, so only the
    // commits' own times can tell what came before.
    let change_id = approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    set_evidence(&repo, &change_id, None);
    let older = plain_git_commit(&repo, "old edit", start() - Duration::days(1), &[], true);
    let newer = plain_git_commit(&repo, "new edit", start() + Duration::days(1), &[], true);

    let audit = audit(&repo);
    let entries = main_entries(&audit);
    assert!(
        entries.contains(&(older, LandingState::PreFeature)),
        "{audit:?}"
    );
    assert!(entries.contains(&(newer, unrecorded())), "{audit:?}");
}

#[test]
fn a_backdated_commit_above_the_first_landing_fails_and_older_history_is_not_walked() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    // Committed on top of the landing, with a committer date from before it.
    let backdated = plain_git_commit(
        &repo,
        "backdated edit",
        start() - Duration::days(30),
        &[],
        true,
    );

    let audit = audit(&repo);
    // The project's own history below the first landing is not reported at all.
    assert_eq!(main_entries(&audit), vec![(backdated, unrecorded())]);
    assert_eq!(
        (audit.checked, audit.pre_feature, audit.failing),
        (2, 0, 1),
        "{audit:?}"
    );
}

#[test]
fn a_merge_commit_inside_an_adopted_outside_range_passes() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    let side = plain_git_commit(&repo, "side edit", start() + Duration::hours(1), &[], false);
    let merge = plain_git_commit(
        &repo,
        "merge with git",
        start() + Duration::hours(2),
        &[&side],
        true,
    );
    let tip = outside_document(&repo, "two.md", "an edit made with git");
    let MasterStatus::Outside(seen) = block_on(repo.check_master()).unwrap() else {
        panic!("expected an outside change");
    };
    assert_eq!(seen.commit, tip);
    block_on(repo.approve_outside(
        bongos_project_repo_model::PersonAtKeyboard::for_test(),
        start(),
    ))
    .unwrap();

    let audit = audit(&repo);
    assert_eq!(
        main_entries(&audit),
        vec![(merge, LandingState::Ok), (tip, LandingState::Ok)]
    );
    assert_eq!(audit.failing, 0, "{audit:?}");
}

#[test]
fn a_merge_commit_is_followed_along_its_first_parent_only() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    let side = plain_git_commit(&repo, "side edit", start() + Duration::hours(1), &[], false);
    let merge = plain_git_commit(
        &repo,
        "merge with git",
        start() + Duration::hours(2),
        &[&side],
        true,
    );

    let audit = audit(&repo);
    assert_eq!(main_entries(&audit), vec![(merge, unrecorded())]);
    assert!(!audit.landings.iter().any(|landing| landing.commit == side));
}

#[test]
fn a_changed_approvers_root_fails() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    assert_eq!(audit(&repo).failing, 0);

    let other_key = bongos_approvals_model::generate_pkcs8().unwrap();
    repo.set_approval_verifiers(fake_approvers(|keys| {
        keys.insert(
            0,
            bongos_approvals_model::FixedKey::trusted(
                "someone else",
                bongos_approvals_model::public_key(&other_key).unwrap(),
            ),
        );
    }));

    let root_failures = |audit: &ApprovalAudit| -> Vec<LandingState> {
        audit
            .landings
            .iter()
            .filter(|landing| landing.change_id.is_empty())
            .map(|landing| landing.state.clone())
            .collect()
    };
    assert_eq!(
        root_failures(&audit(&repo)),
        vec![LandingState::Failing {
            claimed: String::new(),
            reason: ROOT_CHANGED_SINCE_FIRST_LANDING.to_string(),
        }]
    );

    // The person re-enrolled the new root and the project pinned it: the root is the pinned one.
    let pinned = repo
        .read_state(|read| read.meta(crate::integrity::APPROVAL_ROOT_KEY_ID_KEY))
        .unwrap()
        .expect("the first landing pinned the root");
    let new_root = repo
        .approval_verifiers()
        .and_then(|trusted| trusted.root_key_id())
        .expect("the trusted approvers have a root");
    assert_ne!(pinned, new_root);
    assert!(repo.repin_approval_root(&pinned, &new_root).unwrap());
    assert_eq!(root_failures(&audit(&repo)), Vec::new());
}

#[test]
fn the_walk_of_main_runs_while_a_writer_holds_the_store() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    let plain = plain_git_commit(
        &repo,
        "edit with git",
        start() + Duration::hours(1),
        &[],
        true,
    );
    let writer = repo.writer_or_error().unwrap();
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();

    /// Releases the holder when dropped, so a panic in the scope cannot leave it waiting.
    struct Release(std::sync::mpsc::Sender<()>);
    impl Drop for Release {
        fn drop(&mut self) {
            self.0.send(()).ok();
        }
    }

    let audit = std::thread::scope(|scope| {
        let release = Release(release_tx);
        let holder = scope.spawn(move || {
            writer.transact(|tx| {
                tx.set_meta("audit-test-held", "yes")?;
                held_tx.send(()).unwrap();
                release_rx.recv().ok();
                Ok(())
            })
        });
        held_rx.recv().unwrap();
        let audit = audit(&repo);
        drop(release);
        holder.join().unwrap().unwrap();
        audit
    });

    assert_eq!(main_entries(&audit), vec![(plain, unrecorded())]);
    assert_eq!((audit.checked, audit.failing), (2, 1), "{audit:?}");
}

#[test]
fn cancel_during_the_walk_of_main_returns_a_partial_result() {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    let change_id = approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    plain_git_commit(&repo, "first edit", start() + Duration::hours(1), &[], true);
    plain_git_commit(
        &repo,
        "second edit",
        start() + Duration::hours(2),
        &[],
        true,
    );
    let cancel = AtomicBool::new(false);

    // Cancelled once the last landing is judged, before the first commit of `main`.
    let audit = block_on(repo.verify_approvals_every(
        1,
        |_, _| cancel.store(true, Ordering::SeqCst),
        &cancel,
    ))
    .unwrap();

    assert!(audit.cancelled);
    assert_eq!(main_entries(&audit), Vec::new());
    assert_eq!(audit.landings.len(), 1);
    assert_eq!(audit.landings[0].change_id, change_id);
    assert_eq!(audit.summary(), "checked 1 approval (cancelled)");
}

#[test]
fn re_pinning_the_approvers_root_changes_only_a_project_pinned_to_the_previous_root() {
    let root = TempDir::new().unwrap();
    let unpinned = enforced_project(&root);
    assert!(
        !unpinned
            .repin_approval_root("old-root", "new-root")
            .unwrap()
    );
    let pin = |repo: &ProjectRepo| {
        repo.read_state(|read| read.meta(crate::integrity::APPROVAL_ROOT_KEY_ID_KEY))
            .unwrap()
    };
    assert_eq!(pin(&unpinned), None);

    approved_and_landed(&unpinned, "amber-otter-0001", "alpha", start());
    let first = pin(&unpinned).expect("the first landing pinned the root");
    assert!(!unpinned.repin_approval_root(&first, &first).unwrap());
    // Pinned to another root than the one re-enrolled from: kept.
    assert!(
        !unpinned
            .repin_approval_root("other-root", "new-root")
            .unwrap()
    );
    assert_eq!(pin(&unpinned).as_deref(), Some(first.as_str()));
    assert!(unpinned.repin_approval_root(&first, "new-root").unwrap());
    assert_eq!(pin(&unpinned).as_deref(), Some("new-root"));
}

/// A project whose first landing is a normal one and whose second (not squashed, so its commit's
/// first parent is the first landing's) has its evidence replaced by an automatic approval with
/// `line`. `settings` is the text of `definitions/github/github.toml` on `main` under the second
/// landing, when there is one. Returns the audit and the second landing's change id.
fn audit_of_automatic_landing(settings: Option<&str>, line: &str) -> (ApprovalAudit, String) {
    let root = TempDir::new().unwrap();
    let repo = enforced_project(&root);
    approved_and_landed(&repo, "amber-otter-0001", "alpha", start());
    without_squash(&repo);
    let later = approved_and_landed(
        &repo,
        "calm-heron-0002",
        "beta",
        start() + Duration::hours(1),
    );
    let mut evidence = record(&repo, &later).evidence().expect("the evidence");
    evidence.approval = Some(LandedApproval::Automatic {
        line: line.to_string(),
    });
    set_evidence(&repo, &later, Some(evidence));
    if let Some(settings) = settings {
        // The settings file lands on `main` under the second landing: an outside commit, then the
        // landing's commit made again on top of it and its record pointed there.
        let outside = block_on(crate::test_support::outside_commit(
            repo.git().clone(),
            repo.location().repository.clone(),
            vec![(
                "definitions/github/github.toml".to_string(),
                settings.to_string(),
            )],
            "set the hosted settings".to_string(),
        ));
        let mut landing = record(&repo, &later);
        let repository = &repo.location().repository;
        let tree = block_on(
            repo.git()
                .rev_parse(repository, &format!("{outside}^{{tree}}")),
        )
        .unwrap();
        let remade = block_on(repo.git().commit_tree(
            repository,
            &tree,
            &[&outside],
            "add beta\n",
            &crate::Identity::default(),
        ))
        .unwrap();
        run_git(&repo, &["update-ref", "refs/heads/main", &remade, &outside]);
        landing.commit = remade;
        let text = toml::to_string(&landing).unwrap();
        repo.writer_or_error()
            .unwrap()
            .transact(|tx| tx.replace_landing(&later, &text))
            .unwrap();
    }
    (audit(&repo), later)
}

#[test]
fn an_unattended_approval_with_the_setting_on_at_its_parent_groups_apart_and_does_not_fail() {
    let line = unattended_line("0123456789abcdef");
    let (audit, later) =
        audit_of_automatic_landing(Some("[approvals]\nunattended = true\n"), &line);
    assert_eq!(state_of(&audit, &later), LandingState::Unattended);
    assert_eq!(
        (audit.checked, audit.unattended, audit.failing),
        (2, 1, 0),
        "{audit:?}"
    );
    assert_eq!(audit.summary(), "checked 2 approvals, 1 unattended");
}

#[test]
fn an_unattended_approval_with_the_setting_off_or_no_file_at_its_parent_fails() {
    let line = unattended_line("0123456789abcdef");
    for settings in [Some("[approvals]\nunattended = false\n"), None] {
        let (audit, later) = audit_of_automatic_landing(settings, &line);
        assert_eq!(
            state_of(&audit, &later),
            LandingState::Failing {
                claimed: "automatic".to_string(),
                reason: UNATTENDED_WITHOUT_SETTING.to_string(),
            },
            "{settings:?}"
        );
        assert_eq!(
            (audit.checked, audit.unattended, audit.failing),
            (2, 0, 1),
            "{audit:?}"
        );
        assert_eq!(audit.summary(), "checked 2 approvals, 1 failing");
    }
}

#[test]
fn another_automatic_approval_keeps_its_state_whatever_the_setting() {
    let (audit, later) = audit_of_automatic_landing(
        Some("[approvals]\nunattended = true\n"),
        "approved automatically: rule=x",
    );
    assert_eq!(state_of(&audit, &later), LandingState::Automatic);
    assert_eq!(
        (
            audit.checked,
            audit.automatic,
            audit.unattended,
            audit.failing
        ),
        (2, 1, 0, 0),
        "{audit:?}"
    );
    assert_eq!(audit.summary(), "checked 2 approvals, 1 automatic");
}

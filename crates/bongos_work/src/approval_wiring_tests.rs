//! The approver states in the landing view and in the history, through a real repository: real
//! git and a real state store in a temporary folder, a fake signer and fixed trusted approvers
//! (no keyring), and fixed times.

use std::sync::Arc;

use bongos_approvals_model::{
    ApprovalSigner, ApprovalStatement, FixedApprovers, FixedKey, Method, SignError, SignedApproval,
    Tone, generate_pkcs8, public_key, sign_with,
};
use bongos_project_repo::{
    HistoryFilter, Identity, LandMode, LandRequest, ProjectRepo, WorkingCopy,
};
use bongos_project_repo_model::ChangeMeta;
use bongos_work_model::commands::Context;
use futures::future::BoxFuture;
use gpui::TestAppContext;

use crate::approval_rows::{ApprovalRead, approval_caveat, read_approvals};
use crate::command_tests::{dispatch, wait_until};
use crate::landing_commands::{LandingModal, history_labels_with_caveat, tone_color};
use crate::landing_view::LandingView;
use crate::working_copy_tests::{fixture, start};

/// Signs with one fixed key and claims the keyring, as the window's signer does.
struct FakeSigner(Vec<u8>);

impl ApprovalSigner for FakeSigner {
    fn sign(
        &self,
        mut statement: ApprovalStatement,
    ) -> BoxFuture<'static, Result<SignedApproval, SignError>> {
        statement.method = Method::Keyring;
        Box::pin(futures::future::ready(sign_with(&self.0, statement)))
    }
}

fn person() -> Context {
    Context::at_keyboard(bongos_work_model::PersonAtKeyboard::for_test())
}

fn person_name() -> String {
    person().author.name
}

/// Makes `repo` sign person approvals with a fresh fake key, trust that key for the person and
/// enforce signed approvals when `enforce`.
fn configure(repo: &ProjectRepo, enforce: bool) {
    let key = generate_pkcs8().unwrap();
    repo.set_approval_verifiers(Arc::new(FixedApprovers::new(vec![FixedKey::trusted(
        person_name(),
        public_key(&key).unwrap(),
    )])));
    repo.set_approval_signer(Some(Arc::new(FakeSigner(key))));
    repo.set_approval_integrity_enforced(enforce);
}

async fn edited_copy(repo: &ProjectRepo, name: &str, text: &str) -> WorkingCopy {
    let copy = repo
        .create_working_copy(name, "work/", &person().author, start())
        .await
        .unwrap();
    std::fs::write(copy.path.join("definitions/plan.md"), text).unwrap();
    repo.git()
        .commit_all(&copy.path, "edit", &Identity::default())
        .await
        .unwrap();
    copy
}

async fn landed_copy(repo: &ProjectRepo, name: &str, text: &str) -> WorkingCopy {
    let copy = edited_copy(repo, name, text).await;
    let request = LandRequest {
        meta: ChangeMeta::new("Write the plan", person().author),
        mode: LandMode::Land,
    };
    repo.land_as_person(&copy.change_id, request, person(), start())
        .await
        .unwrap();
    copy
}

/// The text of the landing view's row of `change_id`, built as `project: show changes` builds it.
async fn row_text(repo: &ProjectRepo, change_id: &str, with_approvals: bool) -> String {
    let listing = repo.change_listing().await.unwrap();
    let mut view = LandingView::build(&listing, start(), 14);
    if with_approvals {
        let ids = listing
            .changes
            .iter()
            .map(|listed| listed.row.change_id.clone())
            .collect::<Vec<_>>();
        view = view.with_approvals(&read_approvals(repo, ids, start()).await);
    }
    view.sections
        .iter()
        .flat_map(|block| block.rows.iter())
        .find(|row| {
            matches!(&row.target, crate::landing_view::RowTarget::Change { change_id: id, .. } if id == change_id)
        })
        .expect("the change's row")
        .full_text()
}

#[gpui::test]
async fn show_changes_and_history_show_weaker_approvers_in_the_same_words_while_unconfined(
    cx: &mut TestAppContext,
) {
    let (fixture, cx) = fixture(cx).await;
    configure(&fixture.repo, true);
    let landed = landed_copy(&fixture.repo, "landed-one", "the plan\n").await;
    let waiting = edited_copy(&fixture.repo, "waiting-one", "another plan\n").await;
    fixture
        .repo
        .approve(&waiting.change_id, person(), start())
        .await
        .unwrap();
    let name = person_name();
    let suffix = format!(" [approved by {name}, weaker (unconfined agents can reach the key)]");
    assert!(!suffix.contains('\u{2713}'));

    dispatch(cx, "project::ShowChanges");
    wait_until(cx, "the landing view", |cx| {
        fixture
            .workspace
            .read_with(cx, |workspace, cx| {
                workspace.active_modal::<LandingModal>(cx)
            })
            .is_some()
    })
    .await;
    let modal = fixture
        .workspace
        .read_with(cx, |workspace, cx| {
            workspace.active_modal::<LandingModal>(cx)
        })
        .unwrap();
    let view = modal.read_with(cx, |modal, _| modal.view().clone());
    let rows: Vec<String> = view.rows().iter().map(|row| row.full_text()).collect();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows.iter().all(|text| text.ends_with(&suffix)), "{rows:?}");

    let entries = fixture
        .repo
        .change_history(&HistoryFilter::default(), start())
        .await
        .unwrap();
    let ids: Vec<String> = entries
        .iter()
        .map(|entry| entry.change_id.clone())
        .collect();
    let approvals = read_approvals(&fixture.repo, ids, start()).await;
    let caveat = approval_caveat(&fixture.repo, false);
    assert!(caveat.is_some());
    let labels = history_labels_with_caveat(&entries, &approvals, caveat);
    assert_eq!(labels.len(), 1, "{labels:?}");
    assert_eq!(entries[0].change_id, landed.change_id);
    assert!(labels[0].ends_with(&suffix), "{labels:?}");
}

#[gpui::test]
async fn an_unverified_claim_is_an_error_without_approved_or_a_check_mark(cx: &mut TestAppContext) {
    let (fixture, _) = fixture(cx).await;
    configure(&fixture.repo, true);
    let waiting = edited_copy(&fixture.repo, "waiting-one", "another plan\n").await;
    fixture
        .repo
        .approve(&waiting.change_id, person(), start())
        .await
        .unwrap();
    // The person's key is no longer one the trusted approvers know.
    fixture
        .repo
        .set_approval_verifiers(Arc::new(FixedApprovers::new(vec![FixedKey::trusted(
            person_name(),
            public_key(&generate_pkcs8().unwrap()).unwrap(),
        )])));

    let text = row_text(&fixture.repo, &waiting.change_id, true).await;
    assert!(
        text.contains(&format!(
            "unverified approval claimed by {}: ",
            person_name()
        )),
        "{text}"
    );
    assert!(!text.contains("approved by"), "{text}");
    assert!(!text.contains('\u{2713}'), "{text}");
}

#[gpui::test]
async fn a_failed_state_read_says_unavailable_never_approved(cx: &mut TestAppContext) {
    let (fixture, _) = fixture(cx).await;
    configure(&fixture.repo, true);
    let waiting = edited_copy(&fixture.repo, "waiting-one", "another plan\n").await;
    fixture
        .repo
        .approve(&waiting.change_id, person(), start())
        .await
        .unwrap();
    // Without its branch the author part of the change cannot be read.
    let branch = fixture
        .repo
        .change(&waiting.change_id)
        .unwrap()
        .unwrap()
        .branch;
    let reference = fixture
        .repo
        .location()
        .repository
        .join(".git/refs/heads")
        .join(branch);
    std::fs::remove_file(&reference).unwrap();

    let approvals = read_approvals(&fixture.repo, [waiting.change_id.clone()], start()).await;
    assert_eq!(
        approvals.get(&waiting.change_id),
        Some(&ApprovalRead::Unavailable)
    );
    let text = approvals_text(&fixture.repo, &waiting.change_id, &approvals).await;
    assert!(text.ends_with(" [approval state unavailable]"), "{text}");
    assert!(!text.contains("approved"), "{text}");
}

/// The row of `change_id` of the listing built with `approvals`.
async fn approvals_text(
    repo: &ProjectRepo,
    change_id: &str,
    approvals: &crate::approval_rows::ApprovalsByChange,
) -> String {
    let listing = repo.change_listing().await.unwrap();
    let view = LandingView::build(&listing, start(), 14).with_approvals(approvals);
    view.rows()
        .iter()
        .find(|row| {
            matches!(&row.target, crate::landing_view::RowTarget::Change { change_id: id, .. } if id == change_id)
        })
        .expect("the change's row")
        .full_text()
}

#[gpui::test]
async fn a_change_with_no_approval_keeps_its_waiting_text(cx: &mut TestAppContext) {
    let (fixture, _) = fixture(cx).await;
    configure(&fixture.repo, true);
    let waiting = edited_copy(&fixture.repo, "waiting-one", "another plan\n").await;

    let approvals = read_approvals(&fixture.repo, [waiting.change_id.clone()], start()).await;
    assert_eq!(
        approvals.get(&waiting.change_id),
        Some(&ApprovalRead::Approvers(Vec::new()))
    );
    let with = row_text(&fixture.repo, &waiting.change_id, true).await;
    let without = row_text(&fixture.repo, &waiting.change_id, false).await;
    assert_eq!(with, without);
}

#[gpui::test]
async fn with_enforce_off_nothing_is_read_so_an_unreadable_store_shows_nothing(
    cx: &mut TestAppContext,
) {
    let (fixture, _) = fixture(cx).await;
    // The same project with its state store not open: every read of it fails.
    let unopened = ProjectRepo::new(fixture.repo.location().clone(), fixture.repo.git().clone());
    unopened.set_approval_integrity_enforced(false);
    let ids = vec!["any-change".to_string()];
    assert!(
        read_approvals(&unopened, ids.clone(), start())
            .await
            .is_empty()
    );

    unopened.set_approval_integrity_enforced(true);
    assert_eq!(
        read_approvals(&unopened, ids, start())
            .await
            .get("any-change"),
        Some(&ApprovalRead::Unavailable)
    );
}

#[gpui::test]
async fn the_landing_view_carries_each_approvers_tone_to_its_color(cx: &mut TestAppContext) {
    let (fixture, _) = fixture(cx).await;
    configure(&fixture.repo, true);
    let landed = landed_copy(&fixture.repo, "landed-one", "the plan\n").await;
    let waiting = edited_copy(&fixture.repo, "waiting-one", "another plan\n").await;
    fixture
        .repo
        .approve(&waiting.change_id, person(), start())
        .await
        .unwrap();
    // The landed change's approval verifies; the waiting one is read as unsigned.
    let listing = fixture.repo.change_listing().await.unwrap();
    let ids = vec![landed.change_id.clone(), waiting.change_id.clone()];
    let mut approvals = read_approvals(&fixture.repo, ids, start()).await;
    approvals.insert(
        waiting.change_id.clone(),
        ApprovalRead::Approvers(vec![bongos_approvals_model::ApproverState::Row(
            bongos_approvals_model::RowState::unsigned(person_name()),
        )]),
    );
    let view = LandingView::build(&listing, start(), 14).with_approvals(&approvals);
    let colors = |change_id: &str| -> Vec<ui::Color> {
        view.rows()
            .iter()
            .find(|row| {
                matches!(&row.target, crate::landing_view::RowTarget::Change { change_id: id, .. } if id == change_id)
            })
            .expect("the change's row")
            .approvers
            .iter()
            .map(|line| tone_color(line.tone))
            .collect()
    };
    assert_eq!(colors(&landed.change_id), vec![ui::Color::Default]);
    assert_eq!(colors(&waiting.change_id), vec![ui::Color::Error]);
    assert_eq!(tone_color(Tone::Warning), ui::Color::Warning);
    assert_eq!(tone_color(Tone::Muted), ui::Color::Muted);
}

#[gpui::test]
async fn nothing_changes_while_signed_approvals_are_not_enforced(cx: &mut TestAppContext) {
    let (fixture, _) = fixture(cx).await;
    configure(&fixture.repo, false);
    let landed = landed_copy(&fixture.repo, "landed-one", "the plan\n").await;
    let waiting = edited_copy(&fixture.repo, "waiting-one", "another plan\n").await;
    fixture
        .repo
        .approve(&waiting.change_id, person(), start())
        .await
        .unwrap();

    let ids = vec![landed.change_id.clone(), waiting.change_id.clone()];
    assert!(read_approvals(&fixture.repo, ids, start()).await.is_empty());
    for id in [&landed.change_id, &waiting.change_id] {
        let with = row_text(&fixture.repo, id, true).await;
        let without = row_text(&fixture.repo, id, false).await;
        assert_eq!(with, without);
        assert!(!with.contains("approved by"), "{with}");
    }
}

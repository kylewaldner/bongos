use bongos_approvals_model::{Method, RowState, Tone, UnverifiedReason, WeakerReason};
use bongos_project_repo::ChangeState;

use crate::approval_rows::{
    ApprovalRead, ApprovalsByChange, ApproverState, UNAVAILABLE, approver_lines,
    approver_lines_with_caveat, approvers_suffix, history_label_with_approvals,
};
use crate::landing_view::{Block, LandingView, Row, RowTarget, Section};

fn verified(name: &str) -> ApproverState {
    ApproverState::Row(RowState::Verified {
        approver: name.to_string(),
        method: Method::Keyring,
    })
}

fn one(state: ApproverState) -> (String, Tone, bool) {
    let lines = approver_lines(&ApprovalRead::Approvers(vec![state]));
    assert_eq!(lines.len(), 1);
    let line = lines.into_iter().next().unwrap();
    (line.text, line.tone, line.check_mark)
}

#[test]
fn verified_row_renders_text_and_tone() {
    let (text, tone, check) = one(verified("ana"));
    assert_eq!(
        text,
        "approved by ana, verified (signed with ana's approval key)"
    );
    assert_eq!(tone, Tone::Normal);
    assert!(check);
}

#[test]
fn weaker_grant_and_pre_feature_rows_render_text_and_tone() {
    let (text, tone, check) = one(ApproverState::Row(RowState::Weaker {
        approver: "ana".to_string(),
        method: Method::TestStore,
        reason: WeakerReason::TestStore,
    }));
    assert_eq!(
        text,
        "approved by ana, weaker verification: test key store (debug build)"
    );
    assert_eq!(tone, Tone::Warning);
    assert!(!check);

    let (text, tone, _) = one(ApproverState::Grant {
        approver: "ben".to_string(),
    });
    assert_eq!(text, "approved by ben's earlier grant, verified");
    assert_eq!(tone, Tone::Normal);

    let (text, tone, check) = one(ApproverState::PreFeature);
    assert_eq!(
        text,
        "no verifiable approval (landed before approval integrity)"
    );
    assert_eq!(tone, Tone::Muted);
    assert!(!check);
}

#[test]
fn unverified_row_is_an_error_without_check_mark() {
    let state = ApproverState::Row(RowState::Unverified {
        claimed_by: "cy".to_string(),
        reason: UnverifiedReason::NoSignature,
    });
    let (text, tone, check) = one(state.clone());
    assert_eq!(text, "unverified approval claimed by cy: no signature");
    assert_eq!(tone, Tone::Error);
    assert!(!check);
    let suffix = approvers_suffix(Some(&ApprovalRead::Approvers(vec![state])));
    assert!(!suffix.contains('\u{2713}'));
    assert!(!suffix.contains("approved by"));
}

#[test]
fn two_approvers_are_each_listed_with_their_state() {
    let read = ApprovalRead::Approvers(vec![
        verified("ana"),
        ApproverState::Row(RowState::Unverified {
            claimed_by: "cy".to_string(),
            reason: UnverifiedReason::NoSignature,
        }),
    ]);
    let lines = approver_lines(&read);
    assert_eq!(lines.len(), 2);
    assert!(lines[0].check_mark && lines[0].text.contains("ana"));
    assert!(!lines[1].check_mark && lines[1].text.contains("cy"));
}

#[test]
fn unavailable_read_never_says_approved() {
    let lines = approver_lines(&ApprovalRead::Unavailable);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].text, UNAVAILABLE);
    assert!(!lines[0].check_mark);
    assert!(!lines[0].text.contains("approved"));
    assert_eq!(approvers_suffix(None), "");
}

#[test]
fn history_uses_the_landing_view_words() {
    let read = ApprovalRead::Approvers(vec![verified("ana"), ApproverState::PreFeature]);
    let view = LandingView {
        sections: vec![Block {
            section: Section::Landed,
            rows: vec![Row {
                target: RowTarget::Change {
                    change_id: "c1".to_string(),
                    state: ChangeState::Landed,
                },
                text: "fix it".to_string(),
                approvers: Vec::new(),
            }],
        }],
    };
    let mut approvals = ApprovalsByChange::new();
    approvals.insert("c1".to_string(), read.clone());
    let row_text = view.with_approvals(&approvals).rows()[0].full_text();
    let history = history_label_with_approvals("fix it", Some(&read));
    assert_eq!(row_text, history);
    for line in approver_lines(&read) {
        assert!(history.contains(&line.text));
    }
}

#[test]
fn a_verified_row_reads_weaker_without_a_check_mark_while_the_caveat_holds() {
    let caveat = bongos_approvals_model::caveat(false, false);
    let read = ApprovalRead::Approvers(vec![verified("ana")]);
    let line = approver_lines_with_caveat(&read, caveat).remove(0);
    assert_eq!(
        line.text,
        "approved by ana, weaker (unconfined agents can reach the key)"
    );
    assert_eq!(line.tone, Tone::Warning);
    assert!(!line.check_mark);
    let plain = approver_lines_with_caveat(&read, None).remove(0);
    assert_eq!(plain, approver_lines(&read).remove(0));
    assert!(plain.check_mark && plain.tone == Tone::Normal);
}

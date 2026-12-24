use std::collections::HashSet;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Duration, Utc};

use crate::*;

/// The fixed base of every time in these tests; other times are offsets from it.
fn base_time() -> DateTime<Utc> {
    DateTime::from_timestamp(1_700_000_000, 0).expect("a valid timestamp")
}

struct Key {
    pkcs8: Vec<u8>,
    public: Vec<u8>,
}

fn new_key() -> Key {
    let pkcs8 = generate_pkcs8().expect("generate a key");
    let public = public_key(&pkcs8).expect("read the public key");
    Key { pkcs8, public }
}

fn statement() -> ApprovalStatement {
    ApprovalStatement {
        project_id: "project-1".into(),
        change_id: "change-1".into(),
        author_patch_id: "author-patch".into(),
        amend_patch_id: "amend-patch".into(),
        commit: "c0ffee".into(),
        base: None,
        adopted: Vec::new(),
        basis: Basis::Land,
        approver: "alice".into(),
        key_id: String::new(),
        method: Method::Keyring,
        at: base_time(),
    }
}

fn expected() -> Expected {
    Expected {
        project_id: "project-1".into(),
        change_id: "change-1".into(),
        author_patch_id: "author-patch".into(),
        basis: Basis::Land,
    }
}

fn reason(state: &RowState) -> Option<&'static str> {
    match state {
        RowState::Unverified { reason, .. } => Some(reason.text()),
        _ => None,
    }
}

#[test]
fn signed_approval_round_trips_through_its_line_and_verifies() {
    let key = new_key();
    let trusted = FixedApprovers::new(vec![FixedKey::trusted("alice", key.public.clone())]);
    let mut adopting = statement();
    adopting.basis = Basis::Adopt;
    adopting.base = Some("base-tip".into());
    adopting.adopted = vec!["one".into(), "two".into()];
    let mut adopting_expected = expected();
    adopting_expected.basis = Basis::Adopt;

    for (statement, expected) in [(statement(), expected()), (adopting, adopting_expected)] {
        let signed = sign_with(&key.pkcs8, statement).expect("sign");
        assert_eq!(signed.statement.key_id, key_id(&key.public));
        assert_eq!(signed.statement.key_id.len(), 16);
        let line = signed.to_line();
        assert!(line.starts_with("ba1."));
        let parsed = SignedApproval::from_line(&line).expect("parse the line");
        assert_eq!(parsed, signed);
        assert_eq!(
            verify(&parsed, &trusted, &expected),
            RowState::Verified {
                approver: "alice".into(),
                method: Method::Keyring
            }
        );
    }
    assert_eq!(trusted.root_key_id(), Some(key_id(&key.public)));

    let other = new_key();
    let mut wrong_id = statement();
    wrong_id.key_id = key_id(&other.public);
    assert!(sign_with(&key.pkcs8, wrong_id).is_err());
}

#[test]
fn changing_any_field_breaks_the_signature() {
    let key = new_key();
    let other = new_key();
    // The second key is trusted so a changed key id still finds a key and reaches the signature.
    let trusted = FixedApprovers::new(vec![
        FixedKey::trusted("alice", key.public.clone()),
        FixedKey::trusted("alice", other.public.clone()),
    ]);
    let signed = sign_with(&key.pkcs8, statement()).expect("sign");
    let other_id = key_id(&other.public);

    let mutations: Vec<(&str, Box<dyn Fn(&mut ApprovalStatement)>)> = vec![
        ("project_id", Box::new(|s| s.project_id.push('x'))),
        ("change_id", Box::new(|s| s.change_id.push('x'))),
        ("author_patch_id", Box::new(|s| s.author_patch_id.push('x'))),
        ("amend_patch_id", Box::new(|s| s.amend_patch_id.push('x'))),
        ("commit", Box::new(|s| s.commit.push('x'))),
        ("base", Box::new(|s| s.base = Some("base-tip".into()))),
        ("adopted", Box::new(|s| s.adopted.push("one".into()))),
        ("basis", Box::new(|s| s.basis = Basis::Approve)),
        ("approver", Box::new(|s| s.approver = "mallory".into())),
        ("key_id", Box::new(move |s| s.key_id = other_id.clone())),
        ("method", Box::new(|s| s.method = Method::TestStore)),
        ("at", Box::new(|s| s.at += Duration::seconds(1))),
    ];
    assert_eq!(mutations.len(), 12, "every field is changed once");
    for (field, mutate) in mutations {
        let mut changed = signed.clone();
        mutate(&mut changed.statement);
        assert_ne!(
            changed.statement.signing_bytes(),
            signed.statement.signing_bytes(),
            "{field}"
        );
        let parsed = SignedApproval::from_line(&changed.to_line()).expect(field);
        assert_eq!(
            reason(&verify(&parsed, &trusted, &expected())),
            Some("signature does not match"),
            "{field}"
        );
    }

    let mut flipped = signed;
    flipped.signature[0] ^= 1;
    assert_eq!(
        reason(&verify(&flipped, &trusted, &expected())),
        Some("signature does not match")
    );
}

#[test]
fn encoded_newlines_and_equals_cannot_forge_a_field() {
    let key = new_key();
    let trusted = FixedApprovers::new(vec![FixedKey::trusted("alice", key.public.clone())]);
    let mut tricky = statement();
    tricky.change_id = "a\napprover=evil".into();
    tricky.commit = "a%0Aapprover=evil".into();
    tricky.amend_patch_id = "100%,=\r".into();
    tricky.base = Some("-".into());
    tricky.adopted = vec!["x,y".into(), String::new(), "%2C".into()];
    tricky.method = Method::Paired {
        requested_on: "host\nmethod=keyring".into(),
    };
    let signed = sign_with(&key.pkcs8, tricky).expect("sign");

    let bytes = signed.statement.signing_bytes();
    let text = String::from_utf8(bytes).expect("utf-8");
    assert_eq!(text.lines().count(), 13, "the header and twelve fields");
    assert_eq!(text.matches("\napprover=").count(), 1);
    assert_eq!(text.matches("\nmethod=").count(), 1);
    assert!(text.contains("\nchange_id=a%0Aapprover%3Devil\n"));
    assert!(text.contains("\ncommit=a%250Aapprover%3Devil\n"));
    for line in text.lines().skip(1) {
        assert_eq!(line.matches('=').count(), 1, "{line}");
    }

    let parsed = SignedApproval::from_line(&signed.to_line()).expect("parse");
    assert_eq!(parsed.statement, signed.statement);
    let mut tricky_expected = expected();
    tricky_expected.change_id = "a\napprover=evil".into();
    assert!(matches!(
        verify(&parsed, &trusted, &tricky_expected),
        RowState::Weaker { .. }
    ));

    // Bytes with an injected second approver line are not a statement at all.
    let forged = text.replacen("\napprover=alice\n", "\napprover=alice\napprover=evil\n", 1);
    assert!(ApprovalStatement::from_signing_bytes(forged.as_bytes()).is_err());
    // A value written with a raw = or a non-canonical escape is refused.
    let raw_equals = text.replacen("\nproject_id=project-1\n", "\nproject_id=a=b\n", 1);
    assert!(ApprovalStatement::from_signing_bytes(raw_equals.as_bytes()).is_err());
    let lowercase = text.replacen("%0A", "%0a", 1);
    assert_eq!(
        ApprovalStatement::from_signing_bytes(lowercase.as_bytes()),
        Err(LineError::NotCanonical)
    );
}

#[test]
fn untrusted_keys_and_mismatched_statements_give_the_fixed_reasons() {
    let at = base_time();
    let alice = new_key();
    let stranger = new_key();
    let chainless = new_key();
    let retired_early = new_key();
    let retired_now = new_key();
    let retired_later = new_key();
    let retired = |key: &Key, retired_at| FixedKey {
        retired_at: Some(retired_at),
        ..FixedKey::trusted("alice", key.public.clone())
    };
    let trusted = FixedApprovers::new(vec![
        FixedKey::trusted("alice", alice.public.clone()),
        FixedKey {
            chained: false,
            ..FixedKey::trusted("alice", chainless.public.clone())
        },
        retired(&retired_early, at - Duration::hours(1)),
        retired(&retired_now, at),
        retired(&retired_later, at + Duration::hours(1)),
    ]);
    let check = |key: &Key, statement: ApprovalStatement, expected: &Expected| {
        let signed = sign_with(&key.pkcs8, statement).expect("sign");
        verify(&signed, &trusted, expected)
    };

    let cases: Vec<(&str, &Key, ApprovalStatement, Expected, Option<&str>)> = vec![
        (
            "unknown key",
            &stranger,
            statement(),
            expected(),
            Some("unknown approval key"),
        ),
        (
            "no chain",
            &chainless,
            statement(),
            expected(),
            Some("approval key has no valid chain"),
        ),
        (
            "retired before",
            &retired_early,
            statement(),
            expected(),
            Some("key retired before the approval"),
        ),
        (
            "retired at the approval",
            &retired_now,
            statement(),
            expected(),
            Some("key retired before the approval"),
        ),
        (
            "retired after",
            &retired_later,
            statement(),
            expected(),
            None,
        ),
        (
            "wrong approver",
            &alice,
            ApprovalStatement {
                approver: "mallory".into(),
                ..statement()
            },
            expected(),
            Some("approver does not match the key"),
        ),
        (
            "wrong change",
            &alice,
            statement(),
            Expected {
                change_id: "change-2".into(),
                ..expected()
            },
            Some("statement is for another change"),
        ),
        (
            "wrong project",
            &alice,
            statement(),
            Expected {
                project_id: "project-2".into(),
                ..expected()
            },
            Some("statement is for another change"),
        ),
        (
            "wrong author version",
            &alice,
            statement(),
            Expected {
                author_patch_id: "other".into(),
                ..expected()
            },
            Some("statement is for another change"),
        ),
        (
            "wrong basis",
            &alice,
            statement(),
            Expected {
                basis: Basis::Edit,
                ..expected()
            },
            Some("statement is for another change"),
        ),
    ];
    for (name, key, statement, expected, want) in cases {
        let state = check(key, statement, &expected);
        assert_eq!(reason(&state), want, "{name}");
        if let RowState::Unverified { claimed_by, .. } = &state {
            assert!(!claimed_by.is_empty(), "{name}");
        }
    }

    assert_eq!(
        verify_line(None, "alice", &trusted, &expected()),
        RowState::unsigned("alice")
    );
    assert_eq!(reason(&RowState::unsigned("alice")), Some("no signature"));
}

#[test]
fn malformed_lines_are_errors() {
    let key = new_key();
    let signed = sign_with(&key.pkcs8, statement()).expect("sign");
    let line = signed.to_line();
    let parts: Vec<&str> = line.split('.').collect();
    let encode = |bytes: &[u8]| URL_SAFE_NO_PAD.encode(bytes);
    let bytes = signed.statement.signing_bytes();

    let mut not_utf8 = bytes.clone();
    not_utf8[30] = 0xff;
    let unknown_basis = String::from_utf8(bytes.clone())
        .expect("utf-8")
        .replace("basis=land", "basis=merge");
    let malformed = vec![
        String::new(),
        "ba1".to_string(),
        format!("ba1.{}", parts[1]),
        format!("{line}.extra"),
        format!("ba2.{}.{}", parts[1], parts[2]),
        format!("BA1.{}.{}", parts[1], parts[2]),
        format!("ba1.{}!.{}", parts[1], parts[2]),
        format!("ba1.{}.{}=", parts[1], parts[2]),
        format!("ba1.{}.{}", encode(&not_utf8), parts[2]),
        format!("ba1.{}.{}", encode(&bytes[..bytes.len() / 2]), parts[2]),
        format!("ba1.{}.{}", encode(&bytes[..bytes.len() - 1]), parts[2]),
        format!("ba1.{}.{}", encode(b"bongos-approval/2\n"), parts[2]),
        format!("ba1.{}.{}", encode(unknown_basis.as_bytes()), parts[2]),
        format!("ba1..{}", parts[2]),
    ];
    for bad in malformed {
        assert!(SignedApproval::from_line(&bad).is_err(), "{bad:?}");
    }
    for cut in 0..line.len() {
        // Any truncation is an error or, at worst, a statement that does not verify.
        if let Ok(parsed) = SignedApproval::from_line(&line[..cut]) {
            let trusted = FixedApprovers::new(vec![FixedKey::trusted("alice", key.public.clone())]);
            assert!(matches!(
                verify(&parsed, &trusted, &expected()),
                RowState::Unverified { .. }
            ));
        }
    }

    let trusted = FixedApprovers::new(vec![FixedKey::trusted("alice", key.public)]);
    assert_eq!(
        reason(&verify_line(
            Some("ba1.garbage"),
            "alice",
            &trusted,
            &expected()
        )),
        Some("signature does not match")
    );
}

#[test]
fn unverified_words_never_say_approved() {
    let reasons = [
        UnverifiedReason::NoSignature,
        UnverifiedReason::SignatureMismatch,
        UnverifiedReason::UnknownKey,
        UnverifiedReason::NoValidChain,
        UnverifiedReason::KeyRetired,
        UnverifiedReason::OtherChange,
        UnverifiedReason::ApproverMismatch,
        UnverifiedReason::RootChanged,
    ];
    for reason in reasons {
        let state = RowState::Unverified {
            claimed_by: "mallory".into(),
            reason,
        };
        let (text, tone) = words(&ApprovalView::Row { state: &state });
        assert_eq!(
            text,
            format!("unverified approval claimed by mallory: {}", reason.text())
        );
        assert_eq!(tone, Tone::Error);
        assert!(!text.contains("approved"), "{text}");
        for mark in ['\u{2713}', '\u{2714}', '\u{2705}', '\u{2611}'] {
            assert!(!text.contains(mark), "{text}");
        }
    }

    let verified = RowState::Verified {
        approver: "alice".into(),
        method: Method::Keyring,
    };
    assert_eq!(
        words(&ApprovalView::Row { state: &verified }),
        (
            "approved by alice, verified (signed with alice's approval key)".to_string(),
            Tone::Normal
        )
    );
    assert_eq!(
        words(&ApprovalView::Grant { approver: "alice" }),
        (
            "approved by alice's earlier grant, verified".to_string(),
            Tone::Normal
        )
    );
    assert_eq!(
        words(&ApprovalView::PreFeature),
        (
            "no verifiable approval (landed before approval integrity)".to_string(),
            Tone::Muted
        )
    );
}

#[test]
fn paired_and_test_store_approvals_verify_as_weaker() {
    let key = new_key();
    let trusted = FixedApprovers::new(vec![FixedKey::trusted("alice", key.public.clone())]);
    let cases = [
        (
            Method::Paired {
                requested_on: "laptop".into(),
            },
            "approved by alice, weaker verification: confirmed by pairing from another machine",
        ),
        (
            Method::TestStore,
            "approved by alice, weaker verification: test key store (debug build)",
        ),
    ];
    for (method, want) in cases {
        let signed = sign_with(
            &key.pkcs8,
            ApprovalStatement {
                method: method.clone(),
                ..statement()
            },
        )
        .expect("sign");
        let state = verify(&signed, &trusted, &expected());
        assert!(
            matches!(&state, RowState::Weaker { method: m, .. } if *m == method),
            "{state:?}"
        );
        assert_eq!(
            words(&ApprovalView::Row { state: &state }),
            (want.to_string(), Tone::Warning)
        );
    }
}

#[test]
fn a_line_signed_by_someone_else_does_not_verify_for_the_claimed_row() {
    let alice = new_key();
    let bob = new_key();
    let trusted = FixedApprovers::new(vec![
        FixedKey::trusted("alice", alice.public),
        FixedKey::trusted("bob", bob.public),
    ]);
    let line = sign_with(
        &bob.pkcs8,
        ApprovalStatement {
            approver: "bob".into(),
            ..statement()
        },
    )
    .expect("sign")
    .to_line();

    assert_eq!(
        verify_line(Some(&line), "alice", &trusted, &expected()),
        RowState::Unverified {
            claimed_by: "alice".into(),
            reason: UnverifiedReason::ApproverMismatch,
        }
    );
    let state = verify_line(Some(&line), "bob", &trusted, &expected());
    assert_eq!(
        words(&ApprovalView::Row { state: &state }).0,
        "approved by bob, verified (signed with bob's approval key)"
    );
}

#[test]
fn an_empty_trusted_list_verifies_nothing() {
    let key = new_key();
    let empty = FixedApprovers::default();
    let signed = sign_with(&key.pkcs8, statement()).expect("sign");
    assert_eq!(
        verify(&signed, &empty, &expected()),
        RowState::Unverified {
            claimed_by: "alice".into(),
            reason: UnverifiedReason::UnknownKey,
        }
    );
    assert_eq!(empty.root_key_id(), None);
    assert_ne!(
        empty.fingerprint(),
        FixedApprovers::new(vec![FixedKey::trusted("alice", key.public)]).fingerprint()
    );
}

fn grant(scope: GrantScope) -> ApprovalGrant {
    ApprovalGrant {
        grant_id: "grant-1".into(),
        project_id: "project-1".into(),
        approver: "alice".into(),
        key_id: String::new(),
        scope,
        created_at: base_time(),
        expires_at: base_time() + Duration::hours(1),
    }
}

fn facts(change_id: &str, author_kind: AuthorKind, task_path: &[&str]) -> ChangeFacts {
    ChangeFacts {
        project_id: "project-1".into(),
        change_id: change_id.into(),
        author_kind,
        task_path: task_path.iter().map(|task| task.to_string()).collect(),
    }
}

fn no_revocations() -> HashSet<String> {
    HashSet::new()
}

#[test]
fn a_grant_covers_its_named_change_and_not_another() {
    let key = new_key();
    let trusted = FixedApprovers::new(vec![FixedKey::trusted("alice", key.public.clone())]);
    let signed = sign_grant_with(
        &key.pkcs8,
        grant(GrantScope::Changes(vec![
            "change-1".into(),
            "a,b=c\n".into(),
        ])),
    )
    .expect("sign");
    let line = signed.to_line();
    assert!(line.starts_with("bag1."));
    let parsed = SignedGrant::from_line(&line).expect("parse");
    assert_eq!(parsed, signed);
    assert_eq!(verify_grant(&parsed, &trusted), Ok(()));

    let now = base_time() + Duration::minutes(5);
    let revoked = no_revocations();
    let named = facts("change-1", AuthorKind::Agent, &[]);
    assert_eq!(covers(&parsed.grant, &named, now, &revoked), Ok(()));
    let tricky = facts("a,b=c\n", AuthorKind::Agent, &[]);
    assert_eq!(covers(&parsed.grant, &tricky, now, &revoked), Ok(()));
    assert_eq!(
        covers(
            &parsed.grant,
            &facts("change-2", AuthorKind::Agent, &[]),
            now,
            &revoked
        ),
        Err(NotCovered::ChangeNotNamed)
    );
    let other_project = ChangeFacts {
        project_id: "project-2".into(),
        ..named.clone()
    };
    assert_eq!(
        covers(&parsed.grant, &other_project, now, &revoked),
        Err(NotCovered::OtherProject)
    );
    assert_eq!(first_covering(&[], &named, now, &revoked), None);
    assert_eq!(
        first_covering(std::slice::from_ref(&parsed.grant), &named, now, &revoked),
        Some(&parsed.grant)
    );

    // A changed field or signature no longer verifies; tampered bytes do not parse.
    let mut changed = parsed.clone();
    changed.grant.expires_at += Duration::days(365);
    let changed = SignedGrant::from_line(&changed.to_line()).expect("parse");
    assert_eq!(
        verify_grant(&changed, &trusted),
        Err(UnverifiedReason::SignatureMismatch)
    );
    let text = String::from_utf8(parsed.grant.signing_bytes()).expect("utf-8");
    assert!(text.starts_with("bongos-approval-grant/1\ngrant_id=grant-1\n"));
    for forged in [
        text.replacen("scope=changes,2,", "scope=changes,3,", 1),
        text.replacen("\napprover=alice\n", "\napprover=alice\napprover=evil\n", 1),
        text.replacen("bongos-approval-grant/1", "bongos-approval-grant/2", 1),
        text.replacen("scope=changes", "scope=everything", 1),
    ] {
        assert!(ApprovalGrant::parse(forged.as_bytes()).is_err(), "{forged}");
    }
    assert!(SignedGrant::from_line(&line.replacen("bag1.", "ba1.", 1)).is_err());
}

#[test]
fn a_class_grant_covers_changes_inside_its_task_subtree_only() {
    let key = new_key();
    let signed = sign_grant_with(
        &key.pkcs8,
        grant(GrantScope::Class {
            author_kind: AuthorKind::Agent,
            within_task: Some("task-parent".into()),
        }),
    )
    .expect("sign");
    let grant = SignedGrant::from_line(&signed.to_line())
        .expect("parse")
        .grant;
    let now = base_time() + Duration::minutes(5);
    let revoked = no_revocations();

    let inside = facts(
        "change-1",
        AuthorKind::Agent,
        &["task-child", "task-parent", "root"],
    );
    let the_task_itself = facts("change-2", AuthorKind::Agent, &["task-parent", "root"]);
    let outside = facts("change-3", AuthorKind::Agent, &["task-sibling", "root"]);
    let no_task = facts("change-4", AuthorKind::Agent, &[]);
    let by_a_person = facts(
        "change-5",
        AuthorKind::Person,
        &["task-child", "task-parent"],
    );
    assert_eq!(covers(&grant, &inside, now, &revoked), Ok(()));
    assert_eq!(covers(&grant, &the_task_itself, now, &revoked), Ok(()));
    assert_eq!(
        covers(&grant, &outside, now, &revoked),
        Err(NotCovered::OutsideTask)
    );
    assert_eq!(
        covers(&grant, &no_task, now, &revoked),
        Err(NotCovered::OutsideTask)
    );
    assert_eq!(
        covers(&grant, &by_a_person, now, &revoked),
        Err(NotCovered::OtherAuthorKind)
    );

    let anywhere = sign_grant_with(
        &key.pkcs8,
        ApprovalGrant {
            scope: GrantScope::Class {
                author_kind: AuthorKind::Agent,
                within_task: None,
            },
            ..grant
        },
    )
    .expect("sign");
    let anywhere = SignedGrant::from_line(&anywhere.to_line())
        .expect("parse")
        .grant;
    assert_eq!(covers(&anywhere, &outside, now, &revoked), Ok(()));
    assert_eq!(covers(&anywhere, &no_task, now, &revoked), Ok(()));
}

#[test]
fn a_grant_expires_exactly_at_its_expiry_time() {
    let grant = grant(GrantScope::Changes(vec!["change-1".into()]));
    let change = facts("change-1", AuthorKind::Agent, &[]);
    let revoked = no_revocations();
    let expires_at = grant.expires_at;
    assert_eq!(
        covers(
            &grant,
            &change,
            expires_at - Duration::nanoseconds(1),
            &revoked
        ),
        Ok(())
    );
    assert_eq!(
        covers(&grant, &change, expires_at - Duration::seconds(1), &revoked),
        Ok(())
    );
    assert_eq!(
        covers(&grant, &change, expires_at, &revoked),
        Err(NotCovered::Expired)
    );
    assert_eq!(
        covers(&grant, &change, expires_at + Duration::seconds(1), &revoked),
        Err(NotCovered::Expired)
    );
    assert_eq!(covers(&grant, &change, grant.created_at, &revoked), Ok(()));
    assert_eq!(
        covers(
            &grant,
            &change,
            grant.created_at - Duration::nanoseconds(1),
            &revoked
        ),
        Err(NotCovered::NotYetValid)
    );
}

#[test]
fn a_revoked_grant_covers_nothing() {
    let grant = grant(GrantScope::Changes(vec!["change-1".into()]));
    let change = facts("change-1", AuthorKind::Agent, &[]);
    let now = base_time() + Duration::minutes(5);
    let revoked: HashSet<String> = ["grant-1".to_string()].into_iter().collect();
    let other_revoked: HashSet<String> = ["grant-2".to_string()].into_iter().collect();
    assert_eq!(
        covers(&grant, &change, now, &revoked),
        Err(NotCovered::Revoked)
    );
    assert_eq!(covers(&grant, &change, now, &other_revoked), Ok(()));
    assert_eq!(
        first_covering(std::slice::from_ref(&grant), &change, now, &revoked),
        None
    );
}

fn paired_statement() -> ApprovalStatement {
    ApprovalStatement {
        method: Method::Paired {
            requested_on: "laptop".into(),
        },
        key_id: "0123456789abcdef".into(),
        ..statement()
    }
}

#[test]
fn a_tampered_pairing_line_is_rejected() {
    let request = paired_statement();
    let line = request_line(&request).expect("request line");
    assert!(line.starts_with("bap1."));
    assert_eq!(parse_request(&line), Ok(request.clone()));
    assert_eq!(
        request_line(&statement()),
        Err(PairingError::NotPaired),
        "only a paired statement makes a request"
    );

    for bad in [
        String::new(),
        "bap1".to_string(),
        line.replacen("bap1.", "bap2.", 1),
        line.replacen("bap1.", "ba1.", 1),
        format!("{line}."),
        format!("{line}!"),
        format!(
            "bap1.{}",
            URL_SAFE_NO_PAD.encode(statement().signing_bytes())
        ),
        format!("bap1.{}", URL_SAFE_NO_PAD.encode(b"bongos-approval/1\n")),
    ] {
        assert!(parse_request(&bad).is_err(), "{bad:?}");
    }

    let code = pairing_code(&request.signing_bytes());
    let alphabet: Vec<char> = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_."
        .chars()
        .collect();
    for (index, original) in line.char_indices() {
        for replacement in [alphabet[0], alphabet[27], alphabet[60]] {
            if replacement == original {
                continue;
            }
            let mut tampered = line.clone();
            tampered.replace_range(index..index + original.len_utf8(), &replacement.to_string());
            if let Ok(parsed) = parse_request(&tampered) {
                assert_ne!(parsed, request, "{tampered}");
                assert_ne!(parsed.signing_bytes(), request.signing_bytes());
                assert_ne!(pairing_code(&parsed.signing_bytes()), code, "{tampered}");
            }
        }
    }

    // A response is accepted only for its request and verifies only with its signature.
    let key = new_key();
    let trusted = FixedApprovers::new(vec![FixedKey::trusted("alice", key.public.clone())]);
    let mut to_sign = request.clone();
    to_sign.key_id = key_id(&key.public);
    let signed = sign_with(&key.pkcs8, to_sign.clone()).expect("sign");
    let response = response_line(&signed);
    assert!(response.starts_with("bar1."));
    assert_eq!(parse_response(&response, &to_sign), Ok(signed.clone()));
    assert_eq!(
        parse_response(&response, &request),
        Err(PairingError::OtherRequest)
    );
    assert!(parse_response(&signed.to_line(), &to_sign).is_err());
    for (index, original) in response.char_indices().skip("bar1.".len()) {
        let replacement = if original == 'A' { 'B' } else { 'A' };
        let mut tampered = response.clone();
        tampered.replace_range(index..index + original.len_utf8(), &replacement.to_string());
        if let Ok(parsed) = parse_response(&tampered, &to_sign) {
            assert!(
                matches!(
                    verify(&parsed, &trusted, &expected()),
                    RowState::Unverified { .. }
                ),
                "{tampered}"
            );
        }
    }
}

#[test]
fn the_pairing_code_is_the_same_on_both_machines() {
    let request = paired_statement();
    let requesting_side = pairing_code(&request.signing_bytes());
    let line = request_line(&request).expect("request line");
    let key_side = pairing_code(&parse_request(&line).expect("parse").signing_bytes());
    assert_eq!(requesting_side, key_side);
    assert_eq!(requesting_side.len(), 6);
    assert!(requesting_side.chars().all(|ch| ch.is_ascii_digit()));

    let other = ApprovalStatement {
        change_id: "change-2".into(),
        ..paired_statement()
    };
    assert_ne!(pairing_code(&other.signing_bytes()), requesting_side);
    // Zero-padded: SHA-256("") starts e3 b0 c4 42, and 0xe3b0c442 % 1_000_000 = 12610.
    assert_eq!(pairing_code(b""), "012610");
}

fn evidence(approval: Option<LandedApproval>) -> LandedEvidence {
    LandedEvidence {
        approval,
        approvers_fingerprint: fingerprint_of(&["alice key".into(), "bob key".into()]),
        root_key_id: "0123456789abcdef".into(),
    }
}

fn audit_input(evidence: Option<LandedEvidence>, landed_at: DateTime<Utc>) -> AuditInput {
    let has_trailer = evidence.is_some();
    AuditInput {
        evidence,
        landed_at,
        since: Some(base_time()),
        has_format_trailer: has_trailer,
        trailer_matches_record: has_trailer,
        signatures_verified: true,
        grant_covered_at_landing: true,
        squashed_without_amendments: false,
        patch_id_matches: true,
        weaker: None,
        unattended_setting: None,
    }
}

#[test]
fn classify_gives_pre_feature_only_before_since_without_a_format_trailer() {
    let before = base_time() - Duration::seconds(1);
    let at_since = base_time();
    let after = base_time() + Duration::days(1);

    assert_eq!(
        classify(&audit_input(None, before)),
        LandingState::PreFeature
    );
    assert_eq!(
        classify(&AuditInput {
            since: None,
            ..audit_input(None, after)
        }),
        LandingState::PreFeature
    );
    let outside = LandingState::Failing {
        claimed: String::new(),
        reason: OUTSIDE_VERIFIED_PATH.into(),
    };
    assert_eq!(classify(&audit_input(None, at_since)), outside);
    assert_eq!(classify(&audit_input(None, after)), outside);
    for (landed_at, since) in [
        (before, Some(at_since)),
        (after, None),
        (at_since, Some(at_since)),
    ] {
        let with_trailer = AuditInput {
            has_format_trailer: true,
            since,
            ..audit_input(None, landed_at)
        };
        assert_eq!(
            classify(&with_trailer),
            LandingState::Failing {
                claimed: String::new(),
                reason: EVIDENCE_DIFFERS.into()
            },
            "{landed_at} {since:?}"
        );
    }
}

#[test]
fn classify_judges_evidence_after_since() {
    let after = base_time() + Duration::hours(1);
    let person = || {
        Some(evidence(Some(LandedApproval::Person {
            rows: vec!["ba1.bad".into()],
        })))
    };
    let failing = |reason: &str, claimed: &str| LandingState::Failing {
        claimed: claimed.into(),
        reason: reason.into(),
    };

    assert_eq!(
        classify(&audit_input(
            Some(evidence(Some(LandedApproval::Person { rows: Vec::new() }))),
            after
        )),
        failing(OUTSIDE_VERIFIED_PATH, "")
    );
    assert_eq!(
        classify(&AuditInput {
            signatures_verified: false,
            ..audit_input(person(), after)
        }),
        failing(OUTSIDE_VERIFIED_PATH, "unknown")
    );

    assert_eq!(classify(&audit_input(person(), after)), LandingState::Ok);
    // Evidence makes a landing before `since` no longer pre-feature.
    assert_eq!(
        classify(&audit_input(person(), base_time() - Duration::days(1))),
        LandingState::Ok
    );
    assert_eq!(
        classify(&AuditInput {
            trailer_matches_record: false,
            ..audit_input(person(), after)
        }),
        failing(EVIDENCE_DIFFERS, "unknown")
    );
    assert_eq!(
        classify(&AuditInput {
            grant_covered_at_landing: false,
            ..audit_input(
                Some(evidence(Some(LandedApproval::Grant {
                    grant: "bag1.bad".into(),
                    row: "ba1.bad".into(),
                }))),
                after
            )
        }),
        failing(GRANT_NOT_COVERING, "unknown")
    );
    assert_eq!(
        classify(&AuditInput {
            squashed_without_amendments: true,
            patch_id_matches: false,
            ..audit_input(person(), after)
        }),
        failing(DIFFERENT_VERSION, "unknown")
    );
    assert_eq!(
        classify(&AuditInput {
            weaker: Some(WeakerReason::Paired),
            ..audit_input(person(), after)
        }),
        LandingState::Weaker {
            reason: "confirmed by pairing from another machine".into()
        }
    );
    // A test key store's approval is weaker too, as the verify view shows it.
    assert_eq!(
        classify(&AuditInput {
            weaker: Some(WeakerReason::TestStore),
            ..audit_input(person(), after)
        }),
        LandingState::Weaker {
            reason: "test key store (debug build)".into()
        }
    );
    assert_eq!(
        classify(&audit_input(
            Some(evidence(Some(LandedApproval::Automatic {
                line: "auto".into()
            }))),
            after
        )),
        LandingState::Automatic
    );
    let unattended = |setting| AuditInput {
        unattended_setting: setting,
        ..audit_input(
            Some(evidence(Some(LandedApproval::Automatic {
                line: "approved automatically: unattended approvals (x)".into(),
            }))),
            after,
        )
    };
    assert_eq!(classify(&unattended(Some(true))), LandingState::Unattended);
    assert_eq!(
        classify(&unattended(Some(false))),
        failing(UNATTENDED_WITHOUT_SETTING, "automatic")
    );
    assert_eq!(classify(&unattended(None)), LandingState::Automatic);
    assert_eq!(
        classify(&AuditInput {
            trailer_matches_record: false,
            ..unattended(Some(true))
        }),
        failing(EVIDENCE_DIFFERS, "automatic")
    );
    assert_eq!(
        classify(&audit_input(
            Some(evidence(Some(LandedApproval::Unsigned {
                names: vec!["mallory".into(), "eve".into()]
            }))),
            after
        )),
        failing(OUTSIDE_VERIFIED_PATH, "mallory, eve")
    );
}

#[test]
fn trailer_text_round_trips_for_every_kind_of_approval() {
    let cases = [
        None,
        Some(LandedApproval::Person { rows: Vec::new() }),
        Some(LandedApproval::Person {
            rows: vec!["ba1.one.sig".into(), "ba1.two.sig".into()],
        }),
        Some(LandedApproval::Grant {
            grant: "bag1.grant.sig".into(),
            row: "ba1.row.sig".into(),
        }),
        Some(LandedApproval::Automatic {
            line: "automatic: rule=x, 100%\nnext".into(),
        }),
        Some(LandedApproval::Unsigned {
            names: vec!["mallory".into(), String::new(), "eve: the\nsecond".into()],
        }),
        Some(LandedApproval::Unsigned {
            names: vec!["  padded  ".into(), " ".into()],
        }),
        Some(LandedApproval::Unsigned { names: Vec::new() }),
    ];
    for approval in cases {
        let evidence = evidence(approval);
        let text = trailer_text(&evidence);
        assert!(text.starts_with("Bongos-Approval-Format: 1\n"), "{text}");
        let message = format!("land the change\n\nSigned-off-by: someone\n{text}");
        let trailers = parse_trailer_text(&message);
        assert!(has_format_trailer(&trailers));
        assert_eq!(trailers.len(), text.lines().count() + 1);
        assert_eq!(from_trailer(&trailers), Ok(evidence.clone()), "{text}");
        assert_eq!(from_trailer(&to_trailer(&evidence)), Ok(evidence));
    }

    let no_format = parse_trailer_text("land the change\n\nSigned-off-by: someone\n");
    assert!(!has_format_trailer(&no_format));
    assert_eq!(from_trailer(&no_format), Err(TrailerError::NoFormat));
    let future = trailer_text(&evidence(None)).replacen("Format: 1", "Format: 2", 1);
    assert_eq!(
        from_trailer(&parse_trailer_text(&future)),
        Err(TrailerError::UnknownFormat("2".into()))
    );
    for approval in [
        LandedApproval::Person {
            rows: vec!["ba1.one.sig".into(), "ba1.two.sig".into()],
        },
        LandedApproval::Unsigned {
            names: vec!["eve".into()],
        },
    ] {
        let mut trailers = to_trailer(&evidence(Some(approval)));
        let index = trailers
            .iter()
            .position(|(key, _)| key == "Bongos-Approval-Row" || key == "Bongos-Approval-Unsigned")
            .unwrap();
        trailers[index].1 = "%zz".into();
        assert!(matches!(from_trailer(&trailers), Err(TrailerError::Bad(_))));
    }
    let truncated = trailer_text(&evidence(None)).replacen("Bongos-Approvers-Root", "X", 1);
    assert!(from_trailer(&parse_trailer_text(&truncated)).is_err());

    assert_ne!(
        fingerprint_of(&["ab".into(), "c".into()]),
        fingerprint_of(&["a".into(), "bc".into()])
    );
    assert_eq!(fingerprint_of(&[]).len(), 64);
}

#[test]
fn caveat_holds_when_agent_steps_are_not_confined() {
    let text = caveat(false, true);
    assert_eq!(text, Some("weaker (unconfined agents can reach the key)"));
    assert_eq!(caveat(false, false), text);
}

#[test]
fn caveat_holds_when_chat_agents_are_not_confined_and_only_both_confined_clears_it() {
    assert_eq!(
        caveat(true, false),
        Some("weaker (unconfined agents can reach the key)")
    );
    assert_eq!(caveat(true, true), None);
}

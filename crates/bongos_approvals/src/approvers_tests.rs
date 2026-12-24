//! The signed chain of trusted approvers: root enrollment by a person's approval, chain-signed
//! entries and retirements, the pinned root and its re-enrollment. Every test uses its own
//! temporary directory, the in-memory key store and one fixed time that others are offsets from.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};

use bongos_approvals_model::{
    ApprovalStatement, ApproverEntry, Basis, Expected, KeyLookup, Method, RowState,
    TrustedApprovers, UnverifiedReason, sign_entry, sign_with, verify,
};
use bongos_work_model::PersonAtKeyboard;
use chrono::{DateTime, Duration, Utc};
use futures::executor::block_on;
use tempfile::TempDir;

use crate::approvers::{
    Enrollment, FileApprovers, add_signed, approvers_path, enroll_root, replace_entries,
    retire_signed, root_pin_path,
};
use crate::keys::{FakeKeyStore, KeyPair, load_or_create};
use crate::window::{ProcessKind, SharedKeyStore, TrustError, process_signer, re_enroll_key};

const ADA: &str = "Ada Lovelace";
const GRACE: &str = "Grace Hopper";

/// The fixed time every test time is an offset from.
fn base() -> DateTime<Utc> {
    DateTime::from_timestamp(1_700_000_000, 0).expect("a valid timestamp")
}

fn approvals() -> (TempDir, PathBuf) {
    let root = TempDir::new().unwrap();
    let dir = root.path().join("approvals");
    (root, dir)
}

fn statement(approver: &str, at: DateTime<Utc>) -> ApprovalStatement {
    ApprovalStatement {
        project_id: "project-1".into(),
        change_id: "change-1".into(),
        author_patch_id: "author-patch".into(),
        amend_patch_id: "amend-patch".into(),
        commit: "c0ffee".into(),
        base: None,
        adopted: Vec::new(),
        basis: Basis::Approve,
        approver: approver.into(),
        key_id: String::new(),
        method: Method::Keyring,
        at,
    }
}

fn expected() -> Expected {
    Expected {
        project_id: "project-1".into(),
        change_id: "change-1".into(),
        author_patch_id: "author-patch".into(),
        basis: Basis::Approve,
    }
}

/// The state of an approval by `key` of `approver`, verified against `dir`'s approvers as read now.
fn approval_state(dir: &Path, key: &KeyPair, approver: &str, at: DateTime<Utc>) -> RowState {
    let signed = sign_with(key.pkcs8(), statement(approver, at)).unwrap();
    verify(&signed, &FileApprovers::load(dir).unwrap(), &expected())
}

fn unverified(approver: &str, reason: UnverifiedReason) -> RowState {
    RowState::Unverified {
        claimed_by: approver.into(),
        reason,
    }
}

fn verified(approver: &str) -> RowState {
    RowState::Verified {
        approver: approver.into(),
        method: Method::Keyring,
    }
}

/// An entry for `key` of `approver`, signed by `signer`.
fn entry_signed_by(
    signer: &KeyPair,
    key: &KeyPair,
    approver: &str,
    at: DateTime<Utc>,
) -> ApproverEntry {
    sign_entry(
        signer.pkcs8(),
        ApproverEntry {
            approver: approver.into(),
            key_id: key.key_id().into(),
            public_key: key.public_key().to_vec(),
            added_at: at,
            retired_at: None,
            signed_by: String::new(),
            chain_signature: Vec::new(),
        },
    )
    .unwrap()
}

/// `dir` with `root` of `GRACE` enrolled as the root at `base()`.
fn with_root(dir: &Path) -> KeyPair {
    let root = KeyPair::generate().unwrap();
    let enrolled = enroll_root(dir, &root, GRACE, base()).unwrap();
    assert!(matches!(enrolled, Enrollment::Enrolled(_)), "{enrolled:?}");
    root
}

fn entries(dir: &Path) -> Vec<ApproverEntry> {
    FileApprovers::load(dir).unwrap().entries().to_vec()
}

#[test]
fn a_first_approval_enrolls_a_self_signed_root() {
    let (_root, dir) = approvals();
    let store = Arc::new(FakeKeyStore::new());
    let shared: SharedKeyStore = store.clone();
    let signer = process_signer(ProcessKind::Window, shared, &dir).unwrap();
    let at = base();

    // Empty state: no entries, so every key is unknown.
    let before = FileApprovers::load(&dir).unwrap();
    assert!(before.entries().is_empty());
    assert_eq!(before.root_key_id(), None);

    let signed = block_on(signer.sign(statement(ADA, at))).unwrap();

    let key = block_on(load_or_create(&*store, &dir, ADA)).unwrap();
    assert_eq!(store.created(), 1);
    let listed = entries(&dir);
    assert_eq!(listed.len(), 1);
    let root = &listed[0];
    assert_eq!(root.key_id, key.key_id());
    assert_eq!(root.signed_by, key.key_id());
    assert_eq!(root.approver, ADA);
    assert_eq!(root.added_at, at);
    assert!(root.claims_root());
    let approvers = FileApprovers::load(&dir).unwrap();
    assert_eq!(approvers.root_key_id().as_deref(), Some(key.key_id()));
    assert!(root_pin_path(&dir).exists());
    assert_eq!(verify(&signed, &approvers, &expected()), verified(ADA));

    // A second approval changes nothing.
    let written = std::fs::read(approvers_path(&dir)).unwrap();
    block_on(signer.sign(statement(ADA, at + Duration::minutes(1)))).unwrap();
    assert_eq!(std::fs::read(approvers_path(&dir)).unwrap(), written);
}

#[test]
fn a_plain_appended_entry_is_untrusted() {
    let (_root, dir) = approvals();
    let root = with_root(&dir);
    let plain = KeyPair::generate().unwrap();
    let mut list = entries(&dir);
    list.push(ApproverEntry {
        approver: ADA.into(),
        key_id: plain.key_id().into(),
        public_key: plain.public_key().to_vec(),
        added_at: base() + Duration::hours(1),
        retired_at: None,
        signed_by: String::new(),
        chain_signature: Vec::new(),
    });
    // Naming a trusted signer without its signature trusts nothing either.
    let named = KeyPair::generate().unwrap();
    list.push(ApproverEntry {
        approver: ADA.into(),
        key_id: named.key_id().into(),
        public_key: named.public_key().to_vec(),
        added_at: base() + Duration::hours(1),
        retired_at: None,
        signed_by: root.key_id().into(),
        chain_signature: vec![7; 64],
    });
    replace_entries(&dir, &list).unwrap();

    let at = base() + Duration::hours(2);
    for key in [&plain, &named] {
        assert_eq!(
            approval_state(&dir, key, ADA, at),
            unverified(ADA, UnverifiedReason::NoValidChain)
        );
    }
    assert_eq!(
        UnverifiedReason::NoValidChain.text(),
        "approval key has no valid chain"
    );
    assert_eq!(approval_state(&dir, &root, GRACE, at), verified(GRACE));
}

#[test]
fn an_entry_signed_by_a_trusted_key_is_trusted() {
    let (_root, dir) = approvals();
    let root = with_root(&dir);
    let ada = KeyPair::generate().unwrap();
    let ann = KeyPair::generate().unwrap();

    add_signed(
        &dir,
        &root,
        ADA,
        ada.public_key(),
        base() + Duration::hours(1),
    )
    .unwrap();
    // A key trusted through the root signs the next one in.
    add_signed(
        &dir,
        &ada,
        "Ann",
        ann.public_key(),
        base() + Duration::hours(2),
    )
    .unwrap();

    let at = base() + Duration::hours(3);
    assert_eq!(approval_state(&dir, &ada, ADA, at), verified(ADA));
    assert_eq!(approval_state(&dir, &ann, "Ann", at), verified("Ann"));
    let listed = entries(&dir);
    assert_eq!(listed[1].signed_by, root.key_id());
    assert_eq!(listed[2].signed_by, ada.key_id());
}

#[test]
fn an_entry_signed_by_an_untrusted_key_is_not_trusted() {
    let (_root, dir) = approvals();
    with_root(&dir);
    let stranger = KeyPair::generate().unwrap();
    let ada = KeyPair::generate().unwrap();
    let mut list = entries(&dir);
    list.push(entry_signed_by(
        &stranger,
        &ada,
        ADA,
        base() + Duration::hours(1),
    ));
    replace_entries(&dir, &list).unwrap();

    let at = base() + Duration::hours(2);
    assert_eq!(
        approval_state(&dir, &ada, ADA, at),
        unverified(ADA, UnverifiedReason::NoValidChain)
    );

    // Signing through the app with an untrusted key is refused before anything is written.
    let written = std::fs::read(approvers_path(&dir)).unwrap();
    let other = KeyPair::generate().unwrap();
    let refused = add_signed(&dir, &stranger, "Other", other.public_key(), at).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::PermissionDenied);
    assert_eq!(std::fs::read(approvers_path(&dir)).unwrap(), written);
}

#[test]
fn a_tampered_entry_field_breaks_its_signature() {
    let (_root, dir) = approvals();
    let root = with_root(&dir);
    let ada = KeyPair::generate().unwrap();
    add_signed(
        &dir,
        &root,
        ADA,
        ada.public_key(),
        base() + Duration::hours(1),
    )
    .unwrap();
    let good = entries(&dir);
    let at = base() + Duration::hours(2);
    assert_eq!(approval_state(&dir, &ada, ADA, at), verified(ADA));

    let tamperings: [(&str, fn(&mut ApproverEntry)); 4] = [
        ("approver", |entry| entry.approver.push('x')),
        ("added_at", |entry| entry.added_at -= Duration::days(1)),
        ("retired_at", |entry| {
            entry.retired_at = Some(entry.added_at + Duration::days(9))
        }),
        ("chain_signature", |entry| entry.chain_signature[0] ^= 1),
    ];
    for (field, tamper) in tamperings {
        let mut list = good.clone();
        tamper(&mut list[1]);
        let approver = list[1].approver.clone();
        replace_entries(&dir, &list).unwrap();
        let state = approval_state(&dir, &ada, &approver, at);
        assert_eq!(
            state,
            unverified(&approver, UnverifiedReason::NoValidChain),
            "{field}"
        );
    }

    // A tampered root trusts nothing below it.
    let mut list = good;
    list[0].approver.push('x');
    replace_entries(&dir, &list).unwrap();
    assert_eq!(FileApprovers::load(&dir).unwrap().root_key_id(), None);
    assert_ne!(approval_state(&dir, &ada, ADA, at), verified(ADA));
}

#[test]
fn a_retirement_needs_a_trusted_signer() {
    let (_root, dir) = approvals();
    let root = with_root(&dir);
    let ada = KeyPair::generate().unwrap();
    let added_at = base() + Duration::hours(1);
    add_signed(&dir, &root, ADA, ada.public_key(), added_at).unwrap();
    let retired_at = base() + Duration::hours(2);

    // A retirement signed by an untrusted key is ignored, and the app refuses to write one.
    let stranger = KeyPair::generate().unwrap();
    let mut list = entries(&dir);
    let mut retirement = entry_signed_by(&stranger, &ada, ADA, added_at);
    retirement.retired_at = Some(retired_at);
    let retirement = sign_entry(stranger.pkcs8(), retirement).unwrap();
    list.push(retirement);
    replace_entries(&dir, &list).unwrap();
    let approvers = FileApprovers::load(&dir).unwrap();
    assert_eq!(
        approvers.lookup(ada.key_id(), base() + Duration::hours(3)),
        KeyLookup::Trusted {
            approver: ADA.into(),
            public_key: ada.public_key().to_vec(),
        }
    );
    let refused = retire_signed(&dir, &stranger, ada.key_id(), retired_at).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::PermissionDenied);

    // Signed by a trusted key, it retires the key, which stays listed.
    retire_signed(&dir, &root, ada.key_id(), retired_at).unwrap();
    let approvers = FileApprovers::load(&dir).unwrap();
    assert_eq!(
        approvers.lookup(ada.key_id(), base() + Duration::hours(3)),
        KeyLookup::Retired {
            approver: ADA.into(),
            public_key: ada.public_key().to_vec(),
            retired_at,
        }
    );
    assert_eq!(
        approval_state(&dir, &ada, ADA, base() + Duration::hours(3)),
        unverified(ADA, UnverifiedReason::KeyRetired)
    );
    assert!(
        entries(&dir)
            .iter()
            .any(|entry| entry.key_id == ada.key_id() && entry.retired_at.is_none())
    );

    // A retired key signs nothing more into the chain.
    let late = KeyPair::generate().unwrap();
    let after = base() + Duration::hours(4);
    assert!(add_signed(&dir, &ada, "Late", late.public_key(), after).is_err());
    let mut list = entries(&dir);
    list.push(entry_signed_by(&ada, &late, "Late", after));
    replace_entries(&dir, &list).unwrap();
    assert_eq!(
        approval_state(&dir, &late, "Late", after),
        unverified("Late", UnverifiedReason::NoValidChain)
    );
}

/// A retirement of `key` of `approver` (listed at `added_at`), signed by `signer`.
fn retirement_signed_by(
    signer: &KeyPair,
    key: &KeyPair,
    approver: &str,
    added_at: DateTime<Utc>,
    retired_at: DateTime<Utc>,
) -> ApproverEntry {
    let mut entry = entry_signed_by(signer, key, approver, added_at);
    entry.retired_at = Some(retired_at);
    sign_entry(signer.pkcs8(), entry).unwrap()
}

#[test]
fn a_retired_key_cannot_sign_a_backdated_entry() {
    let (_root, dir) = approvals();
    let root = with_root(&dir);
    let ada = KeyPair::generate().unwrap();
    add_signed(
        &dir,
        &root,
        ADA,
        ada.public_key(),
        base() + Duration::hours(1),
    )
    .unwrap();

    // Before its retirement, Ada's key signs in a key at a time after its own addition, but not
    // one dated before it.
    let inside = KeyPair::generate().unwrap();
    let early = KeyPair::generate().unwrap();
    let mut list = entries(&dir);
    list.push(entry_signed_by(
        &ada,
        &inside,
        "Inside",
        base() + Duration::hours(2),
    ));
    list.push(entry_signed_by(
        &ada,
        &early,
        "Early",
        base() + Duration::minutes(30),
    ));
    replace_entries(&dir, &list).unwrap();
    retire_signed(&dir, &root, ada.key_id(), base() + Duration::hours(3)).unwrap();

    // Listed after the retirement, an entry dated before it trusts nothing.
    let late = KeyPair::generate().unwrap();
    let mut list = entries(&dir);
    list.push(entry_signed_by(
        &ada,
        &late,
        "Late",
        base() + Duration::hours(2),
    ));
    replace_entries(&dir, &list).unwrap();

    let at = base() + Duration::hours(4);
    assert_eq!(
        approval_state(&dir, &inside, "Inside", at),
        verified("Inside")
    );
    for (key, approver) in [(&early, "Early"), (&late, "Late")] {
        assert_eq!(
            approval_state(&dir, key, approver, at),
            unverified(approver, UnverifiedReason::NoValidChain),
            "{approver}"
        );
    }
}

#[test]
fn only_the_root_retires_the_root() {
    let (_root, dir) = approvals();
    let root = with_root(&dir);
    let ada = KeyPair::generate().unwrap();
    add_signed(
        &dir,
        &root,
        ADA,
        ada.public_key(),
        base() + Duration::hours(1),
    )
    .unwrap();
    let retired_at = base() + Duration::hours(2);

    let written = std::fs::read(approvers_path(&dir)).unwrap();
    let refused = retire_signed(&dir, &ada, root.key_id(), retired_at).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::PermissionDenied);
    assert_eq!(std::fs::read(approvers_path(&dir)).unwrap(), written);

    // One written by hand is ignored.
    let mut list = entries(&dir);
    list.push(retirement_signed_by(&ada, &root, GRACE, base(), retired_at));
    replace_entries(&dir, &list).unwrap();
    let at = base() + Duration::hours(3);
    assert_eq!(approval_state(&dir, &root, GRACE, at), verified(GRACE));

    // The root retires itself.
    retire_signed(&dir, &root, root.key_id(), retired_at).unwrap();
    assert_eq!(
        approval_state(&dir, &root, GRACE, at),
        unverified(GRACE, UnverifiedReason::KeyRetired)
    );
}

#[test]
fn a_deleted_pin_and_a_new_root_trust_nothing() {
    let (_root, dir) = approvals();
    let machine = with_root(&dir);
    let intruder = KeyPair::generate().unwrap();
    let at = base() + Duration::hours(1);

    std::fs::remove_file(root_pin_path(&dir)).unwrap();
    replace_entries(&dir, &[entry_signed_by(&intruder, &intruder, ADA, at)]).unwrap();
    assert_eq!(
        approval_state(&dir, &intruder, ADA, at),
        unverified(ADA, UnverifiedReason::RootChanged)
    );
    // This machine's key does not pin the other root.
    assert_eq!(
        enroll_root(&dir, &machine, GRACE, at).unwrap(),
        Enrollment::OtherRoot {
            root_key_id: intruder.key_id().into()
        }
    );
    assert!(!root_pin_path(&dir).exists());
    assert_eq!(
        approval_state(&dir, &intruder, ADA, at),
        unverified(ADA, UnverifiedReason::RootChanged)
    );
}

#[test]
fn a_root_written_before_a_crash_is_pinned_at_the_next_enrollment() {
    let (_root, dir) = approvals();
    let root = with_root(&dir);
    let at = base() + Duration::hours(1);
    // The process stopped between writing the root and writing its pin.
    std::fs::remove_file(root_pin_path(&dir)).unwrap();
    assert_eq!(
        approval_state(&dir, &root, GRACE, at),
        unverified(GRACE, UnverifiedReason::RootChanged)
    );

    assert_eq!(
        enroll_root(&dir, &root, GRACE, at).unwrap(),
        Enrollment::Pinned
    );
    assert_eq!(approval_state(&dir, &root, GRACE, at), verified(GRACE));
}

#[test]
fn a_replaced_root_stays_refused_until_it_is_re_enrolled() {
    let (_root, dir) = approvals();
    let grace_store = FakeKeyStore::new();
    let first_root = block_on(load_or_create(&grace_store, &dir, GRACE)).unwrap();
    let enrolled = enroll_root(&dir, &first_root, GRACE, base()).unwrap();
    assert!(matches!(enrolled, Enrollment::Enrolled(_)), "{enrolled:?}");
    let ada_store = FakeKeyStore::new();
    let new_root = block_on(load_or_create(&ada_store, &dir, ADA)).unwrap();
    let at = base() + Duration::hours(1);

    // The file is replaced by a valid chain with another root.
    replace_entries(&dir, &[entry_signed_by(&new_root, &new_root, ADA, at)]).unwrap();
    let replaced = FileApprovers::load(&dir).unwrap();
    assert_eq!(replaced.root_key_id().as_deref(), Some(new_root.key_id()));
    assert_eq!(
        replaced.lookup(new_root.key_id(), at),
        KeyLookup::RootChanged
    );
    assert_eq!(
        approval_state(&dir, &new_root, ADA, at),
        unverified(ADA, UnverifiedReason::RootChanged)
    );
    assert_eq!(UnverifiedReason::RootChanged.text(), "root changed");
    // Approving again does not move the pin.
    assert_eq!(
        enroll_root(&dir, &new_root, ADA, at).unwrap(),
        Enrollment::AlreadyEnrolled
    );
    assert_eq!(
        approval_state(&dir, &new_root, ADA, at),
        unverified(ADA, UnverifiedReason::RootChanged)
    );

    // Re-enrolling needs the key of the current root; this machine's old root key is refused.
    let refused = block_on(re_enroll_key(
        PersonAtKeyboard::for_test(),
        ProcessKind::Window,
        &grace_store,
        &dir,
        GRACE,
        at,
    ));
    assert!(matches!(refused, Err(TrustError::Write(_))), "{refused:?}");
    let headless = block_on(re_enroll_key(
        PersonAtKeyboard::for_test(),
        ProcessKind::Headless,
        &ada_store,
        &dir,
        ADA,
        at,
    ));
    assert_eq!(headless, Err(TrustError::NotAWindow));
    assert_eq!(
        approval_state(&dir, &new_root, ADA, at),
        unverified(ADA, UnverifiedReason::RootChanged)
    );

    let re_enrolled = block_on(re_enroll_key(
        PersonAtKeyboard::for_test(),
        ProcessKind::Window,
        &ada_store,
        &dir,
        ADA,
        at + Duration::minutes(1),
    ))
    .unwrap();
    assert_eq!(re_enrolled.root_key_id, new_root.key_id());
    assert_eq!(re_enrolled.previous.as_deref(), Some(first_root.key_id()));
    assert_eq!(approval_state(&dir, &new_root, ADA, at), verified(ADA));
}

#[test]
fn a_second_root_is_refused() {
    let (_root, dir) = approvals();
    let root = with_root(&dir);
    let second = KeyPair::generate().unwrap();
    let at = base() + Duration::hours(1);

    // The app does not write a second root.
    let written = std::fs::read(approvers_path(&dir)).unwrap();
    assert_eq!(
        enroll_root(&dir, &second, ADA, at).unwrap(),
        Enrollment::OtherRoot {
            root_key_id: root.key_id().into()
        }
    );
    assert_eq!(std::fs::read(approvers_path(&dir)).unwrap(), written);

    // One written by hand is not trusted.
    let mut list = entries(&dir);
    list.push(entry_signed_by(&second, &second, ADA, at));
    replace_entries(&dir, &list).unwrap();
    let approvers = FileApprovers::load(&dir).unwrap();
    assert_eq!(approvers.root_key_id().as_deref(), Some(root.key_id()));
    assert_eq!(
        approval_state(&dir, &second, ADA, at),
        unverified(ADA, UnverifiedReason::NoValidChain)
    );
}

#[test]
fn different_lists_never_share_a_fingerprint() {
    let key = KeyPair::generate().unwrap();
    let entry = |approver: &str, key_id: &str, signed_by: &str| ApproverEntry {
        approver: approver.into(),
        key_id: key_id.into(),
        public_key: key.public_key().to_vec(),
        added_at: base(),
        retired_at: None,
        signed_by: signed_by.into(),
        chain_signature: vec![1, 2, 3],
    };
    // Each pair joined its fields with spaces into the same text before.
    let pairs = [
        (
            vec![entry("Ada Lovelace", "k1", "s")],
            vec![entry("Ada", "Lovelace k1", "s")],
        ),
        (
            vec![entry("a", "k", "s x")],
            vec![entry("a", "k", "s"), entry("x", "k", "s")],
        ),
        (
            vec![entry("a\nb", "k", "s")],
            vec![entry("a", "\nb k", "s")],
        ),
        (vec![], vec![entry("", "", "")]),
    ];
    for (first, second) in pairs {
        assert_ne!(
            FileApprovers::new(first.clone(), Default::default()).fingerprint(),
            FileApprovers::new(second.clone(), Default::default()).fingerprint(),
            "{first:?} and {second:?}"
        );
    }
    let same = vec![entry("a", "k", "s")];
    assert_eq!(
        FileApprovers::new(same.clone(), Default::default()).fingerprint(),
        FileApprovers::new(same, Default::default()).fingerprint()
    );
}

#[test]
fn a_key_made_before_a_crash_is_enrolled_at_the_next_approval() {
    let (_root, dir) = approvals();
    let store = Arc::new(FakeKeyStore::new());
    // The key was made, and the process stopped before enrolling it.
    let key = block_on(load_or_create(&*store, &dir, ADA)).unwrap();
    assert!(entries(&dir).is_empty());

    let shared: SharedKeyStore = store.clone();
    let signer = process_signer(ProcessKind::Window, shared, &dir).unwrap();
    block_on(signer.sign(statement(ADA, base()))).unwrap();

    assert_eq!(store.created(), 1);
    assert_eq!(
        FileApprovers::load(&dir).unwrap().root_key_id().as_deref(),
        Some(key.key_id())
    );
}

#[test]
fn an_enrollment_that_cannot_write_is_tried_again_at_the_next_approval() {
    let (_root, dir) = approvals();
    let shared: SharedKeyStore = Arc::new(FakeKeyStore::new());
    let signer = process_signer(ProcessKind::Window, shared, &dir).unwrap();
    // A directory where the approvers file goes makes reading and writing it fail.
    std::fs::create_dir_all(approvers_path(&dir)).unwrap();

    let signed = block_on(signer.sign(statement(ADA, base()))).unwrap();
    assert!(approvers_path(&dir).is_dir());
    assert!(!root_pin_path(&dir).exists());

    std::fs::remove_dir(approvers_path(&dir)).unwrap();
    block_on(signer.sign(statement(ADA, base() + Duration::minutes(1)))).unwrap();
    let approvers = FileApprovers::load(&dir).unwrap();
    assert_eq!(
        approvers.root_key_id().as_deref(),
        Some(signed.statement.key_id.as_str())
    );
    assert_eq!(verify(&signed, &approvers, &expected()), verified(ADA));
}

#[test]
fn concurrent_enrollments_write_one_root() {
    let (_root, dir) = approvals();
    let keys = [KeyPair::generate().unwrap(), KeyPair::generate().unwrap()];
    let gate = Arc::new(Barrier::new(keys.len()));
    let enrollers: Vec<_> = keys
        .iter()
        .cloned()
        .map(|key| {
            let dir = dir.clone();
            let gate = gate.clone();
            std::thread::spawn(move || {
                gate.wait();
                enroll_root(&dir, &key, ADA, base()).unwrap()
            })
        })
        .collect();
    let results: Vec<Enrollment> = enrollers
        .into_iter()
        .map(|enroller| enroller.join().unwrap())
        .collect();

    let enrolled = results
        .iter()
        .filter(|result| matches!(result, Enrollment::Enrolled(_)))
        .count();
    assert_eq!(enrolled, 1, "{results:?}");
    assert!(
        results
            .iter()
            .any(|result| matches!(result, Enrollment::OtherRoot { .. })),
        "{results:?}"
    );
    assert_eq!(entries(&dir).len(), 1);
}

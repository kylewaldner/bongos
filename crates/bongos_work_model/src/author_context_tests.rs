use std::path::PathBuf;

use crate::commands::Context;
use crate::fixtures::*;
use crate::store::{Task, WorkTree};
use crate::{AgentInput, Author, AuthorKind, PersonAtKeyboard, Status};

#[test]
fn a_new_context_is_unattributed_with_by_verbatim() {
    let context = Context::new("Some One", at("2026-11-08T12:00:00Z"));
    assert_eq!(context.by, "Some One");
    assert_eq!(context.author.kind(), AuthorKind::Unattributed);
    assert_eq!(context.author.name, "Some One");
}

#[test]
fn at_keyboard_is_a_person_whose_attestation_is_taken_once_and_never_cloned() {
    let mut context = Context::at_keyboard(PersonAtKeyboard::for_test());
    assert_eq!(context.author.kind(), AuthorKind::Person);
    assert_eq!(context.by, context.author.name);
    assert!(!context.by.is_empty());

    let mut clone = context.clone();
    assert_eq!(clone, context);
    assert_eq!(clone.author.kind(), AuthorKind::Person);
    assert!(clone.take_attestation().is_none());

    assert!(context.take_attestation().is_some());
    assert!(context.take_attestation().is_none());
}

#[test]
fn at_keyboard_with_a_refused_marker_is_the_attached_agent_without_attestation() {
    let mut context = Context::at_keyboard(PersonAtKeyboard::for_test_refused());
    assert_eq!(context.author.kind(), AuthorKind::Agent);
    assert_eq!(context.author.name, "attach");
    assert_eq!(context.by, "attach");
    assert!(!context.has_attestation());
    assert!(context.take_attestation().is_none());
}

#[test]
fn at_keyboard_with_an_unrefused_marker_is_still_a_person_with_attestation() {
    let marker = PersonAtKeyboard::for_test();
    assert!(!marker.is_refused());
    let mut context = Context::at_keyboard(marker);
    assert_eq!(context.author.kind(), AuthorKind::Person);
    assert!(context.has_attestation());
    assert!(context.take_attestation().is_some());
}

#[test]
fn at_keyboard_inside_agent_input_is_the_attached_agent() {
    let context = {
        let _guard = AgentInput::scope();
        Context::at_keyboard(PersonAtKeyboard::on_this_thread())
    };
    assert_eq!(context.author.kind(), AuthorKind::Agent);
    assert!(!context.has_attestation());

    let context = Context::at_keyboard(PersonAtKeyboard::on_this_thread());
    assert_eq!(context.author.kind(), AuthorKind::Person);
    assert!(context.has_attestation());
}

#[cfg(feature = "person-proof")]
fn verified_proof() -> bongos_approvals_model::VerifiedPersonProof {
    use bongos_approvals_model::{
        FixedApprovers, FixedKey, ProofMethod, ProofMode, ProofPolicy, ProofVerb,
        ProtectedChangeStatement, WeakerRule, generate_pkcs8, key_id, public_key,
        sign_protected_change_with, verify_person_proof,
    };

    let now = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let root = public_key(&generate_pkcs8().unwrap()).unwrap();
    let person_pkcs8 = generate_pkcs8().unwrap();
    let person = public_key(&person_pkcs8).unwrap();
    let trusted = FixedApprovers::new(vec![
        FixedKey::trusted("root", root.clone()),
        FixedKey::trusted("alice", person.clone()),
    ]);
    let statement = ProtectedChangeStatement {
        project_id: "project-1".into(),
        verb: ProofVerb::Enable,
        definitions_commit: "c0ffee".into(),
        plan_digest: "plan".into(),
        before_digest: "before".into(),
        handoff: None,
        nonce: "nonce-1".into(),
        method: ProofMethod::Keyring,
    };
    let line = sign_protected_change_with(&person_pkcs8, statement.clone())
        .unwrap()
        .to_line();
    let policy = ProofPolicy {
        weaker: WeakerRule::Count,
        require_confined_agents: true,
        paired_key_ids: Vec::new(),
        agents_confined: true,
    };
    let proof = verify_person_proof(
        &line,
        &statement,
        &trusted,
        Some(&key_id(&root)),
        &policy,
        now,
    )
    .unwrap();
    assert_eq!(proof.mode(), ProofMode::Verified);
    assert_eq!(proof.key_id(), key_id(&person));
    proof
}

#[cfg(feature = "person-proof")]
#[test]
fn a_verified_proof_is_consumed_into_one_person() {
    let proof = verified_proof();
    // `from_proof` takes the proof by value, and the proof cannot be cloned: it makes one
    // person, whose attestation is taken once.
    let mut context = Context::at_keyboard(PersonAtKeyboard::from_proof(proof));
    assert_eq!(context.author.kind(), AuthorKind::Person);
    assert!(context.take_attestation().is_some());
    assert!(context.take_attestation().is_none());
}

#[cfg(feature = "person-proof")]
#[test]
fn a_proof_used_inside_agent_input_is_the_attached_agent() {
    let _guard = AgentInput::scope();
    let marker = PersonAtKeyboard::from_proof(verified_proof());
    assert!(marker.is_refused());

    let context = Context::proven(verified_proof());
    assert_eq!(context.author.kind(), AuthorKind::Agent);
    assert_eq!(context.by, "attach");
    assert!(!context.has_attestation());
}

#[cfg(feature = "person-proof")]
#[test]
fn a_proof_used_outside_agent_input_is_proven_as_its_approver() {
    let mut context = Context::proven(verified_proof());
    assert_eq!(context.author.kind(), AuthorKind::Person);
    assert_eq!(context.by, "alice");
    assert!(context.take_attestation().is_some());
}

#[test]
fn with_author_sets_the_author_and_by() {
    let mut author = Author::workflow("linear sync");
    author.run = Some("run-1".to_string());
    let context = Context::new("linear", at("2026-11-08T12:00:00Z")).with_author(author.clone());
    assert_eq!(context.author, author);
    assert_eq!(context.author.kind(), AuthorKind::Workflow);
    assert_eq!(context.by, "linear sync");
}

/// `p` holds `a` (holding `b`, holding `c`) and `d`, each with a flat files folder that is not
/// nested under its parent's, as in a new-format project.
fn flat_tree() -> WorkTree {
    let mut tree = tree(vec![
        group("a", vec![group("b", vec![leaf("c", Status::Open)])]),
        leaf("d", Status::Open),
    ]);
    fn flatten(task: &mut Task) {
        task.dir = PathBuf::from("/w/files").join(&task.slug);
        task.definition = Some(PathBuf::from(&task.slug));
        task.children.iter_mut().for_each(flatten);
    }
    flatten(&mut tree.projects[0].task);
    tree
}

#[test]
fn parent_of_follows_the_nesting_not_the_directories() {
    let tree = flat_tree();
    let id = |slug| id_of(&tree, slug);
    let parent = |slug| {
        tree.parent_of(&id(slug))
            .and_then(Task::id)
            .map(str::to_string)
    };

    assert_eq!(parent("c"), Some(id("b")));
    assert_eq!(parent("b"), Some(id("a")));
    assert_eq!(parent("a"), Some(id("p")));
    assert_eq!(parent("d"), Some(id("p")));
    assert_eq!(parent("p"), None);
    assert!(tree.parent_of("no-such-task").is_none());
}

#[test]
fn is_ancestor_on_a_nested_tree() {
    let tree = flat_tree();
    let id = |slug| id_of(&tree, slug);

    assert!(tree.is_ancestor(&id("p"), &id("c")));
    assert!(tree.is_ancestor(&id("a"), &id("c")));
    assert!(tree.is_ancestor(&id("b"), &id("c")));
    assert!(tree.is_ancestor(&id("c"), &id("c")));

    assert!(!tree.is_ancestor(&id("c"), &id("a")));
    assert!(!tree.is_ancestor(&id("d"), &id("c")));
    assert!(!tree.is_ancestor(&id("b"), &id("d")));

    assert!(!tree.is_ancestor("no-such-task", &id("c")));
    assert!(!tree.is_ancestor(&id("a"), "no-such-task"));
    assert!(!tree.is_ancestor("no-such-task", "no-such-task"));
}

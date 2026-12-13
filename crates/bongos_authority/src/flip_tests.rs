use bongos_project_repo::{Adoption, StateError};
use bongos_project_repo_model::PersonAtKeyboard;
use bongos_project_repo_model::authority::RecordKey;
use gpui::TestAppContext;

use crate::connection::{Connection, forged_flip_reason};
use crate::flip::FlipNeedsYou;
use crate::landing_tests::{Engine, Remote, TestTimer, landed, new_task};

/// The project's definitions as the fixture has them: no `[authority]` table (handoff 0).
const PROJECT: &str = "schema = 1\nid = \"project-1\"\ntitle = \"Invoicing\"\n";

/// The project's definitions naming the github authority on `remote` at handoff 1.
fn flipped_project(remote: &Remote) -> String {
    format!(
        "{PROJECT}\n[authority]\nsystem = \"github\"\nhandoff = 1\nremote = \"{}\"\n\
         landing = \"lock\"\n",
        remote.url()
    )
}

/// A commit on the remote main that changes `[authority]` with no handoff ref, between two
/// ordinary commits: (before, flip, after), with the remote main at `after`.
fn push_forged_flip(remote: &Remote) -> (String, String, String) {
    let before = remote.commit(&[("documents/before.md", "before\n")], "before the flip");
    let flip = remote.commit(
        &[("project.toml", &flipped_project(remote))],
        "flip the authority",
    );
    let after = remote.commit(&[("documents/after.md", "after\n")], "after the flip");
    remote.push_main(&after);
    (before, flip, after)
}

async fn open(remote: &Remote, name: &str, cx: &TestAppContext) -> Engine {
    Engine::open(remote, name, TestTimer::new(cx.executor(), false), cx).await
}

fn stopped_by(engine: &Engine) -> Option<String> {
    engine.system.flips().forged()
}

fn assert_stopped_at(engine: &Engine, flip: &str) {
    assert_eq!(stopped_by(engine).as_deref(), Some(flip));
    assert_eq!(
        engine.system.connection().state(),
        Connection::Stopped {
            reason: forged_flip_reason(flip)
        }
    );
}

/// Writes through the connection fail at once while a forged flip stops it.
async fn assert_writes_stopped(engine: &Engine, flip: &str) {
    let written = engine
        .system
        .connection()
        .write(|| async { Ok::<_, StateError>(()) })
        .await;
    assert_eq!(
        written,
        Err(StateError::Stopped {
            commit: flip.to_string()
        })
    );
}

#[gpui::test]
async fn a_history_without_an_authority_change_does_not_stop(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = open(&remote, "engine-a", cx).await;
    let theirs = remote.commit(&[("documents/notes.md", "notes\n")], "an ordinary edit");
    remote.push_main(&theirs);

    engine.refresh().await.unwrap();
    assert_eq!(stopped_by(&engine), None);
    assert_eq!(engine.system.flips().needs_you(), None);
    assert_eq!(engine.system.connection().state(), Connection::Reachable);
    assert_eq!(engine.main().await, theirs);
    assert_eq!(engine.verified().as_deref(), Some(theirs.as_str()));
}

#[gpui::test]
async fn a_forged_flip_stops_writes_and_names_the_commit(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = open(&remote, "engine-a", cx).await;
    let (before, flip, _) = push_forged_flip(&remote);

    engine.refresh().await.unwrap();
    assert_stopped_at(&engine, &flip);
    assert_writes_stopped(&engine, &flip).await;
    assert_eq!(
        engine.main().await,
        before,
        "the adoption is held at its parent"
    );
    let short = &flip[..7];
    assert_eq!(
        engine.system.flips().needs_you(),
        Some(FlipNeedsYou {
            project_id: "project-1".to_string(),
            commit: flip.clone(),
            message: format!(
                "main commit {short} changed the project's authority without a handoff; \
                 writes stopped"
            ),
            action: format!(
                "confirm the handoff of main commit {short} if a person made it, or land a \
                 change that reverts it"
            ),
        })
    );
}

#[gpui::test]
async fn a_failed_fetch_decides_nothing(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = open(&remote, "engine-a", cx).await;
    let (_, flip, _) = push_forged_flip(&remote);
    let away = remote.root.path().join("remote-away.git");

    // A failed fetch sets no stop.
    std::fs::rename(&remote.bare, &away).unwrap();
    assert!(engine.refresh().await.is_err());
    assert_eq!(stopped_by(&engine), None);

    // The next good fetch detects the flip.
    std::fs::rename(&away, &remote.bare).unwrap();
    engine.refresh().await.unwrap();
    assert_stopped_at(&engine, &flip);

    // A failed fetch clears no stop either, even once the flip was reverted on the remote.
    let revert = remote.commit(&[("project.toml", PROJECT)], "revert the flip");
    remote.push_main(&revert);
    std::fs::rename(&remote.bare, &away).unwrap();
    assert!(engine.refresh().await.is_err());
    assert_stopped_at(&engine, &flip);

    std::fs::rename(&away, &remote.bare).unwrap();
    engine.refresh().await.unwrap();
    assert_eq!(stopped_by(&engine), None);
}

#[gpui::test]
async fn the_stop_is_derived_again_after_a_reopen(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = open(&remote, "engine-a", cx).await;
    let (before, flip, _) = push_forged_flip(&remote);
    engine.refresh().await.unwrap();
    assert_stopped_at(&engine, &flip);
    assert_eq!(engine.main().await, before);

    // The process goes away; nothing of the stop is stored.
    drop(engine);
    let engine = open(&remote, "engine-a", cx).await;
    // `open` refreshed once; the adoption it started derives the stop again.
    engine.system.adoption_settled().await;
    assert_stopped_at(&engine, &flip);
    engine.refresh().await.unwrap();
    assert_stopped_at(&engine, &flip);
    assert_eq!(engine.main().await, before);

    // A fresh engine of its own sees the same stop.
    let other = open(&remote, "engine-b", cx).await;
    other.refresh().await.unwrap();
    assert_stopped_at(&other, &flip);
}

#[gpui::test]
async fn a_reverted_flip_no_longer_stops(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = open(&remote, "engine-a", cx).await;
    let (_, flip, _) = push_forged_flip(&remote);
    engine.refresh().await.unwrap();
    assert_stopped_at(&engine, &flip);

    let revert = remote.commit(&[("project.toml", PROJECT)], "revert the flip");
    remote.push_main(&revert);
    engine.refresh().await.unwrap();
    assert_eq!(stopped_by(&engine), None);
    assert_eq!(engine.system.connection().state(), Connection::Reachable);
    assert_eq!(engine.main().await, revert);
    assert_eq!(engine.verified().as_deref(), Some(revert.as_str()));

    // A fresh engine does not stop on the reverted flip either.
    let other = open(&remote, "engine-b", cx).await;
    other.refresh().await.unwrap();
    assert_eq!(stopped_by(&other), None);
    assert_eq!(other.main().await, revert);
}

#[gpui::test]
async fn a_confirmed_flip_stays_confirmed(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = open(&remote, "engine-a", cx).await;
    let (_, flip, after) = push_forged_flip(&remote);
    engine.refresh().await.unwrap();
    assert_stopped_at(&engine, &flip);

    engine
        .system
        .flips()
        .confirm_flip(PersonAtKeyboard::for_test(), &flip)
        .await
        .unwrap();
    assert!(
        remote.value(&RecordKey::Handoff(1).ref_name()).is_some(),
        "the confirmation is the handoff ref on the remote"
    );
    for _ in 0..2 {
        engine.refresh().await.unwrap();
        assert_eq!(stopped_by(&engine), None);
        assert_eq!(engine.main().await, after);
    }
    // The handoff ref is the retained marker: a fresh engine does not stop either.
    let other = open(&remote, "engine-b", cx).await;
    other.refresh().await.unwrap();
    assert_eq!(stopped_by(&other), None);
    assert_eq!(other.main().await, after);
}

#[gpui::test]
async fn a_commit_that_does_not_raise_the_handoff_cannot_be_confirmed(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = open(&remote, "engine-a", cx).await;
    let (_, flip, _) = push_forged_flip(&remote);
    engine.refresh().await.unwrap();
    assert_stopped_at(&engine, &flip);

    // The fixture's first commit does not change [authority] at all.
    let refused = engine
        .system
        .flips()
        .confirm_flip(PersonAtKeyboard::for_test(), &remote.initial)
        .await;
    assert!(refused.is_err());
    assert_eq!(remote.value(&RecordKey::Handoff(0).ref_name()), None);
    assert_stopped_at(&engine, &flip);
}

#[gpui::test]
async fn one_confirmation_releases_every_engine(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let first = open(&remote, "engine-a", cx).await;
    let second = open(&remote, "engine-b", cx).await;
    let (_, flip, after) = push_forged_flip(&remote);
    first.refresh().await.unwrap();
    second.refresh().await.unwrap();
    assert_stopped_at(&first, &flip);
    assert_stopped_at(&second, &flip);

    first
        .system
        .flips()
        .confirm_flip(PersonAtKeyboard::for_test(), &flip)
        .await
        .unwrap();
    assert_eq!(stopped_by(&first), None);
    // The other engine learns of the confirmation at its next good fetch.
    assert_stopped_at(&second, &flip);
    second.refresh().await.unwrap();
    assert_eq!(stopped_by(&second), None);
    assert_eq!(second.main().await, after);

    // A second confirmation of the same commit keeps the ref there.
    let handoff_ref = remote.value(&RecordKey::Handoff(1).ref_name());
    second
        .system
        .flips()
        .confirm_flip(PersonAtKeyboard::for_test(), &flip)
        .await
        .unwrap();
    assert_eq!(remote.value(&RecordKey::Handoff(1).ref_name()), handoff_ref);
}

#[gpui::test]
async fn after_confirmation_the_adoption_goes_past_the_flip(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = open(&remote, "engine-a", cx).await;
    let (before, flip, after) = push_forged_flip(&remote);
    engine.refresh().await.unwrap();
    assert_eq!(engine.verified().as_deref(), Some(before.as_str()));

    let adoption = engine
        .system
        .flips()
        .confirm_flip(PersonAtKeyboard::for_test(), &flip)
        .await
        .unwrap();
    assert_eq!(
        adoption,
        Adoption::Adopted {
            commit: after.clone()
        }
    );
    assert_eq!(engine.main().await, after);
    assert_eq!(engine.verified().as_deref(), Some(after.as_str()));
    assert_eq!(remote.main().as_deref(), Some(after.as_str()));
    assert_eq!(engine.system.connection().state(), Connection::Reachable);

    // Writes go on: the next landing lands on the remote main past the flip.
    let copy = engine
        .change("amber-otter-0001", &[new_task("alpha", "a1")])
        .await;
    let ours = landed(engine.land(&copy).await);
    assert_eq!(remote.parent(&ours), after);
    assert_eq!(remote.main().as_deref(), Some(ours.as_str()));
}

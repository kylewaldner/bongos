use bongos_project_repo::{Adoption, StateError};
use bongos_project_repo_model::PersonAtKeyboard;
use bongos_project_repo_model::authority::RecordKey;
use bongos_work_model::AgentInput;
use gpui::{AppContext as _, TestAppContext};

use crate::connection::{Connection, forged_flip_reason};
use crate::flip::{CONFIRM_NEEDS_A_PERSON, FlipNeedsYou};
use crate::landing_tests::{Engine, Remote, TestTimer, landed, new_task};

/// The project's definitions as the fixture has them: no `[authority]` table (handoff 0).
const PROJECT: &str = "schema = 1\nid = \"project-1\"\ntitle = \"Invoicing\"\n";

/// The project's definitions naming the github authority on `remote` at handoff 1.
fn flipped_project(remote: &Remote) -> String {
    project_at(remote, 1)
}

/// The project's definitions naming the github authority on `remote` at `handoff`.
fn project_at(remote: &Remote, handoff: u64) -> String {
    format!(
        "{PROJECT}\n[authority]\nsystem = \"github\"\nhandoff = {handoff}\nremote = \"{}\"\n\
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
    // A forged change of [authority] that keeps handoff 0.
    let flip = remote.commit(
        &[("project.toml", &project_at(&remote, 0))],
        "change the authority in place",
    );
    remote.push_main(&flip);
    engine.refresh().await.unwrap();
    assert_stopped_at(&engine, &flip);

    let refused = engine
        .system
        .flips()
        .confirm_flip(PersonAtKeyboard::for_test(), &flip)
        .await;
    assert!(refused.is_err());
    assert_eq!(remote.value(&RecordKey::Handoff(0).ref_name()), None);
    assert_stopped_at(&engine, &flip);
}

struct Blank;

impl gpui::Render for Blank {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        gpui::Empty
    }
}

/// The marker a confirm press in `window` builds.
fn press_in(cx: &mut TestAppContext, window: gpui::AnyWindowHandle) -> PersonAtKeyboard {
    cx.update_window(window, |_, window, cx| {
        PersonAtKeyboard::from_action(window, cx)
    })
    .unwrap()
}

#[gpui::test]
async fn a_confirm_from_an_agent_driven_window_is_refused_and_records_nothing(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = open(&remote, "engine-a", cx).await;
    let (_, flip, after) = push_forged_flip(&remote);
    engine.refresh().await.unwrap();
    assert_stopped_at(&engine, &flip);

    let window: gpui::AnyWindowHandle = cx.add_window(|_, _| Blank).into();
    cx.update_window(window, |_, window, cx| AgentInput::mark(window, cx))
        .unwrap();
    let agent = press_in(cx, window);
    let refused = engine.system.flips().confirm_flip(agent, &flip).await;
    let error = format!(
        "{:#}",
        refused.expect_err("an agent's press confirms nothing")
    );
    assert!(error.contains(CONFIRM_NEEDS_A_PERSON), "{error}");
    assert_eq!(remote.value(&RecordKey::Handoff(1).ref_name()), None);
    assert_stopped_at(&engine, &flip);

    // The person's own key press ends the mark; their confirm goes through.
    cx.simulate_platform_input(
        window,
        gpui::PlatformInput::KeyDown(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("a").unwrap(),
            is_held: false,
            prefer_character_input: false,
        }),
    );
    let person = press_in(cx, window);
    engine
        .system
        .flips()
        .confirm_flip(person, &flip)
        .await
        .unwrap();
    assert!(remote.value(&RecordKey::Handoff(1).ref_name()).is_some());
    assert_eq!(stopped_by(&engine), None);
    assert_eq!(engine.main().await, after);
}

#[gpui::test]
async fn only_the_commit_that_stops_writes_can_be_confirmed(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = open(&remote, "engine-a", cx).await;
    let (_, flip, _) = push_forged_flip(&remote);
    // A second forged flip behind the first, which raises the handoff again.
    let second = remote.commit(
        &[("project.toml", &project_at(&remote, 2))],
        "flip the authority again",
    );
    remote.push_main(&second);
    engine.refresh().await.unwrap();
    assert_stopped_at(&engine, &flip);

    for other in [&second, &remote.initial] {
        let refused = engine
            .system
            .flips()
            .confirm_flip(PersonAtKeyboard::for_test(), other)
            .await;
        assert!(refused.is_err(), "{other} is not the stopping commit");
    }
    assert_eq!(remote.value(&RecordKey::Handoff(1).ref_name()), None);
    assert_eq!(remote.value(&RecordKey::Handoff(2).ref_name()), None);
    assert_stopped_at(&engine, &flip);
}

#[gpui::test]
async fn a_confirmed_handoff_after_a_reverted_flip_is_adopted(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = open(&remote, "engine-a", cx).await;
    // Forged to handoff 1, reverted, then a person's handoff to 2 with its ref recorded.
    remote.commit(&[("project.toml", &flipped_project(&remote))], "forge");
    remote.commit(&[("project.toml", PROJECT)], "revert the forgery");
    let handoff = remote.commit(
        &[("project.toml", &project_at(&remote, 2))],
        "hand the authority over",
    );
    let after = remote.commit(&[("documents/after.md", "after\n")], "after the handoff");
    remote.push_main(&after);
    remote.put(&RecordKey::Handoff(2), "handoff 2");

    engine.refresh().await.unwrap();
    assert_eq!(stopped_by(&engine), None);
    assert_eq!(engine.main().await, after);
    assert_eq!(engine.verified().as_deref(), Some(after.as_str()));
    assert_eq!(remote.parent(&after), handoff);
}

#[gpui::test]
async fn no_write_passes_before_the_first_adoption_decided(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = open(&remote, "engine-a", cx).await;
    let (_, flip, _) = push_forged_flip(&remote);
    engine.refresh().await.unwrap();
    assert_stopped_at(&engine, &flip);
    drop(engine);

    // Reopened: whatever the adoption its first good fetch started has done yet, no write
    // passes.
    let engine = open_unsettled(&remote, "engine-a", cx).await;
    assert!(stopped_or_unchecked(&engine).await);
    engine.system.adoption_settled().await;
    assert_stopped_at(&engine, &flip);
    assert_writes_stopped(&engine, &flip).await;
    drop(engine);

    // Reopened while another process holds the landing lock: the adoption is deferred, which
    // decides nothing, so writes stay refused although the fetch was good.
    let lock = hold_landing_lock(&remote, "engine-a");
    let engine = open_unsettled(&remote, "engine-a", cx).await;
    engine.system.adoption_settled().await;
    assert_eq!(stopped_by(&engine), None);
    assert!(engine.system.connection().holding_new_work());
    assert!(matches!(
        write(&engine).await,
        Err(StateError::RemoteUnreachable(_))
    ));
    engine.refresh().await.unwrap();
    assert!(matches!(
        write(&engine).await,
        Err(StateError::RemoteUnreachable(_))
    ));

    // The lock is free again: the next good fetch's adoption finds the flip.
    drop(lock);
    engine.refresh().await.unwrap();
    assert_stopped_at(&engine, &flip);
    assert_writes_stopped(&engine, &flip).await;
}

#[gpui::test]
async fn a_rewritten_adoption_does_not_end_the_wait_for_the_first_check(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let _lock = hold_landing_lock(&remote, "engine-a");
    let engine = open_unsettled(&remote, "engine-a", cx).await;
    engine.system.adoption_settled().await;
    assert!(engine.system.flips().check_pending());

    engine.system.flips().observe(&Adoption::Rewritten {
        main: "main-commit".to_string(),
        verified: "verified-commit".to_string(),
    });
    assert!(engine.system.flips().check_pending());

    engine.system.flips().observe(&Adoption::Unchanged);
    assert!(!engine.system.flips().check_pending());
}

#[gpui::test]
async fn a_write_after_the_system_settled_is_taken(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let engine = open_unsettled(&remote, "engine-a", cx).await;
    bongos_project_repo::AuthoritySystem::settled(engine.system.as_ref()).await;
    assert!(!engine.system.flips().check_pending());
    assert_eq!(write(&engine).await, Ok(()));
}

async fn open_unsettled(remote: &Remote, name: &str, cx: &TestAppContext) -> Engine {
    Engine::open_unsettled(remote, name, TestTimer::new(cx.executor(), false), cx).await
}

async fn write(engine: &Engine) -> Result<(), StateError> {
    engine
        .system
        .connection()
        .write(|| async { Ok::<_, StateError>(()) })
        .await
}

/// Whether a write now is refused, as unreachable (the adoption has not decided yet) or as
/// stopped by a forged flip (it has).
async fn stopped_or_unchecked(engine: &Engine) -> bool {
    matches!(
        write(engine).await,
        Err(StateError::RemoteUnreachable(_) | StateError::Stopped { .. })
    )
}

/// Takes this machine's landing lock of engine `name`'s project, as another process would.
fn hold_landing_lock(remote: &Remote, name: &str) -> std::fs::File {
    let state = remote.root.path().join(name).join("state");
    std::fs::create_dir_all(&state).unwrap();
    let lock =
        std::fs::File::create(state.join(bongos_project_repo_model::layout::LANDING_LOCK_FILE))
            .unwrap();
    lock.try_lock().unwrap();
    lock
}

#[gpui::test]
async fn one_confirmation_releases_every_engine(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let remote = Remote::new();
    let first = open(&remote, "engine-a", cx).await;
    let second = open(&remote, "engine-b", cx).await;
    let third = open(&remote, "engine-c", cx).await;
    let (_, flip, after) = push_forged_flip(&remote);
    for engine in [&first, &second, &third] {
        engine.refresh().await.unwrap();
        assert_stopped_at(engine, &flip);
    }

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

    // A second confirmation of the same commit, by an engine it still stops, keeps the ref there.
    let handoff_ref = remote.value(&RecordKey::Handoff(1).ref_name());
    assert_stopped_at(&third, &flip);
    third
        .system
        .flips()
        .confirm_flip(PersonAtKeyboard::for_test(), &flip)
        .await
        .unwrap();
    assert_eq!(remote.value(&RecordKey::Handoff(1).ref_name()), handoff_ref);
    assert_eq!(stopped_by(&third), None);
    assert_eq!(third.main().await, after);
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

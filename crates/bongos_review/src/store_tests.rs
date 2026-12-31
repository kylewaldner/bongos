//! Tests of the review store against the fake GitHub, real git in a temporary directory standing
//! in for GitHub, and a fake clock.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

use bongos_review_model::{GhError, GhStatus, Operation};
use futures::channel::{mpsc, oneshot};
use futures::{FutureExt as _, StreamExt as _};
use gpui::TestAppContext;
use tempfile::TempDir;

use crate::gh::GhStatusModel;
use crate::objects::{ReviewRef, review_ref};
use crate::objects_fixture::{Fixture, PR, pr};
use crate::store::{Fetch, HeadMoved, RefreshError, Refreshed, ReviewStoreEvent};

use crate::store_fixture::*;

#[gpui::test]
async fn two_refreshes_at_once_make_one_fetch_of_each_kind(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let head = simple_pr(&fixture);
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&head, "main"));
    let session = setup.session(cx);

    let (first, second) =
        session.update(cx, |session, cx| (session.refresh(cx), session.refresh(cx)));
    let first = fresh(first.await);
    let second = fresh(second.await);

    assert!(Arc::ptr_eq(&first, &second), "one result for both");
    assert_eq!(setup.client.calls(Operation::FetchPr), 1);
    assert_eq!(setup.client.calls(Operation::FetchThreads), 1);
    assert_eq!(setup.client.calls(Operation::FetchStack), 1);
    assert_eq!(setup.git_fetches.load(Ordering::SeqCst), 1);
    assert_eq!(first.pr.head_oid, head);
    assert_eq!(paths(&first), ["a.txt"]);
    assert_eq!(first.threads, vec![thread("first")]);
    assert_eq!(
        first.fetched_at,
        SystemTime::UNIX_EPOCH + Duration::from_secs(START)
    );
    assert_eq!(
        cx.update(|cx| GhStatusModel::global(cx).read(cx).status()),
        Some(GhStatus::Ready)
    );
}

#[gpui::test]
async fn offline_returns_the_cache_with_its_time(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let head = simple_pr(&fixture);
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&head, "main"));
    let session = setup.session(cx);
    let good = fresh(refresh(&session, cx).await);

    setup.clock.advance(Duration::from_secs(600));
    setup.fake.fail_next(Operation::FetchPr, GhError::Offline);
    let offline = refresh(&session, cx).await;

    let Refreshed::Offline {
        cached: Some(cached),
    } = &offline
    else {
        panic!("expected the cached copy offline, got {offline:?}");
    };
    assert!(Arc::ptr_eq(cached, &good));
    assert_eq!(
        offline.as_of(),
        Some(SystemTime::UNIX_EPOCH + Duration::from_secs(START))
    );
    assert_eq!(
        offline.message().as_deref(),
        Some("GitHub is unreachable; showing the cached copy")
    );
    assert_eq!(
        session.read_with(cx, |session, _| session.data()),
        Some(good)
    );
    assert_eq!(
        cx.update(|cx| GhStatusModel::global(cx).read(cx).status()),
        Some(GhStatus::Offline)
    );
}

#[gpui::test]
async fn first_use_offline_with_no_cache_says_nothing_fetched_yet(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let setup = Setup::new(fixture, cx);
    setup.fake.fail_next(Operation::FetchPr, GhError::Offline);
    let session = setup.session(cx);

    let offline = refresh(&session, cx).await;

    assert!(matches!(offline, Refreshed::Offline { cached: None }));
    assert_eq!(offline.as_of(), None);
    assert_eq!(
        offline.message().as_deref(),
        Some("GitHub is unreachable; nothing fetched yet")
    );
    assert_eq!(session.read_with(cx, |session, _| session.data()), None);
    assert_eq!(setup.git_fetches.load(Ordering::SeqCst), 0);
    assert!(!setup.cache_dir().exists());
}

#[gpui::test]
async fn a_moved_head_emits_old_and_new_sha_and_the_changed_files(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let old = simple_pr(&fixture);
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&old, "main"));
    let session = setup.session(cx);
    let mut moves = record_head_moves(&session, cx);
    fresh(refresh(&session, cx).await);

    let new = setup
        .fixture
        .commit(&[("a.txt", b"a, changed\n"), ("b.txt", b"b\n")], "more");
    setup.fixture.push(&new, &format!("refs/pull/{PR}/head"));
    setup.fake.set_pr(pull_request(&new, "main"));
    let data = fresh(refresh(&session, cx).await);

    assert_eq!(
        moves.next().await,
        Some(HeadMoved {
            old,
            new: new.clone(),
            changed_files: vec!["a.txt".into(), "b.txt".into()],
        })
    );
    assert_eq!(data.pr.head_oid, new);
    assert_eq!(paths(&data), ["a.txt", "b.txt"]);

    // A refresh that finds the same head says nothing about it.
    fresh(refresh(&session, cx).await);
    assert!(moves.try_recv().is_err(), "no second head move");
}

#[gpui::test]
async fn a_force_pushed_head_still_lists_changed_files_from_prev_head(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let old = simple_pr(&fixture);
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&old, "main"));
    let session = setup.session(cx);
    let mut moves = record_head_moves(&session, cx);
    fresh(refresh(&session, cx).await);

    // The branch is rewritten: the old head is no longer in the pull request's history.
    setup
        .fixture
        .git(&setup.fixture.seed(), &["reset", "--hard", "main"]);
    let new = setup.fixture.commit(&[("c.txt", b"c\n")], "start over");
    setup.fixture.push(&new, &format!("refs/pull/{PR}/head"));
    setup.fake.set_pr(pull_request(&new, "main"));
    let data = fresh(refresh(&session, cx).await);

    let moved = moves.next().await.unwrap();
    assert_eq!(
        (moved.old.as_str(), moved.new.as_str()),
        (old.as_str(), new.as_str())
    );
    assert_eq!(moved.changed_files, ["a.txt", "c.txt"]);
    assert_eq!(paths(&data), ["c.txt"]);
    let prev_head = setup.fixture.git(
        &setup.fixture.mirror_path(),
        &["rev-parse", &review_ref(PR, ReviewRef::PrevHead)],
    );
    assert_eq!(prev_head, old);
}

#[gpui::test]
async fn a_retargeted_base_is_followed(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let head = fixture.stack();
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&head, "parent"));
    let session = setup.session(cx);
    let stacked = fresh(refresh(&session, cx).await);
    assert_eq!(paths(&stacked), ["child.txt"]);

    // The parent merged and GitHub retargeted the pull request to main.
    setup.fake.set_pr(pull_request(&head, "main"));
    let retargeted = fresh(refresh(&session, cx).await);

    assert_eq!(retargeted.pr.base_ref.as_str(), "main");
    assert_eq!(paths(&retargeted), ["child.txt", "parent.txt"]);
}

#[gpui::test]
async fn a_cache_from_a_previous_store_loads(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let head = simple_pr(&fixture);
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&head, "main"));
    let session = setup.session(cx);
    let good = fresh(refresh(&session, cx).await);
    let fetches_before = setup.client.calls(Operation::FetchPr);

    let later = new_store(
        &setup.fixture,
        &setup.cache,
        setup.clock.clone(),
        setup.git_fetches.clone(),
        cx,
    );
    let reopened = session_of(&later, cx);
    let loaded = reopened.read_with(cx, |session, _| session.cache_loaded());
    loaded.await;

    assert_eq!(
        reopened
            .read_with(cx, |session, _| session.data())
            .as_deref(),
        Some(good.as_ref())
    );
    assert_eq!(setup.client.calls(Operation::FetchPr), fetches_before);
}

#[gpui::test]
async fn a_failed_fetch_keeps_the_cache_and_names_the_fetch(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let head = simple_pr(&fixture);
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&head, "main"));
    let session = setup.session(cx);
    let good = fresh(refresh(&session, cx).await);
    let fetched_at_file = setup.cache_dir().join("fetched_at");
    let written = std::fs::read_to_string(&fetched_at_file).unwrap();
    setup.clock.advance(Duration::from_secs(60));

    for (operation, fetch) in [
        (Operation::FetchPr, Fetch::PullRequest),
        (Operation::FetchThreads, Fetch::Threads),
        (Operation::FetchStack, Fetch::Stack),
    ] {
        setup
            .fake
            .fail_next(operation, GhError::Other("HTTP 502".into()));
        let failed = refresh(&session, cx).await;
        let Refreshed::Failed {
            cached: Some(cached),
            error,
        } = &failed
        else {
            panic!("expected a failure for {fetch}, got {failed:?}");
        };
        assert!(Arc::ptr_eq(cached, &good));
        assert_eq!(
            error,
            &RefreshError::Fetch {
                fetch,
                message: "The GitHub CLI failed: HTTP 502".into(),
            }
        );
        assert!(
            failed
                .message()
                .unwrap()
                .starts_with(&format!("could not fetch {fetch}"))
        );
    }

    // GitHub reports a head that the git fetch never finds.
    setup.fake.set_pr(pull_request(&"0".repeat(40), "main"));
    let failed = refresh(&session, cx).await;
    let Refreshed::Failed { cached, error } = &failed else {
        panic!("expected a failure of the commits, got {failed:?}");
    };
    assert!(Arc::ptr_eq(cached.as_ref().unwrap(), &good));
    assert!(matches!(
        error,
        RefreshError::Fetch {
            fetch: Fetch::Commits,
            ..
        }
    ));

    assert_eq!(
        session.read_with(cx, |session, _| session.data()),
        Some(good)
    );
    assert_eq!(std::fs::read_to_string(&fetched_at_file).unwrap(), written);
}

#[gpui::test]
async fn an_interrupted_cache_write_is_refetched(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let head = simple_pr(&fixture);
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&head, "main"));
    let session = setup.session(cx);
    fresh(refresh(&session, cx).await);
    let dir = setup.cache_dir();
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "fetched_at",
            "files.json",
            "pr.json",
            "stack.json",
            "threads.json"
        ],
        "every file in place and no temporary file left"
    );

    // A write killed after `fetched_at` was removed and while a part was being written.
    std::fs::remove_file(dir.join("fetched_at")).unwrap();
    std::fs::write(dir.join(".threads.json.tmp"), "[{\"id\":").unwrap();
    setup.fake.set_threads(pr(), vec![thread("second")]);

    let later = new_store(
        &setup.fixture,
        &setup.cache,
        setup.clock.clone(),
        setup.git_fetches.clone(),
        cx,
    );
    let reopened = session_of(&later, cx);
    let loaded = reopened.read_with(cx, |session, _| session.cache_loaded());
    loaded.await;
    assert_eq!(reopened.read_with(cx, |session, _| session.data()), None);

    let data = fresh(refresh(&reopened, cx).await);
    assert_eq!(data.threads, vec![thread("second")]);
    assert_eq!(setup.client.calls(Operation::FetchPr), 2);
    assert!(dir.join("fetched_at").exists());
    let leftovers = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.contains(".tmp-"))
        .collect::<Vec<_>>();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    let again = new_store(
        &setup.fixture,
        &setup.cache,
        setup.clock.clone(),
        setup.git_fetches.clone(),
        cx,
    );
    let third = session_of(&again, cx);
    let loaded = third.read_with(cx, |session, _| session.cache_loaded());
    loaded.await;
    assert_eq!(
        third.read_with(cx, |session, _| session.data()).as_deref(),
        Some(data.as_ref())
    );
}

#[gpui::test]
async fn a_refetch_after_a_write_wins_over_the_refresh_in_flight(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let head = simple_pr(&fixture);
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&head, "main"));
    let (arrived, has_arrived) = oneshot::channel();
    let (release, released) = oneshot::channel();
    *setup.client.gate.lock().unwrap() = Some(Gate {
        arrived: Some(arrived),
        release: released.shared(),
    });
    let session = setup.session(cx);

    let in_flight = session.update(cx, |session, cx| session.refresh(cx));
    has_arrived.await.unwrap();
    // The write lands on GitHub while the refresh's threads answer is already on its way.
    setup
        .fake
        .set_threads(pr(), vec![thread("first"), thread("reply")]);
    let (after_write, joined, second_refetch) = session.update(cx, |session, cx| {
        (
            session.refetch_after_write(cx),
            session.refresh(cx),
            session.refetch_after_write(cx),
        )
    });
    release.send(()).unwrap();

    let early = fresh(in_flight.await);
    let joined = fresh(joined.await);
    let late = fresh(after_write.await);
    let second_refetch = fresh(second_refetch.await);

    assert_eq!(early.threads, vec![thread("first")]);
    assert!(
        Arc::ptr_eq(&early, &joined),
        "a plain refresh joins the one running"
    );
    assert_eq!(late.threads, vec![thread("first"), thread("reply")]);
    assert!(
        Arc::ptr_eq(&late, &second_refetch),
        "refetches waiting together share one"
    );
    assert_eq!(setup.client.calls(Operation::FetchThreads), 2);
    assert_eq!(
        session
            .read_with(cx, |session, _| session.data())
            .map(|data| data.threads.clone()),
        Some(vec![thread("first"), thread("reply")])
    );
    assert!(!session.read_with(cx, |session, _| session.is_refreshing()));
}

#[gpui::test]
async fn a_session_started_while_a_task_ends_keeps_the_refs(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let head = simple_pr(&fixture);
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&head, "main"));
    let (arrived, has_arrived) = oneshot::channel();
    let (release, released) = oneshot::channel();
    *setup.client.gate.lock().unwrap() = Some(Gate {
        arrived: Some(arrived),
        release: released.shared(),
    });
    let session = setup.session(cx);
    let in_flight = session.update(cx, |session, cx| session.refresh(cx));
    has_arrived.await.unwrap();

    let ending = setup.store.update(cx, |store, cx| store.end_task(TASK, cx));
    // A new session for the same pull request starts before the cleanup runs.
    let replacement = setup.session(cx);
    assert_ne!(replacement.entity_id(), session.entity_id());
    release.send(()).unwrap();
    in_flight.await;
    ending.await;

    assert!(
        setup
            .review_refs()
            .contains(&review_ref(PR, ReviewRef::Head)),
        "the new session's refs stay"
    );
}

mod work {
    use super::*;
    use crate::store_fixture::work::*;

    #[gpui::test]
    async fn marking_the_task_done_leaves_no_review_ref(cx: &mut TestAppContext) {
        let fixture = Fixture::new();
        let head = simple_pr(&fixture);
        let setup = Setup::new(fixture, cx);
        setup.fake.set_pr(pull_request(&head, "main"));
        let work_root = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(work_root.path())
            .unwrap()
            .join("bongos");
        let leaf = seed(&root);
        let work = work_store(&root, cx);
        wait_for_status(&work, bongos_work_model::Status::Open, cx).await;

        let (sender, mut ended) = mpsc::unbounded();
        cx.update(|cx| {
            setup
                .store
                .update(cx, |store, cx| store.observe_work_store(&work, cx));
            cx.subscribe(&setup.store, move |_, event: &ReviewStoreEvent, _| {
                sender.unbounded_send(event.clone()).unwrap();
            })
            .detach();
        });
        let session = setup.session(cx);
        fresh(refresh(&session, cx).await);
        assert!(
            setup
                .review_refs()
                .contains(&review_ref(PR, ReviewRef::Head))
        );
        // The first refresh's background snapshot write emits an event; consume it so it cannot race `TaskEnded`.
        assert!(matches!(
            ended.next().await,
            Some(ReviewStoreEvent::SnapshotsWritten { error: None, .. })
        ));

        write(&leaf, &task_toml("done"));
        wait_for_status(&work, bongos_work_model::Status::Done, cx).await;

        assert_eq!(
            ended.next().await,
            Some(ReviewStoreEvent::TaskEnded {
                task_id: TASK.into(),
                errors: Vec::new(),
            })
        );
        assert_eq!(setup.review_refs(), "");
        let after = refresh(&session, cx).await;
        assert!(matches!(
            after,
            Refreshed::Failed {
                error: RefreshError::Ended,
                ..
            }
        ));
    }
}

#[cfg(unix)]
#[test]
fn a_store_write_gives_a_new_file_the_mode_file_create_gives() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = TempDir::new().unwrap();
    let mode_of = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode();
    let reference = dir.path().join("reference");
    std::fs::File::create(&reference).unwrap();
    crate::store::write_atomic(dir.path(), "data.json", b"{}").unwrap();
    assert_eq!(mode_of(&dir.path().join("data.json")), mode_of(&reference));
}

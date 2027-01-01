//! Tests of the Review tab against the review store: the focus refresh and the refresh banners.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

use bongos_review::objects::DiffBase;
use bongos_review::objects_fixture::Fixture;
use bongos_review::state::ViewStateStore;
use bongos_review::store::{Fetch, PrSession, RefreshError, RefreshProblem, Refreshed};
use bongos_review::store_fixture::{
    Gate, START, Setup, fresh, paths, pull_request, refresh, simple_pr,
};
use bongos_review_model::{Clock, GhError, Operation};
use futures::FutureExt as _;
use futures::channel::oneshot;
use gpui::{AppContext as _, Entity, TestAppContext};
use settings::SettingsStore;
use tempfile::TempDir;

use crate::refresh::BannerKind;
use crate::view::ReviewView;

/// A Review tab on `session`, with the settings' defaults and the clock of the setup.
fn tab_of(
    setup: &Setup,
    session: &Entity<PrSession>,
    cx: &mut TestAppContext,
) -> (Entity<ReviewView>, TempDir) {
    cx.update(|cx| {
        if !cx.has_global::<SettingsStore>() {
            let store = SettingsStore::new(cx, &settings::default_settings());
            cx.set_global(store);
        }
    });
    let state = tempfile::tempdir().unwrap();
    let clock: Arc<dyn Clock> = setup.clock.clone();
    let store = ViewStateStore::new(state.path().to_path_buf());
    let view = cx.new(|cx| ReviewView::new(session.clone(), store, clock, cx));
    (view, state)
}

#[gpui::test]
async fn a_focus_refresh_fetches_at_61_seconds_and_not_at_59(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let head = simple_pr(&fixture);
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&head, "main"));
    let session = setup.session(cx);
    let (view, _state) = tab_of(&setup, &session, cx);
    fresh(refresh(&session, cx).await);
    assert_eq!(setup.client.calls(Operation::FetchPr), 1);

    setup.clock.advance(Duration::from_secs(59));
    let none = view.update(cx, |view, cx| view.focus_refresh(cx));
    assert!(none.is_none(), "59 seconds is recent enough");
    assert_eq!(setup.client.calls(Operation::FetchPr), 1);
    assert!(!session.read_with(cx, |session, _| session.is_refreshing()));

    setup.clock.advance(Duration::from_secs(2));
    let task = view
        .update(cx, |view, cx| view.focus_refresh(cx))
        .expect("61 seconds is old");
    let data = fresh(task.await);
    assert_eq!(setup.client.calls(Operation::FetchPr), 2);
    assert_eq!(
        data.fetched_at,
        SystemTime::UNIX_EPOCH + Duration::from_secs(START + 61)
    );

    // The fresh copy is recent again.
    assert!(view.update(cx, |view, cx| view.focus_refresh(cx)).is_none());
}

#[gpui::test]
async fn the_window_focusing_the_tab_refreshes_an_old_copy(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let head = simple_pr(&fixture);
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&head, "main"));
    let session = setup.session(cx);
    fresh(refresh(&session, cx).await);
    assert_eq!(setup.client.calls(Operation::FetchPr), 1);

    cx.update(|cx| {
        if !cx.has_global::<SettingsStore>() {
            let store = SettingsStore::new(cx, &settings::default_settings());
            cx.set_global(store);
        }
        theme_settings::init(theme::LoadThemes::JustBase, cx);
    });
    let state = tempfile::tempdir().unwrap();
    let clock: Arc<dyn Clock> = setup.clock.clone();
    let store = ViewStateStore::new(state.path().to_path_buf());
    let window = cx.add_window(|window, cx| {
        let mut view = ReviewView::new(session.clone(), store, clock, cx);
        view.watch_focus(window, cx);
        view
    });
    let view = window.root(cx).unwrap();
    let handle = view.read_with(cx, |view, cx| gpui::Focusable::focus_handle(view, cx));
    let cx = &mut gpui::VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();

    // Focus given while the copy is old: the focus event itself fetches.
    setup.clock.advance(Duration::from_secs(61));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.update(|window, _| window.blur());
    cx.run_until_parked();
    cx.update(|window, cx| window.focus(&handle, cx));
    cx.update(|window, cx| window.draw(cx).clear());
    cx.run_until_parked();
    assert_eq!(setup.client.calls(Operation::FetchPr), 2);
}

#[gpui::test]
async fn a_focus_refresh_during_a_manual_refresh_joins_it(cx: &mut TestAppContext) {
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
    let (view, _state) = tab_of(&setup, &session, cx);

    let manual = view.update(cx, |view, cx| view.refresh(cx));
    has_arrived.await.unwrap();
    // Long past the limit, so only the running refresh keeps the focus from fetching.
    setup.clock.advance(Duration::from_secs(3600));
    let focus = view
        .update(cx, |view, cx| view.focus_refresh(cx))
        .expect("the focus joins the running refresh");
    release.send(()).unwrap();

    let manual = fresh(manual.await);
    let focus = fresh(focus.await);
    assert!(Arc::ptr_eq(&manual, &focus), "one result for both");
    assert_eq!(setup.client.calls(Operation::FetchPr), 1);
    assert_eq!(setup.client.calls(Operation::FetchThreads), 1);
    assert_eq!(setup.git_fetches.load(Ordering::SeqCst), 1);
}

#[gpui::test]
async fn a_transient_failure_keeps_the_cache_and_the_banner_names_the_part(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::new();
    let head = simple_pr(&fixture);
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&head, "main"));
    let session = setup.session(cx);
    let (view, _state) = tab_of(&setup, &session, cx);
    let good = fresh(refresh(&session, cx).await);
    assert!(view.read_with(cx, |view, cx| view.banners(cx)).is_empty());

    setup
        .fake
        .fail_next(Operation::FetchThreads, GhError::Other("HTTP 502".into()));
    setup.clock.advance(Duration::from_secs(120));
    let failed = refresh(&session, cx).await;

    assert!(matches!(failed, Refreshed::Failed { .. }));
    assert_eq!(
        session.read_with(cx, |session, _| session.data()),
        Some(good),
        "the copy is kept"
    );
    let problem = session.read_with(cx, |session, _| session.problem().cloned());
    assert_eq!(
        problem,
        Some(RefreshProblem::Failed(RefreshError::Fetch {
            fetch: Fetch::Threads,
            message: "The GitHub CLI failed: HTTP 502".into(),
        }))
    );
    let banners = view.read_with(cx, |view, cx| view.banners(cx));
    assert_eq!(banners.len(), 1);
    assert_eq!(banners[0].kind, BannerKind::Failed);
    assert!(
        banners[0]
            .text
            .contains("could not fetch the review threads"),
        "{}",
        banners[0].text
    );
    assert!(banners[0].text.contains("as of"), "{}", banners[0].text);

    // The next refresh that works takes the banner away.
    fresh(refresh(&session, cx).await);
    assert!(session.read_with(cx, |session, _| session.problem().is_none()));
    assert!(view.read_with(cx, |view, cx| view.banners(cx)).is_empty());
}

#[gpui::test]
async fn the_diff_against_trunk_lists_the_files_against_the_default_branch(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::new();
    let head = fixture.stack();
    let setup = Setup::new(fixture, cx);
    setup.fake.set_pr(pull_request(&head, "parent"));
    let session = setup.session(cx);
    let (view, _state) = tab_of(&setup, &session, cx);
    let own = fresh(refresh(&session, cx).await);
    assert_eq!(paths(&own), ["child.txt"]);

    let reload = view.update(cx, |view, cx| {
        view.toggle_trunk_diff(cx);
        view.refresh(cx)
    });
    assert_eq!(
        session.read_with(cx, |session, _| session.diff_base()),
        DiffBase::Trunk
    );
    let trunk = fresh(reload.await);
    assert_eq!(paths(&trunk), ["child.txt", "parent.txt"]);
    assert_eq!(
        view.read_with(cx, |view, cx| view.pr_files(cx).len()),
        2,
        "the file list reads the trunk list"
    );

    // Swapping back lists the pull request's own files again.
    let back = view.update(cx, |view, cx| {
        view.toggle_trunk_diff(cx);
        view.refresh(cx)
    });
    assert_eq!(paths(&fresh(back.await)), ["child.txt"]);
    assert!(
        session
            .update(cx, |session, cx| session.set_diff_base(DiffBase::Own, cx))
            .is_none(),
        "the same base asks for nothing"
    );
}

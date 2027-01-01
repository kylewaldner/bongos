//! Tests of the Review tab: its top bar, dump, layout toggle, saved row and age, with a fake clock
//! and no window.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bongos_review_model::{
    Checks, ChecksState, Clock, FakeClock, PrState, RefName, StackEntry, parse_pr_ref,
};
use gpui::{AppContext as _, BorrowAppContext as _, Entity, TestAppContext};
use settings::{ReviewLayout, SettingsStore};

use crate::view::{
    ChecksTone, ReviewView, TopBar, ViewRow, base_label, dump_state, format_age, stacked_parent,
};
use bongos_review::objects::{DiffBase, ObjectStore};
use bongos_review::state::ViewStateStore;
use bongos_review::store::{PrData, ReviewStore};
use bongos_review::store_fixture::{TASK, pull_request};

const START: u64 = 1_700_000_000;
const HEAD: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";

fn parent() -> StackEntry {
    StackEntry {
        key: parse_pr_ref("acme/widgets#1").unwrap(),
        title: "Add the parent".into(),
        state: PrState::Open,
        base_ref: RefName::new("main").unwrap(),
        head_ref: RefName::new("invoice-rounding-1").unwrap(),
    }
}

/// A pull request stacked on `acme/widgets#1`, fetched three minutes before `START`.
fn stacked_data(checks: Checks) -> PrData {
    let mut pr = pull_request(HEAD, "invoice-rounding-1");
    pr.checks = checks;
    PrData {
        pr,
        threads: Vec::new(),
        stack: vec![parent()],
        files: Vec::new(),
        fetched_at: SystemTime::UNIX_EPOCH + Duration::from_secs(START - 180),
    }
}

fn clock() -> FakeClock {
    FakeClock::at_unix_seconds(START)
}

#[test]
fn the_dump_shows_the_top_bar_of_a_stacked_pull_request() {
    let data = stacked_data(Checks {
        passed: 5,
        failed: 0,
        pending: 1,
    });
    let bar = TopBar::from_data(&data, false, clock().now());

    let dump = dump_state(&data.pr.key, Some(&bar), ReviewLayout::Right);

    assert_eq!(
        dump,
        "pr: acme/widgets#2\n\
         base: against invoice-rounding-1\n\
         head: a1b2c3d\n\
         top bar number: #2\n\
         top bar title: Round invoices half-up\n\
         top bar state: open\n\
         top bar base: against invoice-rounding-1\n\
         top bar head: a1b2c3d\n\
         top bar stacked on: #1\n\
         top bar checks: checks 5/6 (Muted)\n\
         top bar age: 3 minutes ago\n\
         layout: right\n"
    );
    assert_eq!(bar.stacked_on, Some(parent().key));
    assert_eq!(
        stacked_parent(&data.pr, &data.stack).map(|entry| &entry.key),
        Some(&parent().key)
    );
    let unloaded = dump_state(&data.pr.key, None, ReviewLayout::Bottom);
    assert!(unloaded.contains("top bar: not loaded\n") && unloaded.ends_with("layout: bottom\n"));
}

#[test]
fn the_base_label_follows_the_diff_base_and_the_checks_badge_its_tone() {
    let data = stacked_data(Checks::default());
    assert_eq!(
        base_label(&data.pr, &data.stack, true),
        "against main (cumulative)"
    );
    assert_eq!(
        base_label(&data.pr, &data.stack, false),
        "against invoice-rounding-1"
    );
    let plain = pull_request(HEAD, "main");
    assert_eq!(base_label(&plain, &[], true), "against main (cumulative)");

    let tone = |passed, failed, pending| {
        TopBar::from_data(
            &stacked_data(Checks {
                passed,
                failed,
                pending,
            }),
            false,
            clock().now(),
        )
        .checks
    };
    assert_eq!(tone(6, 0, 0).tone(), ChecksTone::Success);
    assert_eq!(tone(5, 1, 0).tone(), ChecksTone::Error);
    assert_eq!(tone(5, 0, 1).tone(), ChecksTone::Muted);
    assert_eq!(tone(0, 0, 0).tone(), ChecksTone::Muted);
    assert_eq!(tone(0, 0, 0).state, ChecksState::None);
    assert_eq!(tone(6, 0, 0).text(), "checks 6/6");
}

#[test]
fn the_age_reads_three_minutes_ago_from_the_fake_clock() {
    let data = stacked_data(Checks::default());
    let clock = clock();
    assert_eq!(
        TopBar::from_data(&data, false, clock.now()).age,
        "3 minutes ago"
    );
    clock.advance(Duration::from_secs(60));
    assert_eq!(
        TopBar::from_data(&data, false, clock.now()).age,
        "4 minutes ago"
    );
    clock.advance(Duration::from_secs(2 * 3600));
    assert_eq!(
        TopBar::from_data(&data, false, clock.now()).age,
        "2 hours ago"
    );
    let then = SystemTime::UNIX_EPOCH;
    assert_eq!(format_age(then, then), "just now");
    assert_eq!(format_age(then + Duration::from_secs(60), then), "just now");
    assert_eq!(
        format_age(then, then + Duration::from_secs(61)),
        "1 minute ago"
    );
    assert_eq!(
        format_age(then, then + Duration::from_secs(2 * 86_400)),
        "2 days ago"
    );
}

fn enable(cx: &mut TestAppContext, enabled: bool) {
    cx.update(|cx| {
        if !cx.has_global::<SettingsStore>() {
            let store = SettingsStore::new(cx, &settings::default_settings());
            cx.set_global(store);
        }
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.review.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
}

fn make_store(dir: &std::path::Path, cx: &mut TestAppContext) -> Entity<ReviewStore> {
    let store = cx.new(|_| {
        ReviewStore::new(
            ObjectStore::new("git", dir.join("mirror")),
            dir.join("cache"),
            Arc::new(clock()),
        )
    });
    cx.update(|cx| ReviewStore::set_global(store.clone(), cx));
    store
}

fn row() -> ViewRow {
    ViewRow {
        task_id: TASK.to_string(),
        pr: "acme/widgets#2".to_string(),
    }
}

#[gpui::test]
async fn the_layout_toggles_and_persists(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    enable(cx, true);
    make_store(dir.path(), cx);
    let state_store = ViewStateStore::new(dir.path().join("state"));

    let view = cx
        .update(|cx| ReviewView::from_row(&row(), None, state_store.clone(), Arc::new(clock()), cx))
        .unwrap();
    assert_eq!(
        view.read_with(cx, |view, cx| view.layout(cx)),
        ReviewLayout::Right
    );
    assert!(!state_store.path(TASK).unwrap().exists());

    view.update(cx, |view, cx| view.toggle_layout(cx));
    assert_eq!(
        view.read_with(cx, |view, cx| view.layout(cx)),
        ReviewLayout::Bottom
    );
    let saved = state_store.load(TASK, &settings_of(cx));
    assert_eq!(saved.layout, ReviewLayout::Bottom);

    view.update(cx, |view, cx| view.toggle_layout(cx));
    assert_eq!(
        state_store.load(TASK, &settings_of(cx)).layout,
        ReviewLayout::Right
    );
}

fn settings_of(cx: &mut TestAppContext) -> bongos_review::ReviewSettings {
    use settings::Settings as _;
    cx.update(|cx| bongos_review::ReviewSettings::get_global(cx).clone())
}

#[gpui::test]
async fn a_partial_state_file_fills_the_rest_from_the_defaults(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    enable(cx, true);
    make_store(dir.path(), cx);
    let state_dir = dir.path().join("state");
    std::fs::create_dir_all(&state_dir).unwrap();
    std::fs::write(
        state_dir.join(format!("{TASK}.json")),
        "{\"layout\":\"bottom\"}",
    )
    .unwrap();

    let view = cx
        .update(|cx| {
            ReviewView::from_row(
                &row(),
                None,
                ViewStateStore::new(state_dir),
                Arc::new(clock()),
                cx,
            )
        })
        .unwrap();

    assert_eq!(
        view.read_with(cx, |view, cx| view.layout(cx)),
        ReviewLayout::Bottom
    );
}

#[gpui::test]
async fn the_item_restores_from_its_saved_row(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    enable(cx, true);
    make_store(dir.path(), cx);
    let state_store = ViewStateStore::new(dir.path().join("state"));
    let first = cx
        .update(|cx| ReviewView::from_row(&row(), None, state_store.clone(), Arc::new(clock()), cx))
        .unwrap();
    first.update(cx, |view, cx| view.toggle_layout(cx));

    let saved = first.read_with(cx, |view, cx| view.row(cx));
    assert_eq!(saved, row());
    let restored = cx
        .update(|cx| ReviewView::from_row(&saved, None, state_store, Arc::new(clock()), cx))
        .unwrap();

    restored.read_with(cx, |view, cx| {
        assert_eq!(view.task_id(), TASK);
        assert_eq!(view.key(cx), parse_pr_ref("acme/widgets#2").unwrap());
        assert_eq!(view.layout(cx), ReviewLayout::Bottom);
    });
    assert!(
        ViewRow {
            task_id: TASK.into(),
            pr: "not a pr".into()
        }
        .key()
        .is_err()
    );
}

#[gpui::test]
async fn nothing_opens_while_review_mode_is_off(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    enable(cx, false);
    make_store(dir.path(), cx);
    let key = parse_pr_ref("acme/widgets#2").unwrap();

    let opened = cx.update(|cx| ReviewView::open_for(TASK, key, None, cx));
    let restored = cx.update(|cx| {
        ReviewView::from_row(
            &row(),
            None,
            ViewStateStore::new(dir.path().join("state")),
            Arc::new(clock()),
            cx,
        )
    });

    assert!(opened.is_err() && restored.is_err());
}

/// A view of `acme/widgets#2` whose copy holds `data`, and the events it emits.
fn view_with_data(
    dir: &std::path::Path,
    data: PrData,
    cx: &mut TestAppContext,
) -> (
    Entity<ReviewView>,
    std::rc::Rc<std::cell::RefCell<Vec<(String, String, Option<u32>)>>>,
) {
    enable(cx, true);
    let store = make_store(dir, cx);
    let key = parse_pr_ref("acme/widgets#2").unwrap();
    let session = cx
        .update(|cx| store.update(cx, |store, cx| store.session(TASK, key, None, cx)))
        .unwrap();
    session.update(cx, |session, cx| session.set_data_for_test(data, cx));
    let view = cx
        .update(|cx| {
            ReviewView::from_row(
                &row(),
                None,
                ViewStateStore::new(dir.join("state")),
                Arc::new(clock()),
                cx,
            )
        })
        .unwrap();
    let chosen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let sink = chosen.clone();
    cx.update(|cx| {
        cx.subscribe(&view, move |_, event: &crate::view::ReviewViewEvent, _| {
            if let crate::view::ReviewViewEvent::ThreadChosen { id, path, line } = event {
                sink.borrow_mut().push((id.clone(), path.clone(), *line));
            }
        })
        .detach();
    });
    (view, chosen)
}

fn data_with_threads() -> PrData {
    use bongos_review_model::ThreadState;
    let mut data = stacked_data(Checks::default());
    let mut open = bongos_review::store_fixture::thread("open one");
    open.id = "T-open".into();
    open.path = "src/a.kt".into();
    open.line = Some(17);
    let mut resolved = bongos_review::store_fixture::thread("resolved one");
    resolved.id = "T-resolved".into();
    resolved.state = ThreadState::Resolved;
    data.threads = vec![resolved, open];
    data
}

#[gpui::test]
async fn return_on_a_thread_emits_thread_chosen(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (view, chosen) = view_with_data(dir.path(), data_with_threads(), cx);

    view.update(cx, |view, cx| view.choose_selected_thread(cx));
    assert_eq!(
        chosen.borrow().as_slice(),
        [("T-open".to_string(), "src/a.kt".to_string(), Some(17))]
    );

    view.update(cx, |view, cx| {
        view.set_thread_filter(crate::threads_list::ThreadFilter::Resolved, cx);
        view.choose_selected_thread(cx);
    });
    assert_eq!(chosen.borrow().len(), 2);
    assert_eq!(chosen.borrow()[1].0, "T-resolved");

    view.update(cx, |view, cx| {
        view.set_thread_filter(crate::threads_list::ThreadFilter::Mine, cx);
        view.choose_selected_thread(cx);
    });
    assert_eq!(
        chosen.borrow().len(),
        2,
        "nothing is chosen from an empty list"
    );
}

#[gpui::test]
async fn the_view_dump_lists_the_description_and_the_threads(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut data = data_with_threads();
    data.pr.labels = vec!["billing".into()];
    let (view, _) = view_with_data(dir.path(), data, cx);

    let dump = view.read_with(cx, |view, cx| view.dump(cx));

    assert!(dump.contains("description author: alice\n"));
    assert!(dump.contains("description labels: billing\n"));
    assert!(dump.contains("stack: 2 of 2\n"));
    assert!(dump.contains("description: expanded\n"));
    assert!(dump.contains("threads filter: open\n"));
    assert!(dump.contains("thread: src/a.kt:17 open open one\n"));

    view.update(cx, |view, cx| view.toggle_description(cx));
    assert!(
        view.read_with(cx, |view, cx| view.dump(cx))
            .contains("description: collapsed\n")
    );
}

#[gpui::test]
async fn open_in_browser_uses_the_url_rebuilt_from_the_key(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut data = data_with_threads();
    data.threads[0].comments[0].url = "https://evil.example/phish".into();
    data.pr.body = "see https://evil.example/phish".into();
    let (view, _) = view_with_data(dir.path(), data, cx);

    let url = view.read_with(cx, |view, cx| view.browser_url(cx));

    assert_eq!(url, "https://github.com/acme/widgets/pull/2");
    view.update(cx, |view, cx| view.open_in_browser(cx));
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/acme/widgets/pull/2")
    );
}

#[gpui::test]
async fn a_stack_row_switches_the_tab_to_that_pull_request(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (view, _) = view_with_data(dir.path(), data_with_threads(), cx);
    let parent_key = parent().key;

    view.update(cx, |view, cx| view.switch_pr(parent_key.clone(), cx))
        .unwrap();

    assert_eq!(view.read_with(cx, |view, cx| view.key(cx)), parent_key);
    assert_eq!(
        view.read_with(cx, |view, cx| view.row(cx).pr),
        "acme/widgets#1"
    );
}

#[gpui::test]
async fn a_cached_session_takes_the_base_of_the_task_when_switched_to(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (view, _) = view_with_data(dir.path(), data_with_threads(), cx);
    let own_key = view.read_with(cx, |view, cx| view.key(cx));
    let parent_key = parent().key;
    let base = |view: &Entity<ReviewView>, cx: &mut TestAppContext| {
        view.read_with(cx, |view, cx| view.session.read(cx).diff_base())
    };

    view.update(cx, |view, cx| view.toggle_trunk_diff(cx));
    assert_eq!(base(&view, cx), DiffBase::Trunk);
    view.update(cx, |view, cx| view.switch_pr(parent_key.clone(), cx))
        .unwrap();
    view.update(cx, |view, cx| view.toggle_trunk_diff(cx));
    assert_eq!(base(&view, cx), DiffBase::Own);

    view.update(cx, |view, cx| view.switch_pr(own_key, cx))
        .unwrap();

    assert!(!view.read_with(cx, |view, cx| view.trunk_diff(cx)));
    assert_eq!(
        base(&view, cx),
        DiffBase::Own,
        "the cached session follows the task's base"
    );
}

#[gpui::test]
async fn a_refresh_that_shrinks_the_list_clamps_the_selected_row(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut data = stacked_data(Checks::default());
    data.threads = ["one", "two", "three"]
        .into_iter()
        .map(|id| {
            let mut open = bongos_review::store_fixture::thread(id);
            open.id = id.into();
            open
        })
        .collect();
    let (view, _) = view_with_data(dir.path(), data.clone(), cx);
    view.update(cx, |view, cx| {
        view.select_next_thread(cx);
        view.select_next_thread(cx);
    });
    assert_eq!(view.read_with(cx, |view, _| view.selected_thread()), 2);

    data.threads.truncate(1);
    let session = view.read_with(cx, |view, _| view.session.clone());
    session.update(cx, |session, cx| session.set_data_for_test(data, cx));

    assert_eq!(view.read_with(cx, |view, _| view.selected_thread()), 0);
}

#[gpui::test]
async fn a_review_tab_reports_review_mode(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    enable(cx, true);
    make_store(dir.path(), cx);
    let state_store = ViewStateStore::new(dir.path().join("state"));
    let view = cx
        .update(|cx| ReviewView::from_row(&row(), None, state_store, Arc::new(clock()), cx))
        .unwrap();
    let mode = cx.read(|cx| {
        workspace::item::ItemHandle::major_mode(&view, cx)
            .as_str()
            .to_string()
    });
    assert_eq!(mode, "review-mode");
}

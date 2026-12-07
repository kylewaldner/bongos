//! Tests of the Review tab: its top bar, dump, layout toggle, saved row and age, with a fake clock
//! and no window.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bongos_review_model::{
    Checks, ChecksState, Clock, FakeClock, PrState, RefName, StackEntry, parse_pr_ref,
};
use gpui::{AppContext as _, BorrowAppContext as _, Entity, TestAppContext};
use settings::{ReviewLayout, SettingsStore};

use crate::objects::ObjectStore;
use crate::state::ViewStateStore;
use crate::store::{PrData, ReviewStore};
use crate::store_tests::{TASK, pull_request};
use crate::view::{
    ChecksTone, ReviewView, TopBar, ViewRow, base_label, dump_state, format_age, stacked_parent,
};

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
        view.read_with(cx, |view, _| view.layout()),
        ReviewLayout::Right
    );
    assert!(!state_store.path(TASK).unwrap().exists());

    view.update(cx, |view, cx| view.toggle_layout(cx));
    assert_eq!(
        view.read_with(cx, |view, _| view.layout()),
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

fn settings_of(cx: &mut TestAppContext) -> crate::ReviewSettings {
    use settings::Settings as _;
    cx.update(|cx| crate::ReviewSettings::get_global(cx).clone())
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
        view.read_with(cx, |view, _| view.layout()),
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
        assert_eq!(view.layout(), ReviewLayout::Bottom);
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

use std::{cell::Cell, path::PathBuf, rc::Rc, sync::Arc, time::Duration};

use anyhow::Result;
use fs::{FakeFs, Fs as _, RemoveOptions};
use gpui::TestAppContext;

use crate::{
    ClosePosition, SettingsApplied, SettingsFile, SettingsStore, WriteMode, WriteOutcome,
    default_settings,
};

const LEFT: &str = r#"{ "tabs": { "close_position": "left" } }"#;
const RIGHT: &str = r#"{ "tabs": { "close_position": "right" } }"#;
const RIGHT_GIT: &str = r#"{ "tabs": { "close_position": "right", "git_status": true } }"#;

fn settings_path() -> PathBuf {
    paths::settings_file().clone()
}

/// Starts a store that watches the user file, with `initial` in it (no file for `None`).
/// Returns the fs and a count of the user file loads the watcher reported.
async fn start(cx: &mut TestAppContext, initial: Option<&str>) -> (Arc<FakeFs>, Rc<Cell<usize>>) {
    let fs = FakeFs::new(cx.background_executor.clone());
    fs.create_dir(settings_path().parent().unwrap())
        .await
        .unwrap();
    if let Some(text) = initial {
        fs.insert_file(settings_path(), text.as_bytes().to_vec())
            .await;
    }
    cx.run_until_parked();

    let user_loads = Rc::new(Cell::new(0));
    cx.update(|cx| {
        let mut store = SettingsStore::new(cx, &default_settings());
        store.watch_settings_files(fs.clone(), cx, {
            let user_loads = user_loads.clone();
            move |file, _, _| {
                if file == SettingsFile::User {
                    user_loads.set(user_loads.get() + 1);
                }
            }
        });
        cx.set_global(store);
    });
    settle(cx);
    (fs, user_loads)
}

/// Lets the watcher deliver pending events, past its 100 ms debounce.
fn settle(cx: &mut TestAppContext) {
    cx.executor().advance_clock(Duration::from_millis(150));
    cx.run_until_parked();
}

async fn write(
    cx: &mut TestAppContext,
    fs: &Arc<FakeFs>,
    expected: &str,
    new: &str,
    mode: WriteMode,
) -> Result<WriteOutcome> {
    let rx = cx.update(|cx| {
        cx.global::<SettingsStore>().write_user_text(
            fs.clone(),
            expected.to_string(),
            new.to_string(),
            mode,
        )
    });
    rx.await.unwrap()
}

fn file_text(fs: &FakeFs) -> String {
    String::from_utf8(fs.read_file_sync(settings_path()).unwrap()).unwrap()
}

fn close_position(cx: &TestAppContext) -> Option<ClosePosition> {
    cx.read(|cx| {
        cx.global::<SettingsStore>()
            .merged_settings()
            .tabs
            .as_ref()
            .and_then(|tabs| tabs.close_position)
    })
}

fn git_status(cx: &TestAppContext) -> Option<bool> {
    cx.read(|cx| {
        cx.global::<SettingsStore>()
            .raw_user_settings()
            .and_then(|settings| settings.content.tabs.as_ref())
            .and_then(|tabs| tabs.git_status)
    })
}

fn held(cx: &TestAppContext) -> Option<String> {
    cx.read(|cx| {
        cx.global::<SettingsStore>()
            .held_user_text()
            .map(str::to_string)
    })
}

fn observed(cx: &TestAppContext) -> Option<(String, u64)> {
    cx.read(|cx| {
        cx.global::<SettingsStore>()
            .observed_user_text()
            .map(|(text, generation)| (text.to_string(), generation))
    })
}

/// Holds RIGHT over LEFT and lets the watcher see the write.
async fn hold_right(cx: &mut TestAppContext, fs: &Arc<FakeFs>) {
    let outcome = write(cx, fs, LEFT, RIGHT, WriteMode::Hold).await.unwrap();
    assert_eq!(outcome, WriteOutcome::Written);
    settle(cx);
    assert_eq!(held(cx).as_deref(), Some(RIGHT));
    assert_eq!(close_position(cx), Some(ClosePosition::Left));
}

#[gpui::test]
async fn test_hold_writes_the_file_without_loading(cx: &mut TestAppContext) {
    let (fs, user_loads) = start(cx, Some(LEFT)).await;
    assert_eq!(close_position(cx), Some(ClosePosition::Left));
    fs.pause_events();

    let outcome = write(cx, &fs, LEFT, RIGHT, WriteMode::Hold).await.unwrap();

    assert_eq!(outcome, WriteOutcome::Written);
    assert_eq!(file_text(&fs), RIGHT);
    assert_eq!(close_position(cx), Some(ClosePosition::Left));
    assert_eq!(held(cx).as_deref(), Some(RIGHT));
    assert_eq!(user_loads.get(), 1);
}

#[gpui::test]
async fn test_watcher_skips_the_held_text(cx: &mut TestAppContext) {
    let (fs, user_loads) = start(cx, Some(LEFT)).await;
    fs.pause_events();
    write(cx, &fs, LEFT, RIGHT, WriteMode::Hold).await.unwrap();

    fs.unpause_events_and_flush();
    settle(cx);

    assert_eq!(observed(cx), Some((RIGHT.to_string(), 2)));
    assert_eq!(close_position(cx), Some(ClosePosition::Left));
    assert_eq!(held(cx).as_deref(), Some(RIGHT));
    assert_eq!(user_loads.get(), 1);
}

#[gpui::test]
async fn test_outside_write_loads_and_clears_the_hold(cx: &mut TestAppContext) {
    let (fs, user_loads) = start(cx, Some(LEFT)).await;
    hold_right(cx, &fs).await;

    fs.insert_file(settings_path(), RIGHT_GIT.as_bytes().to_vec())
        .await;
    settle(cx);

    assert_eq!(held(cx), None);
    assert_eq!(close_position(cx), Some(ClosePosition::Right));
    assert_eq!(git_status(cx), Some(true));
    assert_eq!(user_loads.get(), 2);
}

#[gpui::test]
async fn test_load_matches_the_watcher_path(
    cx_load: &mut TestAppContext,
    cx_watch: &mut TestAppContext,
) {
    let (fs_load, _) = start(cx_load, Some(LEFT)).await;
    let (fs_watch, _) = start(cx_watch, Some(LEFT)).await;

    fs_load.pause_events();
    let outcome = write(cx_load, &fs_load, LEFT, RIGHT_GIT, WriteMode::Load)
        .await
        .unwrap();
    assert_eq!(outcome, WriteOutcome::Written);
    assert_eq!(held(cx_load), None);

    fs_watch
        .insert_file(settings_path(), RIGHT_GIT.as_bytes().to_vec())
        .await;
    settle(cx_watch);

    let loaded = cx_load.read(|cx| cx.global::<SettingsStore>().merged_settings().clone());
    let watched = cx_watch.read(|cx| cx.global::<SettingsStore>().merged_settings().clone());
    assert_eq!(loaded, watched);
    assert_eq!(close_position(cx_load), Some(ClosePosition::Right));
}

#[gpui::test]
async fn test_apply_user_file_loads_and_clears_the_hold(cx: &mut TestAppContext) {
    let (fs, _) = start(cx, Some(LEFT)).await;
    hold_right(cx, &fs).await;

    let rx = cx.update(|cx| cx.global::<SettingsStore>().apply_user_file(fs.clone()));
    rx.await.unwrap().unwrap();

    assert_eq!(held(cx), None);
    assert_eq!(close_position(cx), Some(ClosePosition::Right));
}

#[gpui::test]
async fn test_changed_file_gives_conflict_and_writes_nothing(cx: &mut TestAppContext) {
    let (fs, _) = start(cx, Some(LEFT)).await;
    fs.pause_events();
    fs.insert_file(settings_path(), RIGHT_GIT.as_bytes().to_vec())
        .await;

    let outcome = write(cx, &fs, LEFT, RIGHT, WriteMode::Hold).await.unwrap();

    assert_eq!(
        outcome,
        WriteOutcome::Conflict {
            current: RIGHT_GIT.to_string()
        }
    );
    assert_eq!(file_text(&fs), RIGHT_GIT);
    assert_eq!(held(cx), None);
    assert_eq!(close_position(cx), Some(ClosePosition::Left));
}

#[gpui::test]
async fn test_another_writer_clears_the_hold(cx: &mut TestAppContext) {
    let (fs, _) = start(cx, Some(LEFT)).await;
    hold_right(cx, &fs).await;

    let rx = cx.update(|cx| {
        cx.global::<SettingsStore>()
            .update_settings_file_with_completion(fs.clone(), |settings, _| {
                settings.tabs.get_or_insert_default().git_status = Some(true);
            })
    });
    rx.await.unwrap().unwrap();
    settle(cx);

    assert_eq!(held(cx), None);
    assert_eq!(close_position(cx), Some(ClosePosition::Right));
    assert_eq!(git_status(cx), Some(true));
}

#[gpui::test]
async fn test_generations_count_delivered_texts(cx: &mut TestAppContext) {
    let (fs, _) = start(cx, Some(LEFT)).await;
    assert_eq!(observed(cx), Some((LEFT.to_string(), 1)));

    fs.insert_file(settings_path(), RIGHT.as_bytes().to_vec())
        .await;
    settle(cx);
    assert_eq!(observed(cx), Some((RIGHT.to_string(), 2)));

    write(cx, &fs, RIGHT, LEFT, WriteMode::Hold).await.unwrap();
    settle(cx);
    assert_eq!(observed(cx), Some((LEFT.to_string(), 3)));
    assert_eq!(held(cx).as_deref(), Some(LEFT));

    fs.insert_file(settings_path(), RIGHT_GIT.as_bytes().to_vec())
        .await;
    settle(cx);
    assert_eq!(observed(cx), Some((RIGHT_GIT.to_string(), 4)));
    assert_eq!(held(cx), None);
}

#[gpui::test]
async fn test_first_write_without_a_file_creates_it(cx: &mut TestAppContext) {
    let (fs, _) = start(cx, None).await;
    assert!(fs.read_file_sync(settings_path()).is_err());

    let outcome = write(cx, &fs, "", LEFT, WriteMode::Load).await.unwrap();

    assert_eq!(outcome, WriteOutcome::Written);
    assert_eq!(file_text(&fs), LEFT);
    assert_eq!(close_position(cx), Some(ClosePosition::Left));
}

#[gpui::test]
async fn test_failed_load_returns_the_error_and_keeps_the_hold(cx: &mut TestAppContext) {
    let (fs, _) = start(cx, Some(LEFT)).await;
    hold_right(cx, &fs).await;

    // A directory where the settings file was makes the load fail.
    fs.pause_events();
    fs.remove_file(&settings_path(), Default::default())
        .await
        .unwrap();
    fs.create_dir(&settings_path()).await.unwrap();

    let result = write(cx, &fs, RIGHT, LEFT, WriteMode::Hold).await;

    assert!(result.is_err());
    assert!(fs.read_file_sync(settings_path()).is_err());
    assert!(fs.is_dir(&settings_path()).await);
    assert_eq!(held(cx).as_deref(), Some(RIGHT));
    assert_eq!(close_position(cx), Some(ClosePosition::Left));
}

#[gpui::test]
async fn test_failed_write_returns_the_error_and_keeps_the_hold(cx: &mut TestAppContext) {
    let (fs, _) = start(cx, Some(LEFT)).await;
    hold_right(cx, &fs).await;

    // A file where the settings directory was: the settings file reads as missing (the
    // empty text) and cannot be written.
    fs.pause_events();
    let config_dir = settings_path().parent().unwrap().to_path_buf();
    fs.remove_dir(
        &config_dir,
        RemoveOptions {
            recursive: true,
            ignore_if_not_exists: false,
        },
    )
    .await
    .unwrap();
    fs.insert_file(&config_dir, b"blocker".to_vec()).await;

    let result = write(cx, &fs, "", LEFT, WriteMode::Hold).await;

    assert!(result.is_err());
    assert_eq!(fs.read_file_sync(&config_dir).unwrap(), b"blocker".to_vec());
    assert_eq!(held(cx).as_deref(), Some(RIGHT));
    assert_eq!(close_position(cx), Some(ClosePosition::Left));
}

#[gpui::test(iterations = 10)]
async fn test_hold_is_set_before_the_file_changes(cx: &mut TestAppContext) {
    let (fs, user_loads) = start(cx, Some(LEFT)).await;

    let mut rx = cx.update(|cx| {
        cx.global::<SettingsStore>().write_user_text(
            fs.clone(),
            LEFT.into(),
            RIGHT.into(),
            WriteMode::Hold,
        )
    });
    // Step the write one task at a time: whenever the file holds the new text, the hold
    // must already be there, so a watcher delivery at that point is skipped.
    let outcome = loop {
        if file_text(&fs) == RIGHT {
            assert_eq!(held(cx).as_deref(), Some(RIGHT));
        }
        if let Some(result) = rx.try_recv().unwrap() {
            break result.unwrap();
        }
        assert!(cx.executor().tick(), "the write stalled");
    };
    assert_eq!(outcome, WriteOutcome::Written);

    settle(cx);
    assert_eq!(held(cx).as_deref(), Some(RIGHT));
    assert_eq!(close_position(cx), Some(ClosePosition::Left));
    assert_eq!(user_loads.get(), 1);
}

#[gpui::test]
async fn test_failed_write_without_a_hold_leaves_none(cx: &mut TestAppContext) {
    let (fs, _) = start(cx, Some(LEFT)).await;

    fs.pause_events();
    let config_dir = settings_path().parent().unwrap().to_path_buf();
    fs.remove_dir(
        &config_dir,
        RemoveOptions {
            recursive: true,
            ignore_if_not_exists: false,
        },
    )
    .await
    .unwrap();
    fs.insert_file(&config_dir, b"blocker".to_vec()).await;

    let result = write(cx, &fs, "", RIGHT, WriteMode::Hold).await;

    assert!(result.is_err());
    assert_eq!(held(cx), None);
    assert_eq!(close_position(cx), Some(ClosePosition::Left));
}

#[gpui::test]
async fn test_stale_expected_from_a_second_caller_conflicts(cx: &mut TestAppContext) {
    let (fs, _) = start(cx, Some(LEFT)).await;
    fs.pause_events();

    let (first, second) = cx.update(|cx| {
        let store = cx.global::<SettingsStore>();
        (
            store.write_user_text(fs.clone(), LEFT.into(), RIGHT.into(), WriteMode::Hold),
            store.write_user_text(fs.clone(), LEFT.into(), RIGHT_GIT.into(), WriteMode::Hold),
        )
    });

    assert_eq!(first.await.unwrap().unwrap(), WriteOutcome::Written);
    assert_eq!(
        second.await.unwrap().unwrap(),
        WriteOutcome::Conflict {
            current: RIGHT.to_string()
        }
    );
    assert_eq!(file_text(&fs), RIGHT);
    assert_eq!(held(cx).as_deref(), Some(RIGHT));
}

fn applied(cx: &TestAppContext) -> u64 {
    cx.read(SettingsApplied::get)
}

#[gpui::test]
async fn test_load_write_bumps_the_applied_count_once(cx: &mut TestAppContext) {
    let (fs, _) = start(cx, Some(LEFT)).await;
    let notified = Rc::new(Cell::new(0));
    let _subscription = cx.update(|cx| {
        let notified = notified.clone();
        cx.observe_global::<SettingsApplied>(move |_| notified.set(notified.get() + 1))
    });
    assert_eq!(applied(cx), 0);

    let outcome = write(cx, &fs, LEFT, RIGHT, WriteMode::Load).await.unwrap();
    settle(cx);

    assert_eq!(outcome, WriteOutcome::Written);
    assert_eq!(applied(cx), 1);
    assert_eq!(notified.get(), 1);
}

#[gpui::test]
async fn test_apply_user_file_bumps_the_applied_count(cx: &mut TestAppContext) {
    let (fs, _) = start(cx, Some(LEFT)).await;
    hold_right(cx, &fs).await;
    assert_eq!(applied(cx), 0);

    let rx = cx.update(|cx| cx.global::<SettingsStore>().apply_user_file(fs.clone()));
    rx.await.unwrap().unwrap();

    assert_eq!(applied(cx), 1);
}

#[gpui::test]
async fn test_hold_write_does_not_bump_the_applied_count(cx: &mut TestAppContext) {
    let (fs, _) = start(cx, Some(LEFT)).await;

    write(cx, &fs, LEFT, RIGHT, WriteMode::Hold).await.unwrap();
    settle(cx);

    assert_eq!(held(cx).as_deref(), Some(RIGHT));
    assert_eq!(applied(cx), 0);
}

#[gpui::test]
async fn test_conflict_does_not_bump_the_applied_count(cx: &mut TestAppContext) {
    let (fs, _) = start(cx, Some(LEFT)).await;
    fs.pause_events();
    fs.insert_file(settings_path(), RIGHT_GIT.as_bytes().to_vec())
        .await;

    let outcome = write(cx, &fs, LEFT, RIGHT, WriteMode::Load).await.unwrap();

    assert!(matches!(outcome, WriteOutcome::Conflict { .. }));
    assert_eq!(applied(cx), 0);
}

#[gpui::test]
async fn test_failed_load_write_does_not_bump_the_applied_count(cx: &mut TestAppContext) {
    let (fs, _) = start(cx, Some(LEFT)).await;
    fs.pause_events();
    let config_dir = settings_path().parent().unwrap().to_path_buf();
    fs.remove_dir(
        &config_dir,
        RemoveOptions {
            recursive: true,
            ignore_if_not_exists: false,
        },
    )
    .await
    .unwrap();
    fs.insert_file(&config_dir, b"blocker".to_vec()).await;

    let result = write(cx, &fs, "", LEFT, WriteMode::Load).await;

    assert!(result.is_err());
    assert_eq!(applied(cx), 0);
}

#[gpui::test]
async fn test_failed_apply_does_not_bump_the_applied_count(cx: &mut TestAppContext) {
    let (fs, _) = start(cx, Some(LEFT)).await;
    fs.pause_events();
    fs.remove_file(&settings_path(), Default::default())
        .await
        .unwrap();
    fs.create_dir(&settings_path()).await.unwrap();

    let rx = cx.update(|cx| cx.global::<SettingsStore>().apply_user_file(fs.clone()));

    assert!(rx.await.unwrap().is_err());
    assert_eq!(applied(cx), 0);
}

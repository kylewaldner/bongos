//! The row chip of a held task: its text, its badge, and its registration.

use std::sync::Arc;

use bongos_checks::{
    ChecksHolds, HoldRow, LIVE_NAMESPACE, OWED_NAMESPACE, OwedMarker, TaskChecksSettings, hold_key,
};
use bongos_project_repo::{Location, StateApplyHooks, StateHandle, StateStore};
use bongos_work::{NeedsYouRegistry, RowChipsRegistry, RowChipsSource as _};
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::holds::ChecksChips;

const TASK: &str = "backfill";
const PROJECT: &str = "project-1";

/// A state store of one project holding `TASK`: an owed marker, no done record, and a hold row
/// that counts one unsatisfied check.
fn held_state(root: &TempDir) -> StateHandle {
    let folder = root.path().join("project");
    let state = folder.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let location = Location {
        id: PROJECT.to_string(),
        folder: folder.clone(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        state,
        files: folder.join("files"),
        remote: None,
        converted_from: None,
    };
    let writer = StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap();
    let marker = toml::Value::try_from(OwedMarker::default()).unwrap();
    let row = toml::Value::try_from(HoldRow {
        reason: "not done: 1 check missing".to_string(),
        unsatisfied: Some(1),
    })
    .unwrap();
    writer
        .transact(|tx| {
            tx.kv(OWED_NAMESPACE).put(TASK, marker.clone())?;
            tx.kv(LIVE_NAMESPACE).put(&hold_key(TASK), row.clone())
        })
        .unwrap();
    StateHandle::Writer(Arc::new(writer))
}

#[gpui::test]
async fn the_chip_counts_the_missing_checks_and_is_not_needs_you(cx: &mut TestAppContext) {
    let root = TempDir::new().unwrap();
    let handle = held_state(&root);
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        TaskChecksSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.task_checks.get_or_insert_default().enabled = Some(true);
            });
        });
        assert!(TaskChecksSettings::get_global(cx).enabled);

        bongos_checks::holds::init(cx);
        crate::holds::init(cx);
        let holds = ChecksHolds::global(cx).unwrap();
        holds.refresh_from(&[(PROJECT.to_string(), handle.clone())]);

        let source = ChecksChips(holds);
        assert_eq!(source.chips(TASK, cx), ["checks 1"]);
        // The badge holds under the same condition as the chip.
        assert_eq!(source.badges(TASK, cx), [ui::Badge::checks(1)]);
        assert!(source.badges("no-such-task", cx).is_empty());
        assert!(source.chips("no-such-task", cx).is_empty());
        // Registered with the row chips while the setting is on, and never as "needs you".
        assert_eq!(RowChipsRegistry::chips(TASK, cx), ["checks 1"]);
        assert!(NeedsYouRegistry::collect(cx).is_empty());
    });
}

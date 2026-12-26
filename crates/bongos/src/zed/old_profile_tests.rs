//! Old-profile fixtures: files a user wrote before the agent was removed must still load without
//! an error, and must not break restoring a window.
//!
//! The fixtures live in `test_data/old_profile/`. They are read in memory, never written to disk.

use db::kvp::KeyValueStore;
use gpui::{BorrowAppContext as _, TestAppContext, WindowId};
use settings::{KeymapFile, KeymapFileLoadResult, MigrationStatus, ParseStatus, SettingsStore};
use util::path_list::PathList;
use workspace::{
    SerializedWorkspaceLocation, SessionWorkspace, WorkspaceId, read_serialized_multi_workspaces,
};

use super::tests::init_keymap_test;

const OLD_SETTINGS: &str = include_str!("../../test_data/old_profile/settings.json");
const OLD_KEYMAP: &str = include_str!("../../test_data/old_profile/keymap.json");
const OLD_WORKSPACE_STATE: &str = include_str!("../../test_data/old_profile/workspace_state.json");

/// The agent actions the keymap fixture binds. Later steps stop registering them, so the
/// keymap loader reports a problem for each; no other row may be reported.
const AGENT_ROWS: &[&str] = &[
    "agent::ToggleFocus",
    "assistant::InlineAssist",
    "agents_sidebar::FocusSidebarFilter",
    "multi_workspace::NextThread",
];

/// A settings file with the whole old `agent` block and the other agent keys parses with no error,
/// so the app shows no "Invalid user settings file" notification. The fixture's
/// `always_allow_tool_actions` is removed by a settings migration, so the real app may show its
/// "settings can be migrated" banner; that is expected, and only a failed migration is an error.
#[gpui::test]
async fn old_settings_file_parses_with_no_error(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        let result = cx.update_global(|store: &mut SettingsStore, cx| {
            store.set_user_settings(OLD_SETTINGS, cx)
        });
        assert!(
            !matches!(result.migration_status, MigrationStatus::Failed { .. }),
            "the old settings failed to migrate: {:?}",
            result.migration_status
        );
        match result.parse_status {
            ParseStatus::Success => {}
            ParseStatus::Unchanged => panic!("the old settings were not read"),
            ParseStatus::Failed { error } => panic!("the old settings failed to parse: {error}"),
        }
    });
}

/// The live row of an old keymap binds. Every problem the loader reports names one of the agent
/// rows and none names the live row. The agent actions are still registered at this step, so
/// nothing is reported yet; once they are gone, each agent row is reported and the live row binds.
#[gpui::test]
async fn old_keymap_binds_the_live_row_and_reports_only_agent_rows(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        let (key_bindings, problems) = match KeymapFile::load(OLD_KEYMAP, cx) {
            KeymapFileLoadResult::Success { key_bindings } => (key_bindings, String::new()),
            KeymapFileLoadResult::SomeFailedToLoad {
                key_bindings,
                error_message,
            } => (key_bindings, error_message.0),
            KeymapFileLoadResult::JsonParseFailure { error } => {
                panic!("the old keymap failed to parse: {error}")
            }
        };
        assert!(
            key_bindings
                .iter()
                .any(|binding| binding.action().name() == "editor::Copy"),
            "the live row does not bind"
        );
        // Each agent row binds or is reported, at every step.
        for row in AGENT_ROWS {
            assert!(
                key_bindings
                    .iter()
                    .any(|binding| binding.action().name() == *row)
                    || problems.contains(row),
                "the agent row {row} neither binds nor is reported"
            );
        }
        for problem in problems.lines().filter(|line| line.starts_with("- In ")) {
            assert!(
                AGENT_ROWS.iter().any(|row| problem.contains(row)),
                "a problem names a row that is not an agent row: {problem}"
            );
            assert!(!problem.contains("editor::Copy"), "{problem}");
        }
    });
}

/// A per-window state row written before the agent was removed (sidebar open, plus extra keys) is
/// read past: the window restores its active workspace with no error. The dock and item rows of
/// the workspace table are covered by `test_old_agent_dock_and_item_rows_are_read_past` in the
/// workspace crate, since those tables cannot be built outside it.
#[gpui::test]
async fn old_window_state_row_restores_with_no_error(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    // Its own database, so the key does not collide with other tests (as zed.rs tests do).
    cx.update(|cx| cx.set_global(db::AppDatabase::test_new()));
    let window = WindowId::from(7u64);
    let kvp = cx.update(|cx| KeyValueStore::global(cx));
    kvp.scoped("multi_workspace_state")
        .write(window.as_u64().to_string(), OLD_WORKSPACE_STATE.to_string())
        .await
        .expect("the old window row is written");

    let session_workspaces = [1_i64, 2]
        .into_iter()
        .map(|id| SessionWorkspace {
            workspace_id: WorkspaceId::from_i64(id),
            location: SerializedWorkspaceLocation::Local,
            paths: PathList::new(&[format!("/old_profile_{id}")]),
            window_id: Some(window),
        })
        .collect::<Vec<_>>();
    let restored = cx.update(|cx| read_serialized_multi_workspaces(session_workspaces, cx));

    assert_eq!(restored.len(), 1);
    assert_eq!(
        restored[0].state.active_workspace_id,
        Some(WorkspaceId::from_i64(2))
    );
    assert_eq!(
        restored[0].active_workspace.workspace_id,
        WorkspaceId::from_i64(2)
    );
}

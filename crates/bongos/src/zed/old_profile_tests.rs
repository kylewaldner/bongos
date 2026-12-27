//! Old-profile fixtures: files a user wrote before the agent was removed must still load without
//! an error, and must not break restoring a window.
//!
//! The fixtures live in `test_data/old_profile/`. They are read in memory, never written to disk.

use db::kvp::KeyValueStore;
use gpui::{BorrowAppContext as _, TestAppContext, WindowId};
use settings::{
    KeymapFile, KeymapFileLoadResult, MigrationStatus, ParseStatus, Settings as _, SettingsStore,
};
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

/// The keys of the `agent` block that are still read.
const AI_KEYS: &[&str] = &[
    "enabled",
    "default_model",
    "commit_message_model",
    "commit_message_instructions",
    "model_parameters",
];

/// The top-level keys of the removed agent, hidden and ignored.
const REMOVED_TOP_LEVEL_KEYS: &[&str] = &[
    "agent_servers",
    "context_servers",
    "context_server_timeout",
    "message_editor",
    "agent_ui_font_size",
    "agent_buffer_font_size",
];

/// The old settings file, once the agent settings are reduced: it parses with no error, the
/// schema finds no problem in it (every agent key is hidden and allowed), and the AI settings that
/// remain read its default model and commit message instructions.
#[gpui::test]
async fn old_settings_file_loads_with_no_problem_and_keeps_its_ai_settings(
    cx: &mut TestAppContext,
) {
    init_keymap_test(cx);
    cx.update(|cx| {
        let result = cx.update_global(|store: &mut SettingsStore, cx| {
            store.set_user_settings(OLD_SETTINGS, cx)
        });
        assert_eq!(result.parse_status, ParseStatus::Success);
        assert!(
            !matches!(result.migration_status, MigrationStatus::Failed { .. }),
            "{:?}",
            result.migration_status
        );

        // Historic migrations still rewrite some keys of the removed agent in memory (they drop
        // `always_allow_tool_actions` and tag `agent_servers` entries); none touches a key that is
        // still read.
        let migrated = migrator::migrate_settings(OLD_SETTINGS)
            .expect("the old settings migrate")
            .unwrap_or_else(|| OLD_SETTINGS.to_string());
        let kept = |text: &str| {
            let mut value: serde_json::Value = settings::parse_json_with_comments(text).unwrap();
            let object = value.as_object_mut().unwrap();
            for key in REMOVED_TOP_LEVEL_KEYS {
                object.remove(*key);
            }
            let agent = object["agent"].as_object_mut().unwrap();
            agent.retain(|key, _| AI_KEYS.contains(&key.as_str()));
            value
        };
        assert_eq!(kept(&migrated), kept(OLD_SETTINGS));

        let schema = SettingsStore::json_schema(&settings::SettingsJsonSchemaParams {
            language_names: &[],
            font_names: &[],
            theme_names: &[],
            lsp_adapter_names: &[],
            action_names: &[],
            action_documentation: &Default::default(),
            deprecations: &Default::default(),
            deprecation_messages: &Default::default(),
        });
        assert_eq!(
            bongos_settings_model::problems(OLD_SETTINGS, &schema),
            Vec::new()
        );
        assert_eq!(
            bongos_settings_model::problems(&migrated, &schema),
            Vec::new()
        );
        settings::validate_user_settings_text(OLD_SETTINGS).expect("the old settings validate");

        let ai = ai_settings::AiSettings::get_global(cx);
        let default_model = ai.default_model.as_ref().expect("a default model");
        assert_eq!(default_model.provider.0, "anthropic");
        assert_eq!(default_model.model, "claude-sonnet-4");
        assert_eq!(
            ai.commit_message_instructions.as_deref(),
            Some("Write the subject in the imperative mood.")
        );
        assert_eq!(
            ai.commit_message_model
                .as_ref()
                .map(|model| model.model.as_str()),
            Some("claude-haiku-4")
        );
        assert!(ai.enabled);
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

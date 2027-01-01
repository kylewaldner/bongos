//! What the prefix argument does with every registered action, written down in
//! `meaning_table.txt` so a change to any meaning shows up as a diff of that file.
//!
//! The table holds meanings only, never bindings, and canonical action names only (a deprecated
//! alias is never consulted by the interceptor, which resolves `action.name()`). Adding or removing
//! an action changes it; so does a change of meaning. Regenerate it with
//! `BONGOS_UPDATE_MEANING_TABLE=1 BONGOS_TEST_FILTER=meaning_table script/bongos/test bongos`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use bongos_emacs::prefix_arg::{self, Meaning};
use editor::Editor;
use gpui::{App, BorrowAppContext as _, TestAppContext};
use project::Project;
use settings::{BaseKeymap, MetaModifier};
use workspace::Workspace;

use super::tests::init_keymap_test;

const TABLE: &str = include_str!("meaning_table.txt");

/// The commit the table was generated at.
const BASE: &str = "e077490d7";

const UPDATE_COMMAND: &str = "BONGOS_UPDATE_MEANING_TABLE=1 BONGOS_TEST_FILTER=meaning_table \
                              script/bongos/test bongos";

/// The namespaces no bongos crate defines an action in. Today an action of these resolves by the
/// repeat fallback, and keeps doing so when the fallback becomes a namespace default.
const REPEAT_NAMESPACES: &[&str] = &[
    "activity_indicator",
    "app_menu",
    "bedrock",
    "branch_picker",
    "buffer_search",
    "cli",
    "command_palette",
    "console",
    "copilot",
    "csv",
    "diagnostics",
    "edit_prediction",
    "editor",
    "encoding_selector",
    "file_finder",
    "git_graph",
    "git_onboarding",
    "git_panel",
    "git_picker",
    "go_to_line",
    "highlights_tree_view",
    "image",
    "image_viewer",
    "keymap_editor",
    "keystroke_input",
    "language_selector",
    "line_ending_selector",
    "lsp_tool",
    "menu",
    "minibuffer",
    "multi_workspace",
    "new_process_modal",
    "outline_panel",
    "pane",
    "picker",
    "project_panel",
    "project_symbols",
    "projects",
    "recent_projects",
    "search",
    "settings",
    "settings_editor",
    "shell_environment",
    "snippets",
    "stash_picker",
    "svg",
    "syntax_tree_view",
    "text_finder",
    "text_input",
    "theme",
    "theme_selector",
    "toast",
    "toolchain",
    "variable_list",
    "vim",
    "workspace",
    "worktree_picker",
    "zed",
];

/// Actions the app crate's own tests define; they are not part of the app.
const TEST_NAMESPACE: &str = "test_only";

fn namespace(name: &str) -> &str {
    name.rsplit_once("::")
        .map_or("", |(namespace, _)| namespace)
}

fn describe(meaning: Option<Meaning>) -> String {
    match meaning {
        None => "Repeat".to_string(),
        Some(Meaning::Reads) => "Reads".to_string(),
        Some(Meaning::Ignored) => "Ignored".to_string(),
        Some(Meaning::Adapter(_)) => "Adapter".to_string(),
        Some(Meaning::CountField) => "CountField".to_string(),
        Some(Meaning::CountFieldSwap(target)) => format!("CountFieldSwap {target}"),
        Some(Meaning::Redirect(target)) => format!("Redirect {target}"),
    }
}

/// Runs the init of every crate that declares a meaning, in the order the app runs them, with fakes
/// and the given directory for what an init writes.
fn init_declaring_crates(
    app_state: &std::sync::Arc<workspace::AppState>,
    dir: &Path,
    cx: &mut App,
) {
    editor::init(cx);
    // The chat engine probes the installed agent CLIs when chats are on, which a test must not do.
    cx.update_global::<settings::SettingsStore, _>(|store, cx| {
        store.update_user_settings(cx, |content| {
            content.work.get_or_insert_default().enabled = Some(false);
            content.chats.get_or_insert_default().enabled = Some(false);
        });
    });
    bongos_work::init(
        app_state.fs.clone(),
        bongos_work::WorkDirs::for_test(dir.join("work")),
        cx,
    );
    bongos_chat::init(
        bongos_chat::ChatDirs {
            types_root: dir.join("chat-types"),
            runtime: dir.join("runtime"),
        },
        bongos_chat::ChannelConfig {
            reporter: vec!["true".to_string()],
        },
        cx,
    );
    bongos_prompts::init(cx);
    bongos_builder::init(
        app_state.fs.clone(),
        bongos_builder::BuilderDirs::new(&dir.join("home")),
        cx,
    );
    bongos_terminal::init(cx);
    bongos_review::init(cx);
    bongos_diagram::init(cx);
    bongos_scratch::init(cx);
    bongos_notes::init(cx);
    bongos_markdown::init(cx);
    bongos_project_profile_ui::init(cx);
    bongos_unattended_ui::init(cx);
    bongos_emacs::init(cx);
    bongos_window::init(cx);
    bongos_navigation::init(cx);
    bongos_buffers_core::init(cx);
    bongos_buffers::init(cx);
    bongos_runners::init(cx);
    bongos_save_flow::init(cx);
    bongos_avy::init(cx);
    bongos_undo_tree::init(cx);
    bongos_isearch::init(cx);
    bongos_query_replace::init(cx);
    bongos_server::init(cx);
    bongos_workflow_ui::init(cx);
}

/// Initializes every declaring crate, then opens a workspace window and an editor in it, so the
/// declarations made when a workspace or an editor is created have run.
async fn app_with_editor(cx: &mut TestAppContext, dir: &Path) {
    let app_state = init_keymap_test(cx);
    cx.update(|cx| init_declaring_crates(&app_state, dir, cx));
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let _workspace = cx.add_window(|window, cx| {
        Workspace::new(None, project.clone(), app_state.clone(), window, cx)
    });
    let _editor = cx.add_window(|window, cx| Editor::multi_line(window, cx));
    cx.run_until_parked();
}

/// The canonical names of every registered action that is part of the app, sorted.
fn registered_names(cx: &App) -> Vec<&'static str> {
    let aliases = cx.deprecated_actions_to_preferred_actions();
    let mut names: Vec<&'static str> = cx
        .all_action_names()
        .iter()
        .copied()
        .filter(|name| !aliases.contains_key(name) && namespace(name) != TEST_NAMESPACE)
        .collect();
    names.sort_unstable();
    names.dedup();
    names
}

fn rows(cx: &App) -> Vec<String> {
    registered_names(cx)
        .into_iter()
        .map(|name| format!("{name} {}", describe(prefix_arg::meaning(cx, name))))
        .collect()
}

fn header(cx: &App) -> String {
    let registered: BTreeSet<&str> = registered_names(cx).into_iter().map(namespace).collect();
    let mut text = format!(
        "# What the prefix argument does with every registered action: `<name> <meaning>`, one\n\
         # line per canonical action name, sorted. Generated by `meaning_table_tests.rs` at {BASE};\n\
         # regenerate with `{UPDATE_COMMAND}`.\n\
         # Repeat is the old fallback for an action nothing declared.\n\
         # Namespaces no bongos crate defines an action in (they keep Repeat):\n"
    );
    for name in REPEAT_NAMESPACES {
        if registered.contains(name) {
            text.push_str(&format!("#   {name}\n"));
        }
    }
    text
}

fn table_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src/zed/meaning_table.txt")
}

fn table_rows(text: &str) -> Vec<&str> {
    text.lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect()
}

#[gpui::test]
async fn every_registered_action_resolves_as_the_table_says(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().expect("a temporary directory");
    app_with_editor(cx, dir.path()).await;
    let (actual, header) = cx.update(|cx| (rows(cx), header(cx)));

    if std::env::var("BONGOS_UPDATE_MEANING_TABLE").is_ok_and(|value| value == "1") {
        let mut text = header;
        for row in &actual {
            text.push_str(row);
            text.push('\n');
        }
        std::fs::write(table_path(), text).expect("write the meaning table");
        return;
    }

    let expected = table_rows(TABLE);
    let expected_set: BTreeSet<&str> = expected.iter().copied().collect();
    let actual_set: BTreeSet<&str> = actual.iter().map(String::as_str).collect();
    let missing: Vec<&&str> = expected_set.difference(&actual_set).collect();
    let extra: Vec<&&str> = actual_set.difference(&expected_set).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "the meaning table is out of date.\n\
         in the table, not resolved so now:\n{}\n\
         resolved so now, not in the table:\n{}\n\
         regenerate it with `{UPDATE_COMMAND}` and review the diff",
        missing
            .iter()
            .map(|row| format!("  {row}"))
            .collect::<Vec<_>>()
            .join("\n"),
        extra
            .iter()
            .map(|row| format!("  {row}"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    assert_eq!(expected.len(), actual.len(), "the table has a repeated row");
}

/// The keymap profiles to load: the Emacs base on both platforms and with Command as Meta, the
/// default (VS Code) base, and vim.
fn profiles() -> Vec<(BaseKeymap, bool, bool, MetaModifier)> {
    vec![
        (BaseKeymap::Emacs, false, false, MetaModifier::Alt),
        (BaseKeymap::Emacs, false, true, MetaModifier::Alt),
        (BaseKeymap::Emacs, false, true, MetaModifier::Command),
        (BaseKeymap::VSCode, false, false, MetaModifier::Alt),
        (BaseKeymap::VSCode, false, true, MetaModifier::Alt),
        (BaseKeymap::Vim, true, false, MetaModifier::Alt),
        (BaseKeymap::Vim, true, true, MetaModifier::Alt),
    ]
}

#[gpui::test]
async fn count_field_bindings_build_with_a_count(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().expect("a temporary directory");
    app_with_editor(cx, dir.path()).await;
    let problems = cx.update(|cx| {
        let known: BTreeSet<&str> = registered_names(cx).into_iter().collect();
        let aliases = cx.deprecated_actions_to_preferred_actions().clone();
        let mut problems = BTreeSet::new();
        for (base, vim, macos, meta) in profiles() {
            for binding in settings::profile_key_bindings(base, vim, macos, meta, cx) {
                let action = binding.action();
                let name = action.name();
                let canonical = aliases.get(name).copied().unwrap_or(name);
                if !known.contains(canonical) && namespace(canonical) != TEST_NAMESPACE {
                    problems.insert(format!("{canonical} is bound and has no row"));
                    continue;
                }
                let count_build = |count: i32, target: &str| {
                    let mut data = binding
                        .action_input()
                        .and_then(|input| serde_json::from_str::<serde_json::Value>(&input).ok())
                        .filter(serde_json::Value::is_object)
                        .unwrap_or_else(|| serde_json::json!({}));
                    data["count"] = serde_json::json!(count);
                    cx.build_action(target, Some(data)).map(|_| ())
                };
                match prefix_arg::meaning(cx, canonical) {
                    Some(Meaning::CountField) => {
                        if let Err(error) = count_build(2, canonical) {
                            problems.insert(format!("{canonical} does not take a count: {error}"));
                        }
                    }
                    Some(Meaning::CountFieldSwap(opposite)) => {
                        if let Err(error) = count_build(2, canonical) {
                            problems.insert(format!("{canonical} does not take a count: {error}"));
                        }
                        if let Err(error) = count_build(2, opposite) {
                            problems.insert(format!("{opposite} does not take a count: {error}"));
                        }
                    }
                    _ => {}
                }
            }
        }
        problems
    });
    assert!(
        problems.is_empty(),
        "bindings the table does not cover or cannot build with a count:\n{}",
        problems.into_iter().collect::<Vec<_>>().join("\n"),
    );
}

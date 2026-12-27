//! The quick project search keys: the openers and mode keys resolve in the Emacs, Vim and VS Code
//! profiles on both platforms and shadow nothing, the commands are in the command palette with
//! their keys, the style setting shows in the settings editor, the binding page lists the keys, and
//! a session opens in both styles.

use collections::HashMap;
use gpui::{
    BorrowAppContext as _, Focusable as _, Keymap, Keystroke, TestAppContext, VisualTestContext, WindowHandle,
};
use project::Project;
use serde_json::Value;
use settings::{BaseKeymap, SettingsJsonSchemaParams, SettingsStore};
use workspace::{AppState, MultiWorkspace};

use super::keybinding_profile_tests::{keys_of, load_profile, resolve};
use super::tests::init_keymap_test;

const EDITOR: [&str; 3] = ["Workspace", "Pane", "Editor mode=full"];
const VIM_NORMAL: [&str; 3] = [
    "Workspace",
    "Pane",
    "Editor mode=full vim_mode=normal vim_operator=none VimControl",
];

const OPEN: &str = "project_search::Quick";
const REGEX: &str = "project_search::QuickRegex";
const CASE: &str = "project_search::QuickCaseSensitive";
const WORD: &str = "project_search::QuickWholeWord";
const INCLUDE: &str = "project_search::QuickInclude";
const EXCLUDE: &str = "project_search::QuickExclude";

/// A profile of the table: its base keymap, whether Vim mode is on, and the context its keys are
/// pressed in.
#[derive(Clone, Copy, Debug)]
struct Profile {
    name: &'static str,
    base: BaseKeymap,
    vim: bool,
    contexts: &'static [&'static str],
}

const EMACS: Profile = Profile {
    name: "emacs",
    base: BaseKeymap::Emacs,
    vim: false,
    contexts: &EDITOR,
};
const VIM: Profile = Profile {
    name: "vim",
    base: BaseKeymap::Emacs,
    vim: true,
    contexts: &VIM_NORMAL,
};
const VSCODE: Profile = Profile {
    name: "vscode",
    base: BaseKeymap::VSCode,
    vim: false,
    contexts: &EDITOR,
};

/// The chord spelled the way a loaded binding spells it (`cmd` reads as `super`).
fn spelled(keys: &str) -> String {
    keys.split(' ')
        .map(|key| Keystroke::parse(key).unwrap().unparse())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The new keys of a profile on a platform, with the action each starts.
fn table(profile: Profile, macos: bool) -> Vec<(String, &'static str)> {
    match profile.name {
        "emacs" => [
            ("alt-s p r", REGEX),
            ("alt-s p c", CASE),
            ("alt-s p w", WORD),
            ("alt-s p i", INCLUDE),
            ("alt-s p x", EXCLUDE),
        ]
        .map(|(keys, action)| (keys.to_string(), action))
        .into(),
        "vim" => [
            ("space s p p", OPEN),
            ("space s p r", REGEX),
            ("space s p c", CASE),
            ("space s p w", WORD),
            ("space s p i", INCLUDE),
            ("space s p x", EXCLUDE),
        ]
        .map(|(keys, action)| (keys.to_string(), action))
        .into(),
        _ => {
            let key = if macos { "cmd" } else { "ctrl" };
            [
                ("f", OPEN),
                ("shift-r", REGEX),
                ("shift-c", CASE),
                ("shift-w", WORD),
                ("shift-i", INCLUDE),
                ("shift-x", EXCLUDE),
            ]
            .map(|(last, action)| (format!("{key}-k {key}-{last}"), action))
            .into()
        }
    }
}

#[gpui::test]
async fn every_new_key_resolves_to_its_action_in_its_profile(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        for profile in [EMACS, VIM, VSCODE] {
            let keymap = Keymap::new(load_profile(profile.base, profile.vim, macos, cx));
            for (keys, action) in table(profile, macos) {
                let (names, pending) = resolve(&keymap, &keys, profile.contexts);
                assert_eq!(
                    names.first().copied(),
                    Some(action),
                    "{} macos={macos}: {keys}",
                    profile.name
                );
                assert!(!pending, "{} macos={macos}: {keys}", profile.name);
            }
        }
    }
}

#[gpui::test]
async fn no_new_key_shadows_or_repeats_a_binding(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        for profile in [EMACS, VIM, VSCODE] {
            let rows = load_profile(profile.base, profile.vim, macos, cx);
            for (keys, action) in table(profile, macos) {
                // The chord is bound once, to its action, across every keymap the profile loads.
                let bound: Vec<&str> = rows
                    .iter()
                    .filter(|binding| keys_of(binding).join(" ") == spelled(&keys))
                    .map(|binding| binding.action().name())
                    .collect();
                assert_eq!(bound, [action], "{} macos={macos}: {keys}", profile.name);
            }
            // The keys the navigation features already bound keep their meaning.
            let keymap = Keymap::new(rows);
            let key = if macos { "cmd" } else { "ctrl" };
            let buffer_list = format!("{key}-k {key}-b");
            let kept: Vec<(&str, &str)> = match profile.name {
                "emacs" => vec![
                    ("alt-s /", "navigation::SearchBufferLines"),
                    ("ctrl-x b", "navigation::SwitchBuffer"),
                    ("ctrl-x ctrl-b", "buffer_list::Open"),
                    ("alt-?", OPEN),
                ],
                "vim" => vec![("space b l", "buffer_list::Open")],
                _ => vec![(buffer_list.as_str(), "buffer_list::Open")],
            };
            for (keys, action) in kept {
                let (names, pending) = resolve(&keymap, keys, profile.contexts);
                assert_eq!(
                    names.first().copied(),
                    Some(action),
                    "{} macos={macos}: {keys}",
                    profile.name
                );
                assert!(!pending, "{} macos={macos}: {keys}", profile.name);
            }
        }
    }
}

#[gpui::test]
async fn every_quick_command_is_in_the_palette_and_the_openers_show_their_key(
    cx: &mut TestAppContext,
) {
    init_keymap_test(cx);
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        bongos_navigation::init(cx);
        let filter = command_palette_hooks::CommandPaletteFilter::try_global(cx)
            .expect("the command palette filter is set");
        let names: Vec<&str> = cx
            .all_action_names()
            .iter()
            .copied()
            .filter(|name| name.starts_with("project_search::Quick"))
            .collect();
        assert_eq!(names.len(), 16, "{names:?}");
        for name in names {
            let action = cx.build_action(name, None).unwrap();
            assert!(!filter.is_hidden(action.as_ref()), "{name} is hidden");
        }
    });
    for macos in [false, true] {
        for profile in [EMACS, VIM, VSCODE] {
            let keymap = Keymap::new(load_profile(profile.base, profile.vim, macos, cx));
            for (keys, action) in table(profile, macos) {
                let built = cx.update(|cx| cx.build_action(action, None).unwrap());
                let shown: Vec<String> = keymap
                    .bindings_for_action(built.as_ref())
                    .map(|binding| keys_of(binding).join(" "))
                    .collect();
                assert!(
                    shown.contains(&spelled(&keys)),
                    "{} macos={macos}: {action} shows {shown:?}, not {keys}",
                    profile.name
                );
            }
        }
    }
}

/// The schema object of the property `name` that has a `quick_style`'s description.
fn find_property<'a>(schema: &'a Value, name: &str) -> Option<&'a Value> {
    match schema {
        Value::Object(map) => {
            if let Some(found) = map
                .get("properties")
                .and_then(|properties| properties.get(name))
            {
                return Some(found);
            }
            map.values().find_map(|value| find_property(value, name))
        }
        Value::Array(items) => items.iter().find_map(|value| find_property(value, name)),
        _ => None,
    }
}

#[gpui::test]
async fn the_style_setting_row_shows_its_description_and_defaults_to_modal(
    cx: &mut TestAppContext,
) {
    let schema = cx.update(|cx| {
        SettingsStore::test(cx);
        SettingsStore::json_schema(&SettingsJsonSchemaParams {
            language_names: &[],
            font_names: &[],
            theme_names: &[],
            lsp_adapter_names: &[],
            action_names: &[],
            action_documentation: &HashMap::default(),
            deprecations: &HashMap::default(),
            deprecation_messages: &HashMap::default(),
        })
    });
    let row = find_property(&schema, "quick_style").expect("the schema has quick_style");
    assert_eq!(row.get("x-hidden"), None, "{row}");
    let description = row.get("description").and_then(Value::as_str).unwrap_or("");
    assert!(description.contains("Default: modal"), "{description}");
    assert!(
        settings::default_settings().contains("\"quick_style\": \"modal\""),
        "default.json does not default quick_style to modal"
    );
}

#[gpui::test]
async fn the_binding_page_lists_the_emacs_keys(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let (rendered, checked_in) = super::keybinding_page_tests::rendered_and_checked_in(cx);
    assert!(rendered == checked_in, "docs/keybindings.md is stale");
    for (keys, _) in table(EMACS, false) {
        let page_keys = keys.replace("alt-", "M-");
        assert!(
            checked_in.contains(&keys) || checked_in.contains(&page_keys),
            "the page does not list {keys}"
        );
    }
}

#[gpui::test]
async fn quick_project_search_opens_in_both_styles(cx: &mut TestAppContext) {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_minibuffer::init(cx);
        bongos_navigation::init(cx);
        app_state
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        window.focus(&workspace.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    for (style, host) in [
        (
            settings::QuickStyleContent::Minibuffer,
            workspace::MinibufferHost::Strip,
        ),
        (
            settings::QuickStyleContent::Modal,
            workspace::MinibufferHost::Dialog,
        ),
    ] {
        cx.update(|_, cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content.project_search.get_or_insert_default().quick_style = Some(style);
                });
            });
        });
        for regex in [false, true] {
            if regex {
                cx.dispatch_action(bongos_navigation::quick::actions::QuickRegex);
            } else {
                cx.dispatch_action(bongos_navigation::quick::actions::Quick);
            }
            cx.run_until_parked();
            assert_eq!(
                workspace.read_with(&cx, |workspace, cx| workspace
                    .modal_layer()
                    .read(cx)
                    .minibuffer_modal()),
                Some(host),
                "{style:?} regex={regex}"
            );
            cx.dispatch_action(zed_actions::minibuffer::Cancel);
            cx.run_until_parked();
        }
    }
}

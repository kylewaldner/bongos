//! Command as Meta: the macOS Emacs profile rewrites its `alt-` chords to `cmd-` chords, drops the
//! default chords they take, and drops Option plus printable key chords. The tests pass `macos`
//! and the meta modifier to the loader explicitly so they run on any platform.

use gpui::{BorrowAppContext, KeyBinding, Keymap, TestAppContext};
use serde_json::Value;
use settings::{
    BaseKeymap, KeybindSource, KeymapFile, KeymapFileLoadResult, MetaModifier, alt_to_cmd,
};
use std::path::PathBuf;

use super::keybinding_profile_tests::{
    EDITOR, PROMPTS_EDITOR, WORKSPACE, context_of, first, keys_of, resolve, stack,
};
use super::tests::init_keymap_test;

const PICKER: [&str; 3] = ["Workspace", "Picker", "Editor mode=single_line"];
const MINIBUFFER: [&str; 4] = ["Workspace", "Minibuffer", "Picker", "Editor mode=full"];
const MODAL_FILE_FINDER: [&str; 4] = ["Workspace", "FileFinder", "Picker", "Editor mode=full"];
const FILE_FINDER_FIELD: [&str; 4] = [
    "Workspace",
    "FileFinder",
    "Picker",
    "Editor mode=single_line",
];
const TEXT_FINDER_FIELD: [&str; 4] = [
    "Workspace",
    "TextFinder",
    "Picker",
    "Editor mode=single_line",
];

const MAC_EMACS: &str = "keymaps/macos/emacs.json";
const MAC_OVERRIDES: &str = "keymaps/specific-overrides-macos.json";

fn load(base: BaseKeymap, macos: bool, meta: MetaModifier, cx: &TestAppContext) -> Vec<KeyBinding> {
    cx.update(|cx| super::profile_key_bindings(base, false, macos, meta, cx))
}

pub(super) fn mac_emacs(meta: MetaModifier, cx: &TestAppContext) -> Vec<KeyBinding> {
    load(BaseKeymap::Emacs, true, meta, cx)
}

/// A binding as `(context, keys, action)`.
fn row(binding: &KeyBinding) -> (String, String, String) {
    (
        context_of(binding),
        keys_of(binding).join(" "),
        binding.action().name().to_string(),
    )
}

pub(super) fn rows(bindings: &[KeyBinding]) -> Vec<(String, String, String)> {
    bindings.iter().map(row).collect()
}

/// The `(context, keys, action name)` of every bound row of an asset.
fn asset_rows(path: &str) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for section in KeymapFile::asset_sections(path).unwrap() {
        let context = section
            .get("context")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let Some(bindings) = section.get("bindings").and_then(Value::as_object) else {
            continue;
        };
        for (keys, action) in bindings {
            let name = match action {
                Value::String(name) => name.clone(),
                Value::Array(items) => items[0].as_str().unwrap().to_string(),
                _ => continue,
            };
            out.push((context.to_string(), keys.clone(), name));
        }
    }
    out
}

/// The context as the loaded binding prints it.
fn printed_context(context: &str) -> String {
    if context.is_empty() {
        return String::new();
    }
    gpui::KeyBindingContextPredicate::parse(context)
        .unwrap()
        .to_string()
}

pub(super) fn normalize_keys(keys: &str) -> String {
    keys.split(' ')
        .map(|keystroke| gpui::Keystroke::parse(keystroke).unwrap().unparse())
        .collect::<Vec<_>>()
        .join(" ")
}

#[gpui::test]
async fn every_alt_binding_moves_to_cmd_under_command(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let command = rows(&mac_emacs(MetaModifier::Command, cx));
    let option = rows(&mac_emacs(MetaModifier::Alt, cx));
    let mut checked = 0;
    for path in [MAC_EMACS, MAC_OVERRIDES] {
        for (context, keys, action) in asset_rows(path) {
            let translated = alt_to_cmd(&keys);
            if translated == keys {
                continue;
            }
            let context = printed_context(&context);
            let option_row = (context.clone(), normalize_keys(&keys), action.clone());
            let command_row = (context, normalize_keys(&translated), action);
            assert!(option.contains(&option_row), "Option: {option_row:?}");
            assert!(command.contains(&command_row), "Command: {command_row:?}");
            checked += 1;
        }
    }
    assert!(checked > 100, "only {checked} alt rows checked");
}

#[gpui::test]
async fn no_option_plus_printable_key_binding_remains_under_command(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let option_printables = |bindings: &[KeyBinding]| -> Vec<String> {
        bindings
            .iter()
            .filter(|binding| {
                let keystroke = binding.keystrokes()[0].inner();
                let modifiers = keystroke.modifiers;
                modifiers.alt
                    && !modifiers.control
                    && !modifiers.platform
                    && keystroke.key.chars().count() == 1
            })
            .map(|binding| format!("{:?}", row(binding)))
            .collect()
    };
    assert!(!option_printables(&mac_emacs(MetaModifier::Alt, cx)).is_empty());
    assert_eq!(
        option_printables(&mac_emacs(MetaModifier::Command, cx)),
        Vec::<String>::new()
    );
}

#[gpui::test]
async fn vscode_and_vim_profiles_ignore_the_meta_modifier(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for base in [BaseKeymap::VSCode, BaseKeymap::Vim] {
        for macos in [true, false] {
            assert_eq!(
                rows(&load(base, macos, MetaModifier::Command, cx)),
                rows(&load(base, macos, MetaModifier::Alt, cx)),
                "{base:?} macos={macos}"
            );
        }
    }
}

#[gpui::test]
async fn linux_never_translates(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    // The chooser yields Alt off macOS, so the Linux profile is the Alt profile.
    let meta = settings::meta_modifier(false, BaseKeymap::Emacs, settings::MacMetaKey::Command);
    assert_eq!(meta, MetaModifier::Alt);
    assert_eq!(
        rows(&load(BaseKeymap::Emacs, false, MetaModifier::Command, cx)),
        rows(&load(BaseKeymap::Emacs, false, MetaModifier::Alt, cx)),
    );
    let keymap = Keymap::new(load(BaseKeymap::Emacs, false, meta, cx));
    assert_eq!(first(&keymap, "alt-f", &EDITOR), Some("emacs::ForwardWord"));
}

#[gpui::test]
async fn m_f_is_forward_word_in_every_editor_context(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let command = Keymap::new(mac_emacs(MetaModifier::Command, cx));
    let option = Keymap::new(mac_emacs(MetaModifier::Alt, cx));
    for contexts in [
        &EDITOR[..],
        &PICKER[..],
        &MINIBUFFER[..],
        &PROMPTS_EDITOR[..],
        &MODAL_FILE_FINDER[..],
        &FILE_FINDER_FIELD[..],
        &TEXT_FINDER_FIELD[..],
    ] {
        assert_eq!(
            first(&command, "cmd-f", contexts),
            Some("emacs::ForwardWord"),
            "Command {contexts:?}"
        );
        assert_eq!(
            first(&option, "alt-f", contexts),
            Some("emacs::ForwardWord"),
            "Option {contexts:?}"
        );
    }
    assert_ne!(
        first(&command, "alt-f", &EDITOR),
        Some("emacs::ForwardWord"),
        "Option-f is no longer Meta"
    );

    // Every M- key of the Editor block works in the file and text finder fields, where the
    // overrides' cmd-h/j/k/l split rows are dropped.
    let mut checked = 0;
    for (context, keys, action) in asset_rows(MAC_EMACS) {
        if context != "Editor" || alt_to_cmd(&keys) == keys {
            continue;
        }
        for field in [&FILE_FINDER_FIELD, &TEXT_FINDER_FIELD] {
            let expected = first(&option, &keys, field);
            assert_eq!(
                first(&command, &alt_to_cmd(&keys), field),
                expected,
                "{keys} ({action}) in {field:?}"
            );
        }
        checked += 1;
    }
    assert!(checked > 20, "only {checked} Editor M- keys checked");
}

#[gpui::test]
async fn quit_close_frame_and_yank_still_resolve_under_command(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let keymap = Keymap::new(mac_emacs(MetaModifier::Command, cx));
    assert_eq!(
        first(&keymap, "ctrl-x ctrl-c", &WORKSPACE),
        Some("zed::Quit")
    );
    assert_eq!(
        first(&keymap, "ctrl-x 5 0", &WORKSPACE),
        Some("workspace::CloseWindow")
    );
    assert_eq!(first(&keymap, "ctrl-y", &EDITOR), Some("emacs::Yank"));
    let (_, pending) = resolve(&keymap, "ctrl-x", &WORKSPACE);
    assert!(pending);
}

#[gpui::test]
async fn a_user_cmd_x_wins_over_the_shipped_meta_x(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let profile = mac_emacs(MetaModifier::Command, cx);
    assert_eq!(
        first(&Keymap::new(profile.clone()), "cmd-x", &WORKSPACE),
        Some("command_palette::Toggle")
    );
    let user = cx.update(|cx| {
        match KeymapFile::load(
            r#"[{"context": "Workspace", "bindings": {"cmd-x": "menu::Confirm"}}]"#,
            cx,
        ) {
            KeymapFileLoadResult::Success { key_bindings } => key_bindings
                .into_iter()
                .map(|mut binding| {
                    binding.set_meta(KeybindSource::User.meta());
                    binding
                })
                .collect::<Vec<_>>(),
            _ => panic!("the user keymap does not load"),
        }
    });
    let mut all = profile;
    all.extend(user);
    assert_eq!(
        first(&Keymap::new(all), "cmd-x", &WORKSPACE),
        Some("menu::Confirm")
    );
}

#[gpui::test]
async fn changing_the_meta_key_setting_reloads_the_keymaps(cx: &mut TestAppContext) {
    let executor = cx.executor();
    let app_state = init_keymap_test(cx);
    cx.update(|cx| cx.set_global(super::ForceMacosKeymap));
    app_state
        .fs
        .save("/keymap.json".as_ref(), &"[]".into(), Default::default())
        .await
        .unwrap();
    let set_settings = |cx: &mut TestAppContext, json: &str| {
        cx.update(|cx| {
            cx.update_global::<settings::SettingsStore, _>(|store, cx| {
                store.set_user_settings(json, cx).expect("settings parse");
            });
        });
    };
    set_settings(cx, r#"{"base_keymap": "Emacs"}"#);
    cx.update(|cx| {
        let (keymap_rx, keymap_watcher) = settings::watch_config_file(
            &executor,
            app_state.fs.clone(),
            PathBuf::from("/keymap.json"),
        );
        super::handle_keymap_file_changes(keymap_rx, keymap_watcher, cx);
    });
    executor.run_until_parked();

    let live_first = |cx: &mut TestAppContext, input: &str| -> Option<&'static str> {
        cx.update(|cx| {
            let keymap = cx.key_bindings();
            let keymap = keymap.borrow();
            let keystroke = gpui::Keystroke::parse(input).unwrap();
            let (bindings, _) = keymap.bindings_for_input(&[keystroke], &stack(&EDITOR));
            bindings.first().map(|binding| binding.action().name())
        })
    };
    assert_eq!(live_first(cx, "alt-f"), Some("emacs::ForwardWord"));
    assert_ne!(live_first(cx, "cmd-f"), Some("emacs::ForwardWord"));

    set_settings(
        cx,
        r#"{"base_keymap": "Emacs", "emacs": {"macos_meta_key": "command"}}"#,
    );
    executor.run_until_parked();
    assert_eq!(live_first(cx, "cmd-f"), Some("emacs::ForwardWord"));
    assert_ne!(live_first(cx, "alt-f"), Some("emacs::ForwardWord"));

    set_settings(
        cx,
        r#"{"base_keymap": "Emacs", "emacs": {"macos_meta_key": "option"}}"#,
    );
    executor.run_until_parked();
    assert_eq!(live_first(cx, "alt-f"), Some("emacs::ForwardWord"));
}

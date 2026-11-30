//! The "Meta key on macOS" setting and the rule that turns it into a modifier.

use crate::{BaseKeymap, MacMetaKey, MetaModifier, SettingsStore, default_settings, meta_modifier};
use gpui::App;

const BASES: [BaseKeymap; 4] = [
    BaseKeymap::Emacs,
    BaseKeymap::VSCode,
    BaseKeymap::Vim,
    BaseKeymap::None,
];

fn resolved(user_settings: &str, cx: &mut App) -> MacMetaKey {
    let mut store = SettingsStore::new(cx, &default_settings());
    store.register_setting::<MacMetaKey>();
    let _ = store.set_user_settings(user_settings, cx);
    *store.get::<MacMetaKey>(None)
}

#[gpui::test]
fn both_values_parse(cx: &mut App) {
    assert_eq!(
        resolved(r#"{ "emacs": { "macos_meta_key": "command" } }"#, cx),
        MacMetaKey::Command
    );
    assert_eq!(
        resolved(r#"{ "emacs": { "macos_meta_key": "option" } }"#, cx),
        MacMetaKey::Option
    );
}

#[gpui::test]
fn the_default_is_command(cx: &mut App) {
    assert_eq!(resolved("{}", cx), MacMetaKey::Command);
}

#[gpui::test]
fn bad_value_falls_back_to_the_default(cx: &mut App) {
    let user = r#"{ "emacs": { "macos_meta_key": "banana", "avy_timeout": 123 }, "tab_size": 7 }"#;
    assert_eq!(resolved(user, cx), MacMetaKey::Command);

    let (content, _) = crate::fallible_options::parse_json::<crate::SettingsContent>(user);
    let content = content.expect("the file still loads");
    let emacs = content.emacs.expect("the emacs block still loads");
    assert_eq!(emacs.macos_meta_key, None);
    assert_eq!(emacs.avy_timeout.map(|delay| delay.0), Some(123));

    let (content, _) = crate::fallible_options::parse_json::<crate::SettingsContent>(
        r#"{ "emacs": { "macos_meta_key": 5, "avy_timeout": 123 } }"#,
    );
    let emacs = content.unwrap().emacs.unwrap();
    assert_eq!(emacs.macos_meta_key, None);
    assert_eq!(emacs.avy_timeout.map(|delay| delay.0), Some(123));
}

#[test]
fn command_is_meta_only_on_macos_under_emacs() {
    assert_eq!(
        meta_modifier(true, BaseKeymap::Emacs, MacMetaKey::Command),
        MetaModifier::Command
    );
    for macos in [true, false] {
        for base in BASES {
            for choice in [MacMetaKey::Command, MacMetaKey::Option] {
                let expected =
                    if macos && base == BaseKeymap::Emacs && choice == MacMetaKey::Command {
                        MetaModifier::Command
                    } else {
                        MetaModifier::Alt
                    };
                assert_eq!(
                    meta_modifier(macos, base, choice),
                    expected,
                    "macos {macos}, {base:?}, {choice:?}"
                );
            }
        }
    }
}

#[test]
fn option_choice_is_always_alt() {
    for macos in [true, false] {
        for base in BASES {
            assert_eq!(
                meta_modifier(macos, base, MacMetaKey::Option),
                MetaModifier::Alt
            );
        }
    }
}

#[test]
fn linux_is_always_alt() {
    for base in BASES {
        for choice in [MacMetaKey::Command, MacMetaKey::Option] {
            assert_eq!(meta_modifier(false, base, choice), MetaModifier::Alt);
        }
    }
}

fn keys(sections: &[serde_json::Value], index: usize) -> Vec<String> {
    sections[index]["bindings"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect()
}

fn sections(json: &str) -> Vec<serde_json::Value> {
    serde_json::from_str(json).unwrap()
}

#[test]
fn alt_x_translates() {
    assert_eq!(crate::alt_to_cmd("alt-x"), "cmd-x");
    assert_eq!(crate::alt_to_cmd("alt--"), "cmd--");
}

#[test]
fn ctrl_alt_z_translates() {
    assert_eq!(crate::alt_to_cmd("ctrl-alt-z"), "ctrl-cmd-z");
}

#[test]
fn sequences_translate_each_keystroke() {
    assert_eq!(crate::alt_to_cmd("alt-s alt-<"), "cmd-s cmd-<");
    assert_eq!(crate::alt_to_cmd("ctrl-x alt-%"), "ctrl-x cmd-%");
}

#[test]
fn cmd_keystrokes_and_action_arguments_are_untouched() {
    assert_eq!(crate::alt_to_cmd("alt-cmd-f"), "alt-cmd-f");
    assert_eq!(crate::alt_to_cmd("cmd-alt-p"), "cmd-alt-p");
    let input = sections(
        r#"[{ "context": "Terminal", "bindings": {
            "alt-x": ["terminal::SendKeystroke", "alt-x"],
            "alt-cmd-f": "editor::Foo",
            "alt-q": null
        } }]"#,
    );
    let out = crate::alt_to_cmd_sections(&input);
    assert_eq!(out[0]["context"], "Terminal");
    assert_eq!(keys(&out, 0), ["cmd-x", "alt-cmd-f", "cmd-q"]);
    assert_eq!(
        out[0]["bindings"]["cmd-x"],
        serde_json::json!(["terminal::SendKeystroke", "alt-x"])
    );
    assert!(out[0]["bindings"]["cmd-q"].is_null());
}

#[test]
fn default_cmd_w_in_a_deeper_context_is_dropped_when_alt_w_is_taken() {
    let emacs = sections(r#"[{ "bindings": { "alt-w": "editor::Copy" } }]"#);
    let defaults = sections(
        r#"[{ "context": "Workspace", "bindings": { "cmd-s": "workspace::Save" } },
            { "context": "Editor && mode == full", "bindings": { "cmd-w": "pane::CloseActiveItem" } }]"#,
    );
    let (translated, _) = crate::split_translated(&emacs);
    let taken = crate::taken_first_keystrokes(&translated);
    assert!(taken.contains("cmd-w"));
    let kept = crate::drop_taken(&defaults, &taken);
    assert_eq!(keys(&kept, 0), ["cmd-s"]);
    assert!(keys(&kept, 1).is_empty());
}

#[test]
fn untranslated_override_cmd_l_is_dropped_but_translated_row_is_kept() {
    let overrides = sections(
        r#"[{ "context": "FileFinder", "bindings": {
                "cmd-l": "pane::SplitRight",
                "alt-l": "editor::Lower",
                "ctrl-g": "menu::Cancel"
        } }]"#,
    );
    let (translated, others) = crate::split_translated(&overrides);
    assert_eq!(keys(&translated, 0), ["cmd-l"]);
    assert_eq!(translated[0]["bindings"]["cmd-l"], "editor::Lower");
    let taken = crate::taken_first_keystrokes(&translated);
    let others = crate::drop_taken(&others, &taken);
    assert_eq!(keys(&others, 0), ["ctrl-g"]);
}

#[test]
fn option_printables_are_dropped() {
    let defaults = sections(
        r#"[{ "bindings": {
            "alt-e": "a", "alt-shift-o": "b", "alt-d": "c", "alt-b": "d", "alt-f": "e",
            "alt-left": "f", "alt-enter": "g", "ctrl-alt-x": "h", "alt-cmd-f": "i"
        } }]"#,
    );
    let kept = crate::drop_option_printables(&defaults);
    assert_eq!(
        keys(&kept, 0),
        ["alt-left", "alt-enter", "ctrl-alt-x", "alt-cmd-f"]
    );
}

#[test]
fn reserved_table_parses() {
    let reserved: Vec<String> = crate::MACOS_RESERVED_CHORDS
        .iter()
        .map(|entry| entry.chord.to_string())
        .collect();
    for entry in crate::MACOS_RESERVED_CHORDS {
        gpui::Keystroke::parse(entry.chord).expect(entry.chord);
        assert_eq!(
            entry.stand_in_action.is_some(),
            entry.stand_in_keys.is_some()
        );
        if let Some(stand_in) = entry.stand_in_keys {
            for keystroke in stand_in.split(' ') {
                gpui::Keystroke::parse(keystroke).expect(stand_in);
                assert!(!reserved.iter().any(|chord| chord == keystroke));
            }
        }
    }
}

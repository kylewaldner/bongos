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
fn bad_value_falls_back_to_the_default(cx: &mut App) {
    let user = r#"{ "emacs": { "macos_meta_key": "banana", "avy_timeout": 123 }, "tab_size": 7 }"#;
    assert_eq!(resolved(user, cx), MacMetaKey::Option);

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

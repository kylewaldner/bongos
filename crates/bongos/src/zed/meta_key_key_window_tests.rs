//! Changing the Command-as-Meta setting reloads the live keymaps, and the app menus show no
//! Command key for a chord a Meta row took. These need the app's own keymap watcher and menus.

use gpui::{BorrowAppContext, Keymap, TestAppContext};
use settings::MetaModifier;
use std::path::PathBuf;

use super::keybinding_profile_tests::{EDITOR, stack};
use super::keymap_test_helpers::mac_emacs;
use super::tests::init_keymap_test;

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
    set_settings(
        cx,
        r#"{"base_keymap": "Emacs", "emacs": {"macos_meta_key": "option"}}"#,
    );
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

/// What the real app menu shows for the item named `title`, resolved against the loaded keymap.
fn menu_shortcut_of(
    title: &str,
    meta: MetaModifier,
    cx: &mut TestAppContext,
) -> gpui::MenuShortcut {
    fn find(items: &[gpui::MenuItem], title: &str, out: &mut Option<Box<dyn gpui::Action>>) {
        for item in items {
            match item {
                gpui::MenuItem::Action { name, action, .. } if name.as_ref() == title => {
                    out.get_or_insert_with(|| action.boxed_clone());
                }
                gpui::MenuItem::Submenu(menu) => find(&menu.items, title, out),
                _ => {}
            }
        }
    }
    let menus = cx.update(|cx| super::app_menus(cx));
    let mut action = None;
    for menu in &menus {
        find(&menu.items, title, &mut action);
    }
    let action = action.unwrap_or_else(|| panic!("no menu item {title}"));
    let keymap = Keymap::new(mac_emacs(meta, cx));
    gpui::menu_shortcut(
        keymap.bindings_for_action(action.as_ref()),
        gpui::default_menu_context(),
    )
}

fn command_key(shortcut: &gpui::MenuShortcut) -> bool {
    matches!(shortcut, gpui::MenuShortcut::Key(keystroke) if keystroke.modifiers.platform)
}

#[gpui::test]
async fn menus_show_no_command_key_for_stolen_chords_under_command(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for title in ["Quit bongos", "Copy", "Paste"] {
        let shortcut = menu_shortcut_of(title, MetaModifier::Command, cx);
        assert!(!command_key(&shortcut), "{title}: {shortcut:?}");
    }
    // Command-w is Meta-w, so Close Window may only keep a Command chord that was never taken:
    // the shifted one the profile leaves in place.
    match menu_shortcut_of("Close Window", MetaModifier::Command, cx) {
        gpui::MenuShortcut::Key(keystroke) => {
            assert!(
                !keystroke.modifiers.platform
                    || (keystroke.modifiers.shift && keystroke.key == "w"),
                "{keystroke:?}"
            );
        }
        gpui::MenuShortcut::Hint(_) | gpui::MenuShortcut::None => {}
    }
    for (title, key) in [
        ("Quit bongos", "q"),
        ("Close Window", "w"),
        ("Copy", "c"),
        ("Paste", "v"),
    ] {
        match menu_shortcut_of(title, MetaModifier::Alt, cx) {
            gpui::MenuShortcut::Key(keystroke) => {
                assert!(keystroke.modifiers.platform, "{title}");
                assert_eq!(keystroke.key, key, "{title}");
            }
            other => panic!("{title}: {other:?}"),
        }
    }
}

#[gpui::test]
async fn new_window_keeps_a_key_only_when_its_chord_is_free(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    // Rule: under Command, a menu item shows a Command key only when no Meta chord took that
    // chord. Plain Command-n is Meta-n (next line) in the Emacs profile, so New Window must not show it;
    // the shifted chord is free and may stay.
    let shortcut = menu_shortcut_of("New Window", MetaModifier::Command, cx);
    match &shortcut {
        gpui::MenuShortcut::Key(keystroke) => {
            assert!(
                !(keystroke.modifiers.platform
                    && !keystroke.modifiers.shift
                    && keystroke.key == "n"),
                "{shortcut:?}"
            );
        }
        gpui::MenuShortcut::Hint(_) | gpui::MenuShortcut::None => {}
    }
}

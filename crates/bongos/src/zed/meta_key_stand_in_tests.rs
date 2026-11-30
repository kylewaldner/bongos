//! Stand-in keys for the chords macOS reserves while Command is Meta (`cmd-space`, `cmd-%`), and
//! the terminal copy and paste keys of the macOS Emacs profile.

use gpui::{Keymap, TestAppContext};
use settings::{BaseKeymap, MACOS_RESERVED_CHORDS, MetaModifier};

use super::keybinding_profile_tests::{EDITOR, TERMINAL, first, load_profile};
use super::meta_key_keymap_tests::{mac_emacs, normalize_keys, rows};
use super::tests::init_keymap_test;

const STAND_INS: [(&str, &str); 2] = [
    ("ctrl-c space", "emacs::JustOneSpace"),
    ("ctrl-c %", "query_replace::QueryReplace"),
];

#[gpui::test]
async fn each_stand_in_resolves_to_its_action_on_both_platforms(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [true, false] {
        let keymap = Keymap::new(load_profile(BaseKeymap::Emacs, false, macos, cx));
        for (keys, action) in STAND_INS {
            assert_eq!(
                first(&keymap, keys, &EDITOR),
                Some(action),
                "{keys} macos={macos}"
            );
        }
    }
    for entry in MACOS_RESERVED_CHORDS {
        if let (Some(keys), Some(action)) = (entry.stand_in_keys, entry.stand_in_action) {
            assert!(STAND_INS.contains(&(keys, action)), "{keys}");
        }
    }
}

#[gpui::test]
async fn every_bound_reserved_chord_has_its_stand_in_in_the_same_context(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let command = rows(&mac_emacs(MetaModifier::Command, cx));
    let mut checked = 0;
    for entry in MACOS_RESERVED_CHORDS {
        let Some(stand_in) = entry.stand_in_keys else {
            continue;
        };
        let chord = normalize_keys(entry.chord);
        let stand_in = normalize_keys(stand_in);
        for (context, keys, _) in &command {
            if *keys != chord {
                continue;
            }
            assert!(
                command
                    .iter()
                    .any(|(other, other_keys, _)| other == context && *other_keys == stand_in),
                "{chord} in {context:?} has no {stand_in}"
            );
            checked += 1;
        }
    }
    assert!(checked >= 2, "only {checked} reserved chords checked");
}

#[gpui::test]
async fn terminal_copy_and_paste_resolve_on_macos(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let keymap = Keymap::new(load_profile(BaseKeymap::Emacs, false, true, cx));
    assert_eq!(
        first(&keymap, "ctrl-shift-c", &TERMINAL),
        Some("terminal::Copy")
    );
    assert_eq!(
        first(&keymap, "ctrl-shift-v", &TERMINAL),
        Some("terminal::Paste")
    );
}

#[gpui::test]
async fn the_vscode_leader_derives_the_stand_in_keys(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for (macos, leader) in [(false, "ctrl-k b"), (true, "cmd-k b")] {
        let keymap = Keymap::new(load_profile(BaseKeymap::VSCode, false, macos, cx));
        assert_eq!(
            first(&keymap, &format!("{leader} %"), &EDITOR),
            Some("query_replace::QueryReplace"),
            "macos={macos}"
        );
        // The leader derives bongos command rows and, of the `emacs::` editing commands, only
        // just-one-space, whose `space` stand-in the other profiles do not bind.
        assert_eq!(
            first(&keymap, &format!("{leader} space"), &EDITOR),
            Some("emacs::JustOneSpace"),
            "macos={macos}"
        );
    }
}

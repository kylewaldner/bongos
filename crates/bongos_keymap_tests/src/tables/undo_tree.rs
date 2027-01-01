//! The undo keys of the Emacs base keymap: undo on ctrl-/ and ctrl-_, redo on ctrl-? and alt-_,
//! and the undo tree on ctrl-x u resolve in editors on both platforms, and cmd-z stays undo on
//! macOS. The Settings > Keymap names of the actions move verbatim to the app's
//! `undo_tree_key_window_tests`, which needs `command_palette`.

use settings::KeybindSource;

use crate::harness::{Expect, Load, Row};

const LINUX: Load = Load::Files(&[
    ("keymaps/default-linux.json", KeybindSource::Default),
    ("keymaps/linux/emacs.json", KeybindSource::Base),
    ("keymaps/specific-overrides.json", KeybindSource::Default),
]);
const MACOS: Load = Load::Files(&[
    ("keymaps/default-macos.json", KeybindSource::Default),
    ("keymaps/macos/emacs.json", KeybindSource::Base),
    (
        "keymaps/specific-overrides-macos.json",
        KeybindSource::Default,
    ),
]);
const MACOS_NO_EMACS: Load = Load::Files(&[
    ("keymaps/default-macos.json", KeybindSource::Default),
    (
        "keymaps/specific-overrides-macos.json",
        KeybindSource::Default,
    ),
]);

const EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full"];
const PANE: &[&str] = &["Workspace", "Pane"];

/// Undo, redo and the undo tree in editors, `ctrl-?` unbound outside them, and `cmd-z` on macOS.
pub const ROWS: &[Row] = &[
    Row {
        load: LINUX,
        contexts: EDITOR,
        keys: "ctrl-/",
        expect: Expect::First("editor::Undo"),
    },
    Row {
        load: LINUX,
        contexts: EDITOR,
        keys: "ctrl-_",
        expect: Expect::First("editor::Undo"),
    },
    Row {
        load: LINUX,
        contexts: EDITOR,
        keys: "ctrl-?",
        expect: Expect::First("editor::Redo"),
    },
    Row {
        load: LINUX,
        contexts: EDITOR,
        keys: "alt-_",
        expect: Expect::First("editor::Redo"),
    },
    Row {
        load: LINUX,
        contexts: EDITOR,
        keys: "ctrl-x u",
        expect: Expect::First("undo_tree::Vundo"),
    },
    Row {
        load: MACOS,
        contexts: EDITOR,
        keys: "ctrl-/",
        expect: Expect::First("editor::Undo"),
    },
    Row {
        load: MACOS,
        contexts: EDITOR,
        keys: "ctrl-_",
        expect: Expect::First("editor::Undo"),
    },
    Row {
        load: MACOS,
        contexts: EDITOR,
        keys: "ctrl-?",
        expect: Expect::First("editor::Redo"),
    },
    Row {
        load: MACOS,
        contexts: EDITOR,
        keys: "alt-_",
        expect: Expect::First("editor::Redo"),
    },
    Row {
        load: MACOS,
        contexts: EDITOR,
        keys: "ctrl-x u",
        expect: Expect::First("undo_tree::Vundo"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-?",
        expect: Expect::Unbound,
    },
    Row {
        load: MACOS_NO_EMACS,
        contexts: EDITOR,
        keys: "cmd-z",
        expect: Expect::First("editor::Undo"),
    },
    Row {
        load: MACOS,
        contexts: EDITOR,
        keys: "cmd-z",
        expect: Expect::First("editor::Undo"),
    },
];

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::ROWS;
    use crate::harness::{check, check_census, init};

    #[gpui::test]
    fn the_undo_tree_keys(cx: &mut TestAppContext) {
        init(cx);
        check(cx, "undo_tree_keymap_tests", ROWS);
        check_census(cx, "undo_tree_keymap_tests", ROWS);
    }
}

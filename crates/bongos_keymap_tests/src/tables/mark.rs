//! The mark ring keys of the Emacs base keymap: set-mark, pop-mark, exchange-point-and-mark and
//! the jumps that push the mark resolve to their `emacs::` actions in editors, and
//! pop-global-mark resolves anywhere in the workspace.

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
const LINUX_NO_EMACS: Load = Load::Files(&[
    ("keymaps/default-linux.json", KeybindSource::Default),
    ("keymaps/specific-overrides.json", KeybindSource::Default),
]);

const EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full"];
const PANE: &[&str] = &["Workspace", "Pane"];
const PROJECT_PANEL: &[&str] = &["Workspace", "Pane", "ProjectPanel"];

/// The Zed actions the mark keys replaced.
const REPLACED_ZED_ACTIONS: &[&str] = &[
    "editor::SetMark",
    "editor::SwapSelectionEnds",
    "editor::GoToDefinition",
    "editor::MoveToBeginning",
    "editor::MoveToEnd",
];

/// The mark keys run their `emacs::` actions in editors, pop-global-mark runs anywhere, the replaced
/// Zed actions no longer run on the mark keys, and `ctrl-.` is code actions without the Emacs base.
pub const ROWS: &[Row] = &[
    Row {
        load: LINUX,
        contexts: EDITOR,
        keys: "ctrl-space",
        expect: Expect::First("emacs::SetMarkCommand"),
    },
    Row {
        load: LINUX,
        contexts: EDITOR,
        keys: "ctrl-@",
        expect: Expect::First("emacs::SetMarkCommand"),
    },
    Row {
        load: LINUX,
        contexts: EDITOR,
        keys: "ctrl-.",
        expect: Expect::First("emacs::SetMarkCommand"),
    },
    Row {
        load: LINUX,
        contexts: EDITOR,
        keys: "ctrl-x ctrl-space",
        expect: Expect::First("emacs::PopMark"),
    },
    Row {
        load: LINUX,
        contexts: EDITOR,
        keys: "ctrl-x ctrl-x",
        expect: Expect::First("emacs::ExchangePointAndMark"),
    },
    Row {
        load: LINUX,
        contexts: EDITOR,
        keys: "alt-<",
        expect: Expect::First("emacs::BeginningOfBuffer"),
    },
    Row {
        load: LINUX,
        contexts: EDITOR,
        keys: "alt->",
        expect: Expect::First("emacs::EndOfBuffer"),
    },
    Row {
        load: LINUX,
        contexts: EDITOR,
        keys: "alt-.",
        expect: Expect::First("emacs::XrefFindDefinitions"),
    },
    Row {
        load: LINUX,
        contexts: EDITOR,
        keys: "ctrl-x ctrl-.",
        expect: Expect::First("emacs::PopGlobalMark"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-x ctrl-.",
        expect: Expect::First("emacs::PopGlobalMark"),
    },
    Row {
        load: LINUX,
        contexts: PROJECT_PANEL,
        keys: "ctrl-x ctrl-.",
        expect: Expect::First("emacs::PopGlobalMark"),
    },
    Row {
        load: LINUX,
        contexts: EDITOR,
        keys: "ctrl-space",
        expect: Expect::NotFirst(REPLACED_ZED_ACTIONS),
    },
    Row {
        load: LINUX,
        contexts: EDITOR,
        keys: "ctrl-@",
        expect: Expect::NotFirst(REPLACED_ZED_ACTIONS),
    },
    Row {
        load: LINUX,
        contexts: EDITOR,
        keys: "ctrl-x ctrl-x",
        expect: Expect::NotFirst(REPLACED_ZED_ACTIONS),
    },
    Row {
        load: LINUX,
        contexts: EDITOR,
        keys: "alt-.",
        expect: Expect::NotFirst(REPLACED_ZED_ACTIONS),
    },
    Row {
        load: LINUX,
        contexts: EDITOR,
        keys: "alt-<",
        expect: Expect::NotFirst(REPLACED_ZED_ACTIONS),
    },
    Row {
        load: LINUX,
        contexts: EDITOR,
        keys: "alt->",
        expect: Expect::NotFirst(REPLACED_ZED_ACTIONS),
    },
    Row {
        load: MACOS,
        contexts: EDITOR,
        keys: "ctrl-space",
        expect: Expect::First("emacs::SetMarkCommand"),
    },
    Row {
        load: MACOS,
        contexts: EDITOR,
        keys: "ctrl-@",
        expect: Expect::First("emacs::SetMarkCommand"),
    },
    Row {
        load: MACOS,
        contexts: EDITOR,
        keys: "ctrl-.",
        expect: Expect::First("emacs::SetMarkCommand"),
    },
    Row {
        load: MACOS,
        contexts: EDITOR,
        keys: "ctrl-x ctrl-space",
        expect: Expect::First("emacs::PopMark"),
    },
    Row {
        load: MACOS,
        contexts: EDITOR,
        keys: "ctrl-x ctrl-x",
        expect: Expect::First("emacs::ExchangePointAndMark"),
    },
    Row {
        load: MACOS,
        contexts: EDITOR,
        keys: "alt-<",
        expect: Expect::First("emacs::BeginningOfBuffer"),
    },
    Row {
        load: MACOS,
        contexts: EDITOR,
        keys: "alt->",
        expect: Expect::First("emacs::EndOfBuffer"),
    },
    Row {
        load: MACOS,
        contexts: EDITOR,
        keys: "alt-.",
        expect: Expect::First("emacs::XrefFindDefinitions"),
    },
    Row {
        load: MACOS,
        contexts: EDITOR,
        keys: "ctrl-x ctrl-.",
        expect: Expect::First("emacs::PopGlobalMark"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-x ctrl-.",
        expect: Expect::First("emacs::PopGlobalMark"),
    },
    Row {
        load: MACOS,
        contexts: PROJECT_PANEL,
        keys: "ctrl-x ctrl-.",
        expect: Expect::First("emacs::PopGlobalMark"),
    },
    Row {
        load: MACOS,
        contexts: EDITOR,
        keys: "ctrl-space",
        expect: Expect::NotFirst(REPLACED_ZED_ACTIONS),
    },
    Row {
        load: MACOS,
        contexts: EDITOR,
        keys: "ctrl-@",
        expect: Expect::NotFirst(REPLACED_ZED_ACTIONS),
    },
    Row {
        load: MACOS,
        contexts: EDITOR,
        keys: "ctrl-x ctrl-x",
        expect: Expect::NotFirst(REPLACED_ZED_ACTIONS),
    },
    Row {
        load: MACOS,
        contexts: EDITOR,
        keys: "alt-.",
        expect: Expect::NotFirst(REPLACED_ZED_ACTIONS),
    },
    Row {
        load: MACOS,
        contexts: EDITOR,
        keys: "alt-<",
        expect: Expect::NotFirst(REPLACED_ZED_ACTIONS),
    },
    Row {
        load: MACOS,
        contexts: EDITOR,
        keys: "alt->",
        expect: Expect::NotFirst(REPLACED_ZED_ACTIONS),
    },
    Row {
        load: LINUX_NO_EMACS,
        contexts: EDITOR,
        keys: "ctrl-.",
        expect: Expect::First("editor::ToggleCodeActions"),
    },
    Row {
        load: LINUX,
        contexts: EDITOR,
        keys: "ctrl-.",
        expect: Expect::First("emacs::SetMarkCommand"),
    },
    Row {
        load: LINUX_NO_EMACS,
        contexts: EDITOR,
        keys: "",
        expect: Expect::Registered("editor::ToggleCodeActions"),
    },
];

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::ROWS;
    use crate::harness::{check, check_census, init};

    #[gpui::test]
    fn the_mark_keys(cx: &mut TestAppContext) {
        init(cx);
        check(cx, "mark_keymap_tests", ROWS);
        check_census(cx, "mark_keymap_tests", ROWS);
    }
}

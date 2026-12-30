//! The keys that open the minibuffer: `ctrl-shift-p` on Linux under every keymap profile, and the
//! page keys that only the dialog binds.

use settings::{BaseKeymap, MetaModifier};

use crate::harness::{Expect, Load, Platform, Row};

const EMACS: Load = profile(BaseKeymap::Emacs, false);
const VIM: Load = profile(BaseKeymap::Vim, true);
const VSCODE: Load = profile(BaseKeymap::VSCode, false);

const fn profile(base: BaseKeymap, vim: bool) -> Load {
    Load::Profile {
        base,
        vim,
        platform: Platform::Linux,
        meta: MetaModifier::Alt,
    }
}

const WORKSPACE: &[&str] = &["Workspace"];
const EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full"];
const TERMINAL: &[&str] = &["Workspace", "Pane", "Terminal"];
const DIALOG_EDITOR: &[&str] = &[
    "Workspace",
    "Modal",
    "Minibuffer",
    "Picker",
    "Editor mode=full",
];
const STRIP_EDITOR: &[&str] = &["Workspace", "Minibuffer", "Picker", "Editor mode=full"];

pub const ROWS: &[Row] = &[
    Row {
        load: EMACS,
        contexts: WORKSPACE,
        keys: "ctrl-shift-p",
        expect: Expect::First("minibuffer::Open"),
    },
    Row {
        load: EMACS,
        contexts: EDITOR,
        keys: "ctrl-shift-p",
        expect: Expect::First("minibuffer::Open"),
    },
    Row {
        load: EMACS,
        contexts: TERMINAL,
        keys: "ctrl-shift-p",
        expect: Expect::First("minibuffer::Open"),
    },
    Row {
        load: VIM,
        contexts: WORKSPACE,
        keys: "ctrl-shift-p",
        expect: Expect::First("minibuffer::Open"),
    },
    Row {
        load: VIM,
        contexts: EDITOR,
        keys: "ctrl-shift-p",
        expect: Expect::First("minibuffer::Open"),
    },
    Row {
        load: VIM,
        contexts: TERMINAL,
        keys: "ctrl-shift-p",
        expect: Expect::First("minibuffer::Open"),
    },
    Row {
        load: VSCODE,
        contexts: WORKSPACE,
        keys: "ctrl-shift-p",
        expect: Expect::First("minibuffer::Open"),
    },
    Row {
        load: VSCODE,
        contexts: EDITOR,
        keys: "ctrl-shift-p",
        expect: Expect::First("minibuffer::Open"),
    },
    Row {
        load: VSCODE,
        contexts: TERMINAL,
        keys: "ctrl-shift-p",
        expect: Expect::First("minibuffer::Open"),
    },
    Row {
        load: EMACS,
        contexts: DIALOG_EDITOR,
        keys: "pageup",
        expect: Expect::First("minibuffer::PageUp"),
    },
    Row {
        load: EMACS,
        contexts: STRIP_EDITOR,
        keys: "pageup",
        expect: Expect::NotFirst(&["minibuffer::PageUp"]),
    },
    Row {
        load: EMACS,
        contexts: DIALOG_EDITOR,
        keys: "pagedown",
        expect: Expect::First("minibuffer::PageDown"),
    },
    Row {
        load: EMACS,
        contexts: STRIP_EDITOR,
        keys: "pagedown",
        expect: Expect::NotFirst(&["minibuffer::PageDown"]),
    },
    Row {
        load: VIM,
        contexts: DIALOG_EDITOR,
        keys: "pageup",
        expect: Expect::First("minibuffer::PageUp"),
    },
    Row {
        load: VIM,
        contexts: STRIP_EDITOR,
        keys: "pageup",
        expect: Expect::NotFirst(&["minibuffer::PageUp"]),
    },
    Row {
        load: VIM,
        contexts: DIALOG_EDITOR,
        keys: "pagedown",
        expect: Expect::First("minibuffer::PageDown"),
    },
    Row {
        load: VIM,
        contexts: STRIP_EDITOR,
        keys: "pagedown",
        expect: Expect::NotFirst(&["minibuffer::PageDown"]),
    },
    Row {
        load: VSCODE,
        contexts: DIALOG_EDITOR,
        keys: "pageup",
        expect: Expect::First("minibuffer::PageUp"),
    },
    Row {
        load: VSCODE,
        contexts: STRIP_EDITOR,
        keys: "pageup",
        expect: Expect::NotFirst(&["minibuffer::PageUp"]),
    },
    Row {
        load: VSCODE,
        contexts: DIALOG_EDITOR,
        keys: "pagedown",
        expect: Expect::First("minibuffer::PageDown"),
    },
    Row {
        load: VSCODE,
        contexts: STRIP_EDITOR,
        keys: "pagedown",
        expect: Expect::NotFirst(&["minibuffer::PageDown"]),
    },
];

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::ROWS;
    use crate::harness::{check, check_census, init};

    #[gpui::test]
    fn the_minibuffer_keys(cx: &mut TestAppContext) {
        init(cx);
        check(cx, "minibuffer_style_keymap_tests", ROWS);
        check_census(cx, "minibuffer_style_keymap_tests", ROWS);
    }
}

//! The keys of the buffers model: `C-x k` is `buffer::KillBuffer` wherever the buffer is, the
//! other `C-x` buffer keys resolve, describe-mode has a key in each profile, and without the Emacs
//! base `C-x k` is not taken over. That the binding page is current moves verbatim to the app's
//! `buffers_model_key_window_tests`, which needs the key bindings page.

use settings::{BaseKeymap, MetaModifier};

use crate::harness::{Expect, Load, Platform, Row};

const EMACS: Load = profile(BaseKeymap::Emacs, false, Platform::Both);
const VSCODE: Load = profile(BaseKeymap::VSCode, false, Platform::Both);
const VSCODE_LINUX: Load = profile(BaseKeymap::VSCode, false, Platform::Linux);
const VSCODE_MACOS: Load = profile(BaseKeymap::VSCode, false, Platform::MacOs);
const VIM: Load = profile(BaseKeymap::Vim, true, Platform::Both);

const fn profile(base: BaseKeymap, vim: bool, platform: Platform) -> Load {
    Load::Profile {
        base,
        vim,
        platform,
        meta: MetaModifier::Alt,
    }
}

const KILL_BUFFER: &str = "buffer::KillBuffer";
const WORKSPACE: &[&str] = &["Workspace"];
const EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full"];
const TERMINAL: &[&str] = &["Workspace", "Pane", "Terminal"];
/// The contexts of a chat buffer's terminal, as `ChatBufferView` and its terminal view set them.
const CHAT_TERMINAL: &[&str] = &[
    "Workspace",
    "Pane",
    "ChatBuffer major_mode=chat-mode",
    "Terminal",
];
const WORK_PANEL: &[&str] = &["Workspace", "major_mode=work-mode"];
const HELIX_NORMAL: &[&str] = &[
    "Workspace",
    "Pane",
    "Editor mode=full vim_mode=helix_normal vim_operator=none VimControl",
];

/// `C-x k` kills the buffer in a file, a terminal, a chat and the work panel, the other `C-x` buffer
/// keys resolve where they are bound, describe-mode has a key in the Emacs, VS Code and Vim
/// profiles, and without the Emacs base the tab keeps its close key.
pub const ROWS: &[Row] = &[
    Row {
        load: EMACS,
        contexts: EDITOR,
        keys: "ctrl-x k",
        expect: Expect::First("buffer::KillBuffer"),
    },
    Row {
        load: EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x k",
        expect: Expect::First("buffer::KillBuffer"),
    },
    Row {
        load: EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x k",
        expect: Expect::First("buffer::KillBuffer"),
    },
    Row {
        load: EMACS,
        contexts: WORK_PANEL,
        keys: "ctrl-x k",
        expect: Expect::First("buffer::KillBuffer"),
    },
    Row {
        load: EMACS,
        contexts: WORKSPACE,
        keys: "ctrl-x b",
        expect: Expect::First("navigation::SwitchBuffer"),
    },
    Row {
        load: EMACS,
        contexts: EDITOR,
        keys: "ctrl-x b",
        expect: Expect::First("navigation::SwitchBuffer"),
    },
    Row {
        load: EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x b",
        expect: Expect::First("navigation::SwitchBuffer"),
    },
    Row {
        load: EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x b",
        expect: Expect::First("navigation::SwitchBuffer"),
    },
    Row {
        load: EMACS,
        contexts: WORK_PANEL,
        keys: "ctrl-x b",
        expect: Expect::First("navigation::SwitchBuffer"),
    },
    Row {
        load: EMACS,
        contexts: WORKSPACE,
        keys: "ctrl-x ctrl-b",
        expect: Expect::First("buffer_list::Open"),
    },
    Row {
        load: EMACS,
        contexts: EDITOR,
        keys: "ctrl-x ctrl-b",
        expect: Expect::First("buffer_list::Open"),
    },
    Row {
        load: EMACS,
        contexts: TERMINAL,
        keys: "ctrl-x ctrl-b",
        expect: Expect::First("buffer_list::Open"),
    },
    Row {
        load: EMACS,
        contexts: CHAT_TERMINAL,
        keys: "ctrl-x ctrl-b",
        expect: Expect::First("buffer_list::Open"),
    },
    Row {
        load: EMACS,
        contexts: WORK_PANEL,
        keys: "ctrl-x ctrl-b",
        expect: Expect::First("buffer_list::Open"),
    },
    Row {
        load: EMACS,
        contexts: WORKSPACE,
        keys: "ctrl-x k",
        expect: Expect::First("buffer::KillBuffer"),
    },
    Row {
        load: EMACS,
        contexts: EDITOR,
        keys: "ctrl-x k",
        expect: Expect::First("buffer::KillBuffer"),
    },
    Row {
        load: EMACS,
        contexts: WORK_PANEL,
        keys: "ctrl-x k",
        expect: Expect::First("buffer::KillBuffer"),
    },
    Row {
        load: EMACS,
        contexts: WORKSPACE,
        keys: "ctrl-x ctrl-f",
        expect: Expect::First("navigation::GoToFile"),
    },
    Row {
        load: EMACS,
        contexts: EDITOR,
        keys: "ctrl-x ctrl-f",
        expect: Expect::First("navigation::GoToFile"),
    },
    Row {
        load: EMACS,
        contexts: WORK_PANEL,
        keys: "ctrl-x ctrl-f",
        expect: Expect::First("navigation::GoToFile"),
    },
    Row {
        load: EMACS,
        contexts: EDITOR,
        keys: "ctrl-h m",
        expect: Expect::First("help::DescribeMode"),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: EDITOR,
        keys: "ctrl-k ctrl-h",
        expect: Expect::First("help::DescribeMode"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: EDITOR,
        keys: "cmd-k cmd-h",
        expect: Expect::First("help::DescribeMode"),
    },
    Row {
        load: VIM,
        contexts: HELIX_NORMAL,
        keys: "space h m",
        expect: Expect::First("help::DescribeMode"),
    },
    Row {
        load: VSCODE,
        contexts: EDITOR,
        keys: "ctrl-x k",
        expect: Expect::NotFirst(&[KILL_BUFFER]),
    },
    Row {
        load: VSCODE_LINUX,
        contexts: EDITOR,
        keys: "ctrl-w",
        expect: Expect::First("pane::CloseActiveItem"),
    },
    Row {
        load: VSCODE_MACOS,
        contexts: EDITOR,
        keys: "cmd-w",
        expect: Expect::First("pane::CloseActiveItem"),
    },
];

#[cfg(test)]
mod tests {
    use gpui::{Keymap, TestAppContext};
    use settings::{BaseKeymap, MetaModifier};

    use super::{EDITOR, KILL_BUFFER, ROWS};
    use crate::harness::{check, check_census, init, resolve};

    #[gpui::test]
    fn the_buffers_model_keys(cx: &mut TestAppContext) {
        init(cx);
        check(cx, "buffers_model_keymap_tests", ROWS);
        check_census(cx, "buffers_model_keymap_tests", ROWS);
    }

    #[gpui::test]
    fn without_the_emacs_base_ctrl_x_k_is_not_kill_buffer(cx: &mut TestAppContext) {
        init(cx);
        for macos in [false, true] {
            let keymap = Keymap::new(cx.update(|cx| {
                settings::profile_key_bindings(
                    BaseKeymap::VSCode,
                    false,
                    macos,
                    MetaModifier::Alt,
                    cx,
                )
            }));
            let (names, _) = resolve(&keymap, "ctrl-x k", EDITOR);
            assert!(!names.contains(&KILL_BUFFER), "macos={macos}: {names:?}");
        }
    }
}

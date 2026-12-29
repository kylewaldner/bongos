//! The `C-c m` chords of the IDE MCP server in the Emacs keymaps. The asset reads of the old file
//! (`the_mcp_chords_resolve_in_both_emacs_keymaps`, `the_macos_notebook_ctrl_c_m_row_is_gone`) move
//! verbatim to `window::mcp`; these rows also resolve the chords through each loaded keymap.

use settings::KeybindSource;

use crate::harness::{Expect, Load, Row};

const LINUX: Load = Load::Files(&[("keymaps/linux/emacs.json", KeybindSource::Base)]);
const MACOS: Load = Load::Files(&[("keymaps/macos/emacs.json", KeybindSource::Base)]);

const WORKSPACE: &[&str] = &["Workspace"];

pub const ROWS: &[Row] = &[
    Row {
        load: LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-c m l",
        expect: Expect::First("mcp::ShowLog"),
    },
    Row {
        load: LINUX,
        contexts: WORKSPACE,
        keys: "ctrl-c m t",
        expect: Expect::First("mcp::ShowTools"),
    },
    Row {
        load: MACOS,
        contexts: WORKSPACE,
        keys: "ctrl-c m l",
        expect: Expect::First("mcp::ShowLog"),
    },
    Row {
        load: MACOS,
        contexts: WORKSPACE,
        keys: "ctrl-c m t",
        expect: Expect::First("mcp::ShowTools"),
    },
];

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::ROWS;
    use crate::harness::{check, check_census, init};

    #[gpui::test]
    fn the_mcp_chords_resolve_in_both_emacs_keymaps(cx: &mut TestAppContext) {
        init(cx);
        check(cx, "mcp_keymap_tests", ROWS);
        check_census(cx, "mcp_keymap_tests", ROWS);
    }
}

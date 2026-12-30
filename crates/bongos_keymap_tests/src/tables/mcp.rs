//! The `C-c m` chords of the IDE MCP server in the Emacs keymaps. The asset reads of the old file
//! (`the_mcp_chords_resolve_in_both_emacs_keymaps`, `the_macos_notebook_ctrl_c_m_row_is_gone`) move
//! verbatim to `window::mcp`.

use crate::harness::Row;

pub const ROWS: &[Row] = &[];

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

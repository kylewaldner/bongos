//! `shell environment: show` is in the palette and has no key under any keymap profile. The old
//! tests read no keymap (census 0); their assertions live verbatim in the app's
//! `shell_env_key_window_tests.rs`, which owns the palette filter.

use crate::harness::Row;

pub const ROWS: &[Row] = &[];

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::ROWS;
    use crate::harness::{check, check_census, init};

    #[gpui::test]
    fn the_table_is_empty(cx: &mut TestAppContext) {
        init(cx);
        check(cx, "shell_env_keymap_tests", ROWS);
        check_census(cx, "shell_env_keymap_tests", ROWS);
    }
}

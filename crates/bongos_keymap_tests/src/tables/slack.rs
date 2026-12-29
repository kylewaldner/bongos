//! The `slack` actions are in the palette and have no key under any keymap profile. The old tests
//! read no keymap (census 0); their assertions live verbatim in the app's
//! `slack_key_window_tests.rs`, which owns the palette filter.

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
        check(cx, "slack_keymap_tests", ROWS);
        check_census(cx, "slack_keymap_tests", ROWS);
    }
}

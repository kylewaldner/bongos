//! `shell environment: show` is in the palette and has no key under any keymap profile; that test (`shell_env_key_window_tests`) stays in the app, which owns the palette filter.
//! This table only checks that the profiles' keymap assets load and that a chord they share
//! still waits for more keys.

use settings::KeybindSource;

use crate::harness::{Expect, Load, Row};

const LINUX_EMACS: Load = Load::Files(&[
    ("keymaps/default-linux.json", KeybindSource::Default),
    ("keymaps/linux/emacs.json", KeybindSource::Base),
]);

pub const ROWS: &[Row] = &[Row {
    load: LINUX_EMACS,
    contexts: &["Workspace"],
    keys: "ctrl-x",
    expect: Expect::Pending,
}];

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::ROWS;
    use crate::harness::{check, check_census, init};

    #[gpui::test]
    fn the_profile_assets_load(cx: &mut TestAppContext) {
        init(cx);
        check(cx, "shell_env_keymap_tests", ROWS);
        check_census(cx, "shell_env_keymap_tests", ROWS);
    }
}

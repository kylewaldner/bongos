//! The keys of the Supervision view (key context `SupervisionView`): every action the view declares is bound,
//! and each key resolves to its action on the view's focus path.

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

const VIEW: &[&str] = &["Workspace", "Pane", "SupervisionView"];

/// The keys of the view and what each asks for.
pub const ROWS: &[Row] = &[
    Row {
        load: LINUX,
        contexts: VIEW,
        keys: "enter",
        expect: Expect::First("supervision_view::Open"),
    },
    Row {
        load: LINUX,
        contexts: VIEW,
        keys: "g",
        expect: Expect::First("supervision_view::Refresh"),
    },
    Row {
        load: LINUX,
        contexts: VIEW,
        keys: "tab",
        expect: Expect::First("supervision_view::NextSection"),
    },
    Row {
        load: LINUX,
        contexts: VIEW,
        keys: "shift-tab",
        expect: Expect::First("supervision_view::PreviousSection"),
    },
    Row {
        load: LINUX,
        contexts: VIEW,
        keys: "y",
        expect: Expect::First("supervision_view::StopAndRestart"),
    },
    Row {
        load: MACOS,
        contexts: VIEW,
        keys: "enter",
        expect: Expect::First("supervision_view::Open"),
    },
    Row {
        load: MACOS,
        contexts: VIEW,
        keys: "g",
        expect: Expect::First("supervision_view::Refresh"),
    },
    Row {
        load: MACOS,
        contexts: VIEW,
        keys: "tab",
        expect: Expect::First("supervision_view::NextSection"),
    },
    Row {
        load: MACOS,
        contexts: VIEW,
        keys: "shift-tab",
        expect: Expect::First("supervision_view::PreviousSection"),
    },
    Row {
        load: MACOS,
        contexts: VIEW,
        keys: "y",
        expect: Expect::First("supervision_view::StopAndRestart"),
    },
];

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::ROWS;
    use crate::harness::{Expect, check, check_census, init};

    #[gpui::test]
    fn every_action_the_supervision_view_declares_is_bound(cx: &mut TestAppContext) {
        init(cx);
        let declared: Vec<&'static str> = cx.update(|cx| {
            cx.all_action_names()
                .iter()
                .copied()
                .filter(|name| name.starts_with("supervision_view::"))
                .collect()
        });
        assert!(!declared.is_empty(), "the view declares no actions");
        for name in &declared {
            assert!(
                ROWS.iter()
                    .any(|row| matches!(row.expect, Expect::First(action) if action == *name)),
                "{name} is declared but missing from the key table of this test"
            );
        }
        check(cx, "supervision_view_keymap_tests", ROWS);
        check_census(cx, "supervision_view_keymap_tests", ROWS);
    }
}

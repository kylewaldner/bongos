//! The keys of supervision in the Emacs base keymap: the commands under `C-c f S` beside the keys
//! of unattended runs, with no clash between them or with any other binding.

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

const PANE: &[&str] = &["Workspace", "Pane"];

/// Each key under `C-c f S` runs exactly its action, the prefix alone binds nothing and waits, and
/// wait-explain is on `C-c f S b`.
pub const ROWS: &[Row] = &[
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S S",
        expect: Expect::Only("supervision::Show"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S t",
        expect: Expect::Only("heal::Toggle"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S l",
        expect: Expect::Only("heal::ShowLog"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S c",
        expect: Expect::Only("heal::Promote"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S n",
        expect: Expect::Only("heal::Now"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S p",
        expect: Expect::Only("heal::Pause"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S P",
        expect: Expect::Only("heal::Resume"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S a",
        expect: Expect::Only("watch::Add"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S w",
        expect: Expect::Only("watch::List"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S k",
        expect: Expect::Only("watch::Stop"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S m",
        expect: Expect::Only("watch::WakeMode"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S u",
        expect: Expect::Only("watch::ToggleMute"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S r",
        expect: Expect::Only("workflow::Roll"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S M",
        expect: Expect::Only("roll::MarkSafe"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S U",
        expect: Expect::Only("roll::Apply"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S H",
        expect: Expect::Only("supervision::HandOff"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S x",
        expect: Expect::Only("overrun::Explain"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S d",
        expect: Expect::Only("overrun::Dismiss"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S X",
        expect: Expect::Only("overrun::Status"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S",
        expect: Expect::PendingAlone,
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S b",
        expect: Expect::Only("wait::Explain"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S S",
        expect: Expect::Only("supervision::Show"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S t",
        expect: Expect::Only("heal::Toggle"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S l",
        expect: Expect::Only("heal::ShowLog"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S c",
        expect: Expect::Only("heal::Promote"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S n",
        expect: Expect::Only("heal::Now"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S p",
        expect: Expect::Only("heal::Pause"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S P",
        expect: Expect::Only("heal::Resume"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S a",
        expect: Expect::Only("watch::Add"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S w",
        expect: Expect::Only("watch::List"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S k",
        expect: Expect::Only("watch::Stop"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S m",
        expect: Expect::Only("watch::WakeMode"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S u",
        expect: Expect::Only("watch::ToggleMute"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S r",
        expect: Expect::Only("workflow::Roll"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S M",
        expect: Expect::Only("roll::MarkSafe"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S U",
        expect: Expect::Only("roll::Apply"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S H",
        expect: Expect::Only("supervision::HandOff"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S x",
        expect: Expect::Only("overrun::Explain"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S d",
        expect: Expect::Only("overrun::Dismiss"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S X",
        expect: Expect::Only("overrun::Status"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S",
        expect: Expect::PendingAlone,
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S b",
        expect: Expect::Only("wait::Explain"),
    },
];

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::ROWS;
    use crate::harness::{check, check_census, init};

    use settings::KeymapFile;

    /// The keys of supervision and the actions they run.
    const SUPERVISION_KEYS: &[&str] = &[
        "S", "t", "l", "c", "n", "p", "P", "a", "w", "k", "m", "u", "r", "M", "U", "H", "x", "d",
        "X",
    ];

    /// The keys of unattended runs under the same prefix.
    const UNATTENDED_KEYS: &[&str] = &["e", "o", "g", "T", "y", "Y", "i", "b"];

    const PROFILES: [[&str; 3]; 2] = [
        [
            "keymaps/default-linux.json",
            "keymaps/linux/emacs.json",
            "keymaps/specific-overrides.json",
        ],
        [
            "keymaps/default-macos.json",
            "keymaps/macos/emacs.json",
            "keymaps/specific-overrides-macos.json",
        ],
    ];

    #[gpui::test]
    fn the_supervision_keys(cx: &mut TestAppContext) {
        init(cx);
        check(cx, "supervision_keymap_tests", ROWS);
        check_census(cx, "supervision_keymap_tests", ROWS);
    }

    #[gpui::test]
    fn no_supervision_key_is_taken_by_unattended_runs_and_no_key_is_bound_twice(
        cx: &mut TestAppContext,
    ) {
        init(cx);
        for paths in PROFILES {
            let bindings = cx.update(|cx| {
                let mut all = Vec::new();
                for path in paths {
                    all.extend(
                        KeymapFile::load_asset(path, None, cx)
                            .unwrap_or_else(|error| panic!("{path}: {error}")),
                    );
                }
                all
            });
            for last in SUPERVISION_KEYS {
                assert!(
                    !UNATTENDED_KEYS.contains(last),
                    "{}: {last} is taken by unattended runs",
                    paths[1]
                );
            }
            // No key is bound twice under the prefix.
            let mut seen = std::collections::BTreeSet::new();
            for binding in &bindings {
                let keys: Vec<String> = binding
                    .keystrokes()
                    .iter()
                    .map(|k| k.inner().unparse())
                    .collect();
                // An upper-case key unparses as `shift-<letter>`.
                if keys.len() >= 3 && keys[..3] == ["ctrl-c", "f", "shift-s"] {
                    assert!(keys.len() > 3, "{}: C-c f S is bound", paths[1]);
                    assert!(seen.insert(keys.join(" ")), "{}: {keys:?} twice", paths[1]);
                }
            }
            assert_eq!(
                seen.len(),
                SUPERVISION_KEYS.len() + UNATTENDED_KEYS.len(),
                "{}: {seen:?}",
                paths[1]
            );
        }
    }
}

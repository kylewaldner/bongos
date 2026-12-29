//! The keys of unattended runs in the Emacs base keymap: the commands under `C-c f S`, the keys
//! of the Ledger view (key context `LedgerView`), and no clash with any other binding.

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
const LEDGER_VIEW: &[&str] = &["Workspace", "Pane", "LedgerView"];

/// Each command key runs exactly its action, the prefix alone binds nothing and waits, the keys
/// beside them stay as they were, and each key of the Ledger view runs its action.
pub const ROWS: &[Row] = &[
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S e",
        expect: Expect::Only("wait::ProbeNow"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S o",
        expect: Expect::Only("workflow::ToolPolicy"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S g",
        expect: Expect::Only("ledger::Show"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S T",
        expect: Expect::Only("ledger::ThroughputReport"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S y",
        expect: Expect::Only("decision::Accept"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S Y",
        expect: Expect::Only("decision::Overturn"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f S i",
        expect: Expect::Only("supervision::ProgressReport"),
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
        keys: "ctrl-c f s",
        expect: Expect::Only("workflow::ShowRun"),
    },
    Row {
        load: LINUX,
        contexts: PANE,
        keys: "ctrl-c f L L",
        expect: Expect::Only("lanes::Show"),
    },
    Row {
        load: LINUX,
        contexts: LEDGER_VIEW,
        keys: "tab",
        expect: Expect::First("ledger_view::NextTab"),
    },
    Row {
        load: LINUX,
        contexts: LEDGER_VIEW,
        keys: "shift-tab",
        expect: Expect::First("ledger_view::PreviousTab"),
    },
    Row {
        load: LINUX,
        contexts: LEDGER_VIEW,
        keys: "enter",
        expect: Expect::First("ledger_view::Open"),
    },
    Row {
        load: LINUX,
        contexts: LEDGER_VIEW,
        keys: "e",
        expect: Expect::First("ledger_view::ProbeNow"),
    },
    Row {
        load: LINUX,
        contexts: LEDGER_VIEW,
        keys: "a",
        expect: Expect::First("ledger_view::Answer"),
    },
    Row {
        load: LINUX,
        contexts: LEDGER_VIEW,
        keys: "y",
        expect: Expect::First("ledger_view::Accept"),
    },
    Row {
        load: LINUX,
        contexts: LEDGER_VIEW,
        keys: "Y",
        expect: Expect::First("ledger_view::Overturn"),
    },
    Row {
        load: LINUX,
        contexts: LEDGER_VIEW,
        keys: "g",
        expect: Expect::First("ledger_view::Refresh"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S e",
        expect: Expect::Only("wait::ProbeNow"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S o",
        expect: Expect::Only("workflow::ToolPolicy"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S g",
        expect: Expect::Only("ledger::Show"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S T",
        expect: Expect::Only("ledger::ThroughputReport"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S y",
        expect: Expect::Only("decision::Accept"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S Y",
        expect: Expect::Only("decision::Overturn"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f S i",
        expect: Expect::Only("supervision::ProgressReport"),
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
        keys: "ctrl-c f s",
        expect: Expect::Only("workflow::ShowRun"),
    },
    Row {
        load: MACOS,
        contexts: PANE,
        keys: "ctrl-c f L L",
        expect: Expect::Only("lanes::Show"),
    },
    Row {
        load: MACOS,
        contexts: LEDGER_VIEW,
        keys: "tab",
        expect: Expect::First("ledger_view::NextTab"),
    },
    Row {
        load: MACOS,
        contexts: LEDGER_VIEW,
        keys: "shift-tab",
        expect: Expect::First("ledger_view::PreviousTab"),
    },
    Row {
        load: MACOS,
        contexts: LEDGER_VIEW,
        keys: "enter",
        expect: Expect::First("ledger_view::Open"),
    },
    Row {
        load: MACOS,
        contexts: LEDGER_VIEW,
        keys: "e",
        expect: Expect::First("ledger_view::ProbeNow"),
    },
    Row {
        load: MACOS,
        contexts: LEDGER_VIEW,
        keys: "a",
        expect: Expect::First("ledger_view::Answer"),
    },
    Row {
        load: MACOS,
        contexts: LEDGER_VIEW,
        keys: "y",
        expect: Expect::First("ledger_view::Accept"),
    },
    Row {
        load: MACOS,
        contexts: LEDGER_VIEW,
        keys: "Y",
        expect: Expect::First("ledger_view::Overturn"),
    },
    Row {
        load: MACOS,
        contexts: LEDGER_VIEW,
        keys: "g",
        expect: Expect::First("ledger_view::Refresh"),
    },
];

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::ROWS;
    use crate::harness::{check, check_census, init};

    use settings::KeymapFile;

    /// The last keys of the commands of unattended runs.
    const COMMAND_KEYS: &[(&str, &str)] = &[
        ("ctrl-c f S e", "wait::ProbeNow"),
        ("ctrl-c f S o", "workflow::ToolPolicy"),
        ("ctrl-c f S g", "ledger::Show"),
        ("ctrl-c f S T", "ledger::ThroughputReport"),
        ("ctrl-c f S y", "decision::Accept"),
        ("ctrl-c f S Y", "decision::Overturn"),
        ("ctrl-c f S i", "supervision::ProgressReport"),
    ];

    /// The keys of the Ledger view and what each asks for.
    const VIEW_KEYS: &[(&str, &str)] = &[
        ("tab", "ledger_view::NextTab"),
        ("shift-tab", "ledger_view::PreviousTab"),
        ("enter", "ledger_view::Open"),
        ("e", "ledger_view::ProbeNow"),
        ("a", "ledger_view::Answer"),
        ("y", "ledger_view::Accept"),
        ("Y", "ledger_view::Overturn"),
        ("g", "ledger_view::Refresh"),
    ];

    /// The last keys of `C-c f S` that another feature takes.
    const OTHER_S_KEYS: &str = "tlnpPcawkmurMUHSxdX";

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

    fn load(paths: &[&str], cx: &TestAppContext) -> Vec<gpui::KeyBinding> {
        cx.update(|cx| {
            let mut all = Vec::new();
            for path in paths {
                all.extend(
                    KeymapFile::load_asset(path, None, cx)
                        .unwrap_or_else(|error| panic!("{path}: {error}")),
                );
            }
            all
        })
    }

    #[gpui::test]
    fn the_ledger_keys(cx: &mut TestAppContext) {
        init(cx);
        check(cx, "ledger_keymap_tests", ROWS);
        check_census(cx, "ledger_keymap_tests", ROWS);
    }

    #[gpui::test]
    fn the_command_keys_stay_clear_of_the_other_features_and_every_ledger_view_action_is_bound(
        cx: &mut TestAppContext,
    ) {
        init(cx);
        for paths in PROFILES {
            let bindings = load(&paths, cx);
            // The keys of the other features that sit beside these stay unclaimed here, and the keys
            // already bound stay as they were.
            for key in COMMAND_KEYS
                .iter()
                .map(|(input, _)| input.chars().last().unwrap())
            {
                assert!(!OTHER_S_KEYS.contains(key), "{}: {key} is taken", paths[1]);
            }
            // Every binding under the prefix is
            // either one of ours or of the other feature.
            for binding in &bindings {
                let keys: Vec<String> = binding
                    .keystrokes()
                    .iter()
                    .map(|k| k.inner().unparse())
                    .collect();
                let input = keys.join(" ");
                if input.starts_with("ctrl-c f S ") {
                    let last = input.chars().last().unwrap();
                    assert!(
                        COMMAND_KEYS.iter().any(|(key, _)| *key == input)
                            || OTHER_S_KEYS.contains(last),
                        "{}: {input} is bound but in no table",
                        paths[1]
                    );
                }
            }
            let declared: Vec<&'static str> = cx.update(|cx| {
                cx.all_action_names()
                    .iter()
                    .copied()
                    .filter(|name| name.starts_with("ledger_view::"))
                    .collect()
            });
            for name in declared {
                assert!(
                    VIEW_KEYS.iter().any(|(_, action)| *action == name),
                    "{}: {name} is declared but not bound",
                    paths[2]
                );
            }
        }
    }
}

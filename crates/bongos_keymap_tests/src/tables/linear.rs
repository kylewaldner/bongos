//! The Linear keys of the Emacs base keymap (`ctrl-c w L`).

use gpui::TestAppContext;
use settings::{KeybindSource, KeymapFile};

use crate::harness::{self, Expect, Load, Row};

const LINUX: Load = Load::Files(&[
    ("keymaps/default-linux.json", KeybindSource::Default),
    ("keymaps/linux/emacs.json", KeybindSource::Base),
]);
const MACOS: Load = Load::Files(&[
    ("keymaps/default-macos.json", KeybindSource::Default),
    ("keymaps/macos/emacs.json", KeybindSource::Base),
]);

const CONTEXTS: &[&str] = &["Workspace", "Pane"];

const LINEAR_KEYS: &[(&str, &str)] = &[
    ("ctrl-c w L L", "task::NewFromLinear"),
    ("ctrl-c w L l", "task::LinkToLinear"),
    ("ctrl-c w L u", "task::UnlinkFromLinear"),
    ("ctrl-c w L o", "task::OpenInLinear"),
    ("ctrl-c w L C", "task::CreateMissingSubtickets"),
    ("ctrl-c w L R", "task::RefreshFromLinear"),
    ("ctrl-c w L s", "task::ShowLinearSuggestions"),
];

/// Commands that stay in the palette with no key.
const UNBOUND: &[&str] = &[
    "task::CopyPrTitle",
    "linear::SetToken",
    "linear::ClearToken",
    "linear::DumpState",
];

fn rows() -> Vec<Row> {
    let mut rows = Vec::new();
    for load in [LINUX, MACOS] {
        for &(keys, action) in LINEAR_KEYS {
            rows.push(Row {
                load,
                contexts: CONTEXTS,
                keys,
                expect: Expect::First(action),
            });
        }
        rows.push(Row {
            load,
            contexts: CONTEXTS,
            keys: "ctrl-c w L",
            expect: Expect::Pending,
        });
    }
    rows
}

#[gpui::test]
fn the_linear_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows();
    harness::check(cx, "linear_keymap_tests", &rows);
    harness::check_census(cx, "linear_keymap_tests", &rows);
}

#[gpui::test]
async fn linear_keys_are_bound_once_and_the_rest_are_unbound(cx: &mut TestAppContext) {
    harness::init(cx);
    for emacs in ["keymaps/linux/emacs.json", "keymaps/macos/emacs.json"] {
        let bindings = cx.update(|cx| {
            KeymapFile::load_asset(emacs, None, cx)
                .unwrap_or_else(|error| panic!("{emacs}: {error}"))
        });
        // No Linear chord (`ctrl-c w L ...`) is bound twice.
        let mut seen = std::collections::HashSet::new();
        for binding in &bindings {
            let chord = binding
                .keystrokes()
                .iter()
                .map(|keystroke| keystroke.inner().unparse())
                .collect::<Vec<_>>()
                .join(" ");
            if !chord.starts_with("ctrl-c w shift-l") {
                continue;
            }
            assert!(
                seen.insert(chord.clone()),
                "{emacs}: {chord} is bound twice"
            );
        }
        for binding in &bindings {
            let name = binding.action().name();
            assert!(!UNBOUND.contains(&name), "{emacs}: {name} is bound");
        }
    }
}

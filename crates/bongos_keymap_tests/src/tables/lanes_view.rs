//! The keys of the Lanes view (key context `LanesView`): every action the view declares is bound,
//! and each key resolves to its action on the view's focus path.

use gpui::TestAppContext;
use settings::KeybindSource;

use crate::harness::{self, Expect, Load, Row};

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

const CONTEXTS: &[&str] = &["Workspace", "Pane", "LanesView"];

/// The keys of the view and what each asks for.
const VIEW_KEYS: &[(&str, &str)] = &[
    ("enter", "lanes_view::OpenRun"),
    ("p", "lanes_view::PauseLane"),
    ("c", "lanes_view::ContinueLane"),
    ("S", "lanes_view::StopLane"),
    ("o", "lanes::Adopt"),
    ("d", "lanes_view::DryRun"),
    ("g", "lanes_view::Refresh"),
    ("t", "lanes_view::OpenTask"),
];

fn rows() -> Vec<Row> {
    let mut rows = Vec::new();
    for load in [LINUX, MACOS] {
        for &(keys, action) in VIEW_KEYS {
            rows.push(Row {
                load,
                contexts: CONTEXTS,
                keys,
                expect: Expect::First(action),
            });
        }
    }
    rows
}

#[gpui::test]
fn the_lanes_view_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows();
    harness::check(cx, "lanes_view_keymap_tests", &rows);
    harness::check_census(cx, "lanes_view_keymap_tests", &rows);
}

#[gpui::test]
async fn every_action_the_lanes_view_declares_is_in_the_key_table(cx: &mut TestAppContext) {
    harness::init(cx);
    let declared: Vec<&'static str> = cx.update(|cx| {
        cx.all_action_names()
            .iter()
            .copied()
            .filter(|name| name.starts_with("lanes_view::"))
            .collect()
    });
    assert!(!declared.is_empty(), "the view declares no actions");
    for name in &declared {
        assert!(
            VIEW_KEYS.iter().any(|(_, action)| action == name),
            "{name} is declared but missing from the key table of this test"
        );
    }
}

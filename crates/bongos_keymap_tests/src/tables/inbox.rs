//! The keys of the Inbox: `C-c i` opens it under the Emacs base and the mode keys of the view (key
//! context `InboxView`) reach their actions. The tests that open a window (`n` typed in an editor is
//! still text, the list keys, `g`, `o` and `/` bound in the focused view, the palette) stay in the
//! app's `inbox_key_window_tests`, which need the app state.

use gpui::{Keymap, TestAppContext};
use settings::{KeybindSource, KeymapFile};

use crate::harness::{self, Expect, Load, Row};

const LINUX: &[(&str, KeybindSource)] = &[
    ("keymaps/default-linux.json", KeybindSource::Default),
    ("keymaps/linux/emacs.json", KeybindSource::Base),
    ("keymaps/specific-overrides.json", KeybindSource::Default),
];
const MACOS: &[(&str, KeybindSource)] = &[
    ("keymaps/default-macos.json", KeybindSource::Default),
    ("keymaps/macos/emacs.json", KeybindSource::Base),
    (
        "keymaps/specific-overrides-macos.json",
        KeybindSource::Default,
    ),
];

/// The keys of the view and what each asks for; the Emacs base adds the keys of `EMACS_VIEW_KEYS`.
const VIEW_KEYS: &[(&str, &str)] = &[
    ("n", "inbox::Next"),
    ("p", "inbox::Previous"),
    ("enter", "inbox::OpenItem"),
    ("a", "inbox::Accept"),
    ("d", "inbox::Dismiss"),
    ("o", "inbox::OpenTarget"),
    ("u", "inbox::MarkUnread"),
    ("/", "inbox::Filter"),
    ("g", "inbox::Refresh"),
    ("right", "inbox::FocusItem"),
    ("left", "inbox::FocusList"),
    ("escape", "menu::Cancel"),
];

const EMACS_VIEW_KEYS: &[(&str, &str)] = &[
    ("ctrl-n", "inbox::Next"),
    ("ctrl-p", "inbox::Previous"),
    ("ctrl-f", "inbox::FocusItem"),
    ("ctrl-b", "inbox::FocusList"),
];

/// Every `inbox::` action the keys above and `C-c i` name.
const INBOX_ACTIONS: &[&str] = &[
    "inbox::Next",
    "inbox::Previous",
    "inbox::OpenItem",
    "inbox::Accept",
    "inbox::Dismiss",
    "inbox::OpenTarget",
    "inbox::MarkUnread",
    "inbox::Filter",
    "inbox::Refresh",
    "inbox::FocusItem",
    "inbox::FocusList",
    "inbox::Open",
];

const VIEW: &[&str] = &["Workspace", "Pane", "InboxView"];
const ITEM_PANE: &[&str] = &["Workspace", "Pane", "InboxView", "InboxItem"];
const EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full"];
const PANE: &[&str] = &["Workspace", "Pane"];

/// The four keymaps of the old test: both platforms with the Emacs base, and both defaults alone.
const LOADS: [(Load, &[(&str, KeybindSource)], bool); 4] = [
    (Load::Files(LINUX), LINUX, true),
    (Load::Files(MACOS), MACOS, true),
    (Load::Files(&[LINUX[0]]), &[LINUX[0]], false),
    (Load::Files(&[MACOS[0]]), &[MACOS[0]], false),
];

/// A one-action list that lives as long as the process.
fn only(action: &'static str) -> &'static [&'static str] {
    Box::leak(Box::new([action]))
}

fn rows() -> Vec<Row> {
    let mut rows = Vec::new();
    let mut add = |load, contexts, keys, expect| {
        rows.push(Row {
            load,
            contexts,
            keys,
            expect,
        });
    };
    for (load, _, emacs_base) in LOADS {
        for &(keys, action) in VIEW_KEYS {
            for contexts in [VIEW, ITEM_PANE] {
                add(load, contexts, keys, Expect::Contains(action));
            }
        }
        // The Emacs keys come with the Emacs base only.
        for &(keys, action) in EMACS_VIEW_KEYS {
            let expect = if emacs_base {
                Expect::Contains(action)
            } else {
                Expect::NoneOf(only(action))
            };
            add(load, VIEW, keys, expect);
        }
        // The Inbox keys are the view's alone: an editor keeps its own.
        for &(keys, _) in VIEW_KEYS.iter().chain(EMACS_VIEW_KEYS) {
            add(load, EDITOR, keys, Expect::NoneOf(INBOX_ACTIONS));
        }
        for contexts in [PANE, EDITOR] {
            let expect = if emacs_base {
                Expect::Contains("inbox::Open")
            } else {
                Expect::NoneOf(&["inbox::Open"])
            };
            add(load, contexts, "ctrl-c i", expect);
        }
    }
    rows
}

#[gpui::test]
fn the_view_resolves_its_keys_in_both_profiles(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows();
    harness::check(cx, "inbox_keymap_tests", &rows);
    harness::check_census(cx, "inbox_keymap_tests", &rows);
}

/// The old assertion that no binding an editor resolves these keys to is an `inbox::` one, by
/// prefix: the rows name the inbox actions, this scan covers any other.
#[gpui::test]
fn no_inbox_action_resolves_in_an_editor(cx: &mut TestAppContext) {
    harness::init(cx);
    for (_, files, _) in LOADS {
        let bindings = cx.update(|cx| {
            let mut all = Vec::new();
            for &(path, source) in files {
                all.extend(
                    KeymapFile::load_asset(path, Some(source), cx)
                        .unwrap_or_else(|error| panic!("{path}: {error}")),
                );
            }
            all
        });
        let keymap = Keymap::new(bindings);
        let profile = files[0].0;
        for (input, _) in VIEW_KEYS.iter().chain(EMACS_VIEW_KEYS) {
            assert!(
                !harness::resolve(&keymap, input, EDITOR)
                    .0
                    .iter()
                    .any(|name| name.starts_with("inbox::")),
                "{profile}: {input} in an editor"
            );
        }
    }
}

//! The keys of the buffer list: each resolves to its action in the `BufferList` context under
//! every profile, and `g` runs at once instead of waiting as the prefix of vim's `g t`.

use gpui::TestAppContext;
use settings::{BaseKeymap, MetaModifier};

use crate::harness::{self, Expect, Load, Platform, Row};

const BUFFER_LIST: &[&str] = &["Workspace", "Pane", "BufferList"];

const KEYS: &[(&str, &str)] = &[
    ("enter", "buffer_list::Visit"),
    ("o", "buffer_list::VisitOtherWindow"),
    ("d", "buffer_list::MarkKill"),
    ("s", "buffer_list::MarkSave"),
    ("u", "buffer_list::Unmark"),
    ("x", "buffer_list::Execute"),
    ("n", "buffer_list::Next"),
    ("down", "buffer_list::Next"),
    ("p", "buffer_list::Previous"),
    ("up", "buffer_list::Previous"),
    ("tab", "buffer_list::ToggleFold"),
    ("g", "buffer_list::Refresh"),
    (",", "buffer_list::CycleSort"),
    ("f m", "buffer_list::FilterMode"),
    ("f p", "buffer_list::FilterProject"),
    ("f s", "buffer_list::CycleShown"),
    ("F", "buffer_list::ClearFilters"),
    ("/", "buffer_list::Narrow"),
    ("q", "buffer_list::Bury"),
];

/// Every action of the `buffer_list` namespace: none of them is typed by the narrowing prompt.
const BUFFER_LIST_ACTIONS: &[&str] = &[
    "buffer_list::Visit",
    "buffer_list::VisitOtherWindow",
    "buffer_list::Next",
    "buffer_list::Previous",
    "buffer_list::ToggleFold",
    "buffer_list::Refresh",
    "buffer_list::CycleSort",
    "buffer_list::FilterMode",
    "buffer_list::FilterProject",
    "buffer_list::CycleShown",
    "buffer_list::ClearFilters",
    "buffer_list::MarkKill",
    "buffer_list::MarkSave",
    "buffer_list::Unmark",
    "buffer_list::Narrow",
    "buffer_list::Execute",
    "buffer_list::OpenFromSwitcher",
    "buffer_list::Bury",
    "buffer_list::Dump",
    "buffer_list::Open",
];

/// What the focus is in while the narrowing prompt is open: the minibuffer's input, not the list.
const NARROW_PROMPT: &[&str] = &["Workspace", "Minibuffer", "Picker", "Editor mode=full"];

const EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full"];
const VIM_NORMAL: &[&str] = &[
    "Workspace",
    "Pane",
    "Editor mode=full vim_mode=normal vim_operator=none VimControl",
];
const SWITCHER: &[&str] = &[
    "Workspace",
    "Minibuffer",
    "NavSwitcher",
    "Picker",
    "Editor mode=full",
];

const fn profile(base: BaseKeymap, vim: bool, platform: Platform) -> Load {
    Load::Profile {
        base,
        vim,
        platform,
        meta: MetaModifier::Alt,
    }
}

/// The four profiles the list's keys are checked under, on both platforms.
const PROFILES: [Load; 4] = [
    profile(BaseKeymap::Emacs, false, Platform::Both),
    profile(BaseKeymap::Emacs, true, Platform::Both),
    profile(BaseKeymap::VSCode, false, Platform::Both),
    profile(BaseKeymap::VSCode, true, Platform::Both),
];

fn row(load: Load, contexts: &'static [&'static str], keys: &'static str, expect: Expect) -> Row {
    Row {
        load,
        contexts,
        keys,
        expect,
    }
}

fn rows() -> Vec<Row> {
    let mut rows = Vec::new();
    for load in PROFILES {
        for &(keys, action) in KEYS {
            rows.push(row(load, BUFFER_LIST, keys, Expect::First(action)));
        }
        // `f` waits for its second key, every other key runs at once.
        rows.push(row(load, BUFFER_LIST, "f", Expect::Pending));
        for keys in ["d", "x", "q", "s", "u", "/"] {
            rows.push(row(
                load,
                NARROW_PROMPT,
                keys,
                Expect::NoneOf(BUFFER_LIST_ACTIONS),
            ));
        }
        rows.push(row(
            load,
            SWITCHER,
            "ctrl-c ctrl-b",
            Expect::First("buffer_list::OpenFromSwitcher"),
        ));
    }
    for platform in [Platform::Linux, Platform::MacOs] {
        let emacs = profile(BaseKeymap::Emacs, false, platform);
        for contexts in [&["Workspace"][..], EDITOR] {
            rows.push(row(
                emacs,
                contexts,
                "ctrl-x ctrl-b",
                Expect::First("buffer_list::Open"),
            ));
        }
        rows.push(row(
            profile(BaseKeymap::Emacs, true, platform),
            VIM_NORMAL,
            "space b l",
            Expect::First("buffer_list::Open"),
        ));
        let keys = match platform {
            Platform::MacOs => "cmd-k cmd-b",
            _ => "ctrl-k ctrl-b",
        };
        for vim in [false, true] {
            for contexts in [&["Workspace"][..], EDITOR] {
                rows.push(row(
                    profile(BaseKeymap::VSCode, vim, platform),
                    contexts,
                    keys,
                    Expect::First("buffer_list::Open"),
                ));
            }
        }
    }
    rows
}

#[gpui::test]
fn every_buffer_list_action_is_in_the_namespace_list(cx: &mut TestAppContext) {
    harness::init(cx);
    cx.update(|cx| {
        for name in cx.all_action_names() {
            if name.starts_with("buffer_list::") {
                assert!(
                    BUFFER_LIST_ACTIONS.contains(name),
                    "{name} is missing from BUFFER_LIST_ACTIONS"
                );
            }
        }
    });
}

#[gpui::test]
fn the_buffer_list_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows();
    harness::check(cx, "buffer_list_keymap_tests", &rows);
    harness::check_census(cx, "buffer_list_keymap_tests", &rows);
}

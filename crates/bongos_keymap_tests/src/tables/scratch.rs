//! The keys of scratch notes: the list view's keys (key context `ScratchList`) under every
//! profile, the `scratch` chords under each profile's leader, and what `space s` does under helix
//! mode.

use gpui::TestAppContext;
use settings::{BaseKeymap, MetaModifier};

use crate::harness::{self, Expect, Load, Platform, Row};

/// The focus path of the list view.
const LIST: &[&str] = &["Workspace", "Pane", "ScratchList"];

const WORKSPACE: &[&str] = &["Workspace"];
const EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full"];
const VIM_NORMAL: &[&str] = &[
    "Workspace",
    "Pane",
    "Editor mode=full vim_mode=normal vim_operator=none VimControl",
];

/// Vim's visual mode, where the `space` chords bind too.
const VIM_VISUAL: &[&str] = &[
    "Workspace",
    "Pane",
    "Editor mode=full vim_mode=visual vim_operator=none VimControl",
];

/// Helix's normal mode, which loads the helix block of `vim.json`.
const HELIX_NORMAL: &[&str] = &[
    "Workspace",
    "Pane",
    "Editor mode=full vim_mode=helix_normal vim_operator=none VimControl",
];

/// The keys of the list view and what each asks for.
const LIST_KEYS: &[(&str, &str)] = &[
    ("enter", "scratch_list::Open"),
    ("s", "scratch::Sort"),
    ("d", "scratch::Delete"),
    ("g", "scratch_list::Refresh"),
    ("q", "scratch_list::Close"),
    ("j", "menu::SelectNext"),
    ("n", "menu::SelectNext"),
    ("ctrl-n", "menu::SelectNext"),
    ("down", "menu::SelectNext"),
    ("k", "menu::SelectPrevious"),
    ("p", "menu::SelectPrevious"),
    ("ctrl-p", "menu::SelectPrevious"),
    ("up", "menu::SelectPrevious"),
    ("home", "menu::SelectFirst"),
    ("alt-<", "menu::SelectFirst"),
    ("end", "menu::SelectLast"),
    ("alt->", "menu::SelectLast"),
];

/// The commands and the keys after the leader that run them.
const CHORDS: &[(&str, &str)] = &[
    ("n", "scratch::New"),
    ("l", "scratch::List"),
    ("s", "scratch::Sort"),
];

/// The profiles checked: the base keymap and whether vim (or helix) mode is on.
const PROFILES: [(BaseKeymap, bool); 3] = [
    (BaseKeymap::Emacs, false),
    (BaseKeymap::Vim, true),
    (BaseKeymap::VSCode, false),
];

const fn profile(base: BaseKeymap, vim: bool, platform: Platform) -> Load {
    Load::Profile {
        base,
        vim,
        platform,
        meta: MetaModifier::Alt,
    }
}

fn row(load: Load, contexts: &'static [&'static str], keys: &'static str, expect: Expect) -> Row {
    Row {
        load,
        contexts,
        keys,
        expect,
    }
}

/// A string that lives as long as the program, for keys spelled from a platform's modifier.
fn leak(text: String) -> &'static str {
    Box::leak(text.into_boxed_str())
}

fn rows() -> Vec<Row> {
    let mut rows = Vec::new();
    for (base, vim) in PROFILES {
        for &(keys, action) in LIST_KEYS {
            rows.push(row(
                profile(base, vim, Platform::Both),
                LIST,
                keys,
                Expect::First(action),
            ));
        }
    }
    for platform in [Platform::Linux, Platform::MacOs] {
        let modifier = if platform == Platform::MacOs {
            "cmd"
        } else {
            "ctrl"
        };
        let emacs = profile(BaseKeymap::Emacs, false, platform);
        let vscode = profile(BaseKeymap::VSCode, false, platform);
        let vim = profile(BaseKeymap::Vim, true, platform);
        for &(tail, action) in CHORDS {
            let mut cases: Vec<(Load, String, &'static [&'static str])> = Vec::new();
            for contexts in [WORKSPACE, EDITOR] {
                cases.push((emacs, format!("ctrl-c s {tail}"), contexts));
                cases.push((vscode, format!("{modifier}-k b s {tail}"), contexts));
                cases.push((vim, format!("{modifier}-k b s {tail}"), contexts));
            }
            for contexts in [VIM_NORMAL, VIM_VISUAL] {
                cases.push((vim, format!("space s {tail}"), contexts));
            }
            for (load, input, contexts) in cases {
                rows.push(row(
                    load,
                    contexts,
                    leak(input.clone()),
                    Expect::First(action),
                ));
                // Every shorter prefix waits for more keys.
                let keys: Vec<&str> = input.split(' ').collect();
                for len in 1..keys.len() {
                    rows.push(row(
                        load,
                        contexts,
                        leak(keys[..len].join(" ")),
                        Expect::Pending,
                    ));
                }
            }
        }
        // `space s` is a prefix of the derived chords under helix, so it waits for the next key;
        // when the chord timeout ends the wait it runs the outline.
        for &(tail, action) in CHORDS {
            rows.push(row(
                vim,
                HELIX_NORMAL,
                leak(format!("space s {tail}")),
                Expect::First(action),
            ));
        }
        rows.push(row(
            vim,
            HELIX_NORMAL,
            "space s",
            Expect::FirstAndPending("outline::Toggle"),
        ));
    }
    rows
}

#[gpui::test]
fn every_scratch_list_action_is_in_the_key_table(cx: &mut TestAppContext) {
    harness::init(cx);
    let declared: Vec<&'static str> = cx.update(|cx| {
        cx.all_action_names()
            .iter()
            .copied()
            .filter(|name| name.starts_with("scratch_list::"))
            .collect()
    });
    assert!(!declared.is_empty(), "the list view declares no actions");
    for name in &declared {
        assert!(
            LIST_KEYS.iter().any(|(_, action)| action == name),
            "{name} is declared but missing from the key table of this test"
        );
    }
}

#[gpui::test]
fn the_scratch_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows();
    harness::check(cx, "scratch_keymap_tests", &rows);
    harness::check_census(cx, "scratch_keymap_tests", &rows);
}

#[gpui::test]
fn space_s_under_helix_mode_is_the_outline_in_a_context_of_its_own(cx: &mut TestAppContext) {
    harness::init(cx);
    for macos in [false, true] {
        let bindings = cx.update(|cx| {
            settings::profile_key_bindings(BaseKeymap::Vim, true, macos, MetaModifier::Alt, cx)
        });
        // The helix block of `vim.json` binds `space s` to the outline, in a context of its own.
        assert!(
            bindings.iter().any(|binding| {
                binding.action().name() == "outline::Toggle"
                    && harness::keys_of(binding) == ["space", "s"]
                    && harness::context_of(binding).contains("helix_normal")
            }),
            "macos={macos}: vim.json no longer binds `space s` for helix"
        );
    }
}

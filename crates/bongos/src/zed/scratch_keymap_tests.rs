//! The keys of scratch notes: the list view's keys (key context `ScratchList`) under every
//! profile, the `scratch` chords under each profile's leader, what `space s` does under helix
//! mode, and that the commands are on the keybinding page and in the command palette.

use gpui::{Keymap, TestAppContext};
use settings::BaseKeymap;

use super::keybinding_profile_tests::{
    EDITOR, VIM_NORMAL, WORKSPACE, context_of, keys_of, load_profile, resolve,
};
use super::tests::init_keymap_test;

/// The focus path of the list view.
const LIST: [&str; 3] = ["Workspace", "Pane", "ScratchList"];

/// Vim's visual mode, where the `space` chords bind too.
const VIM_VISUAL: [&str; 3] = [
    "Workspace",
    "Pane",
    "Editor mode=full vim_mode=visual vim_operator=none VimControl",
];

/// Helix's normal mode, which loads the helix block of `vim.json`.
const HELIX_NORMAL: [&str; 3] = [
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

fn modifier(macos: bool) -> &'static str {
    if macos { "cmd" } else { "ctrl" }
}

#[gpui::test]
async fn every_scratch_list_action_and_each_list_key_resolves_under_every_profile(
    cx: &mut TestAppContext,
) {
    init_keymap_test(cx);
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
    for macos in [false, true] {
        for (base, vim) in PROFILES {
            let keymap = Keymap::new(load_profile(base, vim, macos, cx));
            for (input, action) in LIST_KEYS {
                let (names, pending) = resolve(&keymap, input, &LIST);
                assert_eq!(
                    names.first(),
                    Some(action),
                    "macos={macos} {base:?}: {input}"
                );
                assert!(!pending, "macos={macos} {base:?}: {input}");
            }
        }
    }
}

#[gpui::test]
async fn the_derived_chords_resolve_and_nothing_outranks_them(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        let modifier = modifier(macos);
        let emacs = Keymap::new(load_profile(BaseKeymap::Emacs, false, macos, cx));
        let vscode = Keymap::new(load_profile(BaseKeymap::VSCode, false, macos, cx));
        let vim = Keymap::new(load_profile(BaseKeymap::Vim, true, macos, cx));
        for (tail, action) in CHORDS {
            let mut cases: Vec<(&Keymap, String, &[&str])> = Vec::new();
            for contexts in [&WORKSPACE[..], &EDITOR[..]] {
                cases.push((&emacs, format!("ctrl-c s {tail}"), contexts));
                cases.push((&vscode, format!("{modifier}-k b s {tail}"), contexts));
                cases.push((&vim, format!("{modifier}-k b s {tail}"), contexts));
            }
            for contexts in [&VIM_NORMAL[..], &VIM_VISUAL[..]] {
                cases.push((&vim, format!("space s {tail}"), contexts));
            }
            for (keymap, input, contexts) in cases {
                let label = format!("macos={macos}: {input} in {contexts:?}");
                let (names, pending) = resolve(keymap, &input, contexts);
                assert_eq!(names.first(), Some(action), "{label}");
                assert!(!pending, "{label}");
                // Every shorter prefix waits for more keys.
                let keys: Vec<&str> = input.split(' ').collect();
                for len in 1..keys.len() {
                    let prefix = keys[..len].join(" ");
                    assert!(
                        resolve(keymap, &prefix, contexts).1,
                        "{label}: {prefix} does not wait"
                    );
                }
            }
        }
    }
}

#[gpui::test]
async fn space_s_under_helix_mode_waits_for_the_scratch_chords(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        let bindings = load_profile(BaseKeymap::Vim, true, macos, cx);
        // The helix block of `vim.json` binds `space s` to the outline, in a context of its own.
        assert!(
            bindings.iter().any(|binding| {
                binding.action().name() == "outline::Toggle"
                    && keys_of(binding) == ["space", "s"]
                    && context_of(binding).contains("helix_normal")
            }),
            "macos={macos}: vim.json no longer binds `space s` for helix"
        );
        let keymap = Keymap::new(bindings);
        for (tail, action) in CHORDS {
            let input = format!("space s {tail}");
            let (names, pending) = resolve(&keymap, &input, &HELIX_NORMAL);
            assert_eq!(names.first(), Some(action), "macos={macos}: {input}");
            assert!(!pending, "macos={macos}: {input}");
        }
        // `space s` is a prefix of the derived chords, so it waits for the next key; when the
        // chord timeout ends the wait it runs the outline.
        let (names, pending) = resolve(&keymap, "space s", &HELIX_NORMAL);
        assert_eq!(names.first(), Some(&"outline::Toggle"), "macos={macos}");
        assert!(pending, "macos={macos}: `space s` does not wait");
    }
}

/// The row of the page that starts with a command's name.
fn page_row<'a>(page: &'a str, action: &str) -> &'a str {
    page.lines()
        .find(|line| line.starts_with(&format!("| `{action}`")))
        .unwrap_or_else(|| panic!("the page has no row for {action}"))
}

#[gpui::test]
async fn the_binding_page_is_current_and_lists_the_scratch_commands(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let (rendered, checked_in) = super::keybinding_page_tests::rendered_and_checked_in(cx);
    assert!(
        rendered == checked_in,
        "docs/keybindings.md is out of date with the keymaps: rerun the keybindings page test \
         with BONGOS_UPDATE_KEYBINDINGS_PAGE=1 to rewrite it, then commit the file"
    );
    for (tail, action) in CHORDS {
        let row = page_row(&checked_in, action);
        for chord in [
            format!("`ctrl-c s {tail}`"),
            format!("`ctrl-k b s {tail}`"),
            format!("`cmd-k b s {tail}`"),
            format!("`space s {tail}`"),
        ] {
            assert!(row.contains(&chord), "{chord} is not in {row}");
        }
    }
    // The list's own keys are in the panel key table.
    for (input, action) in [
        ("enter", "scratch_list::Open"),
        ("g", "scratch_list::Refresh"),
        ("q", "scratch_list::Close"),
    ] {
        let line = format!("| `ScratchList` | `{input}` | `{action}` |");
        assert!(checked_in.contains(&line), "the page lacks {line}");
    }
}

#[gpui::test]
async fn the_scratch_commands_show_in_the_palette_with_the_default_settings(
    cx: &mut TestAppContext,
) {
    init_keymap_test(cx);
    cx.update(|cx| {
        command_palette::init(cx);
        bongos_scratch::init(cx);
        bongos_scratch::init_palette(cx);
    });
    cx.update(|cx| {
        let filter = command_palette_hooks::CommandPaletteFilter::try_global(cx)
            .expect("the command palette filter is set");
        for name in ["scratch::New", "scratch::List", "scratch::Sort"] {
            let action = cx
                .build_action(name, None)
                .unwrap_or_else(|error| panic!("{name} is not a registered action: {error}"));
            assert!(
                !filter.is_hidden(action.as_ref()),
                "{name} is hidden from the command palette with the default settings"
            );
        }
    });
}

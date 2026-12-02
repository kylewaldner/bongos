//! The keys of notes: the six `notes` chords under each profile's leader, what `space n` does
//! under helix mode, that the commands are on the keybinding page and in the command palette, and
//! that the `ctrl-c n` row of the toolchain picker survives under Command as Meta on macOS.

use gpui::{BorrowAppContext as _, Keymap, TestAppContext};
use settings::{BaseKeymap, MetaModifier, Settings as _, SettingsStore};

use super::keybinding_profile_tests::{
    EDITOR, VIM_NORMAL, WORKSPACE, context_of, first, keys_of, load_profile, resolve,
};
use super::meta_key_keymap_tests::mac_emacs;
use super::tests::init_keymap_test;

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

/// The query field of the toolchain picker.
const TOOLCHAIN_PICKER: [&str; 4] = [
    "Workspace",
    "ToolchainSelector",
    "Picker",
    "Editor mode=single_line",
];

/// The six commands and the keys after the leader that run them.
const CHORDS: &[(&str, &str)] = &[
    ("n n", "notes::New"),
    ("n l", "notes::List"),
    ("n a", "notes::AddLink"),
    ("n o", "notes::OpenDefault"),
    ("n d", "notes::SetDefault"),
    ("n i", "notes::InsertReference"),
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
async fn the_six_chords_resolve_under_every_profile(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        let modifier = modifier(macos);
        for (base, vim) in PROFILES {
            let keymap = Keymap::new(load_profile(base, vim, macos, cx));
            for (tail, action) in CHORDS {
                let mut inputs: Vec<(String, &[&str])> = Vec::new();
                for contexts in [&WORKSPACE[..], &EDITOR[..]] {
                    match base {
                        BaseKeymap::Emacs => inputs.push((format!("ctrl-c {tail}"), contexts)),
                        // The VS Code leader is also loaded under Vim, outside its modes.
                        _ => inputs.push((format!("{modifier}-k b {tail}"), contexts)),
                    }
                }
                if vim {
                    for contexts in [&VIM_NORMAL[..], &VIM_VISUAL[..]] {
                        inputs.push((format!("space {tail}"), contexts));
                    }
                }
                for (input, contexts) in inputs {
                    let label = format!("macos={macos} {base:?}: {input} in {contexts:?}");
                    let (names, pending) = resolve(&keymap, &input, contexts);
                    assert_eq!(names.first(), Some(action), "{label}");
                    assert!(!pending, "{label}");
                }
            }
        }
    }
    // The chord the brief names: `space n o` in vim normal mode opens the default note.
    let vim = Keymap::new(load_profile(BaseKeymap::Vim, true, false, cx));
    assert_eq!(
        first(&vim, "space n o", &VIM_NORMAL),
        Some("notes::OpenDefault")
    );
}

#[gpui::test]
async fn the_derived_chords_are_not_outranked(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        let modifier = modifier(macos);
        let emacs = Keymap::new(load_profile(BaseKeymap::Emacs, false, macos, cx));
        let vscode = Keymap::new(load_profile(BaseKeymap::VSCode, false, macos, cx));
        let vim = Keymap::new(load_profile(BaseKeymap::Vim, true, macos, cx));
        for (tail, action) in CHORDS {
            let mut cases: Vec<(&Keymap, String, &[&str])> = Vec::new();
            for contexts in [&WORKSPACE[..], &EDITOR[..]] {
                cases.push((&emacs, format!("ctrl-c {tail}"), contexts));
                cases.push((&vscode, format!("{modifier}-k b {tail}"), contexts));
                cases.push((&vim, format!("{modifier}-k b {tail}"), contexts));
            }
            for contexts in [&VIM_NORMAL[..], &VIM_VISUAL[..]] {
                cases.push((&vim, format!("space {tail}"), contexts));
            }
            for (keymap, input, contexts) in cases {
                let label = format!("macos={macos}: {input} in {contexts:?}");
                let (names, pending) = resolve(keymap, &input, contexts);
                // Nothing else is bound to the keys, so the command is the only match.
                assert_eq!(names, vec![*action], "{label}");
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
async fn helix_space_keeps_its_bindings_and_gains_the_notes_chords(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        let bindings = load_profile(BaseKeymap::Vim, true, macos, cx);
        let helix_rows: Vec<(String, &'static str)> = bindings
            .iter()
            .filter(|binding| {
                let keys = keys_of(binding);
                context_of(binding).contains("helix_normal")
                    && keys.len() >= 2
                    && keys[0] == "space"
                    && !binding.action().name().starts_with("notes::")
            })
            .map(|binding| (keys_of(binding).join(" "), binding.action().name()))
            .collect();
        assert!(
            helix_rows.len() >= 10,
            "macos={macos}: vim.json binds only {} helix `space` rows",
            helix_rows.len()
        );
        // The notes rows change nothing about what the helix rows resolve to; a helix row that
        // another command's leader chord already shadows stays shadowed exactly as before.
        let without_notes = Keymap::new(
            load_profile(BaseKeymap::Vim, true, macos, cx)
                .into_iter()
                .filter(|binding| !binding.action().name().starts_with("notes::"))
                .collect(),
        );
        let keymap = Keymap::new(bindings);
        for (input, _) in &helix_rows {
            assert_eq!(
                resolve(&keymap, input, &HELIX_NORMAL),
                resolve(&without_notes, input, &HELIX_NORMAL),
                "macos={macos}: {input}"
            );
        }
        for (input, action) in [
            ("space f", "file_finder::Toggle"),
            ("space b", "tab_switcher::ToggleAll"),
            ("space s", "outline::Toggle"),
            ("space /", "pane::DeploySearch"),
        ] {
            assert_eq!(
                first(&keymap, input, &HELIX_NORMAL),
                Some(action),
                "macos={macos}: {input}"
            );
        }
        for (tail, action) in CHORDS {
            let input = format!("space {tail}");
            let (names, pending) = resolve(&keymap, &input, &HELIX_NORMAL);
            assert_eq!(names.first(), Some(action), "macos={macos}: {input}");
            assert!(!pending, "macos={macos}: {input}");
        }
        // `space n` is not a helix key, so it only waits for the notes chords.
        let (names, pending) = resolve(&keymap, "space n", &HELIX_NORMAL);
        assert!(names.is_empty(), "macos={macos}: {names:?}");
        assert!(pending, "macos={macos}: `space n` does not wait");
    }
}

/// The row of the page that starts with a command's name.
fn page_row<'a>(page: &'a str, action: &str) -> &'a str {
    page.lines()
        .find(|line| line.starts_with(&format!("| `{action}`")))
        .unwrap_or_else(|| panic!("the page has no row for {action}"))
}

#[gpui::test]
async fn the_binding_page_is_current_and_lists_the_notes_commands(cx: &mut TestAppContext) {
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
            format!("`ctrl-c {tail}`"),
            format!("`ctrl-k b {tail}`"),
            format!("`cmd-k b {tail}`"),
            format!("`space {tail}`"),
        ] {
            assert!(row.contains(&chord), "{chord} is not in {row}");
        }
    }
}

#[gpui::test]
async fn the_notes_commands_show_in_the_palette_with_the_default_settings(
    cx: &mut TestAppContext,
) {
    init_keymap_test(cx);
    cx.update(|cx| {
        command_palette::init(cx);
        bongos_notes::NotesSettings::register(cx);
        bongos_notes::init_palette(cx);
        assert!(
            bongos_notes::NotesSettings::get_global(cx).enabled,
            "notes.enabled does not default to true"
        );
    });
    let hidden = |name: &str, cx: &mut TestAppContext| -> bool {
        cx.update(|cx| {
            let filter = command_palette_hooks::CommandPaletteFilter::try_global(cx)
                .expect("the command palette filter is set");
            let action = cx
                .build_action(name, None)
                .unwrap_or_else(|error| panic!("{name} is not a registered action: {error}"));
            filter.is_hidden(action.as_ref())
        })
    };
    for (_, name) in CHORDS {
        assert!(
            !hidden(name, cx),
            "{name} is hidden from the command palette with the default settings"
        );
    }
    // Turning the setting off hides them again, so the default is what shows them.
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store
                .set_user_settings(r#"{ "notes": { "enabled": false } }"#, cx)
                .result()
                .unwrap();
        });
    });
    for (_, name) in CHORDS {
        assert!(hidden(name, cx), "{name} shows with notes.enabled false");
    }
}

#[gpui::test]
async fn the_toolchain_picker_keeps_ctrl_c_n_under_command_as_meta(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    // Under Command as Meta the toolchain picker adds its own `ctrl-c n`, and it wins in the
    // picker even though `ctrl-c n` is now also the prefix of the notes chords elsewhere.
    let keymap = Keymap::new(mac_emacs(MetaModifier::Command, cx));
    assert_eq!(
        resolve(&keymap, "ctrl-c n", &TOOLCHAIN_PICKER),
        (vec!["toolchain::AddToolchain"], false)
    );
    // Outside the picker the same keys are the notes prefix.
    let (names, pending) = resolve(&keymap, "ctrl-c n", &WORKSPACE);
    assert!(names.is_empty() && pending, "{names:?} pending={pending}");
    assert_eq!(
        first(&keymap, "ctrl-c n n", &WORKSPACE),
        Some("notes::New")
    );
    // Under Option as Meta the picker has no such row, so `ctrl-c n` is the notes prefix there too.
    let option = Keymap::new(mac_emacs(MetaModifier::Alt, cx));
    let (names, pending) = resolve(&option, "ctrl-c n", &TOOLCHAIN_PICKER);
    assert!(names.is_empty() && pending, "{names:?} pending={pending}");
}

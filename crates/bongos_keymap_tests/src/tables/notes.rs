//! The keys of notes: the six `notes` chords under each profile's leader, what `space n` does
//! under helix mode, and that the `ctrl-c n` row of the toolchain picker survives under Command as
//! Meta on macOS.

use gpui::{Keymap, TestAppContext};
use settings::{BaseKeymap, MetaModifier};

use crate::harness::{self, Expect, Load, Platform, Row};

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

/// The query field of the toolchain picker.
const TOOLCHAIN_PICKER: &[&str] = &[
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

const fn profile(base: BaseKeymap, vim: bool, platform: Platform, meta: MetaModifier) -> Load {
    Load::Profile {
        base,
        vim,
        platform,
        meta,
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

fn rows(cx: &TestAppContext) -> Vec<Row> {
    let mut rows = Vec::new();
    for platform in [Platform::Linux, Platform::MacOs] {
        let modifier = if platform == Platform::MacOs {
            "cmd"
        } else {
            "ctrl"
        };
        let alt = MetaModifier::Alt;
        let emacs = profile(BaseKeymap::Emacs, false, platform, alt);
        let vscode = profile(BaseKeymap::VSCode, false, platform, alt);
        let vim = profile(BaseKeymap::Vim, true, platform, alt);
        for &(tail, action) in CHORDS {
            let mut cases: Vec<(Load, String, &'static [&'static str])> = Vec::new();
            for contexts in [WORKSPACE, EDITOR] {
                cases.push((emacs, format!("ctrl-c {tail}"), contexts));
                // The VS Code leader is also loaded under Vim, outside its modes.
                cases.push((vscode, format!("{modifier}-k b {tail}"), contexts));
                cases.push((vim, format!("{modifier}-k b {tail}"), contexts));
            }
            for contexts in [VIM_NORMAL, VIM_VISUAL] {
                cases.push((vim, format!("space {tail}"), contexts));
            }
            for (load, input, contexts) in cases {
                // Nothing else is bound to the keys, so the command is the only match.
                rows.push(row(
                    load,
                    contexts,
                    leak(input.clone()),
                    Expect::Only(action),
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
        // Helix gains the notes chords.
        for &(tail, action) in CHORDS {
            rows.push(row(
                vim,
                HELIX_NORMAL,
                leak(format!("space {tail}")),
                Expect::First(action),
            ));
        }
        // `space n` is not a helix key, so it only waits for the notes chords.
        rows.push(row(vim, HELIX_NORMAL, "space n", Expect::PendingAlone));
        rows.extend(helix_rows(platform == Platform::MacOs, cx));
    }
    // Under Command as Meta the toolchain picker adds its own `ctrl-c n`, and it wins in the picker
    // even though `ctrl-c n` is now also the prefix of the notes chords elsewhere.
    let command = profile(
        BaseKeymap::Emacs,
        false,
        Platform::MacOs,
        MetaModifier::Command,
    );
    rows.push(row(
        command,
        TOOLCHAIN_PICKER,
        "ctrl-c n",
        Expect::Only("toolchain::AddToolchain"),
    ));
    rows.push(row(command, WORKSPACE, "ctrl-c n", Expect::PendingAlone));
    rows.push(row(
        command,
        WORKSPACE,
        "ctrl-c n n",
        Expect::First("notes::New"),
    ));
    // Under Option as Meta the picker has no such row, so `ctrl-c n` is the notes prefix there too.
    let option = profile(BaseKeymap::Emacs, false, Platform::MacOs, MetaModifier::Alt);
    rows.push(row(
        option,
        TOOLCHAIN_PICKER,
        "ctrl-c n",
        Expect::PendingAlone,
    ));
    rows
}

/// The `space` rows of the helix block, each asked of the profile with and without the notes rows,
/// and expected to resolve the way it does without them.
fn helix_rows(macos: bool, cx: &TestAppContext) -> Vec<Row> {
    let platform = if macos {
        Platform::MacOs
    } else {
        Platform::Linux
    };
    let bindings = cx.update(|cx| {
        settings::profile_key_bindings(BaseKeymap::Vim, true, macos, MetaModifier::Alt, cx)
    });
    let without = Keymap::new(
        bindings
            .iter()
            .filter(|binding| !binding.action().name().starts_with("notes::"))
            .cloned()
            .collect(),
    );
    let with_notes = profile(BaseKeymap::Vim, true, platform, MetaModifier::Alt);
    let without_notes = Load::ProfileWithout {
        base: BaseKeymap::Vim,
        vim: true,
        platform,
        meta: MetaModifier::Alt,
        without: "notes::",
    };
    let mut rows = Vec::new();
    for binding in &bindings {
        let keys = harness::keys_of(binding);
        if !(harness::context_of(binding).contains("helix_normal")
            && keys.len() >= 2
            && keys[0] == "space"
            && !binding.action().name().starts_with("notes::"))
        {
            continue;
        }
        let input = leak(keys.join(" "));
        let (names, pending) = harness::resolve(&without, input, HELIX_NORMAL);
        let expect = match (names.first().copied(), pending) {
            (Some(action), false) => Expect::First(action),
            (Some(action), true) => Expect::FirstAndPending(action),
            (None, true) => Expect::PendingAlone,
            (None, false) => Expect::Unbound,
        };
        rows.push(row(with_notes, HELIX_NORMAL, input, expect));
        rows.push(row(without_notes, HELIX_NORMAL, input, expect));
    }
    rows
}

#[gpui::test]
fn the_notes_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows(cx);
    harness::check(cx, "notes_keymap_tests", &rows);
    harness::check_census(cx, "notes_keymap_tests", &rows);
}

#[gpui::test]
fn helix_space_keeps_its_bindings_and_gains_the_notes_chords(cx: &mut TestAppContext) {
    harness::init(cx);
    for macos in [false, true] {
        let load = |cx: &TestAppContext| {
            cx.update(|cx| {
                settings::profile_key_bindings(BaseKeymap::Vim, true, macos, MetaModifier::Alt, cx)
            })
        };
        let bindings = load(cx);
        let helix_rows: Vec<(String, &'static str)> = bindings
            .iter()
            .filter(|binding| {
                let keys = harness::keys_of(binding);
                harness::context_of(binding).contains("helix_normal")
                    && keys.len() >= 2
                    && keys[0] == "space"
                    && !binding.action().name().starts_with("notes::")
            })
            .map(|binding| (harness::keys_of(binding).join(" "), binding.action().name()))
            .collect();
        assert!(
            helix_rows.len() >= 10,
            "macos={macos}: vim.json binds only {} helix `space` rows",
            helix_rows.len()
        );
        // The notes rows change nothing about what the helix rows resolve to; a helix row that
        // another command's leader chord already shadows stays shadowed exactly as before.
        let without_notes = Keymap::new(
            load(cx)
                .into_iter()
                .filter(|binding| !binding.action().name().starts_with("notes::"))
                .collect(),
        );
        let keymap = Keymap::new(bindings);
        for (input, _) in &helix_rows {
            assert_eq!(
                harness::resolve(&keymap, input, HELIX_NORMAL),
                harness::resolve(&without_notes, input, HELIX_NORMAL),
                "macos={macos}: {input}"
            );
        }
        for (input, action) in [
            ("space f", "file_finder::Toggle"),
            ("space b b", "navigation::SwitchBuffer"),
            ("space s", "outline::Toggle"),
            ("space /", "pane::DeploySearch"),
        ] {
            let (names, _) = harness::resolve(&keymap, input, HELIX_NORMAL);
            assert_eq!(
                names.first().copied(),
                Some(action),
                "macos={macos}: {input}"
            );
        }
    }
}

#[gpui::test]
fn the_toolchain_picker_keeps_ctrl_c_n_under_command_as_meta(cx: &mut TestAppContext) {
    harness::init(cx);
    // Under Command as Meta the toolchain picker adds its own `ctrl-c n`, and it wins in the
    // picker even though `ctrl-c n` is now also the prefix of the notes chords elsewhere.
    let keymap = Keymap::new(harness::mac_emacs(MetaModifier::Command, cx));
    assert_eq!(
        harness::resolve(&keymap, "ctrl-c n", TOOLCHAIN_PICKER),
        (vec!["toolchain::AddToolchain"], false)
    );
    // Outside the picker the same keys are the notes prefix.
    let (names, pending) = harness::resolve(&keymap, "ctrl-c n", WORKSPACE);
    assert!(names.is_empty() && pending, "{names:?} pending={pending}");
    let (names, _) = harness::resolve(&keymap, "ctrl-c n n", WORKSPACE);
    assert_eq!(names.first().copied(), Some("notes::New"));
    // Under Option as Meta the picker has no such row, so `ctrl-c n` is the notes prefix there too.
    let option = Keymap::new(harness::mac_emacs(MetaModifier::Alt, cx));
    let (names, pending) = harness::resolve(&option, "ctrl-c n", TOOLCHAIN_PICKER);
    assert!(names.is_empty() && pending, "{names:?} pending={pending}");
}

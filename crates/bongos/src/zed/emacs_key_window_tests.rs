//! Switching the Emacs base keymap on and off through the settings, as `load_default_keymap` binds
//! it, with the cursor shape that goes with it. These need the app's keymap loader. The keymap
//! queries of the shipped Emacs keymaps are the `emacs` table of `bongos_keymap_tests`.

use gpui::{KeyBinding, Keymap, Keystroke};

/// A platform's default keymap, its Emacs base keymap and its specific overrides.
struct Platform {
    default: &'static str,
    emacs: &'static str,
    overrides: &'static str,
}

const LINUX: Platform = Platform {
    default: "keymaps/default-linux.json",
    emacs: "keymaps/linux/emacs.json",
    overrides: "keymaps/specific-overrides.json",
};

const EDITOR: [&str; 3] = ["Workspace", "Pane", "Editor mode=full"];
const PANE: [&str; 2] = ["Workspace", "Pane"];

/// The keymaps in load order, with the sources the app loads them with (`load_default_keymap`).
fn load_all(platform: &Platform, emacs: bool, cx: &gpui::TestAppContext) -> Vec<KeyBinding> {
    cx.update(|cx| {
        let mut paths = vec![(platform.default, settings::KeybindSource::Default)];
        if emacs {
            paths.push((platform.emacs, settings::KeybindSource::Base));
        }
        paths.push((platform.overrides, settings::KeybindSource::Default));
        let mut all = Vec::new();
        for (path, source) in paths {
            all.extend(
                settings::KeymapFile::load_asset(path, Some(source), cx)
                    .unwrap_or_else(|error| panic!("{path}: {error}")),
            );
        }
        all
    })
}

fn stack(contexts: &[&str]) -> Vec<gpui::KeyContext> {
    contexts
        .iter()
        .map(|context| gpui::KeyContext::parse(context).unwrap())
        .collect()
}

fn keys(input: &str) -> Vec<Keystroke> {
    input
        .split(' ')
        .map(|key| Keystroke::parse(key).unwrap())
        .collect()
}

/// The bindings a key resolves to, deepest first, and whether it waits for more keys.
fn bindings(keymap: &Keymap, input: &str, contexts: &[&str]) -> (Vec<KeyBinding>, bool) {
    let (bindings, pending) = keymap.bindings_for_input(&keys(input), &stack(contexts));
    (bindings.into_iter().collect(), pending)
}

/// The names of the actions a key resolves to, deepest first, and whether it waits for more keys.
fn resolve(keymap: &Keymap, input: &str, contexts: &[&str]) -> (Vec<&'static str>, bool) {
    let (bindings, pending) = bindings(keymap, input, contexts);
    (
        bindings
            .iter()
            .map(|binding| binding.action().name())
            .collect(),
        pending,
    )
}

fn first(keymap: &Keymap, input: &str, contexts: &[&str]) -> Option<&'static str> {
    resolve(keymap, input, contexts).0.first().copied()
}

/// The bindings the app loads for the current settings, as `load_default_keymap` binds them.
fn reload_keymap(cx: &mut gpui::TestAppContext) -> Vec<KeyBinding> {
    cx.update(|cx| {
        cx.clear_key_bindings();
        super::load_default_keymap(cx);
        let bindings: Vec<KeyBinding> = cx.key_bindings().borrow().bindings().cloned().collect();
        bindings
    })
}

fn set_base_keymap(cx: &mut gpui::TestAppContext, keymap: settings::BaseKeymapContent) {
    use gpui::BorrowAppContext as _;

    cx.update(|cx| {
        cx.update_global::<settings::SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| settings.base_keymap = Some(keymap));
        });
    });
}

fn cursor_shape(cx: &mut gpui::TestAppContext) -> Option<language::CursorShape> {
    use settings::Settings as _;

    cx.update(|cx| editor::EditorSettings::get_global(cx).cursor_shape)
}

#[gpui::test]
async fn the_default_settings_give_the_emacs_base_and_a_block_cursor(
    cx: &mut gpui::TestAppContext,
) {
    use settings::Settings as _;

    super::tests::init_keymap_test(cx);
    cx.update(|cx| {
        assert_eq!(
            *settings::BaseKeymap::get_global(cx),
            settings::BaseKeymap::Emacs
        );
    });
    assert_eq!(cursor_shape(cx), Some(language::CursorShape::Block));

    // No setting is written, and the keymap has the Emacs keys.
    let keymap = reload_keymap(cx);
    let base = settings::KeybindSource::Base.meta();
    assert!(keymap.iter().any(|binding| binding.meta() == Some(base)));
    let keymap = Keymap::new(keymap);
    #[cfg(not(target_os = "macos"))]
    {
        assert_eq!(
            first(&keymap, "alt-x", &PANE),
            Some("command_palette::Toggle")
        );
        assert_eq!(first(&keymap, "ctrl-k", &EDITOR), Some("emacs::KillLine"));
    }
}

#[gpui::test]
async fn switching_the_base_keymap_off_restores_zeds_keys_and_cursor(
    cx: &mut gpui::TestAppContext,
) {
    super::tests::init_keymap_test(cx);
    #[cfg(not(target_os = "macos"))]
    let default_only = Keymap::new(load_all(&LINUX, false, cx));
    assert_eq!(cursor_shape(cx), Some(language::CursorShape::Block));
    #[cfg(not(target_os = "macos"))]
    assert_eq!(
        first(&Keymap::new(reload_keymap(cx)), "ctrl-k", &EDITOR),
        Some("emacs::KillLine")
    );

    set_base_keymap(cx, settings::BaseKeymapContent::VSCode);
    assert_eq!(cursor_shape(cx), Some(language::CursorShape::Bar));
    let keymap = reload_keymap(cx);
    assert!(only_vscode_base_bindings(&keymap));
    let keymap = Keymap::new(keymap);
    #[cfg(not(target_os = "macos"))]
    {
        assert_ne!(first(&keymap, "ctrl-k", &EDITOR), Some("emacs::KillLine"));
        assert_ne!(
            first(&keymap, "alt-x", &PANE),
            Some("command_palette::Toggle")
        );
        assert_eq!(
            resolve(&keymap, "ctrl-k", &EDITOR),
            resolve(&default_only, "ctrl-k", &EDITOR)
        );
    }
}

/// The VS Code base keymap's own rows, its leader rows (`ctrl-k b`, `cmd-k b` on macOS) and its
/// tail rows are the only `Base`-source bindings.
fn only_vscode_base_bindings(keymap: &[KeyBinding]) -> bool {
    let base = settings::KeybindSource::Base.meta();
    let leader: Vec<String> = if cfg!(target_os = "macos") {
        "cmd-k b"
    } else {
        "ctrl-k b"
    }
    .split(' ')
    .map(|key| gpui::Keystroke::parse(key).unwrap().unparse())
    .collect();
    keymap
        .iter()
        .filter(|binding| binding.meta() == Some(base))
        .all(|binding| {
            let keys: Vec<String> = binding
                .keystrokes()
                .iter()
                .map(|key| key.inner().unparse())
                .collect();
            let name = binding.action().name();
            let leader_row = keys.len() > 2
                && keys[..2] == leader
                && (!name.starts_with("emacs::") || name == "emacs::JustOneSpace");
            leader_row
                || matches!(
                    binding.action().name(),
                    "menu::Cancel"
                        | "terminal::SendKeystroke"
                        | "terminal::Clear"
                        | "workspace::ActivatePane"
                        | "recent_projects::ToggleActionsMenu"
                        | "keymap_editor::OpenCreateKeybindingModal"
                        | "help::DescribeMode"
                        | "buffer_list::Open"
                        | "project_search::Quick"
                        | "project_search::QuickRegex"
                        | "project_search::QuickCaseSensitive"
                        | "project_search::QuickWholeWord"
                        | "project_search::QuickInclude"
                        | "project_search::QuickExclude"
                )
        })
}

#[gpui::test]
async fn another_base_keymap_has_no_emacs_binding(cx: &mut gpui::TestAppContext) {
    super::tests::init_keymap_test(cx);
    #[cfg(not(target_os = "macos"))]
    let default_only = Keymap::new(load_all(&LINUX, false, cx));
    // Start from Emacs: the base keymap has bindings, then none remain after the switch.
    set_base_keymap(cx, settings::BaseKeymapContent::Emacs);
    let emacs = reload_keymap(cx);
    let base = settings::KeybindSource::Base.meta();
    assert!(
        emacs.iter().any(|binding| binding.meta() == Some(base)),
        "the Emacs base has no Base-source binding"
    );
    assert!(
        emacs
            .iter()
            .any(|binding| binding.action().name().starts_with("emacs::"))
    );
    set_base_keymap(cx, settings::BaseKeymapContent::VSCode);
    let keymap = reload_keymap(cx);
    assert!(!keymap.is_empty());
    assert!(only_vscode_base_bindings(&keymap));
    // The one `emacs::` binding left is the derived leader row of just-one-space.
    for binding in &keymap {
        let name = binding.action().name();
        let keys: Vec<String> = binding
            .keystrokes()
            .iter()
            .map(|key| key.inner().unparse())
            .collect();
        let leader_just_one_space =
            name == "emacs::JustOneSpace" && keys.len() == 3 && keys[2] == "space";
        assert!(
            !name.starts_with("emacs::") || leader_just_one_space,
            "{name} on {keys:?}"
        );
    }
    #[cfg(not(target_os = "macos"))]
    {
        let keymap = Keymap::new(keymap);
        for input in ["ctrl-k", "ctrl-w"] {
            for contexts in [&EDITOR[..], &PANE[..]] {
                assert_eq!(
                    resolve(&keymap, input, contexts),
                    resolve(&default_only, input, contexts),
                    "{input} in {contexts:?}"
                );
            }
        }
    }
}

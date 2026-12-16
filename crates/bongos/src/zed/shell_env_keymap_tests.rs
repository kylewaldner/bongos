//! `shell environment: show` is in the command palette and has no key under any keymap profile.

use command_palette_hooks::CommandPaletteFilter;
use gpui::TestAppContext;
use settings::KeymapFile;
use zed_actions::shell_environment::Show;

use super::tests::init_keymap_test;

const PROFILES: &[(&str, &[&str])] = &[
    (
        "emacs",
        &["keymaps/default-linux.json", "keymaps/linux/emacs.json"],
    ),
    (
        "emacs (macOS)",
        &["keymaps/default-macos.json", "keymaps/macos/emacs.json"],
    ),
    ("vim", &["keymaps/default-linux.json", "keymaps/vim.json"]),
    (
        "vscode",
        &[
            "keymaps/default-linux.json",
            "keymaps/linux/vscode.json",
            "keymaps/linux/vscode-tail.json",
        ],
    ),
];

#[gpui::test]
async fn shell_environment_show_is_in_the_palette_and_unbound(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        bongos_shell_env_ui::init(cx);
    });

    let hidden = cx.update(|cx| {
        CommandPaletteFilter::try_global(cx)
            .expect("the palette filter exists")
            .is_hidden(&Show)
    });
    assert!(!hidden, "shell environment: show is in the palette");
    let registered = cx.update(|cx| {
        cx.all_action_names()
            .iter()
            .any(|name| *name == "shell_environment::Show")
    });
    assert!(registered, "shell_environment::Show is registered");

    for (profile, paths) in PROFILES {
        for path in *paths {
            let bindings = cx.update(|cx| {
                KeymapFile::load_asset(path, None, cx)
                    .unwrap_or_else(|error| panic!("{path}: {error}"))
            });
            for binding in &bindings {
                let name = binding.action().name();
                assert!(
                    !name.starts_with("shell_environment::"),
                    "{profile}: {name} is bound in {path}"
                );
            }
        }
    }
}

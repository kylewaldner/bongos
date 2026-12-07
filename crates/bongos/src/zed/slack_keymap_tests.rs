//! The `slack` actions are in the command palette and have no key under any keymap profile.

use command_palette_hooks::CommandPaletteFilter;
use gpui::TestAppContext;
use settings::KeymapFile;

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
    (
        "vim",
        &["keymaps/default-linux.json", "keymaps/vim.json"],
    ),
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
async fn every_slack_action_is_in_the_palette_and_unbound(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        bongos_slack::init(cx);
        bongos_slack::init_palette(cx);
    });

    let names: Vec<&'static str> = cx.update(|cx| {
        cx.all_action_names()
            .iter()
            .copied()
            .filter(|name| name.starts_with("slack::"))
            .collect()
    });
    assert_eq!(
        names.len(),
        bongos_slack::action_types().len(),
        "every slack action is registered: {names:?}"
    );

    for name in &names {
        let hidden = cx.update(|cx| {
            let action = cx.build_action(name, None).unwrap();
            CommandPaletteFilter::try_global(cx)
                .expect("the palette filter exists")
                .is_hidden(&*action)
        });
        assert!(!hidden, "{name} is in the palette");
    }

    for (profile, paths) in PROFILES {
        for path in *paths {
            let bindings = cx.update(|cx| {
                KeymapFile::load_asset(path, None, cx)
                    .unwrap_or_else(|error| panic!("{path}: {error}"))
            });
            for binding in &bindings {
                let name = binding.action().name();
                assert!(
                    !name.starts_with("slack::"),
                    "{profile}: {name} is bound in {path}"
                );
            }
        }
    }
}

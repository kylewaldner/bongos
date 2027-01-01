//! Every `isearch::` action is listed in Settings > Keymap and bound by the Emacs keymaps.

use gpui::{KeyBinding, TestAppContext};
use settings::{KeybindSource, KeymapFile};

use super::tests::init_keymap_test;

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
const MACOS: Platform = Platform {
    default: "keymaps/default-macos.json",
    emacs: "keymaps/macos/emacs.json",
    overrides: "keymaps/specific-overrides-macos.json",
};

/// The keymaps in load order, with the sources the app loads them with (`load_default_keymap`).
fn load_all(platform: &Platform, emacs: bool, cx: &TestAppContext) -> Vec<KeyBinding> {
    cx.update(|cx| {
        let mut paths = vec![(platform.default, KeybindSource::Default)];
        if emacs {
            paths.push((platform.emacs, KeybindSource::Base));
        }
        paths.push((platform.overrides, KeybindSource::Default));
        let mut all = Vec::new();
        for (path, source) in paths {
            all.extend(
                KeymapFile::load_asset(path, Some(source), cx)
                    .unwrap_or_else(|error| panic!("{path}: {error}")),
            );
        }
        all
    })
}

#[gpui::test]
async fn every_isearch_action_is_listed_and_bound(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    // Settings > Keymap lists `all_action_names`, bound or not.
    let listed: Vec<&str> = cx.update(|cx| {
        cx.all_action_names()
            .iter()
            .copied()
            .filter(|name| name.starts_with("isearch::"))
            .collect()
    });
    assert_eq!(listed.len(), super::bongos_tests::ISEARCH_ACTIONS.len());
    for platform in [LINUX, MACOS] {
        let bound: Vec<&str> = load_all(&platform, true, cx)
            .iter()
            .map(|binding| binding.action().name())
            .collect();
        for (action, _) in super::bongos_tests::ISEARCH_ACTIONS {
            assert!(listed.contains(&action), "{action} is not listed");
            assert!(bound.contains(&action), "{}: {action}", platform.emacs);
        }
    }
}

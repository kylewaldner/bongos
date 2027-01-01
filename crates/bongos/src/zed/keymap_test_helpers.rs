//! Helpers the keymap tests share: loading a profile's bindings and reading them as rows.

use gpui::{KeyBinding, TestAppContext};
use settings::{BaseKeymap, MetaModifier};

use super::keybinding_profile_tests::{context_of, keys_of};

pub(super) fn load(
    base: BaseKeymap,
    macos: bool,
    meta: MetaModifier,
    cx: &TestAppContext,
) -> Vec<KeyBinding> {
    cx.update(|cx| super::profile_key_bindings(base, false, macos, meta, cx))
}

pub(super) fn mac_emacs(meta: MetaModifier, cx: &TestAppContext) -> Vec<KeyBinding> {
    load(BaseKeymap::Emacs, true, meta, cx)
}

/// A binding as `(context, keys, action)`.
pub(super) fn row(binding: &KeyBinding) -> (String, String, String) {
    (
        context_of(binding),
        keys_of(binding).join(" "),
        binding.action().name().to_string(),
    )
}

pub(super) fn rows(bindings: &[KeyBinding]) -> Vec<(String, String, String)> {
    bindings.iter().map(row).collect()
}

pub(super) fn normalize_keys(keys: &str) -> String {
    keys.split(' ')
        .map(|keystroke| gpui::Keystroke::parse(keystroke).unwrap().unparse())
        .collect::<Vec<_>>()
        .join(" ")
}

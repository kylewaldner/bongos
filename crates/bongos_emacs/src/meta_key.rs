//! `emacs: toggle meta key`: writes the other value of `emacs.macos_meta_key` to the user
//! settings file. Only macOS has the choice, so the other platforms hide the command from the
//! palette.

use std::any::TypeId;
use std::sync::Arc;

use command_palette_hooks::CommandPaletteFilter;
use fs::Fs;
use gpui::App;
use settings::{MacMetaKey, MacMetaKeyContent, Settings as _, update_settings_file};
use workspace::AppState;

use crate::actions::ToggleMetaKey;

/// The other choice than `current`.
fn other(current: MacMetaKeyContent) -> MacMetaKeyContent {
    match current {
        MacMetaKeyContent::Option => MacMetaKeyContent::Command,
        MacMetaKeyContent::Command => MacMetaKeyContent::Option,
    }
}

/// Writes the other choice than the one in effect to the user settings file. A choice the file
/// does not state is the one the settings resolve to (Command by default).
pub(crate) fn toggle_meta_key(fs: Arc<dyn Fs>, cx: &App) {
    update_settings_file(fs, cx, |content, cx| {
        let emacs = content.emacs.get_or_insert_default();
        let current = emacs
            .macos_meta_key
            .unwrap_or(match MacMetaKey::get_global(cx) {
                MacMetaKey::Command => MacMetaKeyContent::Command,
                MacMetaKey::Option => MacMetaKeyContent::Option,
            });
        emacs.macos_meta_key = Some(other(current));
    });
}

pub(crate) fn init(cx: &mut App) {
    cx.on_action(|_: &ToggleMetaKey, cx| {
        if let Some(app_state) = AppState::try_global(cx) {
            toggle_meta_key(app_state.fs.clone(), cx);
        }
    });
}

/// The action types hidden from the palette off macOS.
fn action_types() -> Vec<TypeId> {
    vec![TypeId::of::<ToggleMetaKey>()]
}

/// Shows the command in the palette on macOS and hides it elsewhere. Needs
/// `command_palette_hooks::init` to have run.
pub fn sync_palette(macos: bool, cx: &mut App) {
    let types = action_types();
    CommandPaletteFilter::update_global(cx, |filter, _| {
        if macos {
            filter.show_action_types(&types);
        } else {
            filter.hide_action_types(&types);
        }
    });
}

/// Hides `emacs: toggle meta key` from the palette unless this is macOS. Call after
/// `command_palette_hooks::init`.
pub fn init_palette(cx: &mut App) {
    sync_palette(cfg!(target_os = "macos"), cx);
}

//! The settings editor actions, hidden from the command palette while `settings_editor.enabled`
//! is false, and their handlers. While it is false each handler only says that the editor is off.
//! While it is true `settings: open editor` opens or focuses the editor; save, apply and revert
//! do nothing else yet.

use std::any::TypeId;

use command_palette_hooks::CommandPaletteFilter;
#[cfg(test)]
use gpui::Global;
use gpui::{App, Context};
use settings::{Settings as _, SettingsStore};
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

use crate::SettingsEditorSettings;

/// The toast a handler shows while `settings_editor.enabled` is false.
pub const OFF_MESSAGE: &str = "The settings editor is off (settings_editor.enabled)";

/// The names of the actions this crate gates, for tests and docs.
pub const ENABLED_ACTIONS: [&str; 4] = [
    "settings::OpenEditor",
    "settings::Save",
    "settings::Apply",
    "settings::Revert",
];

/// A toast of the settings editor actions.
pub struct SettingsEditorToast;

/// The message of the last toast of the settings editor actions, for tests.
#[cfg(test)]
pub(crate) struct LastToast(pub String);

#[cfg(test)]
impl Global for LastToast {}

/// Every gated action, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    vec![
        TypeId::of::<zed_actions::settings::OpenEditor>(),
        TypeId::of::<zed_actions::settings::Save>(),
        TypeId::of::<zed_actions::settings::Apply>(),
        TypeId::of::<zed_actions::settings::Revert>(),
    ]
}

pub(crate) fn init(cx: &mut App) {
    sync_palette(cx);
    cx.observe_global::<SettingsStore>(sync_palette).detach();
    cx.observe_new(|workspace: &mut Workspace, _, _| register(workspace))
        .detach();
}

fn sync_palette(cx: &mut App) {
    let enabled = SettingsEditorSettings::get_global(cx).enabled;
    let types = action_types();
    CommandPaletteFilter::update_global(cx, |filter, _| {
        if enabled {
            filter.show_action_types(&types);
        } else {
            filter.hide_action_types(&types);
        }
    });
}

pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(
        |workspace, _: &zed_actions::settings::OpenEditor, window, cx| {
            if say_off(workspace, cx) {
                return;
            }
            crate::view::open_or_focus(workspace, window, cx);
        },
    );
    workspace.register_action(|workspace, _: &zed_actions::settings::Save, _, cx| {
        say_off(workspace, cx);
    });
    workspace.register_action(|workspace, _: &zed_actions::settings::Apply, _, cx| {
        say_off(workspace, cx);
    });
    workspace.register_action(|workspace, _: &zed_actions::settings::Revert, _, cx| {
        say_off(workspace, cx);
    });
}

/// Shows the off toast and returns true while `settings_editor.enabled` is false.
fn say_off(workspace: &mut Workspace, cx: &mut Context<Workspace>) -> bool {
    if SettingsEditorSettings::get_global(cx).enabled {
        return false;
    }
    #[cfg(test)]
    cx.set_global(LastToast(OFF_MESSAGE.to_string()));
    workspace.show_toast(
        Toast::new(NotificationId::unique::<SettingsEditorToast>(), OFF_MESSAGE),
        cx,
    );
    true
}

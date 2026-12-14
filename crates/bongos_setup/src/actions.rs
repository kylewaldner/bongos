//! The setup actions, hidden from the command palette while `setup.enabled` is false, and their
//! handlers. While it is false each handler only says that setup is off. While it is true
//! `setup: run first run setup` opens the setup flow and `settings: open general` opens or
//! focuses the settings editor at its General section, whatever `settings_editor.enabled` says.

use std::any::TypeId;

use command_palette_hooks::CommandPaletteFilter;
#[cfg(test)]
use gpui::Global;
use gpui::{App, Context, actions};
use settings::{Settings as _, SettingsStore};
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

use crate::SetupSettings;

/// The `setup` actions.
pub mod setup {
    use super::actions;

    actions!(
        setup,
        [
            /// Runs the first-run setup.
            RunFirstRunSetup
        ]
    );
}

/// The section of the settings editor `settings: open general` scrolls to.
pub const GENERAL_SECTION: &str = "General";

/// The toast a handler shows while `setup.enabled` is false.
pub const OFF_MESSAGE: &str = "First-run setup is off (setup.enabled)";

/// The names of the actions this crate gates, for tests and docs.
pub const ENABLED_ACTIONS: [&str; 2] = ["setup::RunFirstRunSetup", "settings::OpenGeneral"];

/// A toast of the setup actions.
pub struct SetupToast;

/// The message of the last toast of the setup actions, for tests.
#[cfg(test)]
pub(crate) struct LastToast(pub String);

#[cfg(test)]
impl Global for LastToast {}

/// Every gated action, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    vec![
        TypeId::of::<setup::RunFirstRunSetup>(),
        TypeId::of::<zed_actions::settings::OpenGeneral>(),
    ]
}

pub(crate) fn init(cx: &mut App) {
    sync_palette(cx);
    cx.observe_global::<SettingsStore>(sync_palette).detach();
    cx.observe_new(|workspace: &mut Workspace, _, _| register(workspace))
        .detach();
}

fn sync_palette(cx: &mut App) {
    let enabled = SetupSettings::get_global(cx).enabled;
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
    workspace.register_action(|workspace, _: &setup::RunFirstRunSetup, window, cx| {
        if say_off(workspace, cx) {
            return;
        }
        crate::flow::show(workspace, window, cx);
    });
    workspace.register_action(
        |workspace, _: &zed_actions::settings::OpenGeneral, window, cx| {
            if say_off(workspace, cx) {
                return;
            }
            crate::repository_notes::refresh(cx);
            bongos_settings_editor::open_section(workspace, GENERAL_SECTION, window, cx);
        },
    );
}

/// Shows the off toast and returns true while `setup.enabled` is false.
fn say_off(workspace: &mut Workspace, cx: &mut Context<Workspace>) -> bool {
    if SetupSettings::get_global(cx).enabled {
        return false;
    }
    #[cfg(test)]
    cx.set_global(LastToast(OFF_MESSAGE.to_string()));
    workspace.show_toast(
        Toast::new(NotificationId::unique::<SetupToast>(), OFF_MESSAGE),
        cx,
    );
    true
}

//! The setup actions, hidden from the command palette while `setup.enabled` is false, and their
//! handlers. While it is false each handler only says that setup is off. While it is true
//! `setup: run first run setup` opens the setup flow and `settings: open general` opens or
//! focuses the settings editor at its General section, whatever `settings_editor.enabled` says.

use std::any::TypeId;

use command_palette_hooks::{FeatureGate, register_gated_action};
#[cfg(test)]
use gpui::Global;
use gpui::{App, Context, Window, actions};
use settings::Settings as _;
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
    cx.observe_new(|workspace: &mut Workspace, _, _| register(workspace))
        .detach();
    init_palette(cx);
}

/// The palette gate of the setup actions: shown while `setup.enabled` is true.
fn palette_gate() -> FeatureGate {
    FeatureGate::new("setup", action_types(), setup_enabled)
}

/// Hides the setup actions from the command palette while `setup.enabled` is false and shows them
/// while it is true.
pub(crate) fn init_palette(cx: &mut App) {
    palette_gate().install(cx);
}

fn setup_enabled(cx: &App) -> bool {
    SetupSettings::get_global(cx).enabled
}

pub(crate) fn register(workspace: &mut Workspace) {
    register_gated_action::<setup::RunFirstRunSetup>(
        workspace,
        setup_enabled,
        show_off_toast,
        |workspace, _, window, cx| crate::flow::show(workspace, window, cx),
    );
    register_gated_action::<zed_actions::settings::OpenGeneral>(
        workspace,
        setup_enabled,
        show_off_toast,
        |workspace, _, window, cx| {
            crate::repository_notes::refresh(cx);
            bongos_settings_editor::open_section(workspace, GENERAL_SECTION, window, cx);
        },
    );
}

/// Shows the off toast while `setup.enabled` is false.
fn show_off_toast(workspace: &mut Workspace, _: &mut Window, cx: &mut Context<Workspace>) {
    #[cfg(test)]
    cx.set_global(LastToast(OFF_MESSAGE.to_string()));
    workspace.show_toast(
        Toast::new(NotificationId::unique::<SetupToast>(), OFF_MESSAGE),
        cx,
    );
}

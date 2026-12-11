//! The setup actions, hidden from the command palette while `setup.enabled` is false, and their
//! handlers. While it is false each handler only says that setup is off. While it is true
<<<<<<< HEAD
//! `setup: run first run setup` opens a placeholder tab in the active pane and
//! `settings: open general` opens or focuses the General settings page.
=======
//! `RunFirstRunSetup` opens the setup flow and the general settings action opens a placeholder tab
//! in the active pane.
>>>>>>> origin/topic/43-first-run-setup

use std::any::TypeId;

use command_palette_hooks::CommandPaletteFilter;
#[cfg(test)]
use gpui::Global;
use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Window, actions,
};
use settings::{Settings as _, SettingsStore};
use ui::{Color, Label, LabelCommon as _, prelude::*};
use workspace::item::Item;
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
<<<<<<< HEAD
            crate::general::open_or_focus(workspace, window, cx);
=======
            let pane = workspace.active_pane().clone();
            let page = cx.new(|cx| SetupPage::new("General settings", cx));
            workspace.add_item(pane, Box::new(page), None, true, true, window, cx);
>>>>>>> origin/topic/43-first-run-setup
        },
    );
}

<<<<<<< HEAD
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

fn open_or_say_off(
    workspace: &mut Workspace,
    title: &'static str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if say_off(workspace, cx) {
        return;
=======
/// Whether setup is off, in which case a toast says so.
fn say_off(workspace: &mut Workspace, cx: &mut Context<Workspace>) -> bool {
    if SetupSettings::get_global(cx).enabled {
        return false;
>>>>>>> origin/topic/43-first-run-setup
    }
    #[cfg(test)]
    cx.set_global(LastToast(OFF_MESSAGE.to_string()));
    workspace.show_toast(
        Toast::new(NotificationId::unique::<SetupToast>(), OFF_MESSAGE),
        cx,
    );
    true
}

/// The placeholder tab of the general settings action.
pub struct SetupPage {
    title: &'static str,
    focus_handle: FocusHandle,
}

impl SetupPage {
    fn new(title: &'static str, cx: &mut Context<Self>) -> Self {
        Self {
            title,
            focus_handle: cx.focus_handle(),
        }
    }

    /// The title of the tab.
    pub fn title(&self) -> &'static str {
        self.title
    }
}

impl EventEmitter<()> for SetupPage {}

impl Focusable for SetupPage {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SetupPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        v_flex()
            .track_focus(&self.focus_handle)
            .size_full()
            .p_4()
            .gap_2()
            .bg(colors.editor_background)
            .child(Label::new(self.title))
            .child(Label::new("Not finished yet").color(Color::Muted))
    }
}

impl Item for SetupPage {
    type Event = ();

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        self.title.into()
    }
}

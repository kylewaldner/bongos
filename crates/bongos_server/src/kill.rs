//! Killing a buffer: [`Kill`] is `buffer::KillBuffer`, so there is one kill path.

use command_palette_hooks::CommandPaletteFilter;
use gpui::{App, Window, actions};
use settings::{Settings as _, SettingsStore};
use workspace::Workspace;

use crate::ServerSettings;

actions!(
    buffer,
    [
        /// Kills the active buffer: closes it in every window and lets the session stop holding
        /// it, after asking whether to save or discard its unsaved changes when it has some.
        Kill,
    ]
);

pub(crate) fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|_, _: &Kill, window, cx| kill(window, cx));
    })
    .detach();
    sync_palette(cx);
    cx.observe_global::<SettingsStore>(sync_palette).detach();
}

/// Shows [`Kill`] in the command palette only while the server is on.
fn sync_palette(cx: &mut App) {
    let enabled = ServerSettings::get_global(cx).enabled;
    let types = [std::any::TypeId::of::<Kill>()];
    CommandPaletteFilter::update_global(cx, |filter, _| {
        if enabled {
            filter.show_action_types(&types);
        } else {
            filter.hide_action_types(&types);
        }
    });
}

fn kill(window: &mut Window, cx: &mut App) {
    window.dispatch_action(Box::new(bongos_buffers::actions::KillBuffer), cx);
}

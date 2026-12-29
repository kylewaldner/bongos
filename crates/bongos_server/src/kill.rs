//! Killing a buffer: [`Kill`] is `buffer::KillBuffer`, so there is one kill path.

use command_palette_hooks::FeatureGate;
use gpui::{App, Window, actions};
use settings::Settings as _;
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
    palette_gate().install(cx);
}

/// Shows [`Kill`] in the command palette only while the server is on.
pub(crate) fn palette_gate() -> FeatureGate {
    FeatureGate::new(
        "server.enabled:kill",
        vec![std::any::TypeId::of::<Kill>()],
        |cx| ServerSettings::get_global(cx).enabled,
    )
}

fn kill(window: &mut Window, cx: &mut App) {
    window.dispatch_action(Box::new(bongos_buffers::actions::KillBuffer), cx);
}

//! Modes in the window: the mode indicator of the status bar and `help: describe mode`, which
//! writes the modes of the active buffer and their key bindings to the `*Help*` buffer.
//!
//! Both are hidden while `buffers.enabled` is false. `help: describe mode` has no key binding.

mod describe;
mod help_view;
mod indicator;

#[cfg(test)]
mod modes_tests;

pub use describe::{Described, describe_text};
pub use help_view::{HELP_BUFFER_NAME, HELP_MODE, HelpView, help_view_of};
pub use indicator::ModeIndicator;

use bongos_buffers_core::{
    live,
    modes::{Mode, ModeKind, ModeRegistry},
};
use gpui::{App, Window, actions};
use workspace::Workspace;

actions!(
    help,
    [
        /// Describes the major and minor modes of the active buffer and lists their key
        /// bindings and the buffer and window commands.
        DescribeMode
    ]
);

/// What the echo area says while `buffers.enabled` is false.
pub const OFF_MESSAGE: &str = "Describe mode needs buffers.enabled";

/// Registers `help: describe mode` in every workspace.
pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &DescribeMode, window, cx| {
            if !live::enabled(cx) {
                help_view::echo(workspace, OFF_MESSAGE, cx);
                return;
            }
            // The text is read now, while focus is where the action started.
            let text = describe_active(workspace, window, cx);
            let workspace = cx.entity();
            // Showing a buffer updates the workspace, so it waits for this update to end.
            window.defer(cx, move |window, cx| {
                help_view::show_help(&workspace, &text, window, cx);
            });
        });
    })
    .detach();
}

/// Runs `help: describe mode` for `workspace`: refreshes the one `*Help*` buffer and shows it in
/// the active pane.
pub fn describe_mode(workspace: &gpui::Entity<Workspace>, window: &mut Window, cx: &mut App) {
    let text = workspace.update(cx, |workspace, cx| describe_active(workspace, window, cx));
    help_view::show_help(workspace, &text, window, cx);
}

fn describe_active(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut gpui::Context<Workspace>,
) -> String {
    let (major, minors) = match workspace.active_item(cx) {
        Some(item) => (item.major_mode(cx), item.minor_modes(cx)),
        None => (
            bongos_buffers_model::ModeName::new("fundamental-mode"),
            Vec::new(),
        ),
    };
    let registered = |name: &bongos_buffers_model::ModeName, kind: ModeKind| {
        cx.try_global::<ModeRegistry>()
            .and_then(|registry| registry.get(name).cloned())
            .unwrap_or_else(|| Mode::new(name.clone(), kind, ""))
    };
    let major = registered(&major, ModeKind::Major);
    let minors: Vec<Mode> = minors
        .iter()
        .map(|name| registered(name, ModeKind::Minor))
        .collect();
    let stack = window.context_stack();
    let keymap = cx.key_bindings();
    let keymap = keymap.borrow();
    describe_text(&Described { major, minors }, &keymap, &stack)
}

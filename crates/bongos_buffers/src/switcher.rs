//! Scratch buffers in the buffer switcher: the switcher lists them from the live buffer registry
//! like any buffer, and a typed name that matches no row makes a scratch buffer of that name.

use bongos_buffers_core::live;
use gpui::App;

use crate::commands::open_named_scratch;

/// Lets the switcher make a scratch buffer of a typed name that matches no row. The handler
/// does nothing but echo while `scratch_buffers.enabled` is false.
pub(crate) fn init(cx: &mut App) {
    live::set_create_handler(
        |name, pane, workspace, window, cx| open_named_scratch(workspace, name, pane, window, cx),
        cx,
    );
}

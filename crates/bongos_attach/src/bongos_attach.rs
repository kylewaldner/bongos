//! The in-app side of agent attach. This shell does nothing yet.

use bongos_attach_model::AttachMode;

/// Starts agent attach for the app. Does nothing yet.
pub fn init(cx: &mut gpui::App, mode: AttachMode) {
    let _ = (cx, mode);
}

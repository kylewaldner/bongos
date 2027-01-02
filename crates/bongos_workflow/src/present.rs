pub mod documents_view;
pub mod gates;
pub mod run_view;
pub mod runs_panel;
pub mod status_item;
pub mod summary;

/// Installs what an engine built later gets from the presentation side: the `workflows` needs-you
/// source and the event observer ([`gates::register`]), called right after the engine is set up.
pub(crate) fn register(cx: &mut gpui::App) {
    cx.set_global(crate::view_hooks::EngineSetup(gates::register));
}

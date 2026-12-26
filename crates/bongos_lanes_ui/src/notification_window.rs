use gpui::App;

/// The window a notification opens its target in: the active one, else the first.
pub(crate) fn notification_window(
    cx: &App,
) -> Option<gpui::WindowHandle<workspace::MultiWorkspace>> {
    cx.active_window()
        .and_then(|window| window.downcast::<workspace::MultiWorkspace>())
        .or_else(|| {
            cx.windows()
                .into_iter()
                .find_map(|window| window.downcast::<workspace::MultiWorkspace>())
        })
}

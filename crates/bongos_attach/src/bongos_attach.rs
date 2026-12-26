//! The in-app side of agent attach: the attach server, started only in an app started with attach.

#[cfg(unix)]
pub mod commands;
#[cfg(unix)]
pub mod describe;
#[cfg(unix)]
pub mod indicator;
#[cfg(unix)]
pub mod input;
#[cfg(unix)]
pub mod screenshot;
#[cfg(unix)]
pub mod server;
#[cfg(unix)]
pub mod settle;

use bongos_attach_model::AttachMode;

#[cfg(unix)]
pub use server::{AttachEvent, AttachOptions, AttachServer, AttachState, ToolHandler, ToolOutcome};

/// Starts agent attach for the app: with [`AttachMode::On`], the attach server listens; otherwise
/// nothing is created. Elsewhere than on Unix this does nothing.
pub fn init(cx: &mut gpui::App, mode: AttachMode) {
    #[cfg(unix)]
    {
        init_with(cx, mode, AttachOptions::from_env);
        commands::register_everywhere(cx);
    }
    #[cfg(not(unix))]
    let _ = (cx, mode);
}

/// [`init`] with the options `options` builds, read only when the mode is on.
#[cfg(unix)]
fn init_with(cx: &mut gpui::App, mode: AttachMode, options: impl FnOnce() -> AttachOptions) {
    if mode == AttachMode::On {
        let server = AttachServer::install(options(), cx);
        server.update(cx, |server, _| {
            input::register(server);
            describe::register(server);
            screenshot::register(server);
            settle::register(server);
        });
        indicator::install(&server, cx);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::server::tests::{short_temp, test_options};
    use gpui::TestAppContext;

    #[gpui::test]
    fn attach_off_creates_no_server_and_no_socket(cx: &mut TestAppContext) {
        let (_temp, base) = short_temp();
        cx.update(|cx| init_with(cx, AttachMode::Off, || test_options(&base, 4101)));
        cx.update(|cx| assert!(AttachServer::global(cx).is_none()));
        assert!(!base.join("data").exists());

        cx.executor().allow_parking();
        cx.update(|cx| init_with(cx, AttachMode::On, || test_options(&base, 4101)));
        let server = cx.update(|cx| AttachServer::global(cx)).unwrap();
        let socket = server.read_with(cx, |server, _| server.socket_path().map(ToOwned::to_owned));
        assert!(socket.unwrap().exists());
        server.update(cx, |server, cx| server.detach(cx));
    }
}

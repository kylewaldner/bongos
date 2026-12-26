//! The indicator and the detach behavior it follows, against real sockets.

use std::fs;
use std::path::Path;

use bongos_mcp_ui::status::McpSlotCompanion;
use gpui::TestAppContext;

use super::*;
use crate::server::tests::{
    Client, Env, OWN, names, off_thread, run_dir, short_temp, test_options,
};

fn shown(cx: &mut TestAppContext) -> Option<String> {
    cx.run_until_parked();
    cx.read(|cx| McpSlotCompanion::text(cx))
        .map(|text| text.to_string())
}

#[test]
fn the_text_names_the_state() {
    assert_eq!(indicator_text(true, 0).as_deref(), Some("attach ready"));
    assert_eq!(
        indicator_text(true, 1).as_deref(),
        Some("agent attached (1)")
    );
    assert_eq!(
        indicator_text(true, 2).as_deref(),
        Some("agent attached (2)")
    );
    assert_eq!(indicator_text(false, 0), None);
    assert_eq!(indicator_text(false, 3), None);
}

#[gpui::test]
async fn the_indicator_follows_connects_disconnects_and_detach(cx: &mut TestAppContext) {
    let (_temp, base) = short_temp();
    let env = Env::start(cx, test_options(&base, OWN));
    cx.update(|cx| install(&env.server, cx));
    // First use: no agent ever connected.
    assert_eq!(shown(cx).as_deref(), Some("attach ready"));

    let (socket, token) = (env.socket(cx), env.token(cx));
    let mut clients = off_thread(move || {
        (0..2)
            .map(|_| Client::connect(&socket, &token).unwrap())
            .collect::<Vec<_>>()
    })
    .await;
    env.connections_become(cx, 2).await;
    assert_eq!(shown(cx).as_deref(), Some("agent attached (2)"));

    drop(clients.pop());
    env.connections_become(cx, 1).await;
    assert_eq!(shown(cx).as_deref(), Some("agent attached (1)"));
    drop(clients.pop());
    env.connections_become(cx, 0).await;
    assert_eq!(shown(cx).as_deref(), Some("attach ready"));

    env.server.update(cx, |server, cx| server.detach(cx));
    // The detach emits its events through the effect queue; run them before reading the text.
    cx.run_until_parked();
    assert_eq!(shown(cx), None);
}

#[gpui::test]
async fn detach_closes_connections_and_revokes_the_token(cx: &mut TestAppContext) {
    let (_temp, base) = short_temp();
    let env = Env::start(cx, test_options(&base, OWN));
    cx.update(|cx| install(&env.server, cx));
    let (socket, token_file, token) = (env.socket(cx), env.token_file(cx), env.token(cx));
    let mut client = off_thread({
        let (socket, token) = (socket.clone(), token.clone());
        move || Client::connect(&socket, &token).unwrap()
    })
    .await;
    env.connections_become(cx, 1).await;

    env.server.update(cx, |server, cx| server.detach(cx));
    assert!(!token_file.exists() && !socket.exists());
    assert_eq!(env.connections(cx), 0);
    assert_eq!(shown(cx), None);
    // The connection is closed and the token opens nothing.
    let (answer, reconnect) = off_thread(move || {
        client.send_call(1, "attach_windows", serde_json::json!({}));
        (client.receive(), Client::connect(&socket, &token).err())
    })
    .await;
    assert!(answer.is_none(), "{answer:?}");
    assert!(reconnect.is_some());
    // Nothing is left in the data directory, not even a marker.
    assert_eq!(names(&run_dir(&base)), Vec::<String>::new());
    assert_eq!(names(&base.join("data")), ["run"]);
}

#[test]
fn unlinking_removes_the_token_before_the_socket() {
    let (socket, token) = (Path::new("/x/attach.sock"), Path::new("/x/attach.token"));
    let mut order = Vec::new();
    crate::server::unlink_files(socket, token, &mut |path| order.push(path.to_path_buf()));
    assert_eq!(order, [token, socket]);
}

#[gpui::test]
async fn detach_with_the_socket_already_gone_is_not_an_error(cx: &mut TestAppContext) {
    let (_temp, base) = short_temp();
    let env = Env::start(cx, test_options(&base, OWN));
    let (socket, token_file) = (env.socket(cx), env.token_file(cx));
    fs::remove_file(&socket).unwrap();
    env.server.update(cx, |server, cx| server.detach(cx));
    assert_eq!(env.state(cx), AttachState::Detached);
    assert!(!token_file.exists());
    // A second detach, with both files gone, is fine too.
    env.server.update(cx, |server, cx| server.detach(cx));
    assert_eq!(names(&run_dir(&base)), Vec::<String>::new());
}

#[gpui::test]
async fn a_connect_racing_detach_is_never_left_counted(cx: &mut TestAppContext) {
    let (_temp, base) = short_temp();
    let env = Env::start(cx, test_options(&base, OWN));
    cx.update(|cx| install(&env.server, cx));
    let (socket, token) = (env.socket(cx), env.token(cx));
    let (sender, outcome) = smol::channel::bounded(1);
    std::thread::spawn(move || {
        sender.send_blocking(Client::connect(&socket, &token)).ok();
    });
    env.server.update(cx, |server, cx| server.detach(cx));
    // The connect was refused, or it got in and was closed by the detach.
    match outcome.recv().await.unwrap() {
        Err(_) => {}
        Ok(mut client) => {
            let closed = off_thread(move || client.receive()).await;
            assert!(closed.is_none(), "{closed:?}");
        }
    }
    // Let the connection task's late events (a count change after the detach) reach the indicator.
    cx.run_until_parked();
    assert_eq!(env.connections(cx), 0);
    // A late connect event must not bring the indicator back after the detach.
    assert_eq!(shown(cx), None);
}

//! The `attach:` commands in test workspaces, with and without the attach server.

use std::sync::Arc;

use bongos_mcp_ui::log_view::McpLogView;
use gpui::{Entity, Focusable as _, Task, TestAppContext, VisualTestContext, WindowHandle};
use project::Project;
use serde_json::json;
use workspace::{AppState, MultiWorkspace, Workspace};

use super::*;
use crate::server::AttachState;
use crate::server::tests::{Client, OWN, off_thread, short_temp, test_options};

async fn window(cx: &mut TestAppContext) -> (Entity<Workspace>, VisualTestContext) {
    let app_state: Arc<AppState> = cx.update(|cx| {
        let app_state = AppState::test(cx);
        register_everywhere(cx);
        app_state
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        window.focus(&workspace.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    (workspace, cx)
}

fn last_toast(cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_, cx| cx.try_global::<LastToast>().map(|toast| toast.0.clone()))
}

fn says_not_attachable(vcx: &mut VisualTestContext, action: impl gpui::Action) {
    vcx.update(|_, cx| cx.set_global(LastToast(String::new())));
    vcx.dispatch_action(action);
    vcx.run_until_parked();
    assert_eq!(
        last_toast(vcx).as_deref(),
        Some("this bongos is not attachable; start it with `bongos --agent-attach`")
    );
}

#[gpui::test]
async fn without_the_attach_server_each_command_says_not_attachable(cx: &mut TestAppContext) {
    let (_workspace, mut vcx) = window(cx).await;
    says_not_attachable(&mut vcx, DetachAgents);
    says_not_attachable(&mut vcx, ShowLog);
    says_not_attachable(&mut vcx, ShowSetup);
}

/// Installs the global attach server with test handlers for the two tools the log tests call.
fn install_server(cx: &mut TestAppContext, base: &std::path::Path) -> Entity<AttachServer> {
    cx.executor().allow_parking();
    let server = cx.update(|cx| AttachServer::install(test_options(base, OWN), cx));
    server.update(cx, |server, _| {
        server.register_handler("attach_type_text", |_, _| {
            Task::ready(Ok(vec![
                json!({ "type": "text", "text": "typed 11 characters" }),
            ]))
        });
        server.register_handler("attach_screenshot", |_, _| {
            Task::ready(Ok(vec![
                json!({ "type": "image", "data": "QUJDREVGRw==", "mimeType": "image/png" }),
                json!({ "type": "text", "text": "{\"window\":1,\"width\":320,\"height\":200}" }),
            ]))
        });
    });
    server
}

#[gpui::test]
async fn show_setup_holds_the_setup_text(cx: &mut TestAppContext) {
    let (_temp, base) = short_temp();
    let server = install_server(cx, &base);
    let text = cx.read(|cx| setup_report(cx)).unwrap();
    assert_eq!(text, bongos_attach_model::setup_text());
    assert!(text.contains("claude mcp add bongos-app -- bongos --attach-bridge"));
    assert!(text.contains("bongos --agent-attach"));
    assert!(text.contains("including secrets"));
    assert!(text.contains("without asking for approval"));
    server.update(cx, |server, cx| server.detach(cx));
}

#[gpui::test]
async fn detach_agents_command_detaches_the_server(cx: &mut TestAppContext) {
    let (_temp, base) = short_temp();
    let server = install_server(cx, &base);
    let socket = server.read_with(cx, |server, _| server.socket_path().map(ToOwned::to_owned));
    assert!(socket.as_ref().unwrap().exists());
    cx.update(|cx| detach_agents(cx)).unwrap();
    assert!(!socket.unwrap().exists());
    assert_eq!(
        server.read_with(cx, |server, _| server.state().clone()),
        AttachState::Detached
    );
    // Detaching again is harmless.
    cx.update(|cx| detach_agents(cx)).unwrap();
}

#[gpui::test]
async fn show_log_lists_typed_text_in_full_and_a_screenshot_as_window_and_size(
    cx: &mut TestAppContext,
) {
    let (_temp, base) = short_temp();
    let server = install_server(cx, &base);
    let (workspace, mut vcx) = window(cx).await;
    let (socket, token) = server.read_with(&vcx, |server, _| {
        let token_file = server.token_path().unwrap().to_path_buf();
        (
            server.socket_path().unwrap().to_path_buf(),
            std::fs::read_to_string(token_file)
                .unwrap()
                .trim()
                .to_string(),
        )
    });
    off_thread({
        let token = token.clone();
        move || {
            let mut client = Client::connect(&socket, &token).unwrap();
            client.initialize();
            client.call(
                1,
                "attach_type_text",
                json!({ "text": "hello world", "window": 1 }),
            );
            client.call(2, "attach_screenshot", json!({ "window": 1 }));
        }
    })
    .await;

    vcx.dispatch_action(ShowLog);
    vcx.run_until_parked();
    let entries = workspace.read_with(&vcx, |workspace, cx| {
        let views: Vec<_> = workspace.items_of_type::<McpLogView>(cx).collect();
        assert_eq!(views.len(), 1);
        let view = views[0].read(cx);
        assert_eq!(view.title().as_ref(), "Attach log");
        assert!(view.is_memory_only());
        view.visible().into_iter().cloned().collect::<Vec<_>>()
    });
    let by_tool = |tool: &str| {
        entries
            .iter()
            .find(|entry| entry.tool.as_deref() == Some(tool))
            .unwrap_or_else(|| panic!("no {tool} entry in {entries:?}"))
    };
    assert_eq!(by_tool("attach_type_text").arguments["text"], "hello world");
    let shot = by_tool("attach_screenshot");
    assert_eq!(
        shot.result,
        Some(json!({ "window": 1, "width": 320, "height": 200 }))
    );
    let everything = serde_json::to_string(&entries).unwrap();
    assert!(!everything.contains("QUJDREVGRw"), "image data in the log");
    assert!(!everything.contains(&token), "the token is in the log");

    // A second `attach: show log` activates the open view instead of adding another.
    vcx.dispatch_action(ShowLog);
    vcx.run_until_parked();
    assert_eq!(
        workspace.read_with(&vcx, |workspace, cx| workspace
            .items_of_type::<McpLogView>(cx)
            .count()),
        1
    );
    server.update(&mut vcx, |server, cx| server.detach(cx));
}

#[gpui::test]
async fn the_commands_have_names_and_emacs_keys_but_no_default_keys(cx: &mut TestAppContext) {
    use gpui::Action as _;
    assert_eq!(DetachAgents.name(), "attach::DetachAgents");
    assert_eq!(ShowSetup.name(), "attach::ShowSetup");
    assert_eq!(ShowLog.name(), "attach::ShowLog");
    let read = |file: &str| {
        std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../assets/keymaps")
                .join(file),
        )
        .unwrap_or_else(|error| panic!("{file}: {error}"))
    };
    for file in ["default-linux.json", "default-macos.json"] {
        assert!(
            !read(file).contains("attach::"),
            "{file} binds an attach action"
        );
    }
    for file in ["linux/emacs.json", "macos/emacs.json"] {
        let keymap = read(file);
        for (key, action) in [
            ("ctrl-c m a d", "attach::DetachAgents"),
            ("ctrl-c m a l", "attach::ShowLog"),
            ("ctrl-c m a s", "attach::ShowSetup"),
        ] {
            assert!(
                keymap.contains(&format!("\"{key}\": \"{action}\"")),
                "{file} does not bind {key} to {action}"
            );
        }
    }
    let _ = cx;
}

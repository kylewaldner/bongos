//! `slack: dump state` says what the status item and the pending posts show, and never the token.

use std::rc::Rc;

use bongos_chat_model::channel::report::ChatId;
use bongos_slack_model::bridge::{Reply, Request};
use bongos_slack_model::types::{Conversation, ConversationId, ConversationKind, Page};
use gpui::TestAppContext;

use crate::bridge_handler::{ChatScope, PendingPosts, handle, install_with};
use crate::dump::{DUMP_FILE, render, write_into};
use bongos_slack_engine::test_support::TOKEN;
use bongos_slack_engine::test_support::setup;

fn team() -> Page<Conversation> {
    Page {
        items: vec![Conversation {
            id: ConversationId("C0TEAM".to_string()),
            kind: ConversationKind::Channel,
            name: "team".to_string(),
            user: None,
        }],
        next: None,
    }
}

fn install_bridge(cx: &mut TestAppContext) {
    let clock = cx.update(|cx| {
        cx.background_executor()
            .scheduler_executor()
            .scheduler()
            .clock()
    });
    cx.update(|cx| {
        install_with(
            "'/opt/bongos' '--slack'".to_string(),
            Rc::new(|_: &ChatId, _: &gpui::App| ChatScope {
                task_id: Some("task-1".to_string()),
                project: Some("proj".to_string()),
            }),
            PendingPosts::new(clock, "s1".to_string()),
            cx,
        )
    });
}

#[gpui::test]
async fn not_connected_shows_no_item(cx: &mut TestAppContext) {
    let _fixture = setup(false, cx);
    let text = cx.update(|cx| render(cx));
    assert!(text.contains("state: not connected\n"), "{text}");
    assert!(text.contains("status item: none\n"), "{text}");
    assert!(text.contains("pending posts: 0\n"), "{text}");
}

#[gpui::test]
async fn connected_shows_the_item_and_the_waiting_posts(cx: &mut TestAppContext) {
    let fixture = setup(true, cx);
    install_bridge(cx);
    fixture.fake.push_conversations(Ok(team()));
    let request = Request::Post {
        channel: "#team".to_string(),
        thread: None,
        text: "hello".to_string(),
    };
    let chat = ChatId::new("chat-1").unwrap();
    let value = cx.update(|cx| handle(chat, request.to_body(), cx)).await;
    assert!(Reply::from_value(&value).is_some());

    let text = cx.update(|cx| render(cx));
    assert!(text.contains("state: connected to "), "{text}");
    assert!(text.contains("status item: Slack: "), "{text}");
    assert!(text.contains("wait: none\n"), "{text}");
    assert!(
        text.contains(
            "pending posts: 1\n  s1-1 task=task-1 reason=slack: post to #team waits for you\n"
        ),
        "{text}"
    );
    assert!(!text.contains(TOKEN), "{text}");

    let dir = tempfile::tempdir().unwrap();
    let path = write_into(dir.path(), &text).unwrap();
    assert_eq!(path, dir.path().join(DUMP_FILE));
    assert_eq!(std::fs::read_to_string(path).unwrap(), text);
}

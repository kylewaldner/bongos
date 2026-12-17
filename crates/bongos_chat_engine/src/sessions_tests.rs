use std::sync::Arc;

use gpui::{App, Subscription, TestAppContext};

use crate::sessions::{self, ChatSessions};

struct FakeSessions;

impl ChatSessions for FakeSessions {
    fn task_id(&self, chat_id: &str, _: &App) -> Option<String> {
        (chat_id == "chat-1").then(|| "task-1".to_string())
    }

    fn running_ids(&self, _: &App) -> Vec<String> {
        vec!["chat-1".to_string()]
    }

    fn observe(&self, _: Box<dyn Fn(&str, bool, &mut App) + 'static>, _: &mut App) -> Subscription {
        Subscription::new(|| {})
    }
}

#[gpui::test]
fn no_sessions_installed_answers_none(cx: &mut TestAppContext) {
    cx.update(|cx| {
        assert!(sessions::global(cx).is_none());
        assert_eq!(sessions::task_id("chat-1", cx), None);
    });
}

#[gpui::test]
fn installed_sessions_are_the_global(cx: &mut TestAppContext) {
    cx.update(|cx| {
        sessions::set_global(Arc::new(FakeSessions), cx);
        let global = sessions::global(cx).expect("the fake is installed");
        assert_eq!(global.running_ids(cx), vec!["chat-1".to_string()]);
        assert_eq!(sessions::task_id("chat-1", cx), Some("task-1".to_string()));
        assert_eq!(sessions::task_id("chat-2", cx), None);
    });
}

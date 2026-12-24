//! Tests of the Slack status item over the engine's service, the fake Slack, an in-memory
//! credential store and the test executor's clock: every wait is virtual time, advanced by the
//! test, never slept.

use std::cell::RefCell;
use std::fs;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use bongos_slack_engine::test_support::{Fixture, TOKEN, set_enabled, setup};
use bongos_slack_model::fake::{Call, FakeSlack};
use bongos_slack_model::types::{ConversationId, Message, Page, Ts};
use bongos_slack_model::{AllowedList, ApiError, Destination, Origin, PostedMessage};
use gpui::{AppContext as _, TestAppContext};

use crate::connection;
use crate::service::{
    Answer, NOT_CONNECTED_MESSAGE, OFF_MESSAGE, RECONNECT_MESSAGE, Read, SlackError, SlackState,
};
use crate::status_item::{Shown, SlackStatusItem, StatusFacts, status_text};

fn channel(id: &str) -> ConversationId {
    ConversationId(id.to_string())
}

fn history(id: &str) -> Read {
    Read::History {
        channel: channel(id),
        latest: None,
        limit: 50,
    }
}

fn page(text: &str) -> Page<Message> {
    Page {
        items: vec![Message {
            ts: Ts::new("1730000000.000100"),
            user: None,
            text: text.to_string(),
            thread_ts: None,
            reply_count: 0,
            subtype: None,
        }],
        next: None,
    }
}

fn limited(seconds: u64) -> ApiError {
    ApiError::RateLimited {
        retry_after: Duration::from_secs(seconds),
    }
}

fn call(
    fixture: &Fixture,
    read: Read,
    cx: &mut TestAppContext,
) -> gpui::Task<Result<Answer, SlackError>> {
    fixture
        .service
        .update(cx, |service, cx| service.call(read, cx))
}

fn history_calls(fake: &FakeSlack) -> Vec<ConversationId> {
    fake.calls()
        .into_iter()
        .filter_map(|call| match call {
            Call::History { channel, .. } => Some(channel),
            _ => None,
        })
        .collect()
}

/// Where the answer of a task lands once it finishes.
type Landing<T> = Rc<RefCell<Option<T>>>;

/// Runs `task` to its end in the background of the test; [`finished`] tells whether it has.
fn track<T: 'static>(task: gpui::Task<T>, cx: &mut TestAppContext) -> Landing<T> {
    let landing: Landing<T> = Rc::default();
    let target = landing.clone();
    cx.update(|cx| {
        cx.spawn(async move |_| {
            let result = task.await;
            *target.borrow_mut() = Some(result);
        })
        .detach()
    });
    landing
}

/// The answer of a tracked task if it has finished, without waiting.
fn finished<T>(landing: &Landing<T>) -> Option<T> {
    landing.borrow_mut().take()
}

fn posts(fake: &FakeSlack) -> Vec<String> {
    fake.calls()
        .into_iter()
        .filter_map(|call| match call {
            Call::Post(request) => Some(request.text),
            _ => None,
        })
        .collect()
}

fn posted() -> PostedMessage {
    PostedMessage {
        channel: channel("C1"),
        ts: Ts::new("1730000000.000200"),
    }
}

fn post_to_c1(
    fixture: &Fixture,
    text: &str,
    cx: &mut TestAppContext,
) -> gpui::Task<Result<PostedMessage, SlackError>> {
    let text = text.to_string();
    fixture.service.update(cx, |service, cx| {
        service.post(Destination::parse("C1").unwrap(), text, Origin::User, cx)
    })
}

fn shown(cx: &mut TestAppContext) -> Shown {
    cx.update(|cx| Shown::of(cx))
}

#[gpui::test]
async fn not_connected_makes_no_call(cx: &mut TestAppContext) {
    let fixture = setup(false, cx);

    let error = call(&fixture, history("C1"), cx).await.unwrap_err();
    assert_eq!(error, SlackError::NotConnected);
    assert_eq!(error.to_string(), NOT_CONNECTED_MESSAGE);
    let error = fixture
        .service
        .update(cx, |service, cx| {
            service.post(
                Destination::parse("C1").unwrap(),
                "hello".to_string(),
                Origin::User,
                cx,
            )
        })
        .await
        .unwrap_err();
    assert_eq!(error, SlackError::NotConnected);
    assert_eq!(shown(cx), Shown::Nothing);
    assert!(fixture.fake.calls().is_empty(), "a request was made");
    assert_eq!(fixture.credentials.reads.load(Ordering::SeqCst), 0);

    // Off: no request even with a connection.
    let off = setup(true, cx);
    set_enabled(false, cx);
    let error = call(&off, history("C1"), cx).await.unwrap_err();
    assert_eq!(error, SlackError::Off);
    assert_eq!(error.to_string(), OFF_MESSAGE);
    assert_eq!(shown(cx), Shown::Nothing);
    assert!(off.fake.calls().is_empty(), "a request was made while off");
    assert_eq!(off.credentials.reads.load(Ordering::SeqCst), 0);
}

#[gpui::test]
async fn rate_limit_of_ten_seconds_shows_waiting_then_repeats_once(cx: &mut TestAppContext) {
    let fixture = setup(true, cx);
    fixture.fake.push_history(Err(limited(10)));
    fixture.fake.push_history(Ok(page("after the wait")));
    let item = cx.new(SlackStatusItem::new);

    let task = call(&fixture, history("C1"), cx);
    let task = track(task, cx);
    cx.run_until_parked();

    assert_eq!(history_calls(&fixture.fake).len(), 1);
    assert_eq!(shown(cx), Shown::Waiting(Duration::from_secs(10)));
    assert_eq!(shown(cx).text().as_deref(), Some("Slack: waiting"));
    assert_eq!(shown(cx).tooltip(), "Slack asked to wait, 10 s left");
    assert!(item.read_with(cx, |item, _| item.is_ticking()));

    cx.executor().advance_clock(Duration::from_secs(4));
    cx.run_until_parked();
    assert!(finished(&task).is_none(), "the read did not wait");
    assert_eq!(shown(cx).tooltip(), "Slack asked to wait, 6 s left");
    assert_eq!(history_calls(&fixture.fake).len(), 1);

    cx.executor().advance_clock(Duration::from_secs(6));
    cx.run_until_parked();
    let answer = finished(&task).expect("the read finished after the wait");
    assert_eq!(answer, Ok(Answer::Messages(page("after the wait"))));
    assert_eq!(
        history_calls(&fixture.fake),
        vec![channel("C1"), channel("C1")]
    );
    assert_eq!(shown(cx), Shown::Workspace("Acme".to_string()));
    assert_eq!(shown(cx).text().as_deref(), Some("Slack: Acme"));
    assert!(
        !item.read_with(cx, |item, _| item.is_ticking()),
        "the repaint timer runs after the wait"
    );
}

#[gpui::test]
async fn revoked_token_shows_reconnect(cx: &mut TestAppContext) {
    let fixture = setup(true, cx);
    fixture.fake.push_history(Err(ApiError::Unauthorized {
        reason: "token_revoked".to_string(),
    }));

    let error = call(&fixture, history("C1"), cx).await.unwrap_err();
    cx.run_until_parked();

    assert_eq!(error.to_string(), RECONNECT_MESSAGE);
    assert_eq!(shown(cx), Shown::Reconnect);
    assert_eq!(shown(cx).text().as_deref(), Some("Slack: reconnect"));
    assert!(matches!(
        fixture
            .service
            .read_with(cx, |service, cx| service.state(cx)),
        SlackState::Reconnect(_)
    ));
    // Every later caller gets the same, with no request.
    let error = call(&fixture, history("C2"), cx).await.unwrap_err();
    assert_eq!(error, SlackError::Reconnect);
    assert_eq!(history_calls(&fixture.fake).len(), 1);
}

#[gpui::test]
async fn missing_secret_at_first_use_shows_reconnect(cx: &mut TestAppContext) {
    let fixture = setup(true, cx);
    fixture.credentials.entries.lock().unwrap().clear();

    let error = call(&fixture, history("C1"), cx).await.unwrap_err();
    cx.run_until_parked();

    assert_eq!(error, SlackError::Reconnect);
    assert_eq!(shown(cx), Shown::Reconnect);
    assert!(fixture.fake.calls().is_empty());
}

#[gpui::test]
async fn status_text_never_holds_the_token(cx: &mut TestAppContext) {
    let fixture = setup(true, cx);
    fixture.fake.push_history(Err(limited(30)));
    let _task = call(&fixture, history("C1"), cx);
    cx.run_until_parked();
    fs::write(
        fixture.dir.join(connection::ALLOWED_FILE),
        "[projects.\"p1\"]\nconversations = [\"C9\"]\n",
    )
    .unwrap();

    let waiting = cx.update(|cx| crate::status_item::current_status_text(Some("p1"), cx));
    assert!(waiting.contains("Workspace: Acme"));
    assert!(waiting.contains("Token: user token, slack token (hidden)"));
    assert!(waiting.contains("Allowed channels of project p1: C9"));
    assert!(waiting.contains("Slack asked to wait, 30 s left"));

    let state = fixture
        .service
        .read_with(cx, |service, cx| service.state(cx));
    let connection = match &state {
        SlackState::Connected(connection) => connection.clone(),
        other => panic!("not connected: {other:?}"),
    };
    let reconnect = SlackState::Reconnect(connection);
    let mut texts = vec![waiting, format!("{state:?}"), format!("{reconnect:?}")];
    for state in [&state, &reconnect, &SlackState::NotConnected] {
        texts.push(status_text(&StatusFacts {
            enabled: true,
            state,
            wait: None,
            project: None,
            allowed: &AllowedList::default(),
        }));
    }
    for text in texts {
        assert!(!text.contains(TOKEN), "the status shows the token");
        assert!(!text.contains("xoxp-"), "the status shows a token");
        assert!(!text.contains("TESTSECRET"), "the status shows the token");
    }
}

#[gpui::test]
async fn unauthorized_post_moves_to_reconnect_and_queued_post_makes_no_request(
    cx: &mut TestAppContext,
) {
    let fixture = setup(true, cx);
    fixture.fake.push_post(Err(ApiError::Unauthorized {
        reason: "token_revoked".to_string(),
    }));
    fixture.fake.push_post(Ok(posted()));

    let first = track(post_to_c1(&fixture, "one", cx), cx);
    let second = track(post_to_c1(&fixture, "two", cx), cx);
    cx.run_until_parked();

    assert_eq!(finished(&first), Some(Err(SlackError::Reconnect)));
    assert_eq!(finished(&second), Some(Err(SlackError::Reconnect)));
    assert_eq!(posts(&fixture.fake), vec!["one".to_string()]);
    assert_eq!(shown(cx), Shown::Reconnect);
    assert!(matches!(
        fixture
            .service
            .read_with(cx, |service, cx| service.state(cx)),
        SlackState::Reconnect(_)
    ));
    let later = post_to_c1(&fixture, "three", cx).await.unwrap_err();
    assert_eq!(later.to_string(), RECONNECT_MESSAGE);
    assert_eq!(posts(&fixture.fake), vec!["one".to_string()]);
}

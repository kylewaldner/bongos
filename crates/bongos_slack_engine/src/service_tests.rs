//! Tests of the Slack service over the fake Slack, an in-memory credential store and the test
//! executor's clock: every wait is virtual time, advanced by the test, never slept.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use bongos_core::time::Timestamp;
use bongos_integration_core::{IntegrationStatus, LinkState};
use bongos_integration_gpui::IntegrationStatuses;
use bongos_slack_model::fake::{Call, FakeSlack};
use bongos_slack_model::scopes::SCOPES;
use bongos_slack_model::types::{
    Conversation, ConversationId, ConversationKind, Message, Page, Ts, UserId,
};
use bongos_slack_model::{ApiError, Destination, Origin, PostedMessage, User};
use chrono::{DateTime, Utc};
use gpui::TestAppContext;

use crate::connection;
use crate::service::{Answer, MAY_NOT_HAVE_BEEN_SENT, Read, STATUS_NAME, SlackError, SlackState};
use crate::test_support::{Fixture, TOKEN, auth_info, setup};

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

#[gpui::test]
async fn wait_past_five_minutes_fails_with_local_retry_time(cx: &mut TestAppContext) {
    let fixture = setup(true, cx);
    fixture.fake.push_history(Err(limited(400)));
    let start = cx.update(|cx| {
        cx.background_executor()
            .scheduler_executor()
            .scheduler()
            .clock()
            .utc_now()
    });
    let retry = start + chrono::Duration::seconds(400 + 3600);
    let expected = format!("Slack rate limit, try again at {}", retry.format("%H:%M"));

    let error = call(&fixture, history("C1"), cx).await.unwrap_err();
    assert_eq!(error.to_string(), expected);

    // Another read during that wait fails at once, without a request.
    let error = call(&fixture, history("C2"), cx).await.unwrap_err();
    assert_eq!(error.to_string(), expected);
    assert_eq!(history_calls(&fixture.fake), vec![channel("C1")]);
}

#[gpui::test]
async fn two_reads_during_one_wait_share_it(cx: &mut TestAppContext) {
    let fixture = setup(true, cx);
    fixture.fake.push_history(Err(limited(10)));
    fixture.fake.push_history(Ok(page("one")));
    fixture.fake.push_history(Ok(page("two")));

    let first = call(&fixture, history("C1"), cx);
    let first = track(first, cx);
    cx.run_until_parked();
    let until = fixture
        .service
        .read_with(cx, |service, _| service.waiting_until())
        .expect("waiting");

    cx.executor().advance_clock(Duration::from_secs(3));
    let second = call(&fixture, history("C2"), cx);
    let second = track(second, cx);
    cx.run_until_parked();
    assert_eq!(
        history_calls(&fixture.fake).len(),
        1,
        "the second read did not queue"
    );
    assert_eq!(
        fixture
            .service
            .read_with(cx, |service, _| service.waiting_until()),
        Some(until),
        "the wait moved"
    );

    cx.executor().advance_clock(Duration::from_secs(7));
    cx.run_until_parked();
    assert!(finished(&first).expect("first finished").is_ok());
    assert!(finished(&second).expect("second finished").is_ok());
    let calls = history_calls(&fixture.fake);
    assert_eq!(calls.len(), 3);
    assert_eq!(calls.iter().filter(|id| **id == channel("C2")).count(), 1);
    assert!(
        fixture
            .service
            .read_with(cx, |service, _| service.waiting_until())
            .is_none()
    );
}

#[gpui::test]
async fn a_zero_retry_after_still_waits_a_second(cx: &mut TestAppContext) {
    let fixture = setup(true, cx);
    fixture.fake.push_history(Err(limited(0)));
    fixture.fake.push_history(Ok(page("one")));

    let read = call(&fixture, history("C1"), cx);
    let read = track(read, cx);
    cx.run_until_parked();
    assert_eq!(
        fixture
            .service
            .read_with(cx, |service, _| service.wait_left()),
        Some(Duration::from_secs(1))
    );
    assert_eq!(history_calls(&fixture.fake).len(), 1, "no burst after a 0");

    cx.executor().advance_clock(Duration::from_millis(999));
    cx.run_until_parked();
    assert!(finished(&read).is_none(), "repeated inside the second");

    cx.executor().advance_clock(Duration::from_millis(1));
    cx.run_until_parked();
    assert!(finished(&read).expect("finished").is_ok());
    assert_eq!(history_calls(&fixture.fake).len(), 2);
}

#[gpui::test]
async fn repeated_read_within_five_seconds_makes_one_call(cx: &mut TestAppContext) {
    let fixture = setup(true, cx);
    fixture.fake.push_history(Ok(page("first")));
    fixture.fake.push_history(Ok(page("second")));

    let first = call(&fixture, history("C1"), cx).await.unwrap();
    cx.executor().advance_clock(Duration::from_secs(4));
    let again = call(&fixture, history("C1"), cx).await.unwrap();
    assert_eq!(first, again);
    assert_eq!(history_calls(&fixture.fake).len(), 1);

    cx.executor().advance_clock(Duration::from_secs(2));
    let later = call(&fixture, history("C1"), cx).await.unwrap();
    assert_eq!(later, Answer::Messages(page("second")));
    assert_eq!(history_calls(&fixture.fake).len(), 2);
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

#[gpui::test]
async fn post_failing_with_network_error_is_not_repeated(cx: &mut TestAppContext) {
    let fixture = setup(true, cx);
    fixture.fake.push_post(Err(ApiError::Network));
    fixture.fake.push_post(Ok(posted()));

    let error = fixture
        .service
        .update(cx, |service, cx| {
            service.post(
                Destination::parse("C1").unwrap(),
                "deploy done".to_string(),
                Origin::AttendedRun,
                cx,
            )
        })
        .await
        .unwrap_err();
    cx.run_until_parked();

    assert!(matches!(error, SlackError::PostMaybeNotSent { .. }));
    assert!(error.to_string().contains(MAY_NOT_HAVE_BEEN_SENT));
    assert_eq!(posts(&fixture.fake), vec!["deploy done".to_string()]);
}

async fn failed_post_error(cause: ApiError, cx: &mut TestAppContext) -> SlackError {
    let fixture = setup(true, cx);
    fixture.fake.push_post(Err(cause));
    fixture.fake.push_post(Ok(posted()));
    let error = fixture
        .service
        .update(cx, |service, cx| {
            service.post(
                Destination::parse("C1").unwrap(),
                "deploy done".to_string(),
                Origin::AttendedRun,
                cx,
            )
        })
        .await
        .unwrap_err();
    cx.run_until_parked();
    assert_eq!(posts(&fixture.fake), vec!["deploy done".to_string()]);
    error
}

#[gpui::test]
async fn post_failing_with_server_error_is_not_repeated(cx: &mut TestAppContext) {
    let error = failed_post_error(ApiError::Server { status: 502 }, cx).await;
    assert!(matches!(error, SlackError::PostMaybeNotSent { .. }));
    assert!(error.to_string().contains(MAY_NOT_HAVE_BEEN_SENT));
}

#[gpui::test]
async fn post_with_unreadable_or_oversized_answer_may_not_have_been_sent(cx: &mut TestAppContext) {
    for code in ["invalid_response", crate::client::TOO_LARGE_CODE] {
        let error = failed_post_error(
            ApiError::Other {
                code: code.to_string(),
            },
            cx,
        )
        .await;
        assert!(
            matches!(error, SlackError::PostMaybeNotSent { .. }),
            "{code}"
        );
        assert!(error.to_string().contains(MAY_NOT_HAVE_BEEN_SENT));
    }
}

#[gpui::test]
async fn post_refused_with_a_slack_code_says_it_did_not_post(cx: &mut TestAppContext) {
    let error = failed_post_error(
        ApiError::Other {
            code: "is_archived".to_string(),
        },
        cx,
    )
    .await;
    assert!(matches!(error, SlackError::PostRefused { .. }));
}

#[gpui::test]
async fn posts_run_in_order_and_repeat_only_after_rate_limit(cx: &mut TestAppContext) {
    let fixture = setup(true, cx);
    fixture.fake.push_post(Err(limited(5)));
    fixture.fake.push_post(Ok(posted()));
    fixture.fake.push_post(Ok(posted()));
    let post = |text: &str, cx: &mut TestAppContext| {
        let text = text.to_string();
        fixture.service.update(cx, |service, cx| {
            service.post(Destination::parse("C1").unwrap(), text, Origin::User, cx)
        })
    };

    let first = post("one", cx);
    let first = track(first, cx);
    let second = post("two", cx);
    let second = track(second, cx);
    cx.run_until_parked();
    assert_eq!(posts(&fixture.fake), vec!["one".to_string()]);

    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    assert!(finished(&first).expect("first finished").is_ok());
    assert!(finished(&second).expect("second finished").is_ok());
    assert_eq!(
        posts(&fixture.fake),
        vec!["one".to_string(), "one".to_string(), "two".to_string()]
    );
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

fn user(id: &str) -> User {
    User {
        id: UserId(id.to_string()),
        name: id.to_lowercase(),
        display_name: String::new(),
        real_name: String::new(),
    }
}

fn user_calls(fake: &FakeSlack) -> usize {
    fake.calls()
        .into_iter()
        .filter(|call| matches!(call, Call::User { .. }))
        .count()
}

/// Disconnects and connects again, which changes the connection's generation.
async fn reconnect(fixture: &Fixture, cx: &mut TestAppContext) {
    cx.update(connection::disconnect).await.unwrap();
    fixture.fake.push_auth_test(Ok(auth_info("T1", SCOPES)));
    let now = DateTime::<Utc>::from_timestamp(1_000_000, 0).unwrap();
    cx.update(|cx| connection::connect(TOKEN, now, cx))
        .await
        .unwrap();
    cx.run_until_parked();
}

#[gpui::test]
async fn second_longer_rate_limit_during_a_wait_extends_the_shared_wait(cx: &mut TestAppContext) {
    let fixture = setup(true, cx);
    fixture.fake.push_history(Err(limited(10)));
    fixture.fake.push_history(Err(limited(60)));
    fixture.fake.push_history(Ok(page("one")));
    fixture.fake.push_history(Ok(page("two")));

    let first = track(call(&fixture, history("C1"), cx), cx);
    let second = track(call(&fixture, history("C2"), cx), cx);
    cx.run_until_parked();
    let until = fixture
        .service
        .read_with(cx, |service, _| service.waiting_until())
        .expect("waiting");
    let left = fixture
        .service
        .read_with(cx, |service, _| service.wait_left())
        .expect("waiting");
    assert_eq!(left, Duration::from_secs(60), "the longer limit won");
    assert_eq!(history_calls(&fixture.fake).len(), 2);

    // The first limit's ten seconds do not end the wait.
    cx.executor().advance_clock(Duration::from_secs(10));
    cx.run_until_parked();
    assert!(finished(&first).is_none());
    assert!(finished(&second).is_none());
    assert_eq!(
        fixture
            .service
            .read_with(cx, |service, _| service.waiting_until()),
        Some(until)
    );
    assert_eq!(history_calls(&fixture.fake).len(), 2);

    cx.executor().advance_clock(Duration::from_secs(50));
    cx.run_until_parked();
    assert!(finished(&first).expect("first finished").is_ok());
    assert!(finished(&second).expect("second finished").is_ok());
    assert_eq!(history_calls(&fixture.fake).len(), 4);
}

#[gpui::test]
async fn reconnect_drops_the_client_and_every_cache(cx: &mut TestAppContext) {
    let fixture = setup(true, cx);
    fixture.fake.push_history(Ok(page("before")));
    fixture.fake.push_history(Ok(page("after")));
    fixture.fake.push_conversations(Ok(Page {
        items: vec![Conversation {
            id: channel("C1"),
            kind: ConversationKind::Channel,
            name: "general".to_string(),
            user: None,
        }],
        next: None,
    }));
    fixture.fake.push_conversations(Ok(Page {
        items: Vec::new(),
        next: None,
    }));
    fixture.fake.push_user(Ok(user("U1")));
    fixture.fake.push_user(Ok(user("U1")));

    call(&fixture, history("C1"), cx).await.unwrap();
    let list = fixture
        .service
        .update(cx, |service, cx| service.conversation_list(cx))
        .await
        .unwrap();
    assert_eq!(list.len(), 1);
    fixture
        .service
        .update(cx, |service, cx| service.user(UserId("U1".to_string()), cx))
        .await
        .unwrap();
    assert_eq!(fixture.credentials.reads.load(Ordering::SeqCst), 1);
    assert!(
        fixture
            .service
            .read_with(cx, |service, _| service.cached_conversations().is_some())
    );

    reconnect(&fixture, cx).await;

    assert!(
        fixture
            .service
            .read_with(cx, |service, _| service.cached_conversations().is_none()),
        "the conversation list of the old connection was kept"
    );
    let again = call(&fixture, history("C1"), cx).await.unwrap();
    assert_eq!(again, Answer::Messages(page("after")), "a read was reused");
    assert_eq!(
        fixture.credentials.reads.load(Ordering::SeqCst),
        2,
        "the old client was kept"
    );
    let list = fixture
        .service
        .update(cx, |service, cx| service.conversation_list(cx))
        .await
        .unwrap();
    assert!(list.is_empty());
    fixture
        .service
        .update(cx, |service, cx| service.user(UserId("U1".to_string()), cx))
        .await
        .unwrap();
    assert_eq!(user_calls(&fixture.fake), 2);
}

#[gpui::test]
async fn queued_post_keeps_its_own_five_minute_budget(cx: &mut TestAppContext) {
    let fixture = setup(true, cx);
    fixture.fake.push_post(Err(limited(200)));
    fixture.fake.push_post(Ok(posted()));
    // The second post's wait ends 450 s after the first post began: past five minutes from
    // there, but within five minutes of its own turn.
    fixture.fake.push_post(Err(limited(250)));
    fixture.fake.push_post(Ok(posted()));

    let first = track(post_to_c1(&fixture, "one", cx), cx);
    let second = track(post_to_c1(&fixture, "two", cx), cx);
    cx.run_until_parked();
    assert_eq!(posts(&fixture.fake), vec!["one".to_string()]);

    cx.executor().advance_clock(Duration::from_secs(200));
    cx.run_until_parked();
    assert!(finished(&first).expect("first finished").is_ok());
    assert!(finished(&second).is_none(), "the second post is waiting");
    assert_eq!(
        posts(&fixture.fake),
        vec!["one".to_string(), "one".to_string(), "two".to_string()]
    );

    cx.executor().advance_clock(Duration::from_secs(250));
    cx.run_until_parked();
    assert!(finished(&second).expect("second finished").is_ok());
    assert_eq!(posts(&fixture.fake).len(), 4);
}

#[gpui::test]
async fn joined_read_checks_the_five_minute_rule_from_its_own_start(cx: &mut TestAppContext) {
    let fixture = setup(true, cx);
    fixture.fake.push_history(Err(limited(200)));
    // At 200 s the repeat is limited again: the wait would end 450 s after the first caller
    // began, but within five minutes of the later caller's start.
    fixture.fake.push_history(Err(limited(250)));
    fixture.fake.push_history(Ok(page("late")));

    let first = track(call(&fixture, history("C1"), cx), cx);
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(190));
    let joined = track(call(&fixture, history("C1"), cx), cx);
    cx.run_until_parked();
    assert_eq!(history_calls(&fixture.fake).len(), 1, "the read was joined");

    cx.executor().advance_clock(Duration::from_secs(10));
    cx.run_until_parked();
    assert!(matches!(
        finished(&first).expect("first finished"),
        Err(SlackError::RateLimit { .. })
    ));
    assert!(finished(&joined).is_none(), "the joined read is waiting");

    cx.executor().advance_clock(Duration::from_secs(250));
    cx.run_until_parked();
    assert_eq!(finished(&joined), Some(Ok(Answer::Messages(page("late")))));
    assert_eq!(history_calls(&fixture.fake).len(), 3);
}

#[gpui::test]
async fn user_drops_a_cached_user_after_a_generation_change(cx: &mut TestAppContext) {
    let fixture = setup(true, cx);
    fixture.fake.push_user(Ok(user("U1")));
    fixture.fake.push_user(Ok(user("U1")));
    let id = UserId("U1".to_string());
    let ask = |cx: &mut TestAppContext| {
        let id = id.clone();
        fixture
            .service
            .update(cx, |service, cx| service.user(id, cx))
    };

    ask(cx).await.unwrap();
    // Seen once: the session cache answers.
    ask(cx).await.unwrap();
    assert_eq!(user_calls(&fixture.fake), 1);

    cx.update(connection::disconnect).await.unwrap();
    cx.run_until_parked();
    assert_eq!(ask(cx).await.unwrap_err(), SlackError::NotConnected);
    assert_eq!(user_calls(&fixture.fake), 1);

    fixture.fake.push_auth_test(Ok(auth_info("T1", SCOPES)));
    let now = DateTime::<Utc>::from_timestamp(1_000_000, 0).unwrap();
    cx.update(|cx| connection::connect(TOKEN, now, cx))
        .await
        .unwrap();
    cx.run_until_parked();
    ask(cx).await.unwrap();
    assert_eq!(user_calls(&fixture.fake), 2, "the old user was kept");
}

fn link_state(fixture: &Fixture, cx: &mut TestAppContext) -> LinkState {
    fixture
        .service
        .read_with(cx, |service, cx| service.link(cx).state())
}

/// The status the service last handed to the shared statuses.
fn published(cx: &mut TestAppContext) -> Option<IntegrationStatus> {
    cx.update(|cx| {
        IntegrationStatuses::global(cx)
            .read(cx)
            .get(STATUS_NAME)
            .cloned()
    })
}

#[gpui::test]
async fn a_new_connection_generation_clears_rejected(cx: &mut TestAppContext) {
    let fixture = setup(true, cx);
    assert_eq!(link_state(&fixture, cx), LinkState::Ready);
    fixture.fake.push_history(Err(ApiError::Unauthorized {
        reason: "invalid_auth".to_string(),
    }));

    let error = call(&fixture, history("C1"), cx).await.unwrap_err();
    assert_eq!(error, SlackError::Reconnect);
    assert_eq!(link_state(&fixture, cx), LinkState::Rejected);
    assert!(matches!(
        fixture
            .service
            .read_with(cx, |service, cx| service.state(cx)),
        SlackState::Reconnect(_)
    ));
    assert_eq!(
        published(cx).map(|status| status.state),
        Some(LinkState::Rejected)
    );

    reconnect(&fixture, cx).await;

    assert_eq!(link_state(&fixture, cx), LinkState::Ready);
    assert!(matches!(
        fixture
            .service
            .read_with(cx, |service, cx| service.state(cx)),
        SlackState::Connected(_)
    ));
    let status = published(cx).expect("published");
    assert_eq!(status.state, LinkState::Ready);
    assert_eq!(status.detail.as_deref(), Some("Acme"));
}

#[gpui::test]
async fn a_wait_shows_rate_limited_until_its_end(cx: &mut TestAppContext) {
    let fixture = setup(true, cx);
    fixture.fake.push_history(Err(limited(10)));
    fixture.fake.push_history(Ok(page("one")));
    let start = cx.update(|cx| {
        cx.background_executor()
            .scheduler_executor()
            .scheduler()
            .clock()
            .utc_now()
    });
    let until =
        Timestamp::from_unix_millis((start + chrono::Duration::seconds(10)).timestamp_millis());

    let read = track(call(&fixture, history("C1"), cx), cx);
    cx.run_until_parked();
    let limited_state = LinkState::RateLimited { until: Some(until) };
    assert_eq!(link_state(&fixture, cx), limited_state);
    let status = fixture
        .service
        .read_with(cx, |service, cx| service.status(cx));
    assert_eq!(status.state, limited_state);
    assert_eq!(status.counters.rate_limits, 1);
    assert_eq!(published(cx), Some(status));
    assert!(matches!(
        fixture
            .service
            .read_with(cx, |service, cx| service.state(cx)),
        SlackState::Connected(_)
    ));

    cx.executor().advance_clock(Duration::from_secs(10));
    cx.run_until_parked();
    assert!(finished(&read).expect("finished").is_ok());
    assert_eq!(link_state(&fixture, cx), LinkState::Ready);
    assert_eq!(
        fixture
            .service
            .read_with(cx, |service, _| service.rate_limits_seen()),
        1
    );
    assert_eq!(
        published(cx).map(|status| (status.state, status.counters.rate_limits)),
        Some((LinkState::Ready, 1))
    );
}

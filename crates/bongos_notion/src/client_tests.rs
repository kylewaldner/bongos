//! Tests of the Notion HTTP client over the fake HTTP client, on the test executor's clock. The
//! token is never printed: assertions carry messages that do not contain it.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bongos_notion_model::{ApiError, BlockId, BlockKind, NewBlock, NotionApi};
use futures::future::BoxFuture;
use futures::{AsyncReadExt as _, FutureExt as _};
use gpui::TestAppContext;
use http_client::http::HeaderMap;
use http_client::{AsyncBody, FakeHttpClient, HttpClient, Response};
use serde_json::{Value, json};

use crate::client::{
    ENDPOINT, HttpNotion, Limiter, MAX_RESPONSE_BYTES, NOTION_VERSION, REQUEST_SPACING,
    resolve_endpoint,
};
use crate::token::Token;

const SECRET: &str = "secret_TESTTOKEN0123456789abcdef";
const BLOCK: &str = "0123456789abcdef0123456789abcdef";

struct Seen {
    method: String,
    uri: String,
    headers: HeaderMap,
    at: Instant,
}

struct Reply {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

impl Reply {
    fn json(value: Value) -> Self {
        Self {
            status: 200,
            headers: Vec::new(),
            body: value.to_string().into_bytes(),
        }
    }

    fn status(mut self, status: u16) -> Self {
        self.status = status;
        self
    }

    fn header(mut self, name: &'static str, value: &str) -> Self {
        self.headers.push((name, value.to_string()));
        self
    }
}

fn me_reply() -> Reply {
    Reply::json(json!({ "object": "user", "type": "bot", "bot": { "workspace_name": "acme" } }))
}

fn block_json() -> Value {
    json!({
        "object": "block",
        "id": BLOCK,
        "type": "paragraph",
        "paragraph": { "rich_text": [] },
        "has_children": false,
    })
}

/// A fake Notion: `handler` is given the index of the request. Each request is recorded with the
/// executor's clock at the moment it arrived.
fn server(
    cx: &TestAppContext,
    handler: impl Fn(usize) -> Reply + Send + Sync + 'static,
) -> (Arc<dyn HttpClient>, Arc<Mutex<Vec<Seen>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let handler = Arc::new(handler);
    let log = seen.clone();
    let executor = cx.executor();
    let http = FakeHttpClient::create(move |request| {
        let (log, handler, executor) = (log.clone(), handler.clone(), executor.clone());
        async move {
            let (parts, mut body) = request.into_parts();
            let mut bytes = Vec::new();
            body.read_to_end(&mut bytes).await?;
            let index = {
                let mut seen = log.lock().unwrap();
                seen.push(Seen {
                    method: parts.method.to_string(),
                    uri: parts.uri.to_string(),
                    headers: parts.headers,
                    at: executor.now(),
                });
                seen.len() - 1
            };
            let reply = handler(index);
            let mut response = Response::builder().status(reply.status);
            for (name, value) in reply.headers {
                response = response.header(name, value);
            }
            Ok(response.body(AsyncBody::from(reply.body))?)
        }
    });
    (http as Arc<dyn HttpClient>, seen)
}

fn client(http: Arc<dyn HttpClient>, cx: &TestAppContext) -> HttpNotion {
    HttpNotion::new(
        http,
        cx.executor(),
        Limiter::new(cx.executor()),
        Token::new(SECRET).unwrap(),
        ENDPOINT.to_string(),
    )
}

fn block_id() -> BlockId {
    BLOCK.parse().unwrap()
}

fn count(seen: &Arc<Mutex<Vec<Seen>>>) -> usize {
    seen.lock().unwrap().len()
}

/// Runs `future` to its end, moving the clock one request spacing at a time.
fn drive<T: Send + Unpin + 'static>(cx: &mut TestAppContext, future: BoxFuture<'static, T>) -> T {
    let mut task = cx.executor().spawn(future);
    for _ in 0..60 {
        cx.run_until_parked();
        if let Some(output) = (&mut task).now_or_never() {
            return output;
        }
        cx.executor().advance_clock(REQUEST_SPACING);
    }
    panic!("the request never finished");
}

#[gpui::test]
async fn the_authorization_header_is_sensitive_and_nothing_prints_the_token(
    cx: &mut TestAppContext,
) {
    let (http, seen) = server(cx, |_| me_reply());
    let notion = client(http, cx);

    assert!(notion.me().await == Ok("acme".to_string()));

    let seen = seen.lock().unwrap();
    assert!(seen.len() == 1);
    assert!(seen[0].method == "GET");
    assert!(seen[0].uri == format!("{ENDPOINT}/users/me"));
    assert!(seen[0].headers["notion-version"] == NOTION_VERSION);
    assert!(seen[0].headers["content-type"] == "application/json");
    let authorization = &seen[0].headers["authorization"];
    assert!(
        authorization == format!("Bearer {SECRET}").as_str(),
        "the token is sent as a bearer token"
    );
    assert!(
        authorization.is_sensitive(),
        "the header is marked sensitive"
    );
    assert!(
        !format!("{:?}", seen[0].headers).contains(SECRET),
        "the header map prints no token"
    );
    let text = format!("{notion:?}");
    assert!(!text.contains(SECRET), "the client prints no token");
    assert!(text.contains("<redacted>"));
}

#[test]
fn the_url_override_is_for_debug_builds_and_loopback_only() {
    let local = "http://127.0.0.1:8123/v1";
    assert!(resolve_endpoint(Some(local), true) == local);
    // A release build ignores it.
    assert!(resolve_endpoint(Some(local), false) == ENDPOINT);
    assert!(resolve_endpoint(None, true) == ENDPOINT);
    for other in [
        "https://127.0.0.1:8123/",
        "http://127.0.0.1/",
        "http://localhost:8123/",
        "http://127.0.0.2:8123/",
        "http://example.com:8123/",
        "http://user:pass@127.0.0.1:8123/",
        "http://127.0.0.1:8123/?next=https://example.com",
        "http://127.0.0.1:8123/#x",
        "not a url",
        "",
    ] {
        assert!(resolve_endpoint(Some(other), true) == ENDPOINT, "{other}");
    }
}

#[gpui::test]
async fn requests_made_together_start_one_spacing_apart(cx: &mut TestAppContext) {
    let (http, seen) = server(cx, |_| me_reply());
    let notion = client(http, cx);
    let start = cx.executor().now();

    let tasks: Vec<_> = (0..4).map(|_| cx.executor().spawn(notion.me())).collect();
    for _ in 0..4 {
        cx.run_until_parked();
        cx.executor().advance_clock(REQUEST_SPACING);
    }
    cx.run_until_parked();
    for task in tasks {
        assert!(task.await == Ok("acme".to_string()));
    }

    let offsets: Vec<Duration> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|seen| seen.at - start)
        .collect();
    assert!(REQUEST_SPACING == Duration::from_millis(334));
    assert!(
        offsets == (0..4).map(|n| REQUEST_SPACING * n).collect::<Vec<_>>(),
        "{offsets:?}"
    );
}

#[gpui::test]
async fn a_rate_limit_waits_out_retry_after_then_succeeds(cx: &mut TestAppContext) {
    let (http, seen) = server(cx, |index| {
        if index == 0 {
            Reply::json(json!({ "object": "error", "code": "rate_limited" }))
                .status(429)
                .header("retry-after", "2")
        } else {
            me_reply()
        }
    });
    let notion = client(http, cx);
    let start = cx.executor().now();

    let mut task = cx.executor().spawn(notion.me());
    cx.run_until_parked();
    assert!(count(&seen) == 1);

    cx.executor().advance_clock(Duration::from_millis(1999));
    cx.run_until_parked();
    assert!(count(&seen) == 1, "nothing is sent before two seconds");
    assert!((&mut task).now_or_never().is_none());

    cx.executor().advance_clock(Duration::from_millis(1));
    cx.run_until_parked();
    assert!(task.await == Ok("acme".to_string()));
    let seen = seen.lock().unwrap();
    assert!(seen.len() == 2);
    assert!(seen[1].at - start == Duration::from_secs(2));
}

#[gpui::test]
async fn a_rate_limit_gives_up_after_five_retries(cx: &mut TestAppContext) {
    let (http, seen) = server(cx, |_| {
        Reply::json(json!({ "object": "error", "code": "rate_limited" })).status(429)
    });
    let notion = client(http, cx);

    let result = drive(cx, notion.me());
    assert!(result == Err(ApiError::RateLimited { retry_after: None }));
    assert!(count(&seen) == 6, "one request and five retries");
}

#[gpui::test]
async fn an_append_is_never_retried_on_a_server_error(cx: &mut TestAppContext) {
    let (http, seen) = server(cx, |_| Reply::json(json!({})).status(502));
    let notion = client(http, cx);

    let result = drive(
        cx,
        notion.append(&block_id(), None, vec![NewBlock::new(BlockKind::Paragraph)]),
    );
    assert!(matches!(result, Err(ApiError::Server(_))));
    let seen = seen.lock().unwrap();
    assert!(seen.len() == 1, "an append is sent once");
    assert!(seen[0].method == "PATCH");
    assert!(seen[0].uri.ends_with("/children"));
}

#[gpui::test]
async fn a_read_is_retried_twice_on_a_server_error(cx: &mut TestAppContext) {
    let (http, seen) = server(cx, |_| Reply::json(json!({})).status(502));
    let notion = client(http, cx);

    let result = drive(cx, notion.children(&block_id(), None));
    assert!(matches!(result, Err(ApiError::Server(_))));
    assert!(count(&seen) == 3, "one request and two retries");

    // A retry that succeeds returns the answer.
    let (http, seen) = server(cx, |index| {
        if index == 0 {
            Reply::json(json!({})).status(503)
        } else {
            Reply::json(block_json())
        }
    });
    let notion = client(http, cx);
    let result = drive(
        cx,
        notion.update(&block_id(), NewBlock::new(BlockKind::Paragraph)),
    );
    assert!(result.map(|block| block.id) == Ok(block_id()));
    assert!(count(&seen) == 2);
}

#[gpui::test]
async fn statuses_map_to_errors_without_the_token(cx: &mut TestAppContext) {
    let cases: Vec<(u16, Value, fn(&ApiError) -> bool)> = vec![
        (
            404,
            json!({ "object": "error", "code": "object_not_found", "message": "nope" }),
            |error| *error == ApiError::NotShared,
        ),
        (
            401,
            json!({ "object": "error", "code": "unauthorized", "message": "bad token" }),
            |error| *error == ApiError::Unauthorized,
        ),
        (
            400,
            json!({ "object": "error", "code": "validation_error", "message": format!("bad {SECRET}") }),
            |error| matches!(error, ApiError::Validation(text) if text.contains("[redacted]")),
        ),
        (
            418,
            json!({ "message": format!("teapot {SECRET}") }),
            |error| matches!(error, ApiError::Server(text) if text.contains("[redacted]")),
        ),
    ];
    for (status, body, expected) in cases {
        let (http, seen) = server(cx, move |_| Reply::json(body.clone()).status(status));
        let error = drive(cx, client(http, cx).page(&BLOCK.parse().unwrap())).unwrap_err();
        assert!(expected(&error), "status {status}");
        assert!(!error.to_string().contains(SECRET), "status {status}");
        assert!(count(&seen) == 1, "status {status}");
    }
}

#[gpui::test]
async fn a_redirect_is_refused_and_not_followed(cx: &mut TestAppContext) {
    let (http, seen) = server(cx, |_| {
        Reply::json(json!({}))
            .status(307)
            .header("location", "https://example.com/")
    });
    let error = drive(cx, client(http, cx).me()).unwrap_err();
    assert!(matches!(&error, ApiError::Server(text) if text.contains("redirect")));
    assert!(count(&seen) == 1);
}

#[gpui::test]
async fn a_body_over_eight_megabytes_is_refused(cx: &mut TestAppContext) {
    let padding = |len: usize| {
        let mut body = br#"{"bot":{"workspace_name":"acme"}}"#.to_vec();
        body.resize(len, b' ');
        body
    };
    assert!(MAX_RESPONSE_BYTES == 8 * 1024 * 1024);

    // Exactly the limit is read.
    let (http, _) = server(cx, move |_| Reply {
        status: 200,
        headers: Vec::new(),
        body: padding(MAX_RESPONSE_BYTES),
    });
    assert!(drive(cx, client(http, cx).me()) == Ok("acme".to_string()));

    // One byte more is refused, and a read is not retried for it.
    let (http, seen) = server(cx, move |_| Reply {
        status: 200,
        headers: Vec::new(),
        body: padding(MAX_RESPONSE_BYTES + 1),
    });
    assert!(drive(cx, client(http, cx).me()) == Err(ApiError::TooLarge));
    assert!(count(&seen) == 1);
}

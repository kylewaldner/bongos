//! A fake HTTP server over [`http_client::FakeHttpClient`]: a handler answers each request, and
//! every request is recorded.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use futures::AsyncReadExt as _;
use http_client::http::HeaderMap;
use http_client::{AsyncBody, FakeHttpClient, HttpClient, RedirectPolicy, Response};
use serde_json::Value;

/// A request as the handler sees it.
pub struct Request {
    /// How many requests came before this one.
    pub index: usize,
    pub method: String,
    pub uri: String,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Request {
    /// The body as JSON, or `null` when it is not JSON.
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

/// What the server does with a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Answer with the reply's status, headers and body.
    Answer,
    /// The transport fails, as a dropped connection would.
    Fail,
    /// No answer ever comes.
    Hang,
}

enum Body {
    Bytes(Vec<u8>),
    Raw(AsyncBody),
}

/// What a handler returns for a request.
pub struct Reply {
    pub outcome: Outcome,
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    body: Body,
    failure: String,
}

impl Reply {
    fn answer(body: Body) -> Self {
        Self {
            outcome: Outcome::Answer,
            status: 200,
            headers: Vec::new(),
            body,
            failure: "connection reset".to_string(),
        }
    }

    /// A 200 answer with `value` as its body.
    pub fn json(value: Value) -> Self {
        Self::answer(Body::Bytes(value.to_string().into_bytes()))
    }

    /// A 200 answer with `body` as its body, to stream bytes that are not a whole document.
    pub fn raw(body: AsyncBody) -> Self {
        Self::answer(Body::Raw(body))
    }

    /// The transport fails with "connection reset".
    pub fn fail() -> Self {
        Self::fail_with("connection reset")
    }

    /// The transport fails with `message`.
    pub fn fail_with(message: &str) -> Self {
        Self {
            outcome: Outcome::Fail,
            failure: message.to_string(),
            ..Self::json(Value::Null)
        }
    }

    /// The response never completes.
    pub fn hang() -> Self {
        Self {
            outcome: Outcome::Hang,
            ..Self::json(Value::Null)
        }
    }

    pub fn status(mut self, status: u16) -> Self {
        self.status = status;
        self
    }

    pub fn header(mut self, name: &'static str, value: &str) -> Self {
        self.headers.push((name, value.to_string()));
        self
    }
}

/// A request the server received.
pub struct SeenRequest {
    pub method: String,
    pub uri: String,
    pub headers: HeaderMap,
    pub redirect: Option<RedirectPolicy>,
    pub body: Vec<u8>,
    /// The caller's clock when the request arrived; `None` for a server without a clock.
    pub at: Option<Instant>,
}

impl SeenRequest {
    /// The body as JSON, or `null` when it is not JSON.
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

/// A shared log of the requests a [`FakeServer`] received, oldest first. Clones share the log.
#[derive(Clone, Default)]
pub struct Seen(Arc<Mutex<Vec<SeenRequest>>>);

impl Seen {
    pub fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Takes the requests received so far out of the log.
    pub fn all(&self) -> Vec<SeenRequest> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }

    /// Runs `read` on the most recent request, if there is one.
    pub fn last<T>(&self, read: impl FnOnce(&SeenRequest) -> T) -> Option<T> {
        self.0.lock().unwrap().last().map(read)
    }
}

/// Builds fake HTTP clients.
pub struct FakeServer;

impl FakeServer {
    /// A client whose requests `handler` answers, and the log of those requests.
    pub fn new(
        handler: impl Fn(&Request) -> Reply + Send + Sync + 'static,
    ) -> (Arc<dyn HttpClient>, Seen) {
        Self::build(handler, None)
    }

    /// Like [`Self::new`], and every recorded request carries `now()` in `at`.
    pub fn stamped(
        handler: impl Fn(&Request) -> Reply + Send + Sync + 'static,
        now: impl Fn() -> Instant + Send + Sync + 'static,
    ) -> (Arc<dyn HttpClient>, Seen) {
        Self::build(handler, Some(Arc::new(now)))
    }

    fn build(
        handler: impl Fn(&Request) -> Reply + Send + Sync + 'static,
        now: Option<Arc<dyn Fn() -> Instant + Send + Sync>>,
    ) -> (Arc<dyn HttpClient>, Seen) {
        let seen = Seen::default();
        let handler = Arc::new(handler);
        let log = seen.clone();
        let http = FakeHttpClient::create(move |request| {
            let (log, handler, now) = (log.clone(), handler.clone(), now.clone());
            async move {
                let (parts, mut body) = request.into_parts();
                let mut bytes = Vec::new();
                body.read_to_end(&mut bytes).await?;
                let request = Request {
                    index: 0,
                    method: parts.method.to_string(),
                    uri: parts.uri.to_string(),
                    headers: parts.headers,
                    body: bytes,
                };
                let request = {
                    let mut seen = log.0.lock().unwrap();
                    let request = Request {
                        index: seen.len(),
                        ..request
                    };
                    seen.push(SeenRequest {
                        method: request.method.clone(),
                        uri: request.uri.clone(),
                        headers: request.headers.clone(),
                        redirect: parts.extensions.get::<RedirectPolicy>().cloned(),
                        body: request.body.clone(),
                        at: now.as_ref().map(|now| now()),
                    });
                    request
                };
                let reply = handler(&request);
                match reply.outcome {
                    Outcome::Answer => {}
                    Outcome::Fail => anyhow::bail!("{}", reply.failure),
                    Outcome::Hang => futures::future::pending::<()>().await,
                }
                let mut response = Response::builder().status(reply.status);
                for (name, value) in reply.headers {
                    response = response.header(name, value);
                }
                Ok(response.body(match reply.body {
                    Body::Bytes(bytes) => AsyncBody::from(bytes),
                    Body::Raw(body) => body,
                })?)
            }
        });
        (http as Arc<dyn HttpClient>, seen)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use futures::FutureExt as _;
    use futures::executor::block_on;
    use serde_json::json;

    use super::*;

    fn post(client: &Arc<dyn HttpClient>, body: &str) -> http_client::http::Request<AsyncBody> {
        let _ = client;
        http_client::http::Request::post("http://test.example/x")
            .header("x-test", "1")
            .body(AsyncBody::from(body.to_string()))
            .unwrap()
    }

    #[test]
    fn it_answers_with_a_status_headers_and_json() {
        let (client, seen) = FakeServer::new(|request| {
            Reply::json(json!({ "echo": request.json(), "index": request.index }))
                .status(201)
                .header("x-reply", "yes")
        });
        let mut response = block_on(client.send(post(&client, r#"{"a":1}"#))).unwrap();
        assert_eq!(response.status(), 201);
        assert_eq!(response.headers()["x-reply"], "yes");
        let mut text = String::new();
        block_on(futures::AsyncReadExt::read_to_string(
            response.body_mut(),
            &mut text,
        ))
        .unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value, json!({ "echo": { "a": 1 }, "index": 0 }));
        assert_eq!(seen.len(), 1);
    }

    #[test]
    fn a_failure_carries_its_message() {
        let (client, _) = FakeServer::new(|_| Reply::fail());
        let error = block_on(client.send(post(&client, ""))).err().unwrap();
        assert_eq!(error.to_string(), "connection reset");
        let (client, _) = FakeServer::new(|_| Reply::fail_with("broken pipe"));
        let error = block_on(client.send(post(&client, ""))).err().unwrap();
        assert_eq!(error.to_string(), "broken pipe");
    }

    #[test]
    fn requests_are_recorded_with_the_injected_stamp() {
        let start = Instant::now();
        let (client, seen) = FakeServer::stamped(
            |_| Reply::json(json!({})),
            move || start + Duration::from_secs(5),
        );
        block_on(client.send(post(&client, r#"{"k":"v"}"#))).unwrap();
        block_on(client.send(post(&client, "not json"))).unwrap();
        assert_eq!(seen.last(|r| r.json()), Some(Value::Null));
        let all = seen.all();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].method, "POST");
        assert_eq!(all[0].uri, "http://test.example/x");
        assert_eq!(all[0].headers["x-test"], "1");
        assert_eq!(all[0].json(), json!({ "k": "v" }));
        assert_eq!(all[0].at, Some(start + Duration::from_secs(5)));
        assert_eq!(all[1].at, Some(start + Duration::from_secs(5)));
    }

    #[test]
    fn an_unstamped_server_records_no_time() {
        let (client, seen) = FakeServer::new(|_| Reply::json(json!({})));
        block_on(client.send(post(&client, ""))).unwrap();
        assert_eq!(seen.last(|r| r.at), Some(None));
    }

    #[test]
    fn a_raw_body_is_streamed() {
        let (client, _) = FakeServer::new(|_| Reply::raw(AsyncBody::from(b"abc".to_vec())));
        let mut response = block_on(client.send(post(&client, ""))).unwrap();
        let mut bytes = Vec::new();
        block_on(futures::AsyncReadExt::read_to_end(
            response.body_mut(),
            &mut bytes,
        ))
        .unwrap();
        assert_eq!(bytes, b"abc");
    }

    #[test]
    fn a_hang_never_completes() {
        let (client, seen) = FakeServer::new(|_| Reply::hang());
        let mut future = client.send(post(&client, "")).boxed();
        assert!(future.as_mut().now_or_never().is_none());
        assert!(future.as_mut().now_or_never().is_none());
        assert_eq!(seen.len(), 1);
    }
}

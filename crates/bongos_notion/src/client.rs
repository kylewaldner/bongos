//! [`HttpNotion`]: the [`NotionApi`] over the application's shared HTTP client.
//!
//! Every request goes to [`ENDPOINT`] with the token in a sensitive `Authorization` header, the
//! pinned `Notion-Version` and a JSON content type. Redirects are not followed, so the header never
//! goes to another host; a redirect is an error. One exchange, from sending to the last byte of the
//! response, may take [`TIMEOUT`], and at most [`MAX_RESPONSE_BYTES`] plus one byte of a response is
//! ever read.
//!
//! All clients built by one factory share one [`Limiter`]: requests start at least
//! [`REQUEST_SPACING`] apart. A `429` holds every request, including those already waiting for a
//! slot, for its `Retry-After` and is retried up to [`MAX_RATE_LIMIT_RETRIES`] times, since Notion
//! did nothing with it. A `Retry-After` over [`MAX_RETRY_AFTER`] still holds the others but fails
//! the request as rate limited at once. Reads and block or title
//! updates, which can be sent twice without harm, are retried [`MAX_FAILURE_RETRIES`] times on a
//! network error or a `5xx`; appends, deletes and page creates never are, as the first one may
//! have been done.
//!
//! Error texts are redacted by construction: what this module writes itself is a fixed string,
//! never the transport error, the request, its headers or its url. The only outside text is
//! Notion's own error message, which passes through [`Token::redact`], loses its control
//! characters and is cut short before it leaves this module.

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bongos_notion_model::{
    ApiError, Block, BlockId, ChildrenPage, NewBlock, NotionApi, Page, PageId,
};
use futures::future::{self, BoxFuture, Either};
use futures::{AsyncReadExt as _, FutureExt as _};
use gpui::BackgroundExecutor;
use http_client::http::{HeaderValue, header};
use http_client::{AsyncBody, HttpClient, HttpRequestExt as _, Method, RedirectPolicy, Url};
use serde_json::{Map, Value, json};

use crate::token::{ClientFactory, Token};

/// Where requests go.
pub const ENDPOINT: &str = "https://api.notion.com/v1";
/// A debug build sends to this loopback url instead when it is set (see [`resolve_endpoint`]).
pub const OVERRIDE_ENV: &str = "BONGOS_NOTION_API_URL";
/// The API version every request pins.
pub const NOTION_VERSION: &str = "2022-06-28";
/// How long one exchange, from sending to the last byte of the response, may take.
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// The largest response body accepted.
pub const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
/// The least time between the starts of two requests.
pub const REQUEST_SPACING: Duration = Duration::from_millis(334);
/// How many times a rate-limited request is sent again before [`ApiError::RateLimited`].
pub const MAX_RATE_LIMIT_RETRIES: usize = 5;
/// How many times a request that can be repeated is sent again after a network error or a `5xx`.
pub const MAX_FAILURE_RETRIES: usize = 2;
/// The wait after a `429` without a readable `Retry-After`.
pub const DEFAULT_RETRY_AFTER: Duration = Duration::from_secs(1);
/// A `Retry-After` longer than this is not waited out by the request: it fails as rate limited at
/// once, but the limiter still holds every other request for the `Retry-After` (up to
/// [`MAX_HOLD`]).
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);
/// The longest the limiter holds requests for one `Retry-After`, so an absurd value cannot stop
/// requests for good or overflow the clock.
pub const MAX_HOLD: Duration = Duration::from_secs(60 * 60);
/// The largest page of children asked for.
const PAGE_SIZE: &str = "100";
/// Longest message of Notion's own that is kept.
const MAX_MESSAGE_CHARS: usize = 200;

/// The endpoint to use: `override_url` when this is a debug build and the url is
/// `http://127.0.0.1:<port>/...`, else [`ENDPOINT`]. A release build ignores the override.
pub fn resolve_endpoint(override_url: Option<&str>, is_debug: bool) -> String {
    match override_url.and_then(loopback_url) {
        Some(url) if is_debug => url.to_string(),
        _ => ENDPOINT.to_string(),
    }
}

/// [`resolve_endpoint`] with the environment and this build's profile.
pub fn endpoint() -> String {
    resolve_endpoint(
        std::env::var(OVERRIDE_ENV).ok().as_deref(),
        cfg!(debug_assertions),
    )
}

/// The parsed [`Url`] when `text` is an `http` url to `127.0.0.1` with an explicit port, no
/// credentials, no query and no fragment.
fn loopback_url(text: &str) -> Option<Url> {
    let url = Url::parse(text.trim()).ok()?;
    let loopback = url.scheme() == "http"
        && url.host() == Some(http_client::Host::Ipv4([127, 0, 0, 1].into()))
        && url.port().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none();
    loopback.then_some(url)
}

/// A [`ClientFactory`] that builds [`HttpNotion`]s over `http`, all sharing one [`Limiter`]. It
/// is called only with a token a command read, so nothing is built or sent before then.
pub(crate) fn http_factory(
    http: Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
) -> ClientFactory {
    let limiter = Limiter::new(executor.clone());
    Arc::new(move |token: &Token| {
        Arc::new(HttpNotion::new(
            http.clone(),
            executor.clone(),
            limiter.clone(),
            token.clone(),
            endpoint(),
        )) as Arc<dyn NotionApi>
    })
}

/// Spaces the starts of requests at least [`REQUEST_SPACING`] apart, on the executor's clock, and
/// holds them all while Notion asks to wait.
pub struct Limiter {
    executor: BackgroundExecutor,
    state: Mutex<LimiterState>,
}

#[derive(Default)]
struct LimiterState {
    /// The earliest start of the next request.
    next: Option<Instant>,
    /// No request starts before this, even one that already holds a slot.
    hold_until: Option<Instant>,
}

impl Limiter {
    pub fn new(executor: BackgroundExecutor) -> Arc<Self> {
        Arc::new(Self {
            executor,
            state: Mutex::new(LimiterState::default()),
        })
    }

    /// Waits for the next free slot. Slots are handed out in order, so requests made together
    /// start one spacing apart. A request whose slot comes during a hold gives it up, waits the
    /// hold out and takes a new slot, so nothing starts inside a `Retry-After`.
    async fn acquire(&self) {
        let mut slot: Option<Instant> = None;
        loop {
            let wait = {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let now = self.executor.now();
                match state.hold_until.filter(|hold| *hold > now) {
                    Some(hold) => {
                        slot = None;
                        hold - now
                    }
                    None => {
                        let at = match slot {
                            Some(at) => at,
                            None => {
                                let at = state.next.map_or(now, |next| next.max(now));
                                state.next = Some(at + REQUEST_SPACING);
                                slot = Some(at);
                                at
                            }
                        };
                        if at <= now {
                            return;
                        }
                        at - now
                    }
                }
            };
            self.executor.timer(wait).await;
        }
    }

    /// Starts no request before `delay` from now. A delay past what the clock can hold is cut to
    /// [`MAX_HOLD`].
    fn hold_for(&self, delay: Duration) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let now = self.executor.now();
        let until = now + delay.min(MAX_HOLD);
        state.hold_until = Some(state.hold_until.map_or(until, |hold| hold.max(until)));
        state.next = Some(state.next.map_or(until, |next| next.max(until)));
    }
}

struct Inner {
    http: Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
    limiter: Arc<Limiter>,
    endpoint: String,
    token: Token,
    /// The `Authorization` value, marked sensitive. `None` when the token cannot be a header
    /// value; then nothing is sent.
    authorization: Option<HeaderValue>,
}

/// The Notion API over HTTP. `Debug` shows the endpoint only.
#[derive(Clone)]
pub struct HttpNotion {
    inner: Arc<Inner>,
}

impl fmt::Debug for HttpNotion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpNotion")
            .field("endpoint", &self.inner.endpoint)
            .field("token", &"<redacted>")
            .finish()
    }
}

impl HttpNotion {
    pub fn new(
        http: Arc<dyn HttpClient>,
        executor: BackgroundExecutor,
        limiter: Arc<Limiter>,
        token: Token,
        endpoint: String,
    ) -> Self {
        let authorization = token.authorization();
        Self {
            inner: Arc::new(Inner {
                http,
                executor,
                limiter,
                endpoint,
                token,
                authorization,
            }),
        }
    }
}

/// Whether a request may be sent again after a network error or a `5xx`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Repeat {
    /// Sending it twice does no harm: reads and writes over a block or a title.
    Safe,
    /// It may have been done the first time: appends, deletes and page creates.
    Never,
}

struct Call {
    method: Method,
    path: String,
    query: Vec<(&'static str, String)>,
    body: Option<Value>,
    repeat: Repeat,
}

impl Call {
    fn new(method: Method, path: String, repeat: Repeat) -> Self {
        Self {
            method,
            path,
            query: Vec::new(),
            body: None,
            repeat,
        }
    }

    fn body(mut self, body: Value) -> Self {
        self.body = Some(body);
        self
    }
}

/// What one exchange brought back.
struct Answer {
    status: u16,
    retry_after: Option<Duration>,
    body: Vec<u8>,
}

fn network(text: &str) -> ApiError {
    ApiError::Network(text.to_string())
}

fn server(text: &str) -> ApiError {
    ApiError::Server(text.to_string())
}

fn malformed() -> ApiError {
    server("malformed Notion response")
}

/// Text from Notion made safe to show: without the token, free of control characters, cut short.
fn scrub(text: &str, token: &Token) -> String {
    token
        .redact(text)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_MESSAGE_CHARS)
        .collect()
}

fn clean(error: ApiError, token: &Token) -> ApiError {
    match error {
        ApiError::Server(text) => ApiError::Server(scrub(&text, token)),
        ApiError::Network(text) => ApiError::Network(scrub(&text, token)),
        ApiError::Validation(text) => ApiError::Validation(scrub(&text, token)),
        other => other,
    }
}

fn parse_retry_after(value: Option<&HeaderValue>) -> Option<Duration> {
    let seconds = value?.to_str().ok()?.trim().parse::<u64>().ok()?;
    Some(Duration::from_secs(seconds))
}

fn url_of(inner: &Inner, call: &Call) -> Result<Url, ApiError> {
    let base = inner.endpoint.trim_end_matches('/');
    let mut url = Url::parse(&format!("{base}/{}", call.path))
        .map_err(|_| network("could not build the request"))?;
    if !call.query.is_empty() {
        let mut pairs = url.query_pairs_mut();
        for (name, value) in &call.query {
            pairs.append_pair(name, value);
        }
    }
    Ok(url)
}

/// One exchange: send, read at most [`MAX_RESPONSE_BYTES`] plus one byte.
async fn exchange_unbounded(
    inner: &Inner,
    call: &Call,
    url: &str,
    authorization: HeaderValue,
) -> Result<Answer, ApiError> {
    let body = match &call.body {
        Some(body) => AsyncBody::from(
            serde_json::to_vec(body).map_err(|_| server("could not encode the request"))?,
        ),
        None => AsyncBody::empty(),
    };
    let request = http_client::Request::builder()
        .method(call.method.clone())
        .uri(url)
        .header(header::AUTHORIZATION, authorization)
        .header("Notion-Version", NOTION_VERSION)
        .header(header::CONTENT_TYPE, "application/json")
        .follow_redirects(RedirectPolicy::NoFollow)
        .body(body)
        .map_err(|_| network("could not build the request"))?;
    let response = inner
        .http
        .send(request)
        .await
        .map_err(|_| network("the request failed"))?;
    let status = response.status().as_u16();
    let retry_after = parse_retry_after(response.headers().get(header::RETRY_AFTER));
    let mut reader = response.into_body().take(MAX_RESPONSE_BYTES as u64 + 1);
    let mut buffer = Vec::new();
    reader
        .read_to_end(&mut buffer)
        .await
        .map_err(|_| network("could not read the response"))?;
    if buffer.len() > MAX_RESPONSE_BYTES {
        return Err(server("Notion's response was too large"));
    }
    Ok(Answer {
        status,
        retry_after,
        body: buffer,
    })
}

async fn exchange(
    inner: &Inner,
    call: &Call,
    url: &str,
    authorization: HeaderValue,
) -> Result<Answer, ApiError> {
    let work = exchange_unbounded(inner, call, url, authorization).boxed();
    match future::select(work, inner.executor.timer(TIMEOUT)).await {
        Either::Left((result, _)) => result,
        Either::Right(_) => Err(network("timed out after 30 seconds")),
    }
}

/// Sends `call` through the limiter, retrying as its kind allows, and decodes a success.
async fn send(inner: &Inner, call: Call) -> Result<Value, ApiError> {
    let Some(authorization) = inner.authorization.clone() else {
        return Err(ApiError::Unauthorized);
    };
    let url = url_of(inner, &call)?.to_string();
    let mut rate_limited = 0;
    let mut failures = 0;
    loop {
        inner.limiter.acquire().await;
        let answer = match exchange(inner, &call, &url, authorization.clone()).await {
            Ok(answer) => answer,
            Err(ApiError::Network(_))
                if call.repeat == Repeat::Safe && failures < MAX_FAILURE_RETRIES =>
            {
                failures += 1;
                continue;
            }
            Err(error) => return Err(clean(error, &inner.token)),
        };
        let status = answer.status;
        if status == 429 {
            let wait = answer.retry_after.unwrap_or(DEFAULT_RETRY_AFTER);
            inner.limiter.hold_for(wait);
            if rate_limited >= MAX_RATE_LIMIT_RETRIES || wait > MAX_RETRY_AFTER {
                return Err(ApiError::RateLimited {
                    retry_after: answer.retry_after.map(|wait| wait.as_secs()),
                });
            }
            rate_limited += 1;
            continue;
        }
        if (200..300).contains(&status) {
            if answer.body.iter().all(u8::is_ascii_whitespace) {
                return Ok(Value::Null);
            }
            return serde_json::from_slice(&answer.body).map_err(|_| malformed());
        }
        if (300..400).contains(&status) {
            return Err(server(
                "Notion answered with a redirect, which is not followed",
            ));
        }
        if status >= 500 && call.repeat == Repeat::Safe && failures < MAX_FAILURE_RETRIES {
            failures += 1;
            continue;
        }
        let retry_after = answer.retry_after.map(|wait| wait.as_secs());
        let error = ApiError::from_error_json(status, &answer.body, retry_after);
        return Err(clean(error, &inner.token));
    }
}

fn results(value: &Value) -> Result<&Vec<Value>, ApiError> {
    value
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(malformed)
}

fn title_property(title: &str) -> Value {
    json!({ "title": { "title": [{ "type": "text", "text": { "content": title } }] } })
}

/// The body of a block update: the type object alone, as an update cannot change the type or the
/// children.
fn update_body(block: &NewBlock) -> Value {
    let mut body = Map::new();
    if let Value::Object(mut object) = block.to_json() {
        let type_str = block.kind.as_type_str().to_string();
        if let Some(mut type_object) = object.remove(&type_str) {
            if let Some(fields) = type_object.as_object_mut() {
                fields.remove("children");
            }
            body.insert(type_str, type_object);
        }
    }
    Value::Object(body)
}

impl HttpNotion {
    fn call<T: Send + 'static>(
        &self,
        call: Call,
        parse: impl FnOnce(&Value) -> Result<T, ApiError> + Send + 'static,
    ) -> BoxFuture<'static, Result<T, ApiError>> {
        let inner = self.inner.clone();
        async move {
            let value = send(&inner, call).await?;
            parse(&value)
        }
        .boxed()
    }
}

impl NotionApi for HttpNotion {
    fn me(&self) -> BoxFuture<'static, Result<String, ApiError>> {
        let call = Call::new(Method::GET, "users/me".into(), Repeat::Safe);
        self.call(call, |value| {
            let name = value
                .pointer("/bot/workspace_name")
                .and_then(Value::as_str)
                .or_else(|| value.get("name").and_then(Value::as_str))
                .unwrap_or("Notion");
            Ok(name.to_string())
        })
    }

    fn page(&self, id: &PageId) -> BoxFuture<'static, Result<Page, ApiError>> {
        let call = Call::new(Method::GET, format!("pages/{}", id.dashed()), Repeat::Safe);
        self.call(call, |value| {
            Page::from_json(value).map_err(|_| malformed())
        })
    }

    fn children(
        &self,
        id: &BlockId,
        cursor: Option<String>,
    ) -> BoxFuture<'static, Result<ChildrenPage, ApiError>> {
        let mut call = Call::new(
            Method::GET,
            format!("blocks/{}/children", id.dashed()),
            Repeat::Safe,
        );
        call.query.push(("page_size", PAGE_SIZE.to_string()));
        if let Some(cursor) = cursor {
            call.query.push(("start_cursor", cursor));
        }
        self.call(call, |value| {
            ChildrenPage::from_json(value).map_err(|_| malformed())
        })
    }

    fn append(
        &self,
        parent: &BlockId,
        after: Option<&BlockId>,
        blocks: Vec<NewBlock>,
    ) -> BoxFuture<'static, Result<Vec<Block>, ApiError>> {
        let mut body = Map::new();
        body.insert(
            "children".into(),
            Value::Array(blocks.iter().map(NewBlock::to_json).collect()),
        );
        if let Some(after) = after {
            body.insert("after".into(), json!(after.dashed()));
        }
        let call = Call::new(
            Method::PATCH,
            format!("blocks/{}/children", parent.dashed()),
            Repeat::Never,
        )
        .body(Value::Object(body));
        self.call(call, |value| {
            results(value)?
                .iter()
                .map(|block| Block::from_json(block).map_err(|_| malformed()))
                .collect()
        })
    }

    fn update(&self, id: &BlockId, block: NewBlock) -> BoxFuture<'static, Result<Block, ApiError>> {
        let call = Call::new(
            Method::PATCH,
            format!("blocks/{}", id.dashed()),
            Repeat::Safe,
        )
        .body(update_body(&block));
        self.call(call, |value| {
            Block::from_json(value).map_err(|_| malformed())
        })
    }

    fn delete(&self, id: &BlockId) -> BoxFuture<'static, Result<(), ApiError>> {
        let call = Call::new(
            Method::DELETE,
            format!("blocks/{}", id.dashed()),
            Repeat::Never,
        );
        self.call(call, |_| Ok(()))
    }

    fn set_title(&self, id: &PageId, title: &str) -> BoxFuture<'static, Result<(), ApiError>> {
        let call = Call::new(
            Method::PATCH,
            format!("pages/{}", id.dashed()),
            Repeat::Safe,
        )
        .body(json!({ "properties": title_property(title) }));
        self.call(call, |_| Ok(()))
    }

    fn create_page(
        &self,
        parent: &PageId,
        title: &str,
        blocks: Vec<NewBlock>,
    ) -> BoxFuture<'static, Result<Page, ApiError>> {
        let children: Vec<Value> = blocks.iter().map(NewBlock::to_json).collect();
        let call = Call::new(Method::POST, "pages".into(), Repeat::Never).body(json!({
            "parent": { "type": "page_id", "page_id": parent.dashed() },
            "properties": title_property(title),
            "children": children,
        }));
        self.call(call, |value| {
            Page::from_json(value).map_err(|_| malformed())
        })
    }

    fn search_pages(&self, query: &str) -> BoxFuture<'static, Result<Vec<Page>, ApiError>> {
        let call = Call::new(Method::POST, "search".into(), Repeat::Safe).body(json!({
            "query": query,
            "filter": { "property": "object", "value": "page" },
            "page_size": 100,
        }));
        self.call(call, |value| {
            results(value)?
                .iter()
                .filter(|item| item.get("object").and_then(Value::as_str) == Some("page"))
                .map(|page| Page::from_json(page).map_err(|_| malformed()))
                .collect()
        })
    }
}

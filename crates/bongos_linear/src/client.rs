//! [`HttpLinear`]: the [`LinearApi`] over the application's shared HTTP client.
//!
//! Every request is one `POST` of a GraphQL body to [`ENDPOINT`] with the token in a sensitive
//! `Authorization` header, a 15 second limit for the whole exchange and a 4 MB limit on the
//! response body, of which at most 4 MB plus one byte is ever read. Redirects are not followed, so
//! the header never goes to another host.
//!
//! Error texts are redacted by construction. What this module writes itself is a fixed string:
//! never the underlying transport error, the request, its headers or its url. The only text that
//! comes from outside is a message of Linear's own GraphQL error; it is cut short, stripped of
//! control characters and scrubbed of the token and of anything shaped like a Linear key before it
//! leaves this module. Nothing here logs the token or the header.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bongos_integration_core::{
    Body, Endpoint, Limits, RedirectRule, Request, TrailingSlash, Transport, clean_message,
};
use bongos_integration_gpui::ExecutorClock;
use bongos_linear_model::graphql::{
    BATCH_BUDGET, COMPLEXITY_LIMIT, ParsedIssue, Request as GraphqlRequest, ResponseMeta,
    apply_children_page, batch_size, children_page_request, create_request, issues_requests,
    parse_children_page, parse_create, parse_issues, parse_recent, parse_set_state,
    parse_team_states, parse_viewer, recent_request, set_state_request, shrink_budget,
    team_states_request, viewer_request,
};
use bongos_linear_model::{
    ApiError, Issue, IssueRef, IssueSummary, LinearApi, NewIssue, WorkflowState,
};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::BackgroundExecutor;
use http_client::http::{HeaderValue, header};
use http_client::{HttpClient, Method};
use serde_json::Value;

use crate::token::{ClientFactory, LinearKey, Token};

/// Where requests go.
pub const ENDPOINT: &str = "https://api.linear.app/graphql";
/// A debug build sends to this loopback url instead when it is set (see [`resolve_endpoint`]).
pub const OVERRIDE_ENV: &str = "BONGOS_LINEAR_API_URL";
/// How long one exchange, from sending to the last byte of the response, may take.
pub const TIMEOUT: Duration = Duration::from_secs(15);
/// The largest response body accepted.
pub const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// The endpoint to use: `override_url` when this is a debug build and the url is
/// `http://127.0.0.1:<port>/...`, else [`ENDPOINT`]. A release build ignores the override.
#[cfg(test)]
pub fn resolve_endpoint(override_url: Option<&str>, is_debug: bool) -> String {
    Endpoint::resolve(override_url, ENDPOINT, is_debug, TrailingSlash::Keep)
}

/// [`resolve_endpoint`] with the environment and this build's profile.
pub fn endpoint() -> String {
    Endpoint::from_env(OVERRIDE_ENV, ENDPOINT, TrailingSlash::Keep)
}

/// A [`ClientFactory`] that builds [`HttpLinear`]s over `http`.
pub(crate) fn http_factory(
    http: Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
) -> ClientFactory {
    Arc::new(move |token: &Token| {
        Arc::new(HttpLinear::new(
            http.clone(),
            executor.clone(),
            token.clone(),
            endpoint(),
        )) as Arc<dyn LinearApi>
    })
}

/// Now as Unix milliseconds.
pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

struct Inner {
    transport: Transport,
    endpoint: String,
    token: Token,
    /// The `Authorization` value, marked sensitive. `None` when the token cannot be a header
    /// value; then nothing is sent.
    authorization: Option<HeaderValue>,
    /// What the last response said about the request window; see [`LinearApi::low_requests`].
    low_requests: std::sync::Mutex<Option<Option<u64>>>,
}

/// The Linear API over HTTP. `Debug` shows the endpoint only.
#[derive(Clone)]
pub struct HttpLinear {
    inner: Arc<Inner>,
}

impl fmt::Debug for HttpLinear {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpLinear")
            .field("endpoint", &self.inner.endpoint)
            .field("token", &"<redacted>")
            .finish()
    }
}

impl HttpLinear {
    pub(crate) fn new(
        http: Arc<dyn HttpClient>,
        executor: BackgroundExecutor,
        token: Token,
        endpoint: String,
    ) -> Self {
        let limits = Limits {
            max_bytes: MAX_RESPONSE_BYTES,
            timeout: TIMEOUT,
        };
        let transport = Transport::new(http, limits, Arc::new(ExecutorClock::new(executor)));
        let authorization = token.header_value();
        Self {
            inner: Arc::new(Inner {
                transport,
                endpoint,
                token,
                authorization,
                low_requests: Default::default(),
            }),
        }
    }
}

/// Longest message of Linear's own that is kept.
const MAX_MESSAGE_CHARS: usize = 200;
/// The response headers [`ResponseMeta::from_headers`] reads.
const META_HEADERS: &[&str] = &[
    "retry-after",
    "x-ratelimit-requests-reset",
    "x-complexity",
    "x-ratelimit-requests-remaining",
];

/// Text from outside this module, made safe to show: cut short, free of control characters,
/// without the token and without anything shaped like a Linear key.
fn clean(error: ApiError, token: &Token) -> ApiError {
    let text = |text: String| clean_message::<LinearKey>(&text, token, MAX_MESSAGE_CHARS);
    match error {
        ApiError::Server(message) => ApiError::Server(text(message)),
        ApiError::Network(message) => ApiError::Network(text(message)),
        ApiError::NotFound(message) => ApiError::NotFound(text(message)),
        ApiError::Duplicate(message) => ApiError::Duplicate(text(message)),
        other => other,
    }
}

/// Linear documents the reset header as Unix milliseconds; a value that is plainly seconds (before
/// the year 5138 as seconds, before 1973 as milliseconds) is scaled up.
fn normalize_reset(meta: &mut ResponseMeta) {
    if let Some(reset) = meta.requests_reset_ms
        && reset < 100_000_000_000
    {
        meta.requests_reset_ms = Some(reset * 1000);
    }
}

fn meta_of(status: u16, headers: &[(String, String)]) -> ResponseMeta {
    let mut meta = ResponseMeta::from_headers(status, |name| {
        headers
            .iter()
            .find(|(kept, _)| kept == name)
            .map(|(_, value)| value.clone())
    });
    normalize_reset(&mut meta);
    meta
}

/// One exchange: send, read at most 4 MiB plus one byte, decode.
async fn exchange(inner: &Inner, body: &Value) -> Result<(ResponseMeta, Value), ApiError> {
    let Some(authorization) = inner.authorization.clone() else {
        return Err(ApiError::Unauthorized);
    };
    let request = Request {
        method: Method::POST,
        url: inner.endpoint.clone(),
        headers: vec![
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            ),
            (header::AUTHORIZATION, authorization),
        ],
        body: Body::Json(body.clone()),
        keep_headers: META_HEADERS,
    };
    let raw = inner
        .transport
        .exchange(request, RedirectRule::ReadBody)
        .await?;
    let meta = meta_of(raw.status, &raw.headers);
    if meta.requests_remaining.is_some() {
        *inner.low_requests.lock().unwrap_or_else(|e| e.into_inner()) =
            meta.requests_low().then(|| meta.requests_reset_ms);
    }
    let value = match serde_json::from_slice(&raw.body) {
        Ok(value) => value,
        // A failure page (a proxy's or a gateway's) is not JSON; its status says enough.
        Err(_) if !(200..300).contains(&raw.status) => Value::Null,
        Err(_) => return Err(ApiError::Server("malformed Linear response".to_string())),
    };
    Ok((meta, value))
}

/// Sends `request` and parses its response with `parse`.
async fn call<T>(
    inner: &Inner,
    request: GraphqlRequest,
    parse: impl FnOnce(&Value, &ResponseMeta, u64) -> Result<T, ApiError>,
) -> Result<T, ApiError> {
    let (meta, body) = exchange(inner, &request.body)
        .await
        .map_err(|error| clean(error, &inner.token))?;
    parse(&body, &meta, now_ms()).map_err(|error| clean(error, &inner.token))
}

/// Reads `refs` in batches sized by the server's own complexity figure, then every ticket's
/// remaining subtickets, page by page, up to the cap.
async fn read_issues(inner: &Inner, refs: Vec<IssueRef>) -> Result<Vec<Issue>, ApiError> {
    let mut issues = Vec::new();
    let mut budget = BATCH_BUDGET;
    let mut rest = refs.as_slice();
    while !rest.is_empty() {
        let size = batch_size(budget.min(COMPLEXITY_LIMIT)).min(rest.len());
        let (batch, tail) = rest.split_at(size);
        rest = tail;
        let Some(request) = issues_requests(batch, budget).into_iter().next() else {
            continue;
        };
        let (meta, body) = exchange(inner, &request.body)
            .await
            .map_err(|error| clean(error, &inner.token))?;
        if let Some(observed) = meta.complexity {
            budget = shrink_budget(budget, request.complexity, observed);
        }
        let parsed = parse_issues(batch, &body, &meta, now_ms())
            .map_err(|error| clean(error, &inner.token))?;
        for ParsedIssue {
            mut issue,
            next_children_cursor,
        } in parsed
        {
            let mut cursor = next_children_cursor;
            while let Some(after) = cursor.take() {
                let Some(request) = children_page_request(&issue.id, issue.children.len(), &after)
                else {
                    break;
                };
                let page = call(inner, request, |body, meta, now| {
                    parse_children_page(&issue.id, body, meta, now)
                })
                .await?;
                if page.children.is_empty() {
                    break;
                }
                cursor = apply_children_page(&mut issue, page);
            }
            issues.push(issue);
        }
    }
    Ok(issues)
}

impl LinearApi for HttpLinear {
    fn low_requests(&self) -> Option<Option<u64>> {
        *self
            .inner
            .low_requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn issues(&self, ids: Vec<IssueRef>) -> BoxFuture<'static, Result<Vec<Issue>, ApiError>> {
        let inner = self.inner.clone();
        async move { read_issues(&inner, ids).await }.boxed()
    }

    fn recent(&self, limit: usize) -> BoxFuture<'static, Result<Vec<IssueSummary>, ApiError>> {
        let inner = self.inner.clone();
        async move { call(&inner, recent_request(limit), parse_recent).await }.boxed()
    }

    fn team_states(
        &self,
        team_id: &str,
    ) -> BoxFuture<'static, Result<Vec<WorkflowState>, ApiError>> {
        let inner = self.inner.clone();
        let team_id = team_id.to_string();
        async move {
            let request = team_states_request(&team_id);
            call(&inner, request, |body, meta, now| {
                parse_team_states(&team_id, body, meta, now)
            })
            .await
        }
        .boxed()
    }

    fn set_state(
        &self,
        issue_id: &str,
        state_id: &str,
    ) -> BoxFuture<'static, Result<(), ApiError>> {
        let inner = self.inner.clone();
        let (issue_id, state_id) = (issue_id.to_string(), state_id.to_string());
        async move {
            let request = set_state_request(&issue_id, &state_id);
            call(&inner, request, |body, meta, now| {
                parse_set_state(&issue_id, body, meta, now)
            })
            .await
        }
        .boxed()
    }

    fn create(&self, input: NewIssue) -> BoxFuture<'static, Result<IssueSummary, ApiError>> {
        let inner = self.inner.clone();
        async move {
            let request = create_request(&input);
            call(&inner, request, |body, meta, now| {
                parse_create(input.id, body, meta, now)
            })
            .await
        }
        .boxed()
    }

    fn viewer(&self) -> BoxFuture<'static, Result<String, ApiError>> {
        let inner = self.inner.clone();
        async move { call(&inner, viewer_request(), parse_viewer).await }.boxed()
    }
}

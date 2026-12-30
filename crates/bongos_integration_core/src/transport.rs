//! [`Transport`]: one HTTP exchange of an integration client, from sending to the last byte read.
//!
//! An exchange never follows a redirect, so a credential header never goes to another host. It
//! may take [`Limits::timeout`] in all, timed on the injected clock, and reads at most
//! [`Limits::max_bytes`] of the body plus one byte, so a larger body is refused without reading
//! the rest. Nothing is retried.
//!
//! A [`TransportError`] is a bare kind: the transport's own message may quote the url or the
//! request, so it is dropped. Only the response headers the caller names in
//! [`Request::keep_headers`] are kept.
//!
//! A [`Transport`] holds only the shared HTTP client, the clock and its limits; concurrent
//! exchanges share nothing else.

use std::sync::Arc;
use std::time::Duration;

use bongos_core::time::AsyncClock;
use futures::future::{self, Either};
use futures::{AsyncReadExt as _, FutureExt as _};
use http_client::http::{HeaderMap, HeaderName, HeaderValue};
use http_client::{AsyncBody, HttpClient, HttpRequestExt as _, Method, RedirectPolicy};

/// How much one exchange may read, and for how long.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The largest response body accepted; at most one byte more is read.
    pub max_bytes: usize,
    /// How long one exchange, from sending to the last byte of the response, may take.
    pub timeout: Duration,
}

/// The body of a [`Request`]. The transport encodes it but sets no `Content-Type`; the caller
/// names that in [`Request::headers`].
#[derive(Clone, Debug, PartialEq)]
pub enum Body {
    /// No body.
    Empty,
    /// These bytes as they are.
    Bytes(Vec<u8>),
    /// A JSON document.
    Json(serde_json::Value),
    /// `application/x-www-form-urlencoded` pairs, in order.
    Form(Vec<(&'static str, String)>),
}

/// One request to send.
#[derive(Clone, Debug)]
pub struct Request {
    pub method: Method,
    pub url: String,
    /// Sent as given; mark a credential's value sensitive before it goes here.
    pub headers: Vec<(HeaderName, HeaderValue)>,
    pub body: Body,
    /// The response headers to keep in [`Raw::headers`], matched without regard to case; every
    /// other header is dropped. A header the response repeats keeps its first value.
    pub keep_headers: &'static [&'static str],
}

/// What to do with a 3xx answer. The redirect is never followed either way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RedirectRule {
    /// Fail with [`TransportError::Redirect`] before any of the body is read.
    RefuseBeforeBody,
    /// Read the body and return the answer like any other.
    ReadBody,
}

/// The status, the kept headers and the body of an answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Raw {
    pub status: u16,
    /// The headers named in [`Request::keep_headers`] that the answer had, in that order, each
    /// under the name the caller gave.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Why an exchange failed. It holds no transport message, url or header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportError {
    /// The body could not be encoded.
    Encode,
    /// The request could not be built (an invalid url, method or header).
    Build,
    /// Sending failed or no answer came.
    Send,
    /// Reading the body failed.
    Read,
    /// The body is over [`Limits::max_bytes`].
    TooLarge,
    /// The exchange took [`Limits::timeout`].
    TimedOut,
    /// The answer was a redirect, refused by [`RedirectRule::RefuseBeforeBody`].
    Redirect { status: u16 },
}

/// Sends requests over a shared HTTP client within [`Limits`].
#[derive(Clone)]
pub struct Transport {
    http: Arc<dyn HttpClient>,
    limits: Limits,
    timer: Arc<dyn AsyncClock>,
}

impl std::fmt::Debug for Transport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Transport")
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

impl Transport {
    pub fn new(http: Arc<dyn HttpClient>, limits: Limits, timer: Arc<dyn AsyncClock>) -> Self {
        Self {
            http,
            limits,
            timer,
        }
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// Sends `request` and reads its answer within [`Limits::timeout`].
    pub async fn exchange(
        &self,
        request: Request,
        redirect: RedirectRule,
    ) -> Result<Raw, TransportError> {
        let work = self.exchange_unbounded(request, redirect).boxed();
        match future::select(work, self.timer.timer(self.limits.timeout)).await {
            Either::Left((result, _)) => result,
            Either::Right(_) => Err(TransportError::TimedOut),
        }
    }

    /// One exchange without the time limit.
    async fn exchange_unbounded(
        &self,
        request: Request,
        redirect: RedirectRule,
    ) -> Result<Raw, TransportError> {
        let body = match request.body {
            Body::Empty => AsyncBody::empty(),
            Body::Bytes(bytes) => AsyncBody::from(bytes),
            Body::Json(value) => {
                AsyncBody::from(serde_json::to_vec(&value).map_err(|_| TransportError::Encode)?)
            }
            Body::Form(pairs) => {
                let encoded = url::form_urlencoded::Serializer::new(String::new())
                    .extend_pairs(pairs.iter().map(|(name, value)| (*name, value.as_str())))
                    .finish();
                AsyncBody::from(encoded.into_bytes())
            }
        };
        let mut builder = http_client::Request::builder()
            .method(request.method)
            .uri(request.url);
        for (name, value) in request.headers {
            builder = builder.header(name, value);
        }
        let http_request = builder
            .follow_redirects(RedirectPolicy::NoFollow)
            .body(body)
            .map_err(|_| TransportError::Build)?;
        // The transport error may quote the url or the request; it is dropped.
        let response = self
            .http
            .send(http_request)
            .await
            .map_err(|_| TransportError::Send)?;
        let status = response.status().as_u16();
        if redirect == RedirectRule::RefuseBeforeBody && (300..400).contains(&status) {
            return Err(TransportError::Redirect { status });
        }
        let headers = kept_headers(response.headers(), request.keep_headers);
        let max_bytes = self.limits.max_bytes;
        let mut reader = response.into_body().take(max_bytes as u64 + 1);
        let mut body = Vec::new();
        reader
            .read_to_end(&mut body)
            .await
            .map_err(|_| TransportError::Read)?;
        if body.len() > max_bytes {
            return Err(TransportError::TooLarge);
        }
        Ok(Raw {
            status,
            headers,
            body,
        })
    }
}

/// The first value of each header in `names` that `headers` has and that is text. A
/// [`HeaderMap`] looks names up without regard to case.
fn kept_headers(headers: &HeaderMap, names: &[&str]) -> Vec<(String, String)> {
    names
        .iter()
        .filter_map(|name| {
            let value = headers.get(*name)?.to_str().ok()?;
            Some((name.to_string(), value.to_string()))
        })
        .collect()
}

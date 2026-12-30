//! Tests of [`Transport`] over the fake HTTP server, on a manual fake clock: no test reaches the
//! network or waits on real time.

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use bongos_core::time::FakeClock;
use bongos_test_support::http::{FakeServer, Reply};
use futures::FutureExt as _;
use futures::executor::block_on;
use futures::io::{AsyncRead, Cursor};
use http_client::http::{HeaderName, HeaderValue};
use http_client::{AsyncBody, HttpClient, Method, RedirectPolicy};

use crate::{Body, Limits, Raw, RedirectRule, Request, Transport, TransportError};

const URL: &str = "https://api.example.com/v1/items?secret=1";
const MAX_BYTES: usize = 64;
const TIMEOUT: Duration = Duration::from_secs(15);

fn transport(http: Arc<dyn HttpClient>, clock: &FakeClock) -> Transport {
    let limits = Limits {
        max_bytes: MAX_BYTES,
        timeout: TIMEOUT,
    };
    Transport::new(http, limits, Arc::new(clock.clone()))
}

fn get() -> Request {
    Request {
        method: Method::GET,
        url: URL.to_string(),
        headers: Vec::new(),
        body: Body::Empty,
        keep_headers: &[],
    }
}

/// A body of `len` bytes that counts how many of them were read.
struct Counted {
    inner: Cursor<Vec<u8>>,
    read: Arc<AtomicUsize>,
}

fn counted(len: usize) -> (AsyncBody, Arc<AtomicUsize>) {
    let read = Arc::new(AtomicUsize::new(0));
    let body = Counted {
        inner: Cursor::new(vec![b'x'; len]),
        read: read.clone(),
    };
    (AsyncBody::from_reader(body), read)
}

impl AsyncRead for Counted {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<std::io::Result<usize>> {
        let poll = Pin::new(&mut self.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(count)) = &poll {
            self.read.fetch_add(*count, Ordering::SeqCst);
        }
        poll
    }
}

#[test]
fn an_exchange_times_out_at_the_limit_on_fake_time() {
    let clock = FakeClock::manual();
    let (http, _) = FakeServer::new(|_| Reply::hang());
    let transport = transport(http, &clock);
    let mut exchange = transport.exchange(get(), RedirectRule::ReadBody).boxed();

    assert!((&mut exchange).now_or_never().is_none());
    assert!(clock.sleeps() == [TIMEOUT]);
    clock.advance(TIMEOUT - Duration::from_millis(1));
    assert!((&mut exchange).now_or_never().is_none(), "still waiting");
    clock.advance(Duration::from_millis(1));
    assert!(exchange.now_or_never() == Some(Err(TransportError::TimedOut)));
}

#[test]
fn a_body_of_max_bytes_is_accepted_and_one_more_is_too_large() {
    let clock = FakeClock::manual();
    let (http, _) = FakeServer::new(|_| Reply::raw(AsyncBody::from(vec![b'x'; MAX_BYTES])));
    let raw = block_on(transport(http, &clock).exchange(get(), RedirectRule::ReadBody)).unwrap();
    assert!(raw.body.len() == MAX_BYTES);

    let (body, read) = counted(MAX_BYTES * 4);
    let body = std::sync::Mutex::new(Some(body));
    let (http, _) = FakeServer::new(move |_| {
        Reply::raw(body.lock().unwrap().take().unwrap_or_else(AsyncBody::empty))
    });
    let result = block_on(transport(http, &clock).exchange(get(), RedirectRule::ReadBody));
    assert!(result == Err(TransportError::TooLarge));
    assert!(
        read.load(Ordering::SeqCst) == MAX_BYTES + 1,
        "one byte past the limit is read, no more"
    );
}

#[test]
fn a_redirect_is_refused_before_its_body_is_read() {
    let clock = FakeClock::manual();
    let (body, read) = counted(8);
    let body = std::sync::Mutex::new(Some(body));
    let (http, seen) = FakeServer::new(move |_| {
        Reply::raw(body.lock().unwrap().take().unwrap_or_else(AsyncBody::empty))
            .status(302)
            .header("location", "https://evil.example/steal")
    });
    let result = block_on(transport(http, &clock).exchange(get(), RedirectRule::RefuseBeforeBody));
    assert!(result == Err(TransportError::Redirect { status: 302 }));
    assert!(
        read.load(Ordering::SeqCst) == 0,
        "no byte of the body is read"
    );
    assert!(seen.len() == 1, "the redirect was not followed");
}

#[test]
fn a_redirect_is_returned_with_its_body_when_asked() {
    let clock = FakeClock::manual();
    let (http, seen) = FakeServer::new(|_| {
        Reply::raw(AsyncBody::from(b"moved".to_vec()))
            .status(301)
            .header("location", "https://evil.example/steal")
    });
    let mut request = get();
    request.keep_headers = &["location"];
    let raw = block_on(transport(http, &clock).exchange(request, RedirectRule::ReadBody)).unwrap();
    assert!(
        raw == Raw {
            status: 301,
            headers: vec![("location".into(), "https://evil.example/steal".into())],
            body: b"moved".to_vec(),
        }
    );
    assert!(seen.len() == 1, "the redirect was not followed");
}

#[test]
fn a_request_is_sent_as_given_and_never_follows_a_redirect() {
    let clock = FakeClock::manual();
    let (http, seen) = FakeServer::new(|_| Reply::raw(AsyncBody::from(b"{}".to_vec())));
    let request = Request {
        method: Method::POST,
        url: URL.to_string(),
        headers: vec![(
            HeaderName::from_static("content-type"),
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        )],
        body: Body::Form(vec![("channel", "C1".into()), ("text", "a b&c".into())]),
        keep_headers: &[],
    };
    block_on(transport(http, &clock).exchange(request, RedirectRule::ReadBody)).unwrap();
    let seen = seen.all();
    assert!(seen.len() == 1);
    assert!(seen[0].method == "POST");
    assert!(seen[0].uri == URL);
    assert!(seen[0].headers["content-type"] == "application/x-www-form-urlencoded");
    assert!(seen[0].body == b"channel=C1&text=a+b%26c");
    assert!(seen[0].redirect == Some(RedirectPolicy::NoFollow));
}

#[test]
fn only_the_named_headers_are_kept_matched_without_case() {
    let clock = FakeClock::manual();
    let (http, _) = FakeServer::new(|_| {
        Reply::raw(AsyncBody::from(Vec::new()))
            .header("retry-after", "42")
            .header("x-oauth-scopes", "chat:write")
            .header("set-cookie", "session=secret")
    });
    let mut request = get();
    request.keep_headers = &["Retry-After", "X-OAuth-Scopes", "x-absent"];
    let raw = block_on(transport(http, &clock).exchange(request, RedirectRule::ReadBody)).unwrap();
    assert!(
        raw.headers
            == [
                ("Retry-After".to_string(), "42".to_string()),
                ("X-OAuth-Scopes".to_string(), "chat:write".to_string()),
            ]
    );
}

#[test]
fn a_send_failure_keeps_no_text() {
    let clock = FakeClock::manual();
    let (http, _) = FakeServer::new(|_| {
        Reply::fail_with(&format!(
            "connection reset sending GET {URL} with Bearer s3cr3t"
        ))
    });
    let error =
        block_on(transport(http, &clock).exchange(get(), RedirectRule::ReadBody)).unwrap_err();
    assert!(error == TransportError::Send);
    let text = format!("{error:?}");
    for leak in ["example.com", "s3cr3t", "reset"] {
        assert!(!text.contains(leak), "the error holds {leak}");
    }
}

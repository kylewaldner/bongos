//! What the integration clients (Linear, Notion, Slack) have in common.
//!
//! [`Endpoint`] decides where a client sends its requests: its own default, or, in a debug build
//! only, a loopback url from an environment variable so tests and smoke runs can point a client at
//! a local fake server.

mod busy;
mod error;
mod link;
mod rate;
mod secret;
mod status;
mod transport;

pub use busy::{BusyGuard, BusyGuards};
pub use error::{CommonError, IntegrationError};
pub use link::{Hold, HoldScope, Link, LinkState, TokenFact};
pub use rate::{Attempt, Decision, GatePolicy, RateGate, RetryBudget};
pub use secret::{Secret, SecretKind, clean_message};
pub use status::{Counters, IntegrationStatus};
pub use transport::{Body, Limits, Raw, RedirectRule, Request, Transport, TransportError};

use http_client::{Host, Url};

/// How the resolved endpoint ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrailingSlash {
    /// A loopback override gets a `/` appended when it lacks one, so a method name can follow.
    Add,
    /// A loopback override is used as the url normalizes it.
    Keep,
}

/// Where a client sends its requests.
pub struct Endpoint;

impl Endpoint {
    /// The endpoint to use: `override_url` when `is_debug` and the url is
    /// `http://127.0.0.1:<port>/...`, else `default`. A release build ignores the override.
    pub fn resolve(
        override_url: Option<&str>,
        default: &str,
        is_debug: bool,
        slash: TrailingSlash,
    ) -> String {
        match override_url.and_then(loopback_url) {
            Some(url) if is_debug => {
                let mut text = url.to_string();
                if slash == TrailingSlash::Add && !text.ends_with('/') {
                    text.push('/');
                }
                text
            }
            _ => default.to_string(),
        }
    }

    /// [`Endpoint::resolve`] with the override read from the environment variable `var` and this
    /// build's profile.
    pub fn from_env(var: &str, default: &str, slash: TrailingSlash) -> String {
        Self::resolve(
            std::env::var(var).ok().as_deref(),
            default,
            cfg!(debug_assertions),
            slash,
        )
    }
}

/// The parsed [`Url`] when `text` is an `http` url to `127.0.0.1` with an explicit port, no
/// credentials, no query and no fragment.
fn loopback_url(text: &str) -> Option<Url> {
    let url = Url::parse(text.trim()).ok()?;
    let loopback = url.scheme() == "http"
        && url.host() == Some(Host::Ipv4([127, 0, 0, 1].into()))
        && url.port().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none();
    loopback.then_some(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULT: &str = "https://api.example.com/v1";

    fn keep(override_url: Option<&str>, is_debug: bool) -> String {
        Endpoint::resolve(override_url, DEFAULT, is_debug, TrailingSlash::Keep)
    }

    #[test]
    fn the_url_override_is_for_debug_builds_and_loopback_only() {
        let local = "http://127.0.0.1:8123/v1";
        assert!(keep(Some(local), true) == local);
        assert!(keep(Some(" http://127.0.0.1:1/ "), true) == "http://127.0.0.1:1/");
        // A release build ignores it.
        assert!(keep(Some(local), false) == DEFAULT);
        assert!(keep(None, true) == DEFAULT);
        assert!(keep(None, false) == DEFAULT);
    }

    #[test]
    fn a_url_override_that_is_not_loopback_is_ignored() {
        for other in [
            "http://localhost:8123/v1",
            "http://127.0.0.2:8123/",
            "http://127.0.0.1/",
            "https://127.0.0.1:8123/",
            "http://example.com:8123/",
            "http://127.0.0.1.example.com:8123/",
            "http://127.0.0.1.evil.com:8123/",
            "http://127.0.0.1@evil.com:8123/",
            "http://127.0.0.1:8123@evil.com/",
            "http://user:pass@127.0.0.1:8123/",
            "http://127.0.0.1:8123/?key=1",
            "http://127.0.0.1:8123/?next=https://example.com",
            "http://127.0.0.1:8123/#x",
            "http://[::1]:8123/",
            "https://api.example.com/v1",
            "not a url",
            "",
        ] {
            assert!(loopback_url(other).is_none(), "{other}");
            assert!(keep(Some(other), true) == DEFAULT, "{other}");
            assert!(
                Endpoint::resolve(Some(other), DEFAULT, true, TrailingSlash::Add) == DEFAULT,
                "{other}"
            );
        }
    }

    #[test]
    fn a_loopback_override_gets_a_trailing_slash_when_asked() {
        let add = |url, debug| Endpoint::resolve(url, DEFAULT, debug, TrailingSlash::Add);
        assert!(add(Some("http://127.0.0.1:8123/"), true) == "http://127.0.0.1:8123/");
        assert!(add(Some("http://127.0.0.1:8123"), true) == "http://127.0.0.1:8123/");
        assert!(add(Some("http://127.0.0.1:8123/api"), true) == "http://127.0.0.1:8123/api/");
        assert!(add(Some("http://127.0.0.1:8123/api/"), true) == "http://127.0.0.1:8123/api/");
        assert!(add(Some("http://127.0.0.1:8123/"), false) == DEFAULT);
        assert!(add(None, true) == DEFAULT);
        assert!(keep(Some("http://127.0.0.1:8123/api"), true) == "http://127.0.0.1:8123/api");
    }

    #[test]
    fn an_unset_variable_gives_the_default() {
        let var = "BONGOS_INTEGRATION_CORE_TEST_UNSET_VARIABLE";
        assert!(Endpoint::from_env(var, DEFAULT, TrailingSlash::Add) == DEFAULT);
    }
}

#[cfg(test)]
mod secret_tests;

#[cfg(test)]
mod busy_tests;
#[cfg(test)]
mod link_tests;
#[cfg(test)]
mod rate_tests;
#[cfg(test)]
mod transport_tests;

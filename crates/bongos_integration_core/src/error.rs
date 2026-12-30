use std::time::Duration;

/// The failures every integration client shares, so callers can react without knowing the client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommonError {
    Unauthorized,
    RateLimited { retry_after: Option<Duration> },
    NotFound,
    Network,
    Server,
    Other,
}

/// An integration's own error type, viewed as a [`CommonError`].
pub trait IntegrationError {
    fn common(&self) -> CommonError;
}

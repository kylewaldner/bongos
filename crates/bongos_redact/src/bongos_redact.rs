//! Redaction of secret text: the [`SecretValue`] that never prints itself, and (with the
//! `test-support` feature) the shared table of redaction cases and the harness that runs it
//! against each redactor.

#[cfg(any(test, feature = "test-support"))]
pub mod cases;
#[cfg(any(test, feature = "test-support"))]
pub mod check;
mod secret;

pub use secret::SecretValue;

#[cfg(test)]
mod cases_tests;
#[cfg(test)]
mod secret_tests;

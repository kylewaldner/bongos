//! Redaction of secret text: the [`Redactor`] that replaces secret values and pattern matches in
//! a text, a JSON value or a TOML value, the [`SecretValue`] that never prints itself, and (with
//! the `test-support` feature) the shared table of redaction cases and the harness that runs it
//! against each redactor.

#[cfg(any(test, feature = "test-support"))]
pub mod cases;
#[cfg(any(test, feature = "test-support"))]
pub mod check;
pub mod escape;
mod heuristics;
mod redactor;
mod secret;
pub mod walk;

pub use redactor::{DEFAULT_MARKER, Keys, Redactor};
pub use secret::SecretValue;

#[cfg(test)]
mod cases_tests;
#[cfg(test)]
mod heuristics_tests;
#[cfg(test)]
mod redactor_tests;
#[cfg(test)]
mod secret_tests;

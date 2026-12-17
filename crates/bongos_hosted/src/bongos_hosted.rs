//! What a hosted run does on the machine it runs on before its workflow starts. UI-free, so the
//! headless binary can carry it.
//!
//! - [`checkouts`]: clones (or fetches) the code repositories a project declares, with a git
//!   credential helper that reads each repository's token from the environment, never from a
//!   file.

pub mod checkouts;
pub mod requirements;

#[cfg(test)]
mod checkouts_tests;
#[cfg(test)]
mod requirements_tests;
